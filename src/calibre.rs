use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Row;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibreMetadata {
    pub calibre_id: i64,
    pub title: String,
    pub authors: Vec<String>,
    pub tags: Vec<String>,
    pub series: Option<String>,
    pub series_index: f64,
    pub description: String,
    pub relative_path: String,
    pub has_cover: bool,
    pub files: Vec<(String, PathBuf, i64)>, // (format_lower, full_path, size)
}

/// Resolve the `cover.jpg` path for a Calibre book entry if present on disk.
pub fn resolve_cover_path(library_dir: &Path, relative_path: &str, has_cover: bool) -> Option<PathBuf> {
    if !has_cover || relative_path.trim().is_empty() {
        return None;
    }
    let cover = library_dir.join(relative_path).join("cover.jpg");
    if cover.is_file() {
        Some(cover)
    } else {
        None
    }
}

/// Read Calibre's `metadata.db` in read-only mode so we never lock or corrupt Calibre's DB.
pub async fn load_calibre_metadata(library_dir: &Path) -> Result<Vec<CalibreMetadata>, String> {
    let db_path = library_dir.join("metadata.db");
    if !db_path.is_file() {
        return Ok(Vec::new());
    }

    let dsn = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    let opts = SqliteConnectOptions::from_str(&dsn)
        .map_err(|e| e.to_string())?
        .read_only(true);

    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(opts)
        .await
        .map_err(|e| format!("Failed opening metadata.db: {e}"))?;

    // Authors per book
    let mut authors_map: HashMap<i64, Vec<String>> = HashMap::new();
    if let Ok(rows) = sqlx::query(
        "SELECT l.book, a.name FROM books_authors_link l INNER JOIN authors a ON a.id = l.author ORDER BY l.id",
    )
    .fetch_all(&pool)
    .await
    {
        for r in rows {
            authors_map
                .entry(r.get::<i64, _>("book"))
                .or_default()
                .push(r.get::<String, _>("name"));
        }
    }

    // Tags per book
    let mut tags_map: HashMap<i64, Vec<String>> = HashMap::new();
    if let Ok(rows) = sqlx::query(
        "SELECT l.book, t.name FROM books_tags_link l INNER JOIN tags t ON t.id = l.tag ORDER BY t.name",
    )
    .fetch_all(&pool)
    .await
    {
        for r in rows {
            tags_map
                .entry(r.get::<i64, _>("book"))
                .or_default()
                .push(r.get::<String, _>("name"));
        }
    }

    // Series per book
    let mut series_map: HashMap<i64, String> = HashMap::new();
    if let Ok(rows) = sqlx::query(
        "SELECT l.book, s.name FROM books_series_link l INNER JOIN series s ON s.id = l.series",
    )
    .fetch_all(&pool)
    .await
    {
        for r in rows {
            series_map.insert(r.get::<i64, _>("book"), r.get::<String, _>("name"));
        }
    }

    // Descriptions (comments) per book
    let mut comments_map: HashMap<i64, String> = HashMap::new();
    if let Ok(rows) = sqlx::query("SELECT book, text FROM comments")
        .fetch_all(&pool)
        .await
    {
        for r in rows {
            comments_map.insert(r.get::<i64, _>("book"), r.get::<String, _>("text"));
        }
    }

    // Book files (data table)
    let mut files_map: HashMap<i64, Vec<(String, PathBuf, i64)>> = HashMap::new();
    if let Ok(rows) = sqlx::query(
        "SELECT d.book, d.format, d.name, d.uncompressed_size, b.path
         FROM data d INNER JOIN books b ON b.id = d.book",
    )
    .fetch_all(&pool)
    .await
    {
        for r in rows {
            let book_id: i64 = r.get("book");
            let fmt = r.get::<String, _>("format").to_ascii_lowercase();
            let name: String = r.get("name");
            let size: i64 = r.get("uncompressed_size");
            let rel: String = r.get("path");
            let full = library_dir.join(&rel).join(format!("{name}.{fmt}"));
            files_map.entry(book_id).or_default().push((fmt, full, size));
        }
    }

    let book_rows = sqlx::query(
        "SELECT id, title, path, series_index, has_cover FROM books ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .map_err(|e| format!("Failed reading books table: {e}"))?;

    let mut out = Vec::with_capacity(book_rows.len());
    for r in book_rows {
        let id: i64 = r.get("id");
        out.push(CalibreMetadata {
            calibre_id: id,
            title: r.get("title"),
            authors: authors_map.remove(&id).unwrap_or_else(|| vec!["Unknown".to_string()]),
            tags: tags_map.remove(&id).unwrap_or_default(),
            series: series_map.remove(&id),
            series_index: r.get::<f64, _>("series_index"),
            description: comments_map.remove(&id).unwrap_or_default(),
            relative_path: r.get("path"),
            has_cover: r.get::<i64, _>("has_cover") != 0,
            files: files_map.remove(&id).unwrap_or_default(),
        });
    }

    Ok(out)
}

/// Sync Calibre `metadata.db` titles, authors, series, tags, descriptions, and cover paths into RustedLibrary's DB.
pub async fn sync_calibre_into_db(
    pool: &sqlx::SqlitePool,
    library_dir: &Path,
) -> Result<usize, String> {
    let items = load_calibre_metadata(library_dir).await?;
    let mut updated = 0usize;

    for meta in items {
        let author_str = meta.authors.join(", ");
        let tags_str = meta.tags.join(", ");
        let cover_path = resolve_cover_path(library_dir, &meta.relative_path, meta.has_cover)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        for (fmt, full_path, size) in meta.files {
            if !full_path.is_file() {
                continue;
            }
            let path_str = full_path.to_string_lossy().to_string();
            let _ = sqlx::query(
                "INSERT INTO books (title, author, format, file_path, file_size, description, cover_url, series, series_index, tags)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(file_path) DO UPDATE SET
                   title = excluded.title,
                   author = excluded.author,
                   description = excluded.description,
                   cover_url = excluded.cover_url,
                   series = excluded.series,
                   series_index = excluded.series_index,
                   tags = excluded.tags,
                   file_size = excluded.file_size",
            )
            .bind(&meta.title)
            .bind(&author_str)
            .bind(&fmt)
            .bind(&path_str)
            .bind(size)
            .bind(&meta.description)
            .bind(&cover_path)
            .bind(meta.series.as_deref().unwrap_or(""))
            .bind(meta.series_index)
            .bind(&tags_str)
            .execute(pool)
            .await;
            updated += 1;
        }
    }

    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_cover_path_missing() {
        assert_eq!(
            resolve_cover_path(Path::new("/nonexistent"), "Author/Book (1)", false),
            None
        );
        assert_eq!(
            resolve_cover_path(Path::new("/nonexistent"), "", true),
            None
        );
    }

    #[test]
    fn test_resolve_cover_path_exists() {
        let dir = std::env::temp_dir().join("rl_calibre_cover_test");
        let book_dir = dir.join("Author/Book (1)");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&book_dir).unwrap();
        let cover = book_dir.join("cover.jpg");
        std::fs::write(&cover, b"fakejpg").unwrap();
        assert_eq!(
            resolve_cover_path(&dir, "Author/Book (1)", true),
            Some(cover)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
