use anyhow::Context;
use axum::{
    body::Body,
    extract::{Multipart, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;

use crate::auth::{self, ClientIp};
use crate::calibre::{self, Book, Meta};
use crate::store::{self, User, ROLE_ACQUIRE, ROLE_ADMIN, ROLE_DELETE, ROLE_DOWNLOAD, ROLE_EDIT, ROLE_UPLOAD};
use crate::{acquire, extract, extras, ingest, search, App, Error};

type R<T = Json<Value>> = Result<T, Error>;

fn bad(m: &str) -> Error {
    Error::new(StatusCode::BAD_REQUEST, m)
}
fn ok() -> Json<Value> {
    Json(json!({"ok": true}))
}

async fn book(app: &App, id: i64) -> R<Book> {
    let lib = app.cfg.library_dir.clone();
    app.lib(move |c| calibre::get(c, &lib, id)).await?.ok_or_else(Error::not_found)
}

// ---------- Session and account ----------

#[derive(Deserialize)]
pub struct Login {
    username: String,
    password: String,
}

pub async fn login(State(app): State<App>, Extension(ip): Extension<ClientIp>, h: HeaderMap, Json(l): Json<Login>) -> R<Response> {
    let u = auth::check_login(&app, &l.username, &l.password, ip.0).await?;
    let c = auth::start_session(&app, u.id, &h).await?;
    Ok(([(header::SET_COOKIE, c)], ok()).into_response())
}

pub async fn logout(State(app): State<App>, h: HeaderMap) -> R<Response> {
    if let Some(t) = auth::session_cookie(&h) {
        let t = auth::sha256_hex(&t);
        app.db(move |c| Ok(c.execute("DELETE FROM sessions WHERE token_hash = ?", [t])?)).await?;
    }
    Ok(([(header::SET_COOKIE, "rl_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")], ok()).into_response())
}

pub async fn version(State(app): State<App>) -> R {
    let setup = app.db(|c| store::user_count(c)).await? == 0;
    Ok(Json(json!({"name": "RustedLibrary", "version": env!("CARGO_PKG_VERSION"), "needs_setup": setup})))
}

async fn hash_new(app: &App, pw: &str) -> R<String> {
    if pw.chars().count() < 8 {
        return Err(bad("Use at least 8 characters"));
    }
    let _s = app.hash_slots.acquire().await.map_err(|_| bad("shutting down"))?;
    let pw = pw.to_string();
    Ok(tokio::task::spawn_blocking(move || auth::hash_password(&pw)).await.map_err(|e| anyhow::anyhow!(e))?)
}

/// Create the first account. Only from the local network, so a stranger
/// cannot claim a new server that is already on the internet.
pub async fn setup(State(app): State<App>, Extension(ip): Extension<ClientIp>, Json(l): Json<Login>) -> R {
    if !auth::is_private(ip.0) {
        return Err(Error::new(StatusCode::FORBIDDEN, "Finish setup from your home network"));
    }
    if l.username.trim().is_empty() {
        return Err(bad("Choose a username"));
    }
    let hash = hash_new(&app, &l.password).await?;
    let done = app
        .db(move |c| {
            let tx = c.transaction()?;
            let first = store::user_count(&tx)? == 0;
            if first {
                store::set_password(&tx, l.username.trim(), &hash, true)?;
            }
            tx.commit()?;
            Ok(first)
        })
        .await?;
    if done { Ok(ok()) } else { Err(Error::new(StatusCode::CONFLICT, "Setup is already done")) }
}

pub async fn me(State(app): State<App>, u: User) -> R {
    let id = u.id;
    let (key, ko) = app
        .db(move |c| Ok(c.query_row("SELECT api_key_hash IS NOT NULL, kosync_hash IS NOT NULL FROM users WHERE id = ?", [id], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)))?))
        .await?;
    Ok(Json(json!({
        "id": u.id, "name": u.name, "ereader_email": u.ereader_email, "default_password": u.default_password,
        "admin": u.can(ROLE_ADMIN), "download": u.can(ROLE_DOWNLOAD), "upload": u.can(ROLE_UPLOAD), "edit": u.can(ROLE_EDIT),
        "delete": u.can(ROLE_DELETE), "acquire": u.can(ROLE_ACQUIRE), "has_api_key": key, "has_kosync": ko,
        "converter": app.has_converter, "convert_to": ingest::CONVERT_TO, "sources": acquire::sources(&app).await,
    })))
}

#[derive(Deserialize)]
pub struct MeUpdate {
    ereader_email: Option<String>,
    current_password: Option<String>,
    new_password: Option<String>,
    kosync_password: Option<String>,
}

pub async fn update_me(State(app): State<App>, Extension(ip): Extension<ClientIp>, u: User, Json(p): Json<MeUpdate>) -> R {
    if let Some(m) = p.ereader_email {
        app.db(move |c| Ok(c.execute("UPDATE users SET ereader_email = ? WHERE id = ?", params![m.trim(), u.id])?)).await?;
    }
    if let Some(k) = p.kosync_password {
        if k.len() < 8 {
            return Err(bad("Use at least 8 characters"));
        }
        use md5::Digest;
        let h = auth::sha256_hex(&hex::encode(md5::Md5::digest(k.as_bytes())));
        app.db(move |c| Ok(c.execute("UPDATE users SET kosync_hash = ? WHERE id = ?", params![h, u.id])?)).await?;
    }
    if let Some(new) = p.new_password {
        auth::check_login(&app, &u.name, &p.current_password.unwrap_or_default(), ip.0)
            .await
            .map_err(|_| Error::new(StatusCode::FORBIDDEN, "The current password is wrong"))?;
        let h = hash_new(&app, &new).await?;
        app.db(move |c| store::set_password(c, &u.name, &h, false)).await?;
        return Ok(Json(json!({"ok": true, "signed_out": true})));
    }
    Ok(ok())
}

pub async fn new_api_key(State(app): State<App>, u: User) -> R {
    let k = auth::random_token();
    let h = auth::sha256_hex(&k);
    app.db(move |c| Ok(c.execute("UPDATE users SET api_key_hash = ? WHERE id = ?", params![h, u.id])?)).await?;
    Ok(Json(json!({"api_key": k})))
}

pub async fn delete_api_key(State(app): State<App>, u: User) -> R {
    app.db(move |c| Ok(c.execute("UPDATE users SET api_key_hash = NULL WHERE id = ?", [u.id])?)).await?;
    Ok(ok())
}

// ---------- Library ----------

#[derive(Deserialize, Default)]
pub struct Extra {
    shelf: Option<i64>,
    status: Option<String>,
}

async fn reading_map(app: &App, uid: i64) -> R<std::collections::HashMap<i64, (String, f64)>> {
    Ok(app
        .db(move |c| {
            Ok(c.prepare("SELECT book_id, status, percent FROM reading WHERE user_id = ?")?
                .query_map([uid], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await?)
}

pub async fn list(State(app): State<App>, u: User, Query(mut q): Query<calibre::Query>, Query(x): Query<Extra>) -> R {
    let reading = reading_map(&app, u.id).await?;
    if let Some(sh) = x.shelf {
        let uid = u.id;
        q.ids = Some(
            app.db(move |c| {
                Ok(c.prepare("SELECT b.book_id FROM shelf_books b JOIN shelves s ON s.id=b.shelf_id WHERE s.id=? AND (s.user_id=? OR s.is_public=1)")?
                    .query_map(params![sh, uid], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await?,
        );
    }
    let with = |s: &str| reading.iter().filter(|(_, v)| v.0 == s).map(|(k, _)| *k).collect::<Vec<_>>();
    match x.status.as_deref() {
        Some("unread") => q.exclude = Some([with("read"), with("reading")].concat()),
        Some(s @ ("read" | "reading")) => {
            let ids = with(s);
            q.ids = Some(match q.ids {
                Some(prev) => prev.into_iter().filter(|i| ids.contains(i)).collect(),
                None => ids,
            })
        }
        _ => {}
    }
    let lib = app.cfg.library_dir.clone();
    let (total, books) = app.lib(move |c| calibre::list(c, &lib, &q)).await?;
    let results: Vec<Value> = books
        .into_iter()
        .map(|b| {
            let r = reading.get(&b.id);
            let mut v = json!(b);
            v["status"] = json!(r.map(|r| r.0.as_str()).unwrap_or("unread"));
            v["percent"] = json!(r.map(|r| r.1).unwrap_or(0.0));
            v
        })
        .collect();
    Ok(Json(json!({"count": total, "results": results})))
}

pub async fn get(State(app): State<App>, u: User, Path(id): Path<i64>) -> R {
    let b = book(&app, id).await?;
    let mut v = json!(b);
    let (reading, shelves) = app
        .db(move |c| {
            let r = c
                .query_row("SELECT status, percent, position FROM reading WHERE user_id = ? AND book_id = ?", params![u.id, id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, String>(2)?))
                })
                .optional()?;
            let s = c
                .prepare("SELECT s.id FROM shelves s JOIN shelf_books b ON b.shelf_id = s.id WHERE b.book_id = ? AND s.user_id = ?")?
                .query_map([id, u.id], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            Ok((r, s))
        })
        .await?;
    let (s, p, pos) = reading.unwrap_or(("unread".into(), 0.0, String::new()));
    v["status"] = json!(s);
    v["percent"] = json!(p);
    v["position"] = json!(pos);
    v["shelves"] = json!(shelves);
    Ok(Json(v))
}

pub async fn edit(State(app): State<App>, u: User, Path(id): Path<i64>, Json(p): Json<Value>) -> R {
    u.require(ROLE_EDIT)?;
    let b = book(&app, id).await?;
    // Merge, so clients may send only what changed.
    let mut cur = serde_json::to_value(&b.meta).map_err(anyhow::Error::from)?;
    for (k, v) in p.as_object().ok_or_else(|| bad("Expected an object"))? {
        if cur.get(k).is_some() {
            cur[k] = v.clone();
        }
    }
    let m: Meta = serde_json::from_value(cur).map_err(|e| bad(&format!("Invalid details: {e}")))?;
    if m.title.trim().is_empty() {
        return Err(bad("A title is required"));
    }
    if let Some(url) = p["cover_url"].as_str().filter(|x| !x.is_empty()) {
        let img = acquire::fetch_cover(&app, url).await.map_err(|e| bad(&format!("Cover: {e:#}")))?;
        store_cover(&app, id, img).await?;
    }
    let lib = app.cfg.library_dir.clone();
    app.lib(move |c| calibre::update(c, &lib, id, &m)).await?;
    Ok(Json(json!(book(&app, id).await?)))
}

pub async fn remove(State(app): State<App>, u: User, Path(id): Path<i64>) -> R {
    u.require(ROLE_DELETE)?;
    book(&app, id).await?;
    let lib = app.cfg.library_dir.clone();
    let title = app.lib(move |c| calibre::delete(c, &lib, id)).await?;
    app.db(move |c| {
        c.execute("DELETE FROM shelf_books WHERE book_id = ?", [id])?;
        c.execute("DELETE FROM reading WHERE book_id = ?", [id])?;
        Ok(())
    })
    .await?;
    app.event("info", format!("{} moved “{title}” to the trash", u.name));
    Ok(ok())
}

pub async fn browse(State(app): State<App>, Path(kind): Path<String>) -> R {
    let v = app.lib(move |c| calibre::browse(c, &kind)).await.map_err(|_| Error::not_found())?;
    Ok(Json(json!(v.into_iter().map(|(id, n, c)| json!({"id": id, "name": n, "count": c})).collect::<Vec<_>>())))
}

// ---------- Files ----------

fn disposition(kind: &str, name: &str) -> HeaderValue {
    let ascii: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || " ._-()".contains(c) { c } else { '_' }).collect();
    HeaderValue::from_str(&format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}", urlencoding::encode(name)))
        .unwrap_or(HeaderValue::from_static("attachment"))
}

/// Send a book file, streamed and with range support. Only PDFs open in the
/// browser: HTML from a book must not run on this site.
async fn serve(app: &App, id: i64, format: &str, inline: bool, req: Request) -> R<Response> {
    let b = book(app, id).await?;
    let f = b.formats.iter().find(|f| f.format == format).ok_or_else(Error::not_found)?;
    let mut r = tower_http::services::ServeFile::new(&f.file).oneshot(req).await.unwrap_or_else(|e| match e {}).map(Body::new);
    if r.status() == StatusCode::NOT_FOUND {
        return Err(Error::new(StatusCode::NOT_FOUND, "The file is missing from disk"));
    }
    let name = f.file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let name = if format == "kepub" { format!("{}.kepub.epub", name.trim_end_matches(".kepub")) } else { name };
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(crate::opds::mime(format)));
    h.insert(header::CONTENT_DISPOSITION, disposition(if inline && format == "pdf" { "inline" } else { "attachment" }, &name));
    Ok(r)
}

pub async fn file(State(app): State<App>, u: User, Path((id, format)): Path<(i64, String)>, req: Request) -> R<Response> {
    u.require(ROLE_DOWNLOAD)?;
    let inline = req.uri().query().is_some_and(|q| q.contains("inline"));
    serve(&app, id, &format.to_lowercase(), inline, req).await
}

/// `/api/books/{id}/download`: the most useful format (kept from v0.1).
pub async fn download(State(app): State<App>, u: User, Path(id): Path<i64>, req: Request) -> R<Response> {
    u.require(ROLE_DOWNLOAD)?;
    let b = book(&app, id).await?;
    let f = ["epub", "azw3", "mobi", "pdf"].iter().find(|f| b.formats.iter().any(|x| x.format == **f)).map(|f| f.to_string());
    let f = f.or_else(|| b.formats.first().map(|f| f.format.clone())).ok_or_else(Error::not_found)?;
    serve(&app, id, &f, false, req).await
}

pub async fn kepub(State(app): State<App>, u: User, Path(id): Path<i64>) -> R<Response> {
    u.require(ROLE_DOWNLOAD)?;
    let b = book(&app, id).await?;
    let f = b.formats.iter().find(|f| f.format == "epub").ok_or_else(|| bad("This needs an EPUB file"))?.file.clone();
    let name = format!("{}.kepub.epub", f.file_stem().unwrap_or_default().to_string_lossy());
    let out = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        let mut c = std::io::Cursor::new(vec![]);
        crate::kepub::convert(&f, &mut c)?;
        Ok(c.into_inner())
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))??;
    Ok(([(header::CONTENT_TYPE, HeaderValue::from_static("application/kepub+zip")), (header::CONTENT_DISPOSITION, disposition("attachment", &name))], out).into_response())
}

#[derive(Deserialize)]
pub struct CoverQ {
    size: Option<String>,
}

pub async fn cover(State(app): State<App>, Path(id): Path<i64>, Query(q): Query<CoverQ>, req: Request) -> R<Response> {
    let b = book(&app, id).await?;
    let full = app.cfg.library_dir.join(&b.path).join("cover.jpg");
    if !b.has_cover || !full.exists() {
        return Err(Error::not_found());
    }
    let mut path = full.clone();
    if q.size.as_deref() == Some("thumb") {
        let dir = app.cfg.config_dir.join("rl-thumbnails");
        let v = std::fs::metadata(&full).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        let t = dir.join(format!("{id}-{v}.jpg"));
        if !t.exists() {
            let (src, dst) = (full.clone(), t.clone());
            let _ = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                std::fs::create_dir_all(&dir)?;
                // Drop thumbnails of this book's earlier covers.
                for e in std::fs::read_dir(&dir)?.flatten() {
                    if e.file_name().to_string_lossy().starts_with(&format!("{id}-")) {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
                let j = extract::jpeg(&std::fs::read(src)?, 420)?;
                let tmp = dst.with_extension(uuid::Uuid::new_v4().to_string());
                std::fs::write(&tmp, j)?;
                Ok(std::fs::rename(tmp, dst)?)
            })
            .await;
        }
        if t.exists() {
            path = t;
        }
    }
    let mut r = tower_http::services::ServeFile::new(path).oneshot(req).await.unwrap_or_else(|e| match e {}).map(Body::new);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=86400"));
    Ok(r)
}

async fn store_cover(app: &App, id: i64, img: Vec<u8>) -> R<()> {
    let lib = app.cfg.library_dir.clone();
    Ok(app.lib(move |c| calibre::set_cover(c, &lib, id, &img)).await?)
}

pub async fn upload_cover(State(app): State<App>, u: User, Path(id): Path<i64>, mut mp: Multipart) -> R {
    u.require(ROLE_EDIT)?;
    book(&app, id).await?;
    let mut f = mp.next_field().await.map_err(|e| bad(&e.body_text()))?.ok_or_else(|| bad("No image"))?;
    let mut d = vec![];
    while let Some(c) = f.chunk().await.map_err(|e| bad(&e.body_text()))? {
        d.extend_from_slice(&c);
        if d.len() > 20 * 1024 * 1024 {
            return Err(bad("The image is too large"));
        }
    }
    let j = tokio::task::spawn_blocking(move || extract::jpeg(&d, 1400)).await.map_err(|e| anyhow::anyhow!(e))?.map_err(|_| bad("That is not a supported image"))?;
    store_cover(&app, id, j).await?;
    Ok(ok())
}

/// Stream one uploaded file to disk without holding it in memory.
async fn receive(app: &App, mut f: axum::extract::multipart::Field<'_>) -> R<(PathBuf, String)> {
    let name = f.file_name().unwrap_or_default().rsplit(['/', '\\']).next().unwrap_or_default().to_string();
    extract::format_of(&name).ok_or_else(|| bad(&format!("“{name}” is not a supported book format")))?;
    ingest::check_space(app, 0).map_err(|e| Error::new(StatusCode::INSUFFICIENT_STORAGE, &format!("{e:#}")))?;
    let dir = app.cfg.ingest_dir.join(".rl-uploads");
    tokio::fs::create_dir_all(&dir).await.context("the ingest folder is not writable")?;
    let p = dir.join(uuid::Uuid::new_v4().to_string());
    let r: R<()> = async {
        let mut out = tokio::fs::File::create(&p).await.map_err(anyhow::Error::from)?;
        let mut n = 0u64;
        while let Some(c) = f.chunk().await.map_err(|e| bad(&e.body_text()))? {
            out.write_all(&c).await.map_err(anyhow::Error::from)?;
            let before = n >> 26;
            n += c.len() as u64;
            if n >> 26 != before {
                ingest::check_space(app, n).map_err(|e| Error::new(StatusCode::INSUFFICIENT_STORAGE, &format!("{e:#}")))?;
            }
        }
        Ok(out.flush().await.map_err(anyhow::Error::from)?)
    }
    .await;
    if let Err(e) = r {
        let _ = tokio::fs::remove_file(&p).await;
        return Err(e);
    }
    Ok((p, name))
}

pub async fn upload(State(app): State<App>, u: User, mut mp: Multipart) -> R {
    u.require(ROLE_UPLOAD)?;
    let mut out = vec![];
    while let Some(f) = mp.next_field().await.map_err(|e| bad(&e.body_text()))? {
        if f.file_name().is_none() {
            continue;
        }
        let (p, name) = receive(&app, f).await?;
        let r = ingest::import(&app, &p, &name, Default::default()).await;
        let _ = tokio::fs::remove_file(&p).await;
        out.push(match r {
            Ok(o) => json!({"name": name, "book_id": o.id(), "result": match o { ingest::Outcome::Added(_) => "added", ingest::Outcome::Merged(_) => "merged", ingest::Outcome::Duplicate(_) => "duplicate" }}),
            Err(e) => json!({"name": name, "error": format!("{e:#}")}),
        });
    }
    if out.is_empty() {
        return Err(bad("No file was sent"));
    }
    Ok(Json(json!({"results": out})))
}

pub async fn add_format(State(app): State<App>, u: User, Path(id): Path<i64>, mut mp: Multipart) -> R {
    u.require(ROLE_UPLOAD)?;
    book(&app, id).await?;
    let f = mp.next_field().await.map_err(|e| bad(&e.body_text()))?.ok_or_else(|| bad("No file was sent"))?;
    let (p, name) = receive(&app, f).await?;
    let (lib, p2) = (app.cfg.library_dir.clone(), p.clone());
    let fmt = extract::format_of(&name).unwrap_or_default();
    let r = app.lib(move |c| calibre::add_format(c, &lib, id, &p2, &fmt)).await;
    let _ = tokio::fs::remove_file(&p).await;
    r.map_err(|e| bad(&format!("{e:#}")))?;
    Ok(ok())
}

pub async fn remove_format(State(app): State<App>, u: User, Path((id, f)): Path<(i64, String)>) -> R {
    u.require(ROLE_DELETE)?;
    let lib = app.cfg.library_dir.clone();
    app.lib(move |c| calibre::remove_format(c, &lib, id, &f)).await.map_err(|e| bad(&format!("{e:#}")))?;
    Ok(ok())
}

#[derive(Deserialize)]
pub struct Convert {
    from: String,
    to: String,
}

pub async fn convert(State(app): State<App>, u: User, Path(id): Path<i64>, Json(p): Json<Convert>) -> R {
    u.require(ROLE_EDIT)?;
    if !app.has_converter {
        return Err(bad("The Calibre converter is not installed in this image"));
    }
    let b = book(&app, id).await?;
    tokio::spawn(async move {
        if let Err(e) = ingest::convert(&app, id, &p.from, &p.to).await {
            app.event("error", format!("Converting “{}” failed: {e:#}", b.meta.title));
        }
    });
    Ok(Json(json!({"ok": true, "message": "Converting in the background"})))
}

#[derive(Deserialize)]
pub struct Send {
    format: String,
    #[serde(default)]
    email: String,
}

pub async fn send(State(app): State<App>, u: User, Path(id): Path<i64>, Json(p): Json<Send>) -> R {
    u.require(ROLE_DOWNLOAD)?;
    let to = if p.email.trim().is_empty() { u.ereader_email.clone() } else { p.email.trim().to_string() };
    if to.is_empty() {
        return Err(bad("Set your e-reader's email address under Account first"));
    }
    extras::send_book(&app, id, &p.format, &to).await.map_err(|e| Error::new(StatusCode::BAD_GATEWAY, &format!("{e:#}")))?;
    Ok(ok())
}

pub async fn pages(State(app): State<App>, u: User, Path(id): Path<i64>) -> R {
    u.require(ROLE_DOWNLOAD)?;
    let (p, f) = comic(&app, id).await?;
    Ok(Json(json!({"pages": extract::comic_pages(&p, &f).await?.len()})))
}

async fn comic(app: &App, id: i64) -> R<(PathBuf, String)> {
    let b = book(app, id).await?;
    let f = b.formats.iter().find(|f| matches!(f.format.as_str(), "cbz" | "cbr" | "cb7")).ok_or_else(Error::not_found)?;
    Ok((f.file.clone(), f.format.clone()))
}

pub async fn page(State(app): State<App>, u: User, Path((id, n)): Path<(i64, usize)>) -> R<Response> {
    u.require(ROLE_DOWNLOAD)?;
    let (p, f) = comic(&app, id).await?;
    let names = extract::comic_pages(&p, &f).await?;
    let name = names.get(n).ok_or_else(Error::not_found)?;
    let ty = mime_guess::from_path(name).first_raw().filter(|m| m.starts_with("image/") && !m.contains("svg")).unwrap_or("application/octet-stream");
    let d = extract::comic_page(&p, &f, name).await?;
    Ok(([(header::CONTENT_TYPE, ty), (header::CACHE_CONTROL, "private, max-age=3600")], d).into_response())
}

#[derive(Deserialize)]
pub struct Reading {
    status: Option<String>,
    position: Option<String>,
    percent: Option<f64>,
}

pub async fn set_reading(State(app): State<App>, u: User, Path(id): Path<i64>, Json(p): Json<Reading>) -> R {
    book(&app, id).await?;
    if p.status.as_deref().is_some_and(|s| !matches!(s, "unread" | "reading" | "read")) {
        return Err(bad("Unknown status"));
    }
    app.db(move |c| {
        c.execute("INSERT OR IGNORE INTO reading (user_id, book_id) VALUES (?, ?)", [u.id, id])?;
        c.execute(
            "UPDATE reading SET status = coalesce(?1, status), position = coalesce(?2, position), percent = coalesce(?3, percent), updated = ?4 WHERE user_id = ?5 AND book_id = ?6",
            params![p.status, p.position, p.percent.map(|x| x.clamp(0.0, 1.0)), store::now(), u.id, id],
        )?;
        Ok(())
    })
    .await?;
    Ok(ok())
}

// ---------- Shelves ----------

pub async fn shelves(State(app): State<App>, u: User) -> R {
    let v = app
        .db(move |c| {
            Ok(c.prepare("SELECT s.id, s.name, s.is_public, s.user_id = ?1, (SELECT count(*) FROM shelf_books b WHERE b.shelf_id = s.id) FROM shelves s WHERE s.user_id = ?1 OR s.is_public = 1 ORDER BY s.name")?
                .query_map([u.id], |r| Ok(json!({"id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "public": r.get::<_, bool>(2)?, "mine": r.get::<_, bool>(3)?, "count": r.get::<_, i64>(4)?})))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(json!(v)))
}

#[derive(Deserialize)]
pub struct Shelf {
    name: String,
    #[serde(default)]
    public: bool,
}

pub async fn new_shelf(State(app): State<App>, u: User, Json(s): Json<Shelf>) -> R {
    let name = s.name.trim().to_string();
    if name.is_empty() {
        return Err(bad("Give the shelf a name"));
    }
    let id = app
        .db(move |c| {
            let n = c.execute("INSERT OR IGNORE INTO shelves (user_id, name, is_public) VALUES (?, ?, ?)", params![u.id, name, s.public])?;
            Ok((n > 0).then(|| c.last_insert_rowid()))
        })
        .await?;
    id.map(|i| Json(json!({"id": i}))).ok_or_else(|| Error::new(StatusCode::CONFLICT, "You already have a shelf with that name"))
}

pub async fn edit_shelf(State(app): State<App>, u: User, Path(id): Path<i64>, Json(s): Json<Shelf>) -> R {
    changed(app.db(move |c| Ok(c.execute("UPDATE shelves SET name = ?, is_public = ? WHERE id = ? AND user_id = ?", params![s.name.trim(), s.public, id, u.id])?)).await?)
}

pub async fn delete_shelf(State(app): State<App>, u: User, Path(id): Path<i64>) -> R {
    changed(app.db(move |c| Ok(c.execute("DELETE FROM shelves WHERE id = ? AND user_id = ?", [id, u.id])?)).await?)
}

pub async fn shelve(State(app): State<App>, u: User, Path((id, b)): Path<(i64, i64)>) -> R {
    book(&app, b).await?;
    app.db(move |c| Ok(c.execute("INSERT OR IGNORE INTO shelf_books SELECT id, ? FROM shelves WHERE id = ? AND user_id = ?", [b, id, u.id])?)).await?;
    Ok(ok())
}

pub async fn unshelve(State(app): State<App>, u: User, Path((id, b)): Path<(i64, i64)>) -> R {
    app.db(move |c| Ok(c.execute("DELETE FROM shelf_books WHERE book_id = ? AND shelf_id IN (SELECT id FROM shelves WHERE id = ? AND user_id = ?)", [b, id, u.id])?)).await?;
    Ok(ok())
}

fn changed(n: usize) -> R {
    if n > 0 { Ok(ok()) } else { Err(Error::not_found()) }
}

// ---------- Finding and downloading ----------

#[derive(Deserialize)]
pub struct Q {
    #[serde(default)]
    q: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    format: String,
}

pub async fn discover(State(app): State<App>, _u: User, Query(q): Query<Q>) -> R {
    if q.q.trim().is_empty() {
        return Err(bad("Type something to search for"));
    }
    let (mut r, errs) = acquire::metadata(&app, q.q.trim()).await;
    // Mark what the library already has.
    let keys: Vec<(String, String)> = r.iter().map(|x| (x["title"].as_str().unwrap_or("").into(), x["authors"][0].as_str().unwrap_or("").into())).collect();
    let owned = app.lib(move |c| keys.iter().map(|(t, a)| calibre::find_same(c, t, a)).collect::<anyhow::Result<Vec<_>>>()).await?;
    for (x, o) in r.iter_mut().zip(owned) {
        x["book_id"] = json!(o);
    }
    Ok(Json(json!({"results": r, "errors": errs})))
}

pub async fn releases(State(app): State<App>, _u: User, Query(q): Query<Q>) -> R {
    if q.q.trim().is_empty() {
        return Err(bad("Type something to search for"));
    }
    let f = search::Filter::new(&q.language, &q.format).map_err(|e| bad(&e.to_string()))?;
    let (v, errs) = acquire::releases(&app, &q.source, q.q.trim(), &f).await.map_err(|e| Error::new(StatusCode::BAD_GATEWAY, &format!("{e:#}")))?;
    let keys: Vec<(String, String)> = v.iter().map(|r| (r.title.clone(), r.author.clone())).collect();
    let owned = app.lib(move |c| keys.iter().map(|(t, a)| calibre::find_same(c, t, a)).collect::<anyhow::Result<Vec<_>>>()).await?;
    // Download links can hold indexer keys, so clients get an opaque id
    // instead. It also means nobody can hand the server a URL of their own.
    let mut cache = app.releases.lock().unwrap();
    cache.retain(|_, (t, _)| t.elapsed().as_secs() < 3600);
    let out: Vec<Value> = v
        .into_iter()
        .zip(owned)
        .map(|(r, own)| {
            let id = auth::random_token()[..24].to_string();
            let mut j = json!(r);
            if let Some(o) = j.as_object_mut() {
                o.remove("fetch");
                o.remove("alternates");
            }
            let mut also: Vec<&str> = r.alternates.iter().map(|a| a.indexer.as_str()).filter(|n| *n != r.indexer).collect();
            also.dedup();
            j["also"] = json!(also);
            j["book_id"] = json!(own);
            j["id"] = json!(id);
            cache.insert(id, (std::time::Instant::now(), r));
            j
        })
        .collect();
    Ok(Json(json!({"results": out, "errors": errs})))
}

pub async fn feeds(State(app): State<App>, u: User) -> R {
    u.require(ROLE_ADMIN)?;
    // Passwords are never sent back.
    Ok(Json(json!(search::feeds(&app).await.iter().map(|f| json!({"id": f.id, "name": f.name, "url": f.url, "login": !f.user.is_empty()})).collect::<Vec<_>>())))
}

pub async fn add_feed(State(app): State<App>, u: User, Json(mut p): Json<search::Feed>) -> R {
    u.require(ROLE_ADMIN)?;
    p.url = p.url.trim().to_string();
    p.name = p.name.trim().to_string();
    if p.name.is_empty() {
        return Err(bad("Give the catalogue a name"));
    }
    if reqwest::Url::parse(&p.url).is_ok_and(|u| !u.username().is_empty() || u.password().is_some()) {
        return Err(bad("Put the username and password in their own fields, not in the address"));
    }
    let how = search::check_feed(&app, &p).await.map_err(|e| bad(&format!("Could not use this catalogue: {e:#}")))?;
    p.id = auth::random_token()[..8].to_string();
    save_feeds(&app, move |v| v.push(p)).await?;
    Ok(Json(json!({"ok": true, "search": how})))
}

pub async fn delete_feed(State(app): State<App>, u: User, Path(id): Path<String>) -> R {
    u.require(ROLE_ADMIN)?;
    save_feeds(&app, move |v| v.retain(|f| f.id != id)).await?;
    Ok(ok())
}

async fn save_feeds(app: &App, edit: impl FnOnce(&mut Vec<search::Feed>) + std::marker::Send + 'static) -> anyhow::Result<()> {
    app.db(move |c| {
        let mut v: Vec<search::Feed> = store::setting(c, "opds_feeds").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        edit(&mut v);
        store::set_setting(c, "opds_feeds", &serde_json::to_string(&v)?)?;
        Ok(())
    }).await
}

#[derive(Deserialize)]
pub struct NewDownload {
    release_id: String,
}

pub async fn new_download(State(app): State<App>, u: User, Json(p): Json<NewDownload>) -> R {
    let rel = app.releases.lock().unwrap().get(&p.release_id).map(|x| x.1.clone()).ok_or_else(|| Error::new(StatusCode::GONE, "That search has expired; search again"))?;
    let status = if u.can(ROLE_ACQUIRE) { "queued" } else { "requested" };
    let id = app
        .db(move |c| {
            c.execute(
                "INSERT INTO downloads (user_id, title, author, source, format, size, release, status, created, updated) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)",
                params![u.id, rel.title, rel.author, rel.source, rel.format, rel.size, serde_json::to_string(&rel)?, status, store::now()],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await?;
    Ok(Json(json!({"id": id, "status": status})))
}

pub async fn downloads(State(app): State<App>, u: User) -> R {
    let all = u.can(ROLE_ADMIN);
    let v = app
        .db(move |c| {
            Ok(c.prepare("SELECT d.*, u.name AS user FROM downloads d LEFT JOIN users u ON u.id = d.user_id WHERE ?1 OR d.user_id = ?2 ORDER BY d.id DESC LIMIT 200")?
                .query_map(params![all, u.id], |r| {
                    Ok(json!({"id": r.get::<_, i64>("id")?, "title": r.get::<_, String>("title")?, "author": r.get::<_, String>("author")?, "source": r.get::<_, String>("source")?,
                        "format": r.get::<_, String>("format")?, "size": r.get::<_, i64>("size")?, "status": r.get::<_, String>("status")?, "progress": r.get::<_, f64>("progress")?,
                        "message": r.get::<_, String>("message")?, "book_id": r.get::<_, Option<i64>>("book_id")?, "created": r.get::<_, i64>("created")?, "user": r.get::<_, Option<String>>("user")?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(json!(v)))
}

pub async fn download_action(State(app): State<App>, u: User, Path((id, action)): Path<(i64, String)>) -> R {
    let (admin, uid) = (u.can(ROLE_ADMIN), u.id);
    let owner = app.db(move |c| Ok(c.query_row("SELECT user_id FROM downloads WHERE id = ?", [id], |r| r.get::<_, i64>(0)).optional()?)).await?.ok_or_else(Error::not_found)?;
    if owner != uid && !admin {
        return Err(Error::not_found());
    }
    let upd = |sql: &'static str, app: App| async move { app.db(move |c| Ok(c.execute(sql, params![store::now(), id])?)).await };
    let n = match action.as_str() {
        "approve" | "deny" => {
            u.require(ROLE_ADMIN)?;
            let sql = if action == "approve" { "UPDATE downloads SET status = 'queued', updated = ? WHERE id = ? AND status = 'requested'" } else { "UPDATE downloads SET status = 'denied', updated = ? WHERE id = ? AND status = 'requested'" };
            upd(sql, app).await?
        }
        "retry" => {
            u.require(ROLE_ACQUIRE)?;
            upd("UPDATE downloads SET status = 'queued', progress = 0, message = '', updated = ? WHERE id = ? AND status IN ('failed','cancelled')", app).await?
        }
        "cancel" => {
            acquire::cancel(&app, id).await?;
            1
        }
        "remove" => app.db(move |c| Ok(c.execute("DELETE FROM downloads WHERE id = ? AND status IN ('done','failed','cancelled','denied')", [id])?)).await?,
        _ => return Err(Error::not_found()),
    };
    changed(n)
}

// ---------- Admin ----------

pub async fn users(State(app): State<App>, u: User) -> R {
    u.require(ROLE_ADMIN)?;
    let v = app
        .db(|c| {
            Ok(c.prepare("SELECT * FROM users ORDER BY name")?
                .query_map([], |r| store::row_user(r).map(|u| json!({"id": u.id, "name": u.name, "role": u.role, "ereader_email": u.ereader_email, "default_password": u.default_password})))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    Ok(Json(json!(v)))
}

#[derive(Deserialize)]
pub struct UserEdit {
    name: Option<String>,
    password: Option<String>,
    role: Option<i64>,
}

const ROLE_MASK: i64 = ROLE_ADMIN | ROLE_DOWNLOAD | ROLE_UPLOAD | ROLE_EDIT | ROLE_DELETE | ROLE_ACQUIRE;

pub async fn new_user(State(app): State<App>, u: User, Json(p): Json<UserEdit>) -> R {
    u.require(ROLE_ADMIN)?;
    let name = p.name.unwrap_or_default().trim().to_string();
    if name.is_empty() || name.contains(':') {
        return Err(bad("Choose a username without a colon"));
    }
    let h = hash_new(&app, &p.password.unwrap_or_default()).await?;
    let n = app.db(move |c| Ok(c.execute("INSERT OR IGNORE INTO users (name, password, role) VALUES (?, ?, ?)", params![name, h, p.role.unwrap_or(ROLE_DOWNLOAD) & ROLE_MASK])?)).await?;
    if n > 0 { Ok(ok()) } else { Err(Error::new(StatusCode::CONFLICT, "That username is taken")) }
}

pub async fn edit_user(State(app): State<App>, u: User, Path(id): Path<i64>, Json(p): Json<UserEdit>) -> R {
    u.require(ROLE_ADMIN)?;
    let h = match p.password.filter(|p| !p.is_empty()) {
        Some(pw) => Some(hash_new(&app, &pw).await?),
        None => None,
    };
    let r = app
        .db(move |c| {
            let tx = c.transaction()?;
            if let Some(role) = p.role {
                tx.execute("UPDATE users SET role = ? WHERE id = ?", [role & ROLE_MASK, id])?;
            }
            if let Some(h) = h {
                tx.execute("UPDATE users SET password = ?, default_password = 0 WHERE id = ?", params![h, id])?;
                tx.execute("DELETE FROM sessions WHERE user_id = ?", [id])?;
            }
            let admins: i64 = tx.query_row("SELECT count(*) FROM users WHERE role & 1", [], |r| r.get(0))?;
            if admins == 0 {
                return Ok(false);
            }
            tx.commit()?;
            Ok(true)
        })
        .await?;
    if r { Ok(ok()) } else { Err(bad("There must be at least one administrator")) }
}

pub async fn delete_user(State(app): State<App>, u: User, Path(id): Path<i64>) -> R {
    u.require(ROLE_ADMIN)?;
    if id == u.id {
        return Err(bad("You cannot delete your own account"));
    }
    changed(app.db(move |c| Ok(c.execute("DELETE FROM users WHERE id = ?", [id])?)).await?)
}

const SETTINGS: &[&str] = &[
    "auto_convert", "prowlarr_url", "prowlarr_key", "qbittorrent_url", "qbittorrent_user", "qbittorrent_password", "qbittorrent_path",
    "smtp_host", "smtp_port", "smtp_user", "smtp_password", "smtp_from", "smtp_tls", "openalex_key",
];

fn secret(k: &str) -> bool {
    k.ends_with("_key") || k.ends_with("_password")
}

pub async fn settings(State(app): State<App>, u: User) -> R {
    u.require(ROLE_ADMIN)?;
    let mut o = serde_json::Map::new();
    for k in SETTINGS {
        let v = app.setting(k).await.unwrap_or_default();
        // Secrets are write-only: say whether one is stored, never what it is.
        o.insert(k.to_string(), if secret(k) { json!(!v.is_empty()) } else { json!(v) });
    }
    Ok(Json(json!({"settings": o, "defaults": {"prowlarr_url": app.cfg.download.prowlarr_url, "qbittorrent_url": app.cfg.download.qbit_url, "qbittorrent_path": app.cfg.download.qbit_save_path}})))
}

pub async fn save_settings(State(app): State<App>, u: User, Json(p): Json<std::collections::HashMap<String, String>>) -> R {
    u.require(ROLE_ADMIN)?;
    app.db(move |c| {
        for (k, v) in p.iter().filter(|(k, _)| SETTINGS.contains(&k.as_str())) {
            store::set_setting(c, k, v.trim())?;
        }
        Ok(())
    })
    .await?;
    Ok(ok())
}

pub async fn status(State(app): State<App>, u: User) -> R {
    u.require(ROLE_ADMIN)?;
    let lib = app.cfg.library_dir.clone();
    let (books, missing) = app
        .lib(move |c| {
            let ids: Vec<i64> = c.prepare("SELECT id FROM books")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            let mut missing = vec![];
            for id in &ids {
                if let Some(b) = calibre::get(c, &lib, *id)? {
                    for f in b.formats.iter().filter(|f| !f.file.exists()) {
                        missing.push(json!({"id": id, "title": b.meta.title, "format": f.format}));
                    }
                }
            }
            Ok((ids.len(), missing))
        })
        .await?;
    let events = app
        .db(|c| {
            Ok(c.prepare("SELECT ts, level, message FROM events ORDER BY id DESC LIMIT 100")?
                .query_map([], |r| Ok(json!({"ts": r.get::<_, i64>(0)?, "level": r.get::<_, String>(1)?, "message": r.get::<_, String>(2)?})))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    let loose: Vec<String> = ingest::loose_files(&app).await?.iter().map(|p| p.strip_prefix(&app.cfg.library_dir).unwrap_or(p).to_string_lossy().into_owned()).collect();
    Ok(Json(json!({"books": books, "missing": missing, "loose": loose, "free_bytes": ingest::free_bytes(&app.cfg.library_dir), "checks": acquire::check(&app).await, "events": events})))
}

/// Bring book files lying in the library folder into the Calibre database.
pub async fn adopt(State(app): State<App>, u: User) -> R {
    u.require(ROLE_ADMIN)?;
    let mut out = vec![];
    for p in ingest::loose_files(&app).await? {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let r = ingest::import(&app, &p, &name, ingest::Hint { prefer_name: true, ..Default::default() }).await;
        out.push(match r {
            Ok(o) => json!({"name": name, "book_id": o.id()}),
            Err(e) => json!({"name": name, "error": format!("{e:#}")}),
        });
    }
    Ok(Json(json!({"results": out})))
}

pub async fn duplicates(State(app): State<App>, u: User) -> R {
    u.require(ROLE_ADMIN)?;
    let lib = app.cfg.library_dir.clone();
    Ok(Json(json!(app.lib(move |c| calibre::duplicates(c, &lib)).await?)))
}

pub async fn trash(State(app): State<App>, u: User) -> R {
    u.require(ROLE_ADMIN)?;
    let dir = app.cfg.library_dir.join(".caltrash/b");
    let v: Vec<Value> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let id: i64 = e.file_name().to_string_lossy().parse().ok()?;
            let (m, _) = extract::parse_opf(&std::fs::read(e.path().join("metadata.opf")).ok()?);
            Some(json!({"id": id, "title": m.title, "authors": m.authors}))
        })
        .collect();
    Ok(Json(json!(v)))
}

pub async fn restore(State(app): State<App>, u: User, Path(id): Path<i64>) -> R {
    u.require(ROLE_ADMIN)?;
    let dir = app.cfg.library_dir.join(".caltrash/b").join(id.to_string());
    let (m, _) = extract::parse_opf(&std::fs::read(dir.join("metadata.opf")).map_err(|_| Error::not_found())?);
    let cover = std::fs::read(dir.join("cover.jpg")).ok();
    let files: Vec<PathBuf> = std::fs::read_dir(&dir).map_err(anyhow::Error::from)?.flatten().map(|e| e.path()).filter(|p| extract::format_of(&p.to_string_lossy()).is_some()).collect();
    let lib = app.cfg.library_dir.clone();
    let new = app
        .lib(move |c| {
            let mut id = None;
            for f in files {
                let x = extract::format_of(&f.to_string_lossy()).unwrap_or_default();
                match id {
                    None => id = Some(calibre::add(c, &lib, &m, &f, &x, cover.as_deref())?),
                    Some(i) => calibre::add_format(c, &lib, i, &f, &x)?,
                }
            }
            id.context("nothing to restore")
        })
        .await?;
    let _ = std::fs::remove_dir_all(dir);
    Ok(Json(json!({"book_id": new})))
}
