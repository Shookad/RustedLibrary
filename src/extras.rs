//! Sending books by email (Kindle and other e-readers) and KOReader sync.

use anyhow::{bail, Context, Result};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use lettre::{
    message::{header::ContentType, Attachment, MultiPart, SinglePart},
    transport::smtp::authentication::Credentials,
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::json;

use crate::{auth, calibre, opds, store, App, Error};

pub async fn send_book(app: &App, id: i64, format: &str, to: &str) -> Result<()> {
    let host = app.setting("smtp_host").await.filter(|h| !h.is_empty()).context("email is not set up yet (Settings)")?;
    let get = |k: &'static str| async move { app.setting(k).await.unwrap_or_default() };
    let (port, user, pass, from, tls) = (get("smtp_port").await, get("smtp_user").await, get("smtp_password").await, get("smtp_from").await, get("smtp_tls").await);
    let lib = app.cfg.library_dir.clone();
    let b = app.lib(move |c| calibre::get(c, &lib, id)).await?.context("no such book")?;
    let f = b.formats.iter().find(|f| f.format == format).context("no such format")?;
    if f.size > 25 * 1024 * 1024 {
        bail!("the file is {} MB; most mail servers stop at 25 MB", f.size >> 20);
    }
    let data = tokio::fs::read(&f.file).await?;
    let name = f.file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let msg = Message::builder()
        .from(from.parse().context("the sender address is not valid")?)
        .to(to.parse().context("the e-reader address is not valid")?)
        .subject(b.meta.title.clone())
        .multipart(
            MultiPart::mixed()
                .singlepart(SinglePart::plain("Sent from RustedLibrary.".to_string()))
                .singlepart(Attachment::new(name).body(data, ContentType::parse(opds::mime(format))?)),
        )?;
    let mut t = match tls.as_str() {
        "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&host)?,
        "none" => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&host),
        _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)?,
    };
    if let Ok(p) = port.parse() {
        t = t.port(p);
    }
    if !user.is_empty() {
        t = t.credentials(Credentials::new(user, pass));
    }
    t.build().send(msg).await?;
    app.event("info", format!("Emailed “{}” to an e-reader", b.meta.title));
    Ok(())
}

// ---------- KOReader progress sync ----------
// KOReader sends the username and md5(password). Users set a separate sync
// password, so the library password is never stored in that weak form.

async fn ko_user(app: &App, h: &HeaderMap, ip: std::net::IpAddr) -> Result<i64, Error> {
    let get = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    let (name, key) = (get("x-auth-user"), auth::sha256_hex(&get("x-auth-key").to_lowercase()));
    let slot = format!("kosync|{ip}");
    if app.failures.lock().unwrap().get(&slot).is_some_and(|v| v.iter().filter(|t| t.elapsed().as_secs() < 300).count() >= 20) {
        return Err(Error::new(StatusCode::TOO_MANY_REQUESTS, "Too many failed attempts"));
    }
    let id = app
        .db(move |c| Ok(c.query_row("SELECT id, kosync_hash FROM users WHERE name = ?", [name], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))).optional()?))
        .await?
        .and_then(|(id, h)| h.filter(|h| auth::ct_eq(h.as_bytes(), key.as_bytes())).map(|_| id));
    id.ok_or_else(|| {
        app.failures.lock().unwrap().entry(slot).or_default().push(std::time::Instant::now());
        Error::new(StatusCode::UNAUTHORIZED, "Unauthorized")
    })
}

pub async fn ko_auth(State(app): State<App>, axum::Extension(ip): axum::Extension<auth::ClientIp>, h: HeaderMap) -> Result<Response, Error> {
    ko_user(&app, &h, ip.0).await?;
    Ok(Json(json!({"authorized": "OK"})).into_response())
}

/// KOReader's "Register" button: accounts come from the library instead.
pub async fn ko_register() -> Response {
    (StatusCode::PAYMENT_REQUIRED, Json(json!({"code": 2005, "message": "Set a sync password in RustedLibrary, then use Login"}))).into_response()
}

#[derive(Deserialize)]
pub struct Progress {
    document: String,
    progress: String,
    percentage: f64,
    device: String,
    #[serde(default)]
    device_id: String,
}

pub async fn ko_put(State(app): State<App>, axum::Extension(ip): axum::Extension<auth::ClientIp>, h: HeaderMap, Json(p): Json<Progress>) -> Result<Response, Error> {
    let uid = ko_user(&app, &h, ip.0).await?;
    let ts = store::now();
    let doc = p.document.clone();
    app.db(move |c| {
        c.execute(
            "INSERT OR REPLACE INTO kosync (user_id, document, progress, percentage, device, device_id, timestamp) VALUES (?,?,?,?,?,?,?)",
            params![uid, p.document, p.progress, p.percentage, p.device, p.device_id, ts],
        )?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({"document": doc, "timestamp": ts})).into_response())
}

pub async fn ko_get(State(app): State<App>, axum::Extension(ip): axum::Extension<auth::ClientIp>, h: HeaderMap, Path(doc): Path<String>) -> Result<Response, Error> {
    let uid = ko_user(&app, &h, ip.0).await?;
    let v = app
        .db(move |c| {
            Ok(c.query_row("SELECT * FROM kosync WHERE user_id = ? AND document = ?", params![uid, doc], |r| {
                Ok(json!({"document": r.get::<_, String>("document")?, "progress": r.get::<_, String>("progress")?, "percentage": r.get::<_, f64>("percentage")?,
                    "device": r.get::<_, String>("device")?, "device_id": r.get::<_, String>("device_id")?, "timestamp": r.get::<_, i64>("timestamp")?}))
            })
            .optional()?)
        })
        .await?;
    Ok(Json(v.unwrap_or_else(|| json!({}))).into_response())
}
