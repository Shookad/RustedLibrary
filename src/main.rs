mod acquire;
mod api;
mod auth;
mod calibre;
mod config;
mod downloads;
mod extract;
mod extras;
mod ingest;
mod kepub;
mod opds;
mod search;
mod store;

use anyhow::{Context, Result};
use axum::{
    extract::DefaultBodyLimit,
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use rusqlite::Connection;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

pub struct Inner {
    pub cfg: config::Config,
    db: Mutex<Connection>,
    lib: Mutex<Connection>,
    pub http: reqwest::Client,
    pub http_no_redirect: reqwest::Client,
    /// Cannot reach the local network; for links found in search results.
    pub http_public: reqwest::Client,
    pub has_converter: bool,
    /// Tells this server's torrents apart from another instance's.
    pub instance: String,
    pub dummy_hash: String,
    pub hash_slots: Semaphore,
    pub convert_slot: Semaphore,
    pub download_slots: Semaphore,
    pub import_lock: tokio::sync::Mutex<()>,
    pub failures: Mutex<HashMap<String, Vec<Instant>>>,
    pub login_cache: Mutex<HashMap<String, Instant>>,
    pub releases: Mutex<HashMap<String, (Instant, acquire::Release)>>,
}

#[derive(Clone)]
pub struct App(Arc<Inner>);

impl std::ops::Deref for App {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl App {
    async fn with<T: Send + 'static>(&self, pick: fn(&Inner) -> &Mutex<Connection>, f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let me = self.0.clone();
        tokio::task::spawn_blocking(move || f(&mut pick(&me).lock().unwrap_or_else(|e| e.into_inner()))).await?
    }
    /// Run a query on RustedLibrary's database.
    pub async fn db<T: Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static) -> Result<T> {
        self.with(|i| &i.db, f).await
    }
    /// Run a query on the Calibre library.
    pub async fn lib<T: Send + 'static>(&self, f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static) -> Result<T> {
        self.with(|i| &i.lib, f).await
    }
    pub async fn setting(&self, key: &str) -> Option<String> {
        let k = key.to_string();
        self.db(move |c| Ok(store::setting(c, &k))).await.ok().flatten()
    }
    pub fn event(&self, level: &'static str, message: String) {
        let app = self.clone();
        tokio::spawn(async move {
            let _ = app.db(move |c| Ok(store::event(c, level, &message))).await;
        });
    }
}

#[derive(Debug)]
pub struct Error(pub StatusCode, pub String);

impl Error {
    pub fn new(s: StatusCode, m: &str) -> Self {
        Self(s, m.to_string())
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "Not found")
    }
}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        tracing::error!("{e:#}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({"error": self.1}))).into_response()
    }
}

const CSP: &str = "default-src 'self'; img-src 'self' https: data: blob:; style-src 'self' 'unsafe-inline' blob:; font-src 'self' data: blob:; frame-src 'self' blob:; object-src 'none'; base-uri 'self'; form-action 'self'";

fn page(html: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_SECURITY_POLICY, CSP), (header::CACHE_CONTROL, "no-cache")], Html(html))
}

async fn asset(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    let (ty, body): (&str, &[u8]) = match name.as_str() {
        "app.js" => ("text/javascript; charset=utf-8", include_bytes!("../static/app.js")),
        "login.js" => ("text/javascript; charset=utf-8", include_bytes!("../static/login.js")),
        "reader.js" => ("text/javascript; charset=utf-8", include_bytes!("../static/reader.js")),
        "style.css" => ("text/css; charset=utf-8", include_bytes!("../static/style.css")),
        "epub.min.js" => ("text/javascript; charset=utf-8", include_bytes!("../static/vendor/epub.min.js")),
        "jszip.min.js" => ("text/javascript; charset=utf-8", include_bytes!("../static/vendor/jszip.min.js")),
        "icon.svg" => ("image/svg+xml", include_bytes!("../static/icon.svg")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, ty), (header::CACHE_CONTROL, "no-cache")], body).into_response()
}

fn router(app: App) -> Router {
    let api = Router::new()
        .route("/version", get(api::version))
        .route("/login", post(api::login))
        .route("/logout", post(api::logout))
        .route("/setup", post(api::setup))
        .route("/me", get(api::me).put(api::update_me))
        .route("/me/api-key", post(api::new_api_key).delete(api::delete_api_key))
        .route("/books", get(api::list))
        .route("/books/{id}", get(api::get).patch(api::edit).delete(api::remove))
        .route("/books/{id}/download", get(api::download))
        .route("/books/{id}/kepub", get(api::kepub))
        .route("/books/{id}/file/{format}", get(api::file).delete(api::remove_format))
        .route("/books/{id}/formats", post(api::add_format))
        .route("/books/{id}/cover", get(api::cover).post(api::upload_cover))
        .route("/books/{id}/convert", post(api::convert))
        .route("/books/{id}/send", post(api::send))
        .route("/books/{id}/reading", put(api::set_reading))
        .route("/books/{id}/pages", get(api::pages))
        .route("/books/{id}/pages/{n}", get(api::page))
        .route("/browse/{kind}", get(api::browse))
        .route("/shelves", get(api::shelves).post(api::new_shelf))
        .route("/shelves/{id}", put(api::edit_shelf).delete(api::delete_shelf))
        .route("/shelves/{id}/books/{book}", put(api::shelve).delete(api::unshelve))
        .route("/upload", post(api::upload))
        .route("/discover", get(api::discover))
        .route("/releases", get(api::releases))
        .route("/downloads", get(api::downloads).post(api::new_download))
        .route("/downloads/{id}/{action}", post(api::download_action))
        .route("/admin/users", get(api::users).post(api::new_user))
        .route("/admin/users/{id}", put(api::edit_user).delete(api::delete_user))
        .route("/admin/feeds", get(api::feeds).post(api::add_feed))
        .route("/admin/feeds/{id}", axum::routing::delete(api::delete_feed))
        .route("/admin/settings", get(api::settings).put(api::save_settings))
        .route("/admin/status", get(api::status))
        .route("/admin/adopt", post(api::adopt))
        .route("/admin/duplicates", get(api::duplicates))
        .route("/admin/trash", get(api::trash))
        .route("/admin/trash/{id}/restore", post(api::restore))
        .fallback(|| async { Error::not_found() });
    let opds = Router::new()
        .route("/", get(opds::root))
        .route("/osd", get(opds::osd))
        .route("/new", get(opds::new))
        .route("/books", get(opds::all))
        .route("/unread", get(opds::unread))
        .route("/search", get(opds::search_q))
        .route("/search/{q}", get(opds::search_path))
        .route("/browse/{kind}", get(opds::browse))
        .route("/browse/{kind}/{id}", get(opds::browse_one))
        .route("/shelves", get(opds::shelves))
        .route("/shelves/{id}", get(opds::shelf))
        .route("/cover/{id}", get(api::cover))
        .route("/download/{id}/{format}", get(api::file));
    let ko = Router::new()
        .route("/users/create", post(extras::ko_register))
        .route("/users/auth", get(extras::ko_auth))
        .route("/syncs/progress", put(extras::ko_put))
        .route("/syncs/progress/{doc}", get(extras::ko_get));
    Router::new()
        .route("/", get(|| async { page(include_str!("../static/index.html")) }))
        .route("/login", get(|| async { page(include_str!("../static/login.html")) }))
        .route("/read/{id}", get(|| async { page(include_str!("../static/reader.html")) }))
        .route("/healthz", get(|| async { "ok" }))
        .route("/static/{name}", get(asset))
        .nest("/api", api)
        .route("/opds/", get(opds::root))
        .nest("/opds", opds)
        .nest("/kosync", ko)
        .layer(axum::middleware::from_fn_with_state(app.clone(), auth::gate))
        .layer(DefaultBodyLimit::max(1024 * 1024 * 1024))
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(app)
}

/// `rusted-library set-password <user> [--create-admin]`
fn cli_set_password(c: &Connection, args: &[String]) -> Result<()> {
    let name = args.iter().find(|a| !a.starts_with("--")).context("usage: set-password <user> [--create-admin]")?;
    let pw = if std::io::stdin().is_terminal() {
        let a = rpassword::prompt_password("New password: ")?;
        if a != rpassword::prompt_password("Repeat: ")? {
            anyhow::bail!("the passwords do not match");
        }
        a
    } else {
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        s.trim_end_matches(['\n', '\r']).to_string()
    };
    if pw.chars().count() < 8 {
        anyhow::bail!("use at least 8 characters");
    }
    if !store::set_password(c, name, &auth::hash_password(&pw), args.iter().any(|a| a == "--create-admin"))? {
        anyhow::bail!("no user called {name}; add --create-admin to create it");
    }
    println!("Password set for {name}.");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "rusted_library=info".into()))
        .init();
    let cfg = config::Config::from_env();
    let db = store::open(&cfg.config_dir).context("opening the RustedLibrary database")?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("set-password") {
        return cli_set_password(&db, &args[1..]);
    }
    match store::import_calibre_web_users(&db, &cfg.import_app_db) {
        Ok(0) => {}
        Ok(n) => store::event(&db, "info", &format!("Imported {n} account(s) from Calibre-Web")),
        Err(e) => store::event(&db, "error", &format!("Could not import Calibre-Web accounts: {e:#}")),
    }
    let instance = store::setting(&db, "instance").unwrap_or_else(|| {
        let i = auth::random_token()[..6].to_string();
        let _ = store::set_setting(&db, "instance", &i);
        i
    });
    let lib = calibre::open(&cfg.library_dir)?;
    let builder = || reqwest::Client::builder().user_agent(concat!("RustedLibrary/", env!("CARGO_PKG_VERSION"))).connect_timeout(Duration::from_secs(15));
    let client = |p| builder().redirect(p).build();
    let has_converter = extract::has_program("ebook-convert");
    let app = App(Arc::new(Inner {
        db: Mutex::new(db),
        lib: Mutex::new(lib),
        http: client(reqwest::redirect::Policy::limited(10))?,
        http_no_redirect: client(reqwest::redirect::Policy::none())?,
        http_public: search::public_client(builder())?,
        has_converter,
        instance,
        dummy_hash: auth::hash_password(&auth::random_token()),
        hash_slots: Semaphore::new(2),
        convert_slot: Semaphore::new(1),
        download_slots: Semaphore::new(3),
        import_lock: tokio::sync::Mutex::new(()),
        failures: Default::default(),
        login_cache: Default::default(),
        releases: Default::default(),
        cfg,
    }));
    // Unfinished uploads from before a restart.
    let _ = std::fs::remove_dir_all(app.cfg.ingest_dir.join(".rl-uploads"));
    tokio::spawn(ingest::watch(app.clone()));
    tokio::spawn(acquire::worker(app.clone()));
    let lib_dir = app.cfg.library_dir.clone();
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(86400));
        loop {
            t.tick().await;
            let d = lib_dir.clone();
            let _ = tokio::task::spawn_blocking(move || ingest::purge_trash(&d)).await;
        }
    });

    let books = app.lib(|c| Ok(c.query_row("SELECT count(*) FROM books", [], |r| r.get::<_, i64>(0))?)).await?;
    tracing::info!("{books} book(s) in {}; converter: {}", app.cfg.library_dir.display(), if has_converter { "yes" } else { "no" });
    let svc = router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    if let Some(p) = app.cfg.secondary_port {
        let l = tokio::net::TcpListener::bind(("0.0.0.0", p)).await?;
        let s = svc.clone();
        tokio::spawn(async move { axum::serve(l, s).await });
    }
    let l = tokio::net::TcpListener::bind(("0.0.0.0", app.cfg.port)).await?;
    tracing::info!("listening on port {}", app.cfg.port);
    axum::serve(l, svc)
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
            tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
            // Open streams must not hold up a container restart.
            tokio::spawn(async { tokio::time::sleep(Duration::from_secs(5)).await; std::process::exit(0) });
        })
        .await?;
    Ok(())
}
