//! Reads and writes a standard Calibre library: `metadata.db` plus the
//! `Author/Title (id)/Title - Author.ext` folder layout.

use anyhow::{bail, Context, Result};
use rusqlite::{functions::FunctionFlags, params, params_from_iter, types::Value as Sql, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub fn open(library: &Path) -> Result<Connection> {
    std::fs::create_dir_all(library)?;
    let db = library.join("metadata.db");
    let fresh = !db.exists();
    let c = Connection::open(&db).with_context(|| format!("opening {}", db.display()))?;
    c.busy_timeout(std::time::Duration::from_secs(30))?;
    // Calibre's triggers call these; it registers them itself in Python.
    let det = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    c.create_scalar_function("title_sort", 1, det, |x| Ok(title_sort(&x.get::<Option<String>>(0)?.unwrap_or_default())))?;
    c.create_scalar_function("uuid4", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(uuid::Uuid::new_v4().to_string()))?;
    // SQLite's own lower()/LIKE only fold ASCII.
    c.create_scalar_function("ulower", 1, det, |x| Ok(x.get::<Option<String>>(0)?.unwrap_or_default().to_lowercase()))?;
    if fresh {
        c.execute_batch(include_str!("calibre_schema.sql"))?;
        c.execute("INSERT INTO library_id (uuid) VALUES (uuid4())", [])?;
    }
    c.query_row("SELECT count(*) FROM books", [], |r| r.get::<_, i64>(0)).context("not a Calibre library")?;
    Ok(c)
}

pub fn title_sort(t: &str) -> String {
    let t = t.trim();
    for a in ["the ", "a ", "an "] {
        if t.len() > a.len() && t.is_char_boundary(a.len()) && t[..a.len()].eq_ignore_ascii_case(a) {
            return format!("{}, {}", t[a.len()..].trim(), t[..a.len()].trim());
        }
    }
    t.to_string()
}

pub fn author_sort(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    if name.contains(',') || words.len() < 2 || !name.is_ascii() {
        return name.trim().to_string();
    }
    let (last, first) = words.split_last().unwrap();
    format!("{last}, {}", first.join(" "))
}

/// Make a name safe as one path component on any filesystem, within ext4's
/// 255-byte limit. Letters of every script are kept.
pub fn safe_name(s: &str, max_bytes: usize) -> String {
    let mut out: String = s
        .chars()
        .filter(|c| !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
        .map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '_' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    while out.len() > max_bytes {
        out.pop();
    }
    let out = out.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() { "Unknown".into() } else { out }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Meta {
    pub title: String,
    pub authors: Vec<String>,
    pub series: String,
    pub series_index: f64,
    pub tags: Vec<String>,
    pub publisher: String,
    pub languages: Vec<String>,
    pub identifiers: std::collections::BTreeMap<String, String>,
    pub description: String,
    /// 0-5, halves allowed.
    pub rating: f64,
    /// `YYYY-MM-DD`, or empty.
    pub pubdate: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Format {
    pub format: String,
    pub size: i64,
    #[serde(skip)]
    pub file: PathBuf,
}

#[derive(Serialize, Clone, Debug)]
pub struct Book {
    pub id: i64,
    #[serde(flatten)]
    pub meta: Meta,
    pub author_sort: String,
    pub uuid: String,
    pub has_cover: bool,
    pub added: String,
    pub modified: String,
    pub formats: Vec<Format>,
    #[serde(skip)]
    pub path: String,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Query {
    pub q: String,
    pub author: Option<i64>,
    pub series: Option<i64>,
    pub tag: Option<i64>,
    pub publisher: Option<i64>,
    pub language: Option<i64>,
    pub format: String,
    pub sort: String,
    pub page: i64,
    pub per_page: i64,
    /// Restrict to these ids (shelves and reading state, from the other database).
    #[serde(skip)]
    pub ids: Option<Vec<i64>>,
    #[serde(skip)]
    pub exclude: Option<Vec<i64>>,
}

fn names(c: &Connection, sql: &str, id: i64) -> Result<Vec<String>> {
    let v = c.prepare_cached(sql)?.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

pub fn get(c: &Connection, library: &Path, id: i64) -> Result<Option<Book>> {
    let row = c
        .prepare_cached(
            "SELECT title, series_index, author_sort, path, coalesce(uuid,''), has_cover, timestamp, last_modified, pubdate FROM books WHERE id = ?",
        )?
        .query_row([id], |r| {
            let s = |i: usize| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default);
            Ok((s(0)?, r.get::<_, f64>(1)?, s(2)?, s(3)?, s(4)?, r.get::<_, Option<bool>>(5)?, s(6)?, s(7)?, s(8)?))
        })
        .optional()?;
    let Some((title, series_index, author_sort, path, uuid, cover, added, modified, pubdate)) = row else { return Ok(None) };
    let one = |sql: &str| names(c, sql, id).map(|v| v.into_iter().next().unwrap_or_default());
    let dir = library.join(&path);
    let formats = c
        .prepare_cached("SELECT format, uncompressed_size, name FROM data WHERE book = ? ORDER BY format")?
        .query_map([id], |r| {
            let (f, size, name): (String, i64, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let f = f.to_lowercase();
            Ok(Format { file: dir.join(format!("{name}.{f}")), format: f, size })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(Book {
        id,
        meta: Meta {
            title,
            authors: names(c, "SELECT a.name FROM authors a JOIN books_authors_link l ON l.author = a.id WHERE l.book = ? ORDER BY l.id", id)?
                .into_iter()
                .map(|a| a.replace('|', ","))
                .collect(),
            series: one("SELECT s.name FROM series s JOIN books_series_link l ON l.series = s.id WHERE l.book = ?")?,
            series_index,
            tags: names(c, "SELECT t.name FROM tags t JOIN books_tags_link l ON l.tag = t.id WHERE l.book = ? ORDER BY t.name", id)?,
            publisher: one("SELECT p.name FROM publishers p JOIN books_publishers_link l ON l.publisher = p.id WHERE l.book = ?")?,
            languages: names(c, "SELECT g.lang_code FROM languages g JOIN books_languages_link l ON l.lang_code = g.id WHERE l.book = ? ORDER BY l.item_order", id)?,
            identifiers: c
                .prepare_cached("SELECT type, val FROM identifiers WHERE book = ?")?
                .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?,
            description: one("SELECT text FROM comments WHERE book = ?")?,
            rating: c
                .prepare_cached("SELECT r.rating FROM ratings r JOIN books_ratings_link l ON l.rating = r.id WHERE l.book = ?")?
                .query_row([id], |r| r.get::<_, Option<f64>>(0))
                .optional()?
                .flatten()
                .unwrap_or(0.0)
                / 2.0,
            // Calibre stores year 101 for "unknown".
            pubdate: if pubdate.starts_with("01") { String::new() } else { pubdate.chars().take(10).collect() },
        },
        author_sort,
        uuid,
        has_cover: cover.unwrap_or(false),
        added,
        modified,
        formats,
        path,
    }))
}

fn like(term: &str) -> String {
    format!("%{}%", term.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}

pub fn list(c: &Connection, library: &Path, q: &Query) -> Result<(i64, Vec<Book>)> {
    let mut w: Vec<String> = vec!["1".into()];
    let mut a: Vec<Sql> = vec![];
    for term in q.q.split_whitespace().take(12) {
        w.push(
            "(ulower(b.title) LIKE ? ESCAPE '\\' \
             OR EXISTS(SELECT 1 FROM books_authors_link l JOIN authors x ON x.id=l.author WHERE l.book=b.id AND ulower(x.name) LIKE ? ESCAPE '\\') \
             OR EXISTS(SELECT 1 FROM books_series_link l JOIN series x ON x.id=l.series WHERE l.book=b.id AND ulower(x.name) LIKE ? ESCAPE '\\') \
             OR EXISTS(SELECT 1 FROM books_tags_link l JOIN tags x ON x.id=l.tag WHERE l.book=b.id AND ulower(x.name) LIKE ? ESCAPE '\\') \
             OR EXISTS(SELECT 1 FROM identifiers x WHERE x.book=b.id AND x.val LIKE ? ESCAPE '\\'))"
                .into(),
        );
        for _ in 0..5 {
            a.push(like(term).into());
        }
    }
    for (v, table, col) in [
        (q.author, "books_authors_link", "author"),
        (q.series, "books_series_link", "series"),
        (q.tag, "books_tags_link", "tag"),
        (q.publisher, "books_publishers_link", "publisher"),
        (q.language, "books_languages_link", "lang_code"),
    ] {
        if let Some(v) = v {
            w.push(format!("EXISTS(SELECT 1 FROM {table} l WHERE l.book=b.id AND l.{col}=?)"));
            a.push(v.into());
        }
    }
    if !q.format.is_empty() {
        w.push("EXISTS(SELECT 1 FROM data d WHERE d.book=b.id AND d.format=?)".into());
        a.push(q.format.to_uppercase().into());
    }
    for (ids, op) in [(&q.ids, "IN"), (&q.exclude, "NOT IN")] {
        if let Some(ids) = ids {
            let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
            w.push(format!("b.id {op} ({list})"));
        }
    }
    let order = match q.sort.as_str() {
        "title" => "b.sort COLLATE NOCASE",
        "author" => "b.author_sort COLLATE NOCASE, b.sort COLLATE NOCASE",
        "series" => "b.series_index, b.sort COLLATE NOCASE",
        "pubdate" => "b.pubdate DESC, b.id DESC",
        "oldest" => "b.id",
        _ if q.series.is_some() => "b.series_index, b.sort COLLATE NOCASE",
        _ => "b.timestamp DESC, b.id DESC",
    };
    let w = w.join(" AND ");
    let total = c.query_row(&format!("SELECT count(*) FROM books b WHERE {w}"), params_from_iter(&a), |r| r.get(0))?;
    let per = if q.per_page > 0 { q.per_page.min(200) } else { 60 };
    a.push(per.into());
    a.push(((q.page.max(1) - 1) * per).into());
    let ids: Vec<i64> = c
        .prepare(&format!("SELECT b.id FROM books b WHERE {w} ORDER BY {order} LIMIT ? OFFSET ?"))?
        .query_map(params_from_iter(&a), |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.extend(get(c, library, id)?);
    }
    Ok((total, out))
}

/// `(id, name, book count)` for one browse category.
pub fn browse(c: &Connection, kind: &str) -> Result<Vec<(i64, String, i64)>> {
    let sql = match kind {
        "authors" => "SELECT x.id, replace(x.name,'|',','), count(*) FROM authors x JOIN books_authors_link l ON l.author=x.id GROUP BY x.id ORDER BY x.sort COLLATE NOCASE",
        "series" => "SELECT x.id, x.name, count(*) FROM series x JOIN books_series_link l ON l.series=x.id GROUP BY x.id ORDER BY x.sort COLLATE NOCASE",
        "tags" => "SELECT x.id, x.name, count(*) FROM tags x JOIN books_tags_link l ON l.tag=x.id GROUP BY x.id ORDER BY x.name COLLATE NOCASE",
        "publishers" => "SELECT x.id, x.name, count(*) FROM publishers x JOIN books_publishers_link l ON l.publisher=x.id GROUP BY x.id ORDER BY x.name COLLATE NOCASE",
        "languages" => "SELECT x.id, x.lang_code, count(*) FROM languages x JOIN books_languages_link l ON l.lang_code=x.id GROUP BY x.id ORDER BY 3 DESC",
        "formats" => "SELECT 0, lower(format), count(*) FROM data GROUP BY format ORDER BY 3 DESC",
        _ => bail!("unknown category"),
    };
    let v = c.prepare(sql)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn stamp() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S%.6f+00:00").to_string()
}

/// Replace a book's links to `table`, creating names as needed and removing
/// names no book uses any more (Calibre does the same).
fn relink(c: &Connection, id: i64, table: &str, link: &str, name_col: &str, link_col: &str, values: &[String]) -> Result<()> {
    c.execute(&format!("DELETE FROM {link} WHERE book = ?"), [id])?;
    for (i, v) in values.iter().enumerate() {
        let existing: Option<i64> =
            c.query_row(&format!("SELECT id FROM {table} WHERE {name_col} = ?"), [v], |r| r.get(0)).optional()?;
        let vid = match existing {
            Some(x) => x,
            None => {
                match table {
                    "authors" => c.execute("INSERT INTO authors (name, sort) VALUES (?, ?)", params![v, author_sort(v)])?,
                    "series" => c.execute("INSERT INTO series (name, sort) VALUES (?, ?)", params![v, title_sort(v)])?,
                    _ => c.execute(&format!("INSERT INTO {table} ({name_col}) VALUES (?)"), [v])?,
                };
                c.last_insert_rowid()
            }
        };
        if table == "languages" {
            c.execute("INSERT OR IGNORE INTO books_languages_link (book, lang_code, item_order) VALUES (?,?,?)", params![id, vid, i as i64])?;
        } else {
            c.execute(&format!("INSERT OR IGNORE INTO {link} (book, {link_col}) VALUES (?, ?)"), params![id, vid])?;
        }
    }
    c.execute(&format!("DELETE FROM {table} WHERE id NOT IN (SELECT {link_col} FROM {link})"), [])?;
    Ok(())
}

fn clean_list(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for s in v {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if !s.is_empty() && !out.iter().any(|o| o.to_lowercase() == s.to_lowercase()) {
            out.push(s);
        }
    }
    out
}

fn write_meta(c: &Connection, id: i64, m: &Meta) -> Result<()> {
    let mut authors = clean_list(&m.authors);
    if authors.is_empty() {
        authors.push("Unknown".into());
    }
    let sort = authors.iter().map(|a| author_sort(a)).collect::<Vec<_>>().join(" & ");
    let title = if m.title.trim().is_empty() { "Unknown" } else { m.title.trim() };
    let pubdate = chrono::NaiveDate::parse_from_str(&m.pubdate, "%Y-%m-%d")
        .map(|d| format!("{d} 00:00:00+00:00"))
        .unwrap_or_else(|_| "0101-01-01 00:00:00+00:00".into());
    c.execute(
        "UPDATE books SET title = ?, author_sort = ?, series_index = ?, pubdate = ?, last_modified = ? WHERE id = ?",
        params![title, sort, if m.series_index > 0.0 { m.series_index } else { 1.0 }, pubdate, stamp(), id],
    )?;
    let one = |s: &str| clean_list(&[s.to_string()]);
    let stored: Vec<String> = authors.iter().map(|a| a.replace(',', "|")).collect();
    relink(c, id, "authors", "books_authors_link", "name", "author", &stored)?;
    relink(c, id, "series", "books_series_link", "name", "series", &one(&m.series))?;
    relink(c, id, "tags", "books_tags_link", "name", "tag", &clean_list(&m.tags))?;
    relink(c, id, "publishers", "books_publishers_link", "name", "publisher", &one(&m.publisher))?;
    let langs: Vec<String> = m.languages.iter().filter_map(|l| lang3(l)).collect();
    relink(c, id, "languages", "books_languages_link", "lang_code", "lang_code", &clean_list(&langs))?;
    c.execute("DELETE FROM identifiers WHERE book = ?", [id])?;
    for (k, v) in &m.identifiers {
        let k = k.trim().to_lowercase();
        if !k.is_empty() && !v.trim().is_empty() {
            c.execute("INSERT OR REPLACE INTO identifiers (book, type, val) VALUES (?,?,?)", params![id, k, v.trim()])?;
        }
    }
    c.execute("DELETE FROM comments WHERE book = ?", [id])?;
    if !m.description.trim().is_empty() {
        c.execute("INSERT INTO comments (book, text) VALUES (?, ?)", params![id, m.description.trim()])?;
    }
    c.execute("DELETE FROM books_ratings_link WHERE book = ?", [id])?;
    let stars = (m.rating.clamp(0.0, 5.0) * 2.0).round() as i64;
    if stars > 0 {
        c.execute("INSERT OR IGNORE INTO ratings (rating) VALUES (?)", [stars])?;
        c.execute("INSERT INTO books_ratings_link (book, rating) SELECT ?, id FROM ratings WHERE rating = ?", params![id, stars])?;
    }
    Ok(())
}

fn folder_for(title: &str, author: &str, id: i64) -> (String, String) {
    let (t, a) = (safe_name(title, 120), safe_name(author, 80));
    (format!("{a}/{t} ({id})"), format!("{t} - {a}"))
}

/// Move across filesystems when a rename is not possible, without leaving a
/// half-written destination behind.
pub fn move_file(src: &Path, dst: &Path) -> Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let tmp = dst.with_extension("rl-partial");
    let r = std::fs::copy(src, &tmp).and_then(|_| std::fs::rename(&tmp, dst));
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("copying to {}", dst.display()));
    }
    std::fs::remove_file(src).with_context(|| format!("removing {}", src.display()))
}

/// Add a book. `src` is moved into the library.
pub fn add(c: &mut Connection, library: &Path, m: &Meta, src: &Path, format: &str, cover: Option<&[u8]>) -> Result<i64> {
    let size = std::fs::metadata(src)?.len() as i64;
    let tx = c.transaction()?;
    let now = stamp();
    tx.execute("INSERT INTO books (title, timestamp, last_modified) VALUES (?, ?, ?)", params![m.title, now, now])?;
    let id = tx.last_insert_rowid();
    write_meta(&tx, id, m)?;
    let book = get(&tx, library, id)?.context("new book")?;
    let (path, name) = folder_for(&book.meta.title, &book.meta.authors[0], id);
    let dir = library.join(&path);
    std::fs::create_dir_all(&dir)?;
    let res = (|| -> Result<()> {
        tx.execute("UPDATE books SET path = ?, has_cover = ? WHERE id = ?", params![path, cover.is_some(), id])?;
        tx.execute(
            "INSERT INTO data (book, format, uncompressed_size, name) VALUES (?, ?, ?, ?)",
            params![id, format.to_uppercase(), size, name],
        )?;
        if let Some(b) = cover {
            std::fs::write(dir.join("cover.jpg"), b)?;
        }
        std::fs::write(dir.join("metadata.opf"), opf(&get(&tx, library, id)?.context("new book")?))?;
        Ok(())
    })();
    // The file moves last, so a failure above never strands the original.
    let file = dir.join(format!("{name}.{}", format.to_lowercase()));
    if let Err(e) = res.and_then(|_| move_file(src, &file)) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    if let Err(e) = tx.commit() {
        let _ = move_file(&file, src);
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e.into());
    }
    Ok(id)
}

pub fn add_format(c: &Connection, library: &Path, id: i64, src: &Path, format: &str) -> Result<()> {
    let b = get(c, library, id)?.context("no such book")?;
    if b.formats.iter().any(|f| f.format.eq_ignore_ascii_case(format)) {
        bail!("this book already has a {} file", format.to_uppercase());
    }
    let name = match b.formats.first().and_then(|f| f.file.file_stem()) {
        Some(s) => s.to_string_lossy().to_string(),
        None => folder_for(&b.meta.title, &b.meta.authors[0], id).1,
    };
    let dir = library.join(&b.path);
    std::fs::create_dir_all(&dir)?;
    let size = std::fs::metadata(src)?.len() as i64;
    move_file(src, &dir.join(format!("{name}.{}", format.to_lowercase())))?;
    c.execute(
        "INSERT INTO data (book, format, uncompressed_size, name) VALUES (?, ?, ?, ?)",
        params![id, format.to_uppercase(), size, name],
    )?;
    c.execute("UPDATE books SET last_modified = ? WHERE id = ?", params![stamp(), id])?;
    Ok(())
}

pub fn remove_format(c: &Connection, library: &Path, id: i64, format: &str) -> Result<()> {
    let b = get(c, library, id)?.context("no such book")?;
    let f = b.formats.iter().find(|f| f.format.eq_ignore_ascii_case(format)).context("no such format")?;
    if b.formats.len() == 1 {
        bail!("this is the book's only file; delete the book instead");
    }
    let trash = library.join(".caltrash/f").join(id.to_string());
    std::fs::create_dir_all(&trash)?;
    if f.file.exists() {
        move_file(&f.file, &trash.join(f.file.file_name().context("file name")?))?;
    }
    c.execute("DELETE FROM data WHERE book = ? AND format = ?", params![id, format.to_uppercase()])?;
    Ok(())
}

/// Save edits, renaming the book's folder and files when title or author changed.
pub fn update(c: &mut Connection, library: &Path, id: i64, m: &Meta) -> Result<()> {
    let old = get(c, library, id)?.context("no such book")?;
    let tx = c.transaction()?;
    write_meta(&tx, id, m)?;
    let new = get(&tx, library, id)?.context("no such book")?;
    let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
    if new.meta.title != old.meta.title || new.meta.authors.first() != old.meta.authors.first() {
        let (path, name) = folder_for(&new.meta.title, &new.meta.authors[0], id);
        let (from, to) = (library.join(&old.path), library.join(&path));
        let res = (|| -> Result<()> {
            if from != to {
                std::fs::create_dir_all(to.parent().context("parent")?)?;
                std::fs::rename(&from, &to).context("renaming the book folder")?;
                moved.push((from.clone(), to.clone()));
            }
            for f in &old.formats {
                let cur = to.join(f.file.file_name().context("file name")?);
                let want = to.join(format!("{name}.{}", f.format));
                if cur != want && cur.exists() {
                    std::fs::rename(&cur, &want)?;
                    moved.push((cur, want));
                }
            }
            tx.execute("UPDATE books SET path = ? WHERE id = ?", params![path, id])?;
            tx.execute("UPDATE data SET name = ? WHERE book = ?", params![name, id])?;
            Ok(())
        })();
        if let Err(e) = res {
            undo(&moved);
            return Err(e);
        }
        if from != to {
            // Drops the old author folder only if it is now empty.
            let _ = from.parent().filter(|p| *p != library).map(std::fs::remove_dir);
        }
    }
    if let Err(e) = tx.commit() {
        undo(&moved);
        return Err(e.into());
    }
    write_opf(c, library, id)
}

fn undo(moved: &[(PathBuf, PathBuf)]) {
    for (from, to) in moved.iter().rev() {
        if let Some(p) = from.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let _ = std::fs::rename(to, from);
    }
}

pub fn write_opf(c: &Connection, library: &Path, id: i64) -> Result<()> {
    if let Some(b) = get(c, library, id)? {
        std::fs::write(library.join(&b.path).join("metadata.opf"), opf(&b))?;
    }
    Ok(())
}

pub fn set_cover(c: &Connection, library: &Path, id: i64, jpeg: &[u8]) -> Result<()> {
    let b = get(c, library, id)?.context("no such book")?;
    std::fs::write(library.join(&b.path).join("cover.jpg"), jpeg)?;
    c.execute("UPDATE books SET has_cover = 1, last_modified = ? WHERE id = ?", params![stamp(), id])?;
    Ok(())
}

/// Move a book to the library's trash folder (the one Calibre uses).
pub fn delete(c: &Connection, library: &Path, id: i64) -> Result<String> {
    let b = get(c, library, id)?.context("no such book")?;
    // A damaged row with an empty path must never move the whole library.
    if !b.path.is_empty() && !b.path.contains("..") {
        let dir = library.join(&b.path);
        if dir.is_dir() {
            let _ = std::fs::write(dir.join("metadata.opf"), opf(&b));
            let trash = library.join(".caltrash/b");
            std::fs::create_dir_all(&trash)?;
            let to = trash.join(id.to_string());
            if to.exists() {
                std::fs::remove_dir_all(&to)?;
            }
            std::fs::rename(&dir, &to).context("moving to trash")?;
            let _ = dir.parent().filter(|p| *p != library).map(std::fs::remove_dir);
        }
    }
    c.execute("DELETE FROM books WHERE id = ?", [id])?;
    for (t, l, col) in [
        ("authors", "books_authors_link", "author"),
        ("series", "books_series_link", "series"),
        ("tags", "books_tags_link", "tag"),
        ("publishers", "books_publishers_link", "publisher"),
        ("languages", "books_languages_link", "lang_code"),
    ] {
        c.execute(&format!("DELETE FROM {t} WHERE id NOT IN (SELECT {col} FROM {l})"), [])?;
    }
    Ok(b.meta.title)
}

/// Books that share a title and first author.
pub fn duplicates(c: &Connection, library: &Path) -> Result<Vec<Vec<Book>>> {
    let groups: Vec<String> = c
        .prepare(
            "SELECT group_concat(id) FROM books GROUP BY ulower(trim(title)), ulower(coalesce(author_sort,'')) HAVING count(*) > 1",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = vec![];
    for g in groups {
        let mut v = vec![];
        for id in g.split(',').filter_map(|s| s.parse().ok()) {
            v.extend(get(c, library, id)?);
        }
        out.push(v);
    }
    Ok(out)
}

pub fn find_same(c: &Connection, title: &str, author: &str) -> Result<Option<i64>> {
    Ok(c.query_row(
        "SELECT b.id FROM books b JOIN books_authors_link l ON l.book=b.id JOIN authors a ON a.id=l.author
         WHERE ulower(b.title) = ? AND ulower(a.name) = ? ORDER BY b.id LIMIT 1",
        params![title.trim().to_lowercase(), author.trim().to_lowercase().replace(',', "|")],
        |r| r.get(0),
    )
    .optional()?)
}

pub fn xml(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn opf(b: &Book) -> String {
    let m = &b.meta;
    let mut s = format!(
        "<?xml version='1.0' encoding='utf-8'?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" unique-identifier=\"uuid_id\" version=\"2.0\">\n    <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:opf=\"http://www.idpf.org/2007/opf\">\n        <dc:identifier opf:scheme=\"calibre\" id=\"calibre_id\">{}</dc:identifier>\n        <dc:identifier opf:scheme=\"uuid\" id=\"uuid_id\">{}</dc:identifier>\n        <dc:title>{}</dc:title>\n",
        b.id, xml(&b.uuid), xml(&m.title)
    );
    let mut el = |t: String| {
        s.push_str("        ");
        s.push_str(&t);
        s.push('\n');
    };
    for a in &m.authors {
        el(format!("<dc:creator opf:file-as=\"{}\" opf:role=\"aut\">{}</dc:creator>", xml(&author_sort(a)), xml(a)));
    }
    if !m.pubdate.is_empty() {
        el(format!("<dc:date>{}T00:00:00+00:00</dc:date>", xml(&m.pubdate)));
    }
    if !m.description.is_empty() {
        el(format!("<dc:description>{}</dc:description>", xml(&m.description)));
    }
    if !m.publisher.is_empty() {
        el(format!("<dc:publisher>{}</dc:publisher>", xml(&m.publisher)));
    }
    for (k, v) in &m.identifiers {
        el(format!("<dc:identifier opf:scheme=\"{}\">{}</dc:identifier>", xml(&k.to_uppercase()), xml(v)));
    }
    for l in &m.languages {
        el(format!("<dc:language>{}</dc:language>", xml(l)));
    }
    for t in &m.tags {
        el(format!("<dc:subject>{}</dc:subject>", xml(t)));
    }
    if !m.series.is_empty() {
        el(format!("<meta name=\"calibre:series\" content=\"{}\"/>", xml(&m.series)));
        el(format!("<meta name=\"calibre:series_index\" content=\"{}\"/>", m.series_index));
    }
    if m.rating > 0.0 {
        el(format!("<meta name=\"calibre:rating\" content=\"{}\"/>", m.rating * 2.0));
    }
    el(format!("<meta name=\"calibre:timestamp\" content=\"{}\"/>", xml(&b.added)));
    s.push_str("    </metadata>\n    <guide>\n        <reference type=\"cover\" title=\"Cover\" href=\"cover.jpg\"/>\n    </guide>\n</package>\n");
    s
}

/// ISO 639-2/3 code for a language tag; Calibre stores three-letter codes.
pub fn lang3(l: &str) -> Option<String> {
    let l = l.trim().to_lowercase();
    let base = l.split(['-', '_']).next().unwrap_or("").to_string();
    let code = match base.as_str() {
        "" | "und" | "mul" | "zxx" => return None,
        "en" => "eng", "ar" => "ara", "fr" | "fre" => "fra", "de" | "ger" => "deu", "es" => "spa", "it" => "ita",
        "pt" => "por", "ru" => "rus", "zh" | "chi" => "zho", "ja" => "jpn", "ko" => "kor", "tr" => "tur", "fa" | "per" => "fas",
        "he" => "heb", "ur" => "urd", "hi" => "hin", "nl" | "dut" => "nld", "pl" => "pol", "sv" => "swe", "da" => "dan",
        "no" | "nb" => "nor", "fi" => "fin", "el" | "gre" => "ell", "la" => "lat", "uk" => "ukr", "cs" | "cze" => "ces",
        "ro" | "rum" => "ron", "hu" => "hun", "id" => "ind", "vi" => "vie", "th" => "tha", "bg" => "bul", "sr" => "srp",
        "hr" => "hrv", "ca" => "cat", "english" => "eng", "arabic" => "ara", "french" => "fra", "german" => "deu",
        "spanish" => "spa", x if x.len() == 3 && x.is_ascii() => return Some(x.to_string()),
        _ => return None,
    };
    Some(code.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(title: &str, author: &str) -> Meta {
        Meta { title: title.into(), authors: vec![author.into()], tags: vec!["Test".into()], languages: vec!["ar".into()], ..Default::default() }
    }

    #[test]
    fn library_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let lib = d.path().join("lib");
        let mut c = open(&lib).unwrap();
        let src = d.path().join("x.epub");
        std::fs::write(&src, b"book").unwrap();
        let id = add(&mut c, &lib, &meta("موسوعة: الأحجار", "Herbert, Frank"), &src, "epub", None).unwrap();
        assert!(!src.exists());
        let b = get(&c, &lib, id).unwrap().unwrap();
        assert!(b.formats[0].file.exists());
        assert_eq!(b.meta.authors, ["Herbert, Frank"]);
        assert_eq!(b.meta.languages, ["ara"]);
        assert_eq!(b.uuid.len(), 36, "Calibre's insert trigger ran");

        let mut m = b.meta.clone();
        m.title = "The New Title".into();
        m.series = "Saga".into();
        m.rating = 4.5;
        m.tags = vec!["Other".into()];
        update(&mut c, &lib, id, &m).unwrap();
        let n = get(&c, &lib, id).unwrap().unwrap();
        assert!(n.formats[0].file.exists() && n.formats[0].file.to_string_lossy().contains("The New Title"));
        assert!(!lib.join(&b.path).exists());
        assert_eq!((n.meta.rating, n.meta.series.as_str()), (4.5, "Saga"));
        assert_eq!(browse(&c, "tags").unwrap().len(), 1, "unused tags are removed");

        let q = |s: &str| list(&c, &lib, &Query { q: s.into(), ..Default::default() }).unwrap().0;
        assert_eq!((q("new frank"), q("SAGA"), q("100%"), q("nothing")), (1, 1, 0, 0));

        delete(&c, &lib, id).unwrap();
        assert!(get(&c, &lib, id).unwrap().is_none());
        assert!(lib.join(format!(".caltrash/b/{id}/metadata.opf")).exists());
    }

    #[test]
    fn names_are_safe() {
        assert_eq!(safe_name("../../etc/passwd", 100), "_.._etc_passwd");
        assert_eq!(safe_name("...", 100), "Unknown");
        assert!(safe_name(&"ك".repeat(300), 120).len() <= 120);
        assert_eq!(title_sort("The Hobbit"), "Hobbit, The");
        assert_eq!(author_sort("Frank Herbert"), "Herbert, Frank");
    }
}
