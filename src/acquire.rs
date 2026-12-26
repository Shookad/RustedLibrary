//! Finding books and downloading them (the Shelfmark half): metadata search,
//! release search per source, a download queue and import into the library.
//!
//! Sources: Project Gutenberg and the Internet Archive's unrestricted texts
//! directly, and whatever indexers the owner has set up in Prowlarr, fetched
//! through qBittorrent.

use anyhow::{bail, Context, Result};
use futures::StreamExt;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

use crate::downloads::{self, DownloadConfig};
use crate::{extract, ingest, store, App};

const MAX_DOWNLOAD: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Fetch {
    /// A direct file link on the source's own site.
    Http { url: String },
    /// An Internet Archive item; the file is chosen when the download starts.
    Archive { id: String },
    Torrent { url: String },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Release {
    pub source: String,
    pub indexer: String,
    pub title: String,
    pub author: String,
    pub format: String,
    pub size: i64,
    pub seeders: Option<i64>,
    pub language: String,
    pub info_url: String,
    pub fetch: Fetch,
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_string()
}

fn first(v: &Value, k: &str) -> String {
    v[k].as_str().or_else(|| v[k][0].as_str()).unwrap_or_default().to_string()
}

async fn get_json(app: &App, url: &str, limit: u64) -> Result<Value> {
    let r = app.http.get(url).timeout(Duration::from_secs(limit)).send().await.map_err(|e| e.without_url())?;
    if !r.status().is_success() {
        bail!("HTTP {}", r.status().as_u16());
    }
    Ok(r.json().await.map_err(|e| e.without_url())?)
}

// ---------- Metadata ----------

/// Search Open Library and Google Books. Returns results and per-source errors.
pub async fn metadata(app: &App, q: &str) -> (Vec<Value>, Vec<String>) {
    let e = urlencoding::encode(q);
    let ol = format!("https://openlibrary.org/search.json?q={e}&limit=20&fields=key,title,author_name,first_publish_year,isbn,cover_i,publisher,subject,language");
    let gb = format!("https://www.googleapis.com/books/v1/volumes?q={e}&maxResults=20");
    let (ol, gb) = tokio::join!(get_json(app, &ol, 20), get_json(app, &gb, 15));
    let (mut out, mut errs) = (vec![], vec![]);
    match gb {
        Ok(v) => {
            for i in v["items"].as_array().into_iter().flatten() {
                let b = &i["volumeInfo"];
                let isbn = b["industryIdentifiers"].as_array().and_then(|a| {
                    a.iter().find(|x| x["type"] == "ISBN_13").or(a.first()).map(|x| s(x, "identifier"))
                });
                out.push(json!({
                    "source": "Google Books", "title": s(b, "title"), "authors": b["authors"], "publisher": s(b, "publisher"),
                    "pubdate": extract::date(&s(b, "publishedDate")), "description": extract::strip_scripts(&s(b, "description")),
                    "tags": b["categories"], "languages": [s(b, "language")], "isbn": isbn.unwrap_or_default(),
                    "rating": b["averageRating"].as_f64().unwrap_or(0.0),
                    "cover_url": s(&b["imageLinks"], "thumbnail").replace("http://", "https://").replace("&edge=curl", ""),
                }));
            }
        }
        Err(e) => errs.push(format!("Google Books: {e}")),
    }
    match ol {
        Ok(v) => {
            for d in v["docs"].as_array().into_iter().flatten() {
                let tags: Vec<&str> = d["subject"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).filter(|x| !x.contains(':') && x.len() < 40).take(5).collect();
                let langs: Vec<&str> = d["language"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).take(1).collect();
                out.push(json!({
                    "source": "Open Library", "title": s(d, "title"), "authors": d["author_name"], "publisher": first(d, "publisher"),
                    "pubdate": d["first_publish_year"].as_i64().map(|y| format!("{y:04}-01-01")).unwrap_or_default(),
                    "description": "", "tags": tags, "languages": langs, "isbn": first(d, "isbn"), "rating": 0,
                    "cover_url": d["cover_i"].as_i64().map(|c| format!("https://covers.openlibrary.org/b/id/{c}-L.jpg")).unwrap_or_default(),
                }));
            }
        }
        Err(e) => errs.push(format!("Open Library: {e}")),
    }
    (out, errs)
}

/// Covers may only be fetched from the metadata providers, so a request cannot
/// make the server reach into the local network.
pub async fn fetch_cover(app: &App, url: &str) -> Result<Vec<u8>> {
    let mut u = reqwest::Url::parse(url).context("not a URL")?;
    for _ in 0..5 {
        let host = u.host_str().unwrap_or_default().to_string();
        let ok = ["openlibrary.org", "archive.org", "books.google.com", "googleusercontent.com", "gutenberg.org"]
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")));
        if u.scheme() != "https" || !ok {
            bail!("covers can only come from Open Library, Google Books, Gutenberg or the Internet Archive; upload the image instead");
        }
        let r = app.http_no_redirect.get(u.clone()).timeout(Duration::from_secs(30)).send().await?;
        if r.status().is_redirection() {
            let l = r.headers().get("location").and_then(|l| l.to_str().ok()).context("bad redirect")?;
            u = u.join(l)?;
            continue;
        }
        let r = r.error_for_status()?;
        let mut data = vec![];
        let mut st = r.bytes_stream();
        while let Some(c) = st.next().await {
            data.extend_from_slice(&c?);
            if data.len() > 20 * 1024 * 1024 {
                bail!("cover is too large");
            }
        }
        return tokio::task::spawn_blocking(move || extract::jpeg(&data, 1400)).await?;
    }
    bail!("too many redirects")
}

// ---------- Release search ----------

async fn gutenberg(app: &App, q: &str) -> Result<Vec<Release>> {
    let url = format!("https://www.gutenberg.org/ebooks/search.opds/?query={}", urlencoding::encode(q));
    let xml = app.http.get(url).timeout(Duration::from_secs(25)).send().await?.error_for_status()?.text().await?;
    Ok(parse_gutenberg_opds(&xml))
}

fn parse_gutenberg_opds(xml: &str) -> Vec<Release> {
    let tag = |e: &str, name: &str| {
        let body = e.split_once(&format!("<{name}"))?.1.split_once('>')?.1.split_once(&format!("</{name}>"))?.0;
        Some(quick_xml::escape::unescape(body).map(|c| c.into_owned()).unwrap_or_else(|_| body.to_string()))
    };
    xml.split("<entry>").skip(1).filter_map(|e| {
        let id: u64 = tag(e, "id")?.strip_prefix("https://www.gutenberg.org/ebooks/")?.trim_end_matches(".opds").parse().ok()?;
        Some(Release {
            source: "gutenberg".into(),
            indexer: "Project Gutenberg".into(),
            title: tag(e, "title")?.split_whitespace().collect::<Vec<_>>().join(" "),
            author: tag(e, "content").unwrap_or_default(),
            format: "epub".into(),
            size: 0,
            seeders: None,
            language: String::new(),
            info_url: format!("https://www.gutenberg.org/ebooks/{id}"),
            fetch: Fetch::Http { url: format!("https://www.gutenberg.org/ebooks/{id}.epub3.images") },
        })
    }).collect()
}

async fn archive(app: &App, q: &str) -> Result<Vec<Release>> {
    let words: String = q.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    let query = format!("({}) AND mediatype:texts AND format:(EPUB OR \"Text PDF\") AND NOT access-restricted-item:true AND NOT collection:(inlibrary OR printdisabled)", words.split_whitespace().collect::<Vec<_>>().join(" "));
    let url = format!("https://archive.org/advancedsearch.php?q={}&fl[]=identifier&fl[]=title&fl[]=creator&fl[]=language&fl[]=item_size&sort[]=downloads+desc&rows=25&output=json", urlencoding::encode(&query));
    let v = get_json(app, &url, 40).await?;
    Ok(v["response"]["docs"].as_array().into_iter().flatten().map(|d| Release {
        source: "archive".into(),
        indexer: "Internet Archive".into(),
        title: first(d, "title"),
        author: first(d, "creator"),
        format: "epub/pdf".into(),
        size: 0,
        seeders: None,
        language: first(d, "language"),
        info_url: format!("https://archive.org/details/{}", s(d, "identifier")),
        fetch: Fetch::Archive { id: s(d, "identifier") },
    }).collect())
}

/// Download settings: the environment, overridden by the settings page. The
/// Prowlarr key may also come from Prowlarr's own config file.
async fn config(app: &App) -> DownloadConfig {
    let get = |k: &'static str| async move { app.setting(k).await.filter(|v| !v.is_empty()) };
    let trim = |u: String| u.trim_end_matches('/').to_string();
    let mut c = app.cfg.download.clone();
    c.prowlarr_url = get("prowlarr_url").await.map(trim).or(c.prowlarr_url);
    c.qbit_url = get("qbittorrent_url").await.map(trim).or(c.qbit_url);
    if let Some(p) = get("qbittorrent_path").await {
        c.qbit_save_path = p;
    }
    c.prowlarr_api_key = get("prowlarr_key").await.or(c.prowlarr_api_key);
    if c.prowlarr_api_key.is_none() {
        if let Some(p) = &app.cfg.prowlarr_config {
            let x = tokio::fs::read_to_string(p).await.unwrap_or_default();
            c.prowlarr_api_key = x.split("<ApiKey>").nth(1).and_then(|k| k.split('<').next()).map(str::to_string);
        }
    }
    c
}

async fn prowlarr(app: &App, q: &str) -> Result<Vec<Release>> {
    let hits = downloads::search_prowlarr(&app.http, &config(app).await, q).await.map_err(anyhow::Error::msg)?;
    Ok(hits.into_iter().filter(|h| h.protocol == "torrent").filter_map(|h| {
        let url = h.magnet_url.or(h.download_url).or(Some(h.guid)).filter(|u| u.starts_with("magnet:") || u.starts_with("http"))?;
        Some(Release {
            source: "prowlarr".into(), indexer: h.indexer, title: h.title, author: String::new(), format: h.format.unwrap_or_default(),
            size: h.size as i64, seeders: Some(h.seeders as i64), language: String::new(), info_url: h.info_url, fetch: Fetch::Torrent { url },
        })
    }).take(150).collect())
}

pub async fn releases(app: &App, source: &str, q: &str) -> Result<Vec<Release>> {
    match source {
        "gutenberg" => gutenberg(app, q).await,
        "archive" => archive(app, q).await,
        "prowlarr" => prowlarr(app, q).await,
        _ => bail!("unknown source"),
    }
}

pub async fn sources(app: &App) -> Vec<Value> {
    let mut v = vec![json!({"id": "gutenberg", "name": "Project Gutenberg"}), json!({"id": "archive", "name": "Internet Archive"})];
    let c = config(app).await;
    if c.prowlarr_url.is_some() && c.prowlarr_api_key.is_some() && c.qbit_url.is_some() {
        v.push(json!({"id": "prowlarr", "name": "Prowlarr"}));
    }
    v
}

// ---------- Queue ----------

async fn set(app: &App, id: i64, status: &'static str, progress: f64, message: String) {
    let _ = app.db(move |c| {
        // A cancelled download must not be revived by a late update.
        c.execute(
            "UPDATE downloads SET status = ?, progress = ?, message = ?, updated = ? WHERE id = ? AND status NOT IN ('cancelled','denied')",
            params![status, progress, message, store::now(), id],
        )?;
        Ok(())
    }).await;
}

async fn status(app: &App, id: i64) -> Option<String> {
    app.db(move |c| Ok(c.query_row("SELECT status FROM downloads WHERE id = ?", [id], |r| r.get(0)).optional()?)).await.ok().flatten()
}

async fn fail(app: &App, id: i64, title: &str, e: anyhow::Error) {
    app.event("error", format!("Download of “{title}” failed: {e:#}"));
    set(app, id, "failed", 0.0, format!("{e:#}")).await;
}

/// Run the queue: start what is queued, follow torrents, import what is done.
pub async fn worker(app: App) {
    // Direct downloads do not survive a restart; start them again.
    let _ = app.db(|c| {
        c.execute("UPDATE downloads SET status = 'queued' WHERE status = 'importing' OR (status = 'downloading' AND source <> 'prowlarr')", [])?;
        Ok(())
    }).await;
    let _ = std::fs::remove_dir_all(tmp_dir(&app));
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tick.tick().await;
        let jobs = app.db(|c| {
            Ok(c.prepare("SELECT id, title, release, status FROM downloads WHERE status = 'queued' OR (status = 'downloading' AND source = 'prowlarr') ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<(i64, String, String, String)>>>()?)
        }).await.unwrap_or_default();
        for (id, title, rel, st) in jobs {
            let Ok(rel) = serde_json::from_str::<Release>(&rel) else {
                fail(&app, id, &title, anyhow::anyhow!("unreadable queue entry")).await;
                continue;
            };
            let torrent = matches!(rel.fetch, Fetch::Torrent { .. });
            if st == "queued" {
                set(&app, id, "downloading", 0.0, String::new()).await;
                if torrent {
                    if let Err(e) = start_torrent(&app, id, &rel).await {
                        fail(&app, id, &title, e).await;
                    }
                } else {
                    let app = app.clone();
                    tokio::spawn(async move {
                        if let Err(e) = direct(&app, id, &rel).await {
                            fail(&app, id, &title, e).await;
                        }
                    });
                }
            } else if torrent {
                if let Err(e) = follow_torrent(&app, id, &rel).await {
                    fail(&app, id, &title, e).await;
                }
            }
        }
    }
}

fn tmp_dir(app: &App) -> PathBuf {
    app.cfg.ingest_dir.join(".rl-tmp")
}

async fn direct(app: &App, id: i64, rel: &Release) -> Result<()> {
    let _slot = app.download_slots.acquire().await?;
    let (url, format) = match &rel.fetch {
        Fetch::Http { url } => (url.clone(), rel.format.clone()),
        Fetch::Archive { id } => {
            let v = get_json(app, &format!("https://archive.org/metadata/{}", urlencoding::encode(id)), 30).await?;
            let files: Vec<&Value> = v["files"].as_array().into_iter().flatten().filter(|f| f["private"] != "true").collect();
            let pick = ["epub", "pdf"].iter().find_map(|x| {
                files.iter().filter(|f| s(f, "name").to_lowercase().ends_with(&format!(".{x}")) && !s(f, "format").contains("LCP") && !s(f, "format").contains("ACS"))
                    .min_by_key(|f| s(f, "name").contains("_text.pdf"))
                    .map(|f| (s(f, "name"), x.to_string()))
            });
            let (name, x) = pick.context("this item has no freely downloadable EPUB or PDF")?;
            let path: Vec<String> = name.split('/').map(|p| urlencoding::encode(p).into_owned()).collect();
            (format!("https://archive.org/download/{}/{}", urlencoding::encode(id), path.join("/")), x)
        }
        Fetch::Torrent { .. } => bail!("not a direct download"),
    };
    let r = app.http.get(&url).send().await?.error_for_status()?;
    let total = r.content_length().unwrap_or(0);
    if total > MAX_DOWNLOAD {
        bail!("the file is too large");
    }
    ingest::check_space(app, total)?;
    let dir = tmp_dir(app);
    tokio::fs::create_dir_all(&dir).await?;
    let file = dir.join(format!("{id}.{format}"));
    let res = async {
        let mut f = tokio::fs::File::create(&file).await?;
        let (mut got, mut shown, mut st) = (0u64, std::time::Instant::now(), r.bytes_stream());
        while let Some(c) = tokio::time::timeout(Duration::from_secs(120), st.next()).await.context("the download stalled")? {
            let c = c?;
            got += c.len() as u64;
            if got > MAX_DOWNLOAD {
                bail!("the file is too large");
            }
            f.write_all(&c).await?;
            if shown.elapsed() > Duration::from_secs(1) {
                shown = std::time::Instant::now();
                if status(app, id).await.as_deref() == Some("cancelled") {
                    bail!("cancelled");
                }
                set(app, id, "downloading", if total > 0 { got as f64 / total as f64 } else { 0.0 }, String::new()).await;
            }
        }
        f.flush().await?;
        if total > 0 && got != total {
            bail!("the download was cut short ({got} of {total} bytes)");
        }
        drop(f);
        check_magic(&file, &format)?;
        set(app, id, "importing", 1.0, String::new()).await;
        let hint = ingest::Hint { title: rel.title.clone(), author: rel.author.clone(), prefer_name: false };
        ingest::import(app, &file, &format!("{}.{format}", rel.title), hint).await
    }.await;
    let _ = tokio::fs::remove_file(&file).await;
    finish(app, id, res?.id()).await
}

async fn finish(app: &App, id: i64, book: i64) -> Result<()> {
    app.db(move |c| {
        c.execute("UPDATE downloads SET status = 'done', progress = 1, message = '', book_id = ?, updated = ? WHERE id = ?", params![book, store::now(), id])?;
        Ok(())
    }).await
}

/// Error pages are often served with status 200; check it really is a book.
fn check_magic(p: &Path, format: &str) -> Result<()> {
    use std::io::Read;
    let mut b = [0u8; 8];
    let n = std::fs::File::open(p)?.read(&mut b)?;
    let ok = match format {
        "epub" | "cbz" | "kepub" => b[..n].starts_with(b"PK"),
        "pdf" => b[..n].starts_with(b"%PDF"),
        _ => n > 0,
    };
    if !ok {
        bail!("the source returned something that is not a {} file", format.to_uppercase());
    }
    Ok(())
}

// ---------- qBittorrent ----------

/// Sign in if credentials are set; many setups trust the local network instead.
async fn qbit(app: &App) -> Result<(String, String)> {
    let base = config(app).await.qbit_url.context("qBittorrent is not set up")?;
    let user = app.setting("qbittorrent_user").await.unwrap_or_default();
    if user.is_empty() {
        return Ok((base, String::new()));
    }
    let pass = app.setting("qbittorrent_password").await.unwrap_or_default();
    let r = app.http.post(format!("{base}/api/v2/auth/login")).header("Referer", &base).form(&[("username", user), ("password", pass)]).send().await?;
    let cookie = r.headers().get("set-cookie").and_then(|c| c.to_str().ok()).and_then(|c| c.split(';').next()).unwrap_or_default().to_string();
    if cookie.is_empty() {
        bail!("qBittorrent refused the username or password");
    }
    Ok((base, cookie))
}

fn tag(app: &App, id: i64) -> String {
    format!("rl-{}-{id}", app.instance)
}

async fn start_torrent(app: &App, id: i64, rel: &Release) -> Result<()> {
    let Fetch::Torrent { url } = &rel.fetch else { bail!("not a torrent") };
    let (base, cookie) = qbit(app).await?;
    let c = config(app).await;
    let mut form = reqwest::multipart::Form::new().text("category", c.qbit_category).text("tags", tag(app, id)).text("savepath", c.qbit_save_path);
    // Prowlarr links redirect to a magnet or return a .torrent file.
    let mut u = url.clone();
    let mut file = None;
    for _ in 0..5 {
        if u.starts_with("magnet:") {
            break;
        }
        let r = app.http_no_redirect.get(&u).timeout(Duration::from_secs(60)).send().await.map_err(|e| e.without_url())?;
        if r.status().is_redirection() {
            let l = r.headers().get("location").and_then(|l| l.to_str().ok()).context("the indexer sent a bad redirect")?.to_string();
            u = if l.contains(':') { l } else { reqwest::Url::parse(&u)?.join(&l)?.to_string() };
            continue;
        }
        if !r.status().is_success() {
            bail!("the indexer returned HTTP {}", r.status().as_u16());
        }
        let b = r.bytes().await?;
        if !b.starts_with(b"d") {
            bail!("the indexer did not return a torrent");
        }
        file = Some(b);
        break;
    }
    form = match file {
        Some(b) => form.part("torrents", reqwest::multipart::Part::bytes(b.to_vec()).file_name("book.torrent")),
        None if u.starts_with("magnet:") => form.text("urls", u),
        None => bail!("too many redirects"),
    };
    let r = app.http.post(format!("{base}/api/v2/torrents/add")).header("Cookie", cookie).multipart(form).send().await?;
    let st = r.status();
    let body = r.text().await.unwrap_or_default();
    if st.as_u16() == 403 {
        bail!("qBittorrent needs a username and password (Settings)");
    }
    if !st.is_success() || body.starts_with("Fails") {
        bail!("qBittorrent did not accept it; it may already be in its list");
    }
    set(app, id, "downloading", 0.0, "Sent to qBittorrent".into()).await;
    Ok(())
}

async fn torrent_info(app: &App, id: i64) -> Result<Option<Value>> {
    let (base, cookie) = qbit(app).await?;
    let r = app.http.get(format!("{base}/api/v2/torrents/info")).query(&[("tag", tag(app, id))]).header("Cookie", cookie)
        .timeout(Duration::from_secs(20)).send().await?.error_for_status()?;
    let v: Value = r.json().await?;
    Ok(v.get(0).cloned())
}

async fn follow_torrent(app: &App, id: i64, rel: &Release) -> Result<()> {
    let t = match torrent_info(app, id).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            let age = app.db(move |c| Ok(c.query_row("SELECT updated FROM downloads WHERE id = ?", [id], |r| r.get::<_, i64>(0))?)).await?;
            if store::now() - age > 120 {
                bail!("it is no longer in qBittorrent");
            }
            return Ok(());
        }
        // qBittorrent restarting is not a failed download.
        Err(e) => {
            tracing::debug!("qBittorrent: {e:#}");
            return Ok(());
        }
    };
    let (p, state) = (t["progress"].as_f64().unwrap_or(0.0), s(&t, "state"));
    if matches!(state.as_str(), "error" | "missingFiles") {
        bail!("qBittorrent reports: {state}");
    }
    if p < 1.0 || state.starts_with("checking") || state == "moving" {
        let msg = match state.as_str() {
            "stalledDL" | "metaDL" => format!("Waiting for peers ({} seeds)", t["num_seeds"]),
            _ => format!("{:.1} MB/s", t["dlspeed"].as_f64().unwrap_or(0.0) / 1e6),
        };
        set(app, id, "downloading", p, msg).await;
        return Ok(());
    }
    set(app, id, "importing", 1.0, String::new()).await;
    let (app, rel, content) = (app.clone(), rel.clone(), s(&t, "content_path"));
    tokio::spawn(async move {
        match import_torrent(&app, id, &rel, &content).await {
            Ok(b) => { let _ = finish(&app, id, b).await; }
            Err(e) => fail(&app, id, &rel.title, e).await,
        }
    });
    Ok(())
}

/// Pick the books in a finished torrent. Packs are narrowed to files whose
/// names match what was asked for.
pub fn choose(files: Vec<PathBuf>, title: &str) -> Result<Vec<PathBuf>> {
    let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let audio = |p: &PathBuf| matches!(extract::format_of(&name(p)).as_deref(), Some("mp3" | "m4a" | "m4b"));
    let books: Vec<PathBuf> = files.iter().filter(|p| extract::format_of(&name(p)).is_some() && !audio(p)).cloned().collect();
    if books.is_empty() {
        let a: Vec<PathBuf> = files.into_iter().filter(|p| audio(p)).collect();
        return match a.len() {
            0 => bail!("the download contains no supported book files"),
            1 => Ok(a),
            n => bail!("this is an audiobook in {n} files, which the library cannot hold as one book; it stays in qBittorrent"),
        };
    }
    if books.len() <= 6 {
        return Ok(books);
    }
    let words: Vec<String> = title.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 3).map(str::to_string).collect();
    let hits: Vec<PathBuf> = books.iter().filter(|p| !words.is_empty() && words.iter().all(|w| name(p).contains(w))).cloned().collect();
    if hits.is_empty() || hits.len() > 6 {
        bail!("this is a pack of {} books; copy the ones you want from qBittorrent into the ingest folder", books.len());
    }
    Ok(hits)
}

async fn import_torrent(app: &App, id: i64, rel: &Release, content: &str) -> Result<i64> {
    // The path as qBittorrent sees it, mapped to where it is mounted here.
    let rel_path = content.strip_prefix("/downloads").unwrap_or(content).trim_start_matches('/');
    let root = tokio::fs::canonicalize(&app.cfg.downloads_dir).await.context("the downloads folder is not mounted")?;
    let p = tokio::fs::canonicalize(root.join(rel_path)).await.context("the finished download is not visible here; check the downloads folder mount")?;
    if !p.starts_with(&root) || p == root {
        bail!("the download is outside the downloads folder");
    }
    let files: Vec<PathBuf> = walkdir::WalkDir::new(&p).into_iter().flatten().filter(|e| e.file_type().is_file()).map(|e| e.into_path()).collect();
    let dir = tmp_dir(app).join(id.to_string());
    tokio::fs::create_dir_all(&dir).await?;
    let (mut book, mut err) = (None, None);
    for f in choose(files, &rel.title)? {
        let name = downloads::sanitize_filename(&f.file_name().unwrap_or_default().to_string_lossy());
        // Copied, so qBittorrent can keep seeding.
        let tmp = dir.join(&name);
        let r = async {
            ingest::check_space(app, tokio::fs::metadata(&f).await?.len())?;
            tokio::fs::copy(&f, &tmp).await?;
            ingest::import(app, &tmp, &name, Default::default()).await
        }.await;
        match r {
            Ok(o) => { book.get_or_insert(o.id()); }
            Err(e) => err = Some(e),
        }
    }
    let _ = tokio::fs::remove_dir_all(&dir).await;
    book.ok_or_else(|| err.unwrap_or_else(|| anyhow::anyhow!("nothing could be imported")))
}

/// Cancel a download, removing its torrent and data.
pub async fn cancel(app: &App, id: i64) -> Result<()> {
    let src = app.db(move |c| {
        c.execute("UPDATE downloads SET status = 'cancelled', updated = ? WHERE id = ? AND status IN ('requested','queued','downloading')", params![store::now(), id])?;
        Ok(c.query_row("SELECT source FROM downloads WHERE id = ? AND status = 'cancelled'", [id], |r| r.get::<_, String>(0)).optional()?)
    }).await?;
    if src.as_deref() == Some("prowlarr") {
        if let Ok(Some(t)) = torrent_info(app, id).await {
            let (base, cookie) = qbit(app).await?;
            app.http.post(format!("{base}/api/v2/torrents/delete")).header("Cookie", cookie).form(&[("hashes", s(&t, "hash")), ("deleteFiles", "true".into())]).send().await?;
        }
    }
    Ok(())
}

/// Connection check for the settings page.
pub async fn check(app: &App) -> Value {
    let c = config(app).await;
    let p = match c.prowlarr_url.zip(c.prowlarr_api_key) {
        None => "not set up".to_string(),
        Some((b, k)) => match app.http.get(format!("{b}/api/v1/system/status")).header("X-Api-Key", k).timeout(Duration::from_secs(10)).send().await {
            Ok(r) if r.status().is_success() => "ok".into(),
            Ok(r) => format!("HTTP {}", r.status().as_u16()),
            Err(e) => e.without_url().to_string(),
        },
    };
    let q = match qbit(app).await {
        Err(e) => format!("{e:#}"),
        Ok((b, c)) => match app.http.get(format!("{b}/api/v2/app/version")).header("Cookie", c).timeout(Duration::from_secs(10)).send().await {
            Ok(r) if r.status().is_success() => "ok".into(),
            Ok(r) => format!("HTTP {}", r.status().as_u16()),
            Err(e) => e.without_url().to_string(),
        },
    };
    json!({"prowlarr": p, "qbittorrent": q, "downloads_folder": if app.cfg.downloads_dir.is_dir() { "ok" } else { "not mounted" }, "converter": if app.has_converter { "ok" } else { "not installed" }})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gutenberg_opds() {
        let xml = r#"<feed><title>x</title><entry><id>https://www.gutenberg.org/ebooks/subjects/search.opds/?query=a</id><title>Subjects</title></entry>
<entry><id>https://www.gutenberg.org/ebooks/11.opds</id><title>Alice &amp; Co</title><content type="text">Lewis Carroll</content></entry></feed>"#;
        let r = parse_gutenberg_opds(xml);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].title.as_str(), r[0].author.as_str()), ("Alice & Co", "Lewis Carroll"));
    }

    #[test]
    fn choosing_files() {
        let v = |n: &[&str]| n.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(choose(v(&["a/x.epub", "a/x.nfo", "a/x.mobi"]), "x").unwrap().len(), 2);
        assert!(choose(v(&["a.exe"]), "a").is_err());
        assert!(choose(v(&["1.mp3", "2.mp3"]), "a").is_err());
        let mut pack: Vec<String> = (0..20).map(|i| format!("Book {i}.epub")).collect();
        pack.push("Moby Dick - Melville.epub".into());
        let pack: Vec<PathBuf> = pack.into_iter().map(PathBuf::from).collect();
        assert_eq!(choose(pack.clone(), "Moby Dick").unwrap().len(), 1);
        assert!(choose(pack, "Huge collection").is_err());
    }
}
