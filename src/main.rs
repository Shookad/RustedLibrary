mod calibre;
mod db;
mod downloads;
mod epub;
mod opds;
mod scanner;
mod search;
mod ui;

use axum::{
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{header, StatusCode},
    response::{Html, IntoResponse},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use std::net::SocketAddr;
use std::path::PathBuf;
use tower_http::{compression::CompressionLayer, cors::CorsLayer, trace::TraceLayer};

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub http: reqwest::Client,
    pub library_dir: PathBuf,
    pub ingest_dir: PathBuf,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "rusted_library=info,tower_http=info".into()),
        )
        .init();

    let port: u16 = std::env::var("RL_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8083);
    let secondary_port: Option<u16> = std::env::var("RL_SECONDARY_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .or(Some(8084));

    let library_dir = PathBuf::from(
        std::env::var("RL_LIBRARY_DIR").unwrap_or_else(|_| "/calibre-library".to_string()),
    );
    let ingest_dir = PathBuf::from(
        std::env::var("RL_INGEST_DIR").unwrap_or_else(|_| "/cwa-book-ingest".to_string()),
    );
    let config_dir = PathBuf::from(
        std::env::var("RL_CONFIG_DIR").unwrap_or_else(|_| "/config".to_string()),
    );

    let pool = db::init_db(&config_dir)
        .await
        .expect("Failed to initialize SQLite database");

    let initial_count = scanner::scan_library(&pool, &library_dir).await.unwrap_or(0);
    let calibre_synced = calibre::sync_calibre_into_db(&pool, &library_dir).await.unwrap_or(0);
    tracing::info!(
        "Indexed {} book(s) from {} ({} enriched from Calibre metadata.db)",
        initial_count,
        library_dir.display(),
        calibre_synced
    );

    let http = reqwest::Client::builder()
        .user_agent("RustedLibrary/0.1.0")
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .expect("reqwest client");

    let state = AppState {
        db: pool,
        http,
        library_dir,
        ingest_dir,
    };

    // Background auto-ingest watcher (replaces cwa-ingest-service)
    let ingest_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
        loop {
            interval.tick().await;
            let moved = scanner::ingest_once(
                &ingest_state.db,
                &ingest_state.ingest_dir,
                &ingest_state.library_dir,
            )
            .await;
            if moved > 0 {
                tracing::info!("Auto-ingested {} book(s)", moved);
            }
        }
    });

    let app = Router::new()
        .route("/", get(index_handler))
        .route("/api/version", get(version_handler))
        .route("/api/books", get(list_books))
        .route("/api/books/{id}", delete(delete_book))
        .route("/api/books/{id}/download", get(download_book))
        .route("/api/books/{id}/cover", get(serve_cover))
        .route("/api/books/{id}/read", get(read_book))
        .route("/api/books/{id}/kepub", get(download_kepub))
        .route("/api/scan", post(rescan_handler))
        .route("/api/upload", post(upload_handler))
        .route("/api/search", get(search::search_books))
        .route("/api/prowlarr/search", get(prowlarr_search_handler))
        .route("/api/downloads/send", post(send_download_handler))
        .route("/api/downloads/status", get(downloads_status_handler))
        .route("/api/requests", get(list_requests).post(search::create_request))
        .route("/api/upstream-update", get(upstream_update_handler))
        .route("/opds", get(opds::opds_root))
        .route("/opds/", get(opds::opds_root))
        .route("/opds/books", get(opds::opds_books))
        .layer(DefaultBodyLimit::max(512 * 1024 * 1024)) // 512 MB uploads
        .layer(CompressionLayer::new())
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    if let Some(p2) = secondary_port {
        if p2 != port {
            let app2 = app.clone();
            tokio::spawn(async move {
                let addr2 = SocketAddr::from(([0, 0, 0, 0], p2));
                if let Ok(listener2) = tokio::net::TcpListener::bind(addr2).await {
                    tracing::info!("RustedLibrary secondary listener (Shelfmark port) on http://{}", addr2);
                    let _ = axum::serve(listener2, app2).await;
                }
            });
        }
    }

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!("RustedLibrary listening on http://{}", addr);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind port");
    axum::serve(listener, app).await.expect("Server error");
}

async fn index_handler() -> impl IntoResponse {
    Html(ui::INDEX_HTML)
}

async fn version_handler() -> impl IntoResponse {
    Json(json!({
        "name": "RustedLibrary",
        "version": env!("CARGO_PKG_VERSION"),
        "runtime": "rust"
    }))
}

#[derive(Deserialize)]
struct BookQuery {
    q: Option<String>,
}

async fn list_books(State(state): State<AppState>, Query(query): Query<BookQuery>) -> impl IntoResponse {
    let q = query.q.unwrap_or_default().trim().to_string();
    let rows = if q.is_empty() {
        sqlx::query("SELECT id, title, author, format, file_size, description, cover_url, series, series_index, tags, added_at FROM books ORDER BY id DESC")
            .fetch_all(&state.db)
            .await
            .unwrap_or_default()
    } else {
        let like = format!("%{q}%");
        sqlx::query(
            "SELECT id, title, author, format, file_size, description, cover_url, series, series_index, tags, added_at FROM books
             WHERE title LIKE ? OR author LIKE ? OR format LIKE ? OR series LIKE ? OR tags LIKE ? ORDER BY id DESC",
        )
        .bind(&like)
        .bind(&like)
        .bind(&like)
        .bind(&like)
        .bind(&like)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default()
    };

    let results: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let id: i64 = r.get("id");
            let cover_path: String = r.get("cover_url");
            let has_cover = !cover_path.is_empty();
            json!({
                "id": id,
                "title": r.get::<String, _>("title"),
                "author": r.get::<String, _>("author"),
                "format": r.get::<String, _>("format"),
                "file_size": r.get::<i64, _>("file_size"),
                "description": r.get::<String, _>("description"),
                "series": r.get::<String, _>("series"),
                "series_index": r.get::<f64, _>("series_index"),
                "tags": r.get::<String, _>("tags"),
                "has_cover": has_cover,
                "cover_url": if has_cover { Some(format!("/api/books/{id}/cover")) } else { None },
                "added_at": r.get::<String, _>("added_at"),
            })
        })
        .collect();

    Json(json!({
        "count": results.len(),
        "results": results
    }))
}

async fn serve_cover(State(state): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    let row: Option<(String,)> = sqlx::query_as("SELECT cover_url FROM books WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten();
    let Some((cover_path,)) = row else {
        return (StatusCode::NOT_FOUND, "Cover not found").into_response();
    };
    if cover_path.is_empty() {
        return (StatusCode::NOT_FOUND, "Cover not found").into_response();
    }
    match tokio::fs::read(&cover_path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "image/jpeg".to_string()),
                (header::CACHE_CONTROL, "public, max-age=3600".to_string()),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "Cover file missing").into_response(),
    }
}

async fn delete_book(State(state): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    let _ = sqlx::query("DELETE FROM books WHERE id = ?")
        .bind(id)
        .execute(&state.db)
        .await;
    StatusCode::NO_CONTENT
}

async fn fetch_book_path(state: &AppState, id: i64) -> Option<(String, String)> {
    sqlx::query_as::<_, (String, String)>("SELECT file_path, format FROM books WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
}

async fn download_book(State(state): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    let Some((path_str, _)) = fetch_book_path(&state, id).await else {
        return (StatusCode::NOT_FOUND, "Book not found").into_response();
    };
    let path = PathBuf::from(&path_str);
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("book")
        .to_string();
    let encoded_fname = urlencoding::encode(&fname);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mime = mime_guess::from_path(&path).first_or_octet_stream();
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime.as_ref().to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename*=UTF-8''{encoded_fname}"),
                    ),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "File missing on disk").into_response(),
    }
}

async fn read_book(State(state): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    let Some((path_str, _)) = fetch_book_path(&state, id).await else {
        return (StatusCode::NOT_FOUND, "Book not found").into_response();
    };
    let path = PathBuf::from(&path_str);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mime = mime_guess::from_path(&path).first_or_octet_stream();
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime.as_ref().to_string()),
                    (header::CONTENT_DISPOSITION, "inline".to_string()),
                ],
                bytes,
            )
                .into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "File missing on disk").into_response(),
    }
}

async fn download_kepub(State(state): State<AppState>, Path(id): Path<i64>) -> impl IntoResponse {
    let Some((path_str, format)) = fetch_book_path(&state, id).await else {
        return (StatusCode::NOT_FOUND, "Book not found").into_response();
    };
    if format != "epub" {
        return (StatusCode::BAD_REQUEST, "KEPUB conversion requires an EPUB file").into_response();
    }
    let path = PathBuf::from(&path_str);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("book");
    let raw_out = format!("{stem}.kepub.epub");
    let out_name = urlencoding::encode(&raw_out);
    match tokio::fs::read(&path).await {
        Ok(bytes) => match epub::epub_to_kepub_bytes(&bytes) {
            Ok(kepub_bytes) => (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/epub+zip".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename*=UTF-8''{out_name}"),
                    ),
                ],
                kepub_bytes,
            )
                .into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        },
        Err(_) => (StatusCode::NOT_FOUND, "File missing on disk").into_response(),
    }
}

async fn rescan_handler(State(state): State<AppState>) -> impl IntoResponse {
    let count = scanner::scan_library(&state.db, &state.library_dir)
        .await
        .unwrap_or(0);
    let enriched = calibre::sync_calibre_into_db(&state.db, &state.library_dir)
        .await
        .unwrap_or(0);
    Json(json!({"indexed": count, "calibre_enriched": enriched}))
}

async fn upload_handler(State(state): State<AppState>, mut multipart: Multipart) -> impl IntoResponse {
    while let Ok(Some(field)) = multipart.next_field().await {
        let Some(fname) = field.file_name().map(str::to_string) else {
            continue;
        };
        let safe_name = fname.replace(['/', '\\'], "_");
        let dst = state.library_dir.join(&safe_name);
        if !scanner::is_book_file(&dst) {
            return Json(json!({"error": "Unsupported file format"}));
        }
        match field.bytes().await {
            Ok(bytes) => {
                let _ = tokio::fs::create_dir_all(&state.library_dir).await;
                if let Err(e) = tokio::fs::write(&dst, &bytes).await {
                    return Json(json!({"error": e.to_string()}));
                }
                let _ = scanner::scan_library(&state.db, &state.library_dir).await;
                return Json(json!({"status": "uploaded", "filename": safe_name}));
            }
            Err(e) => return Json(json!({"error": e.to_string()})),
        }
    }
    Json(json!({"error": "No file provided"}))
}

async fn list_requests(State(state): State<AppState>) -> impl IntoResponse {
    let rows = sqlx::query(
        "SELECT id, title, author, isbn, source, status, created_at FROM requests ORDER BY id DESC",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"),
                "title": r.get::<String, _>("title"),
                "author": r.get::<String, _>("author"),
                "isbn": r.get::<String, _>("isbn"),
                "source": r.get::<String, _>("source"),
                "status": r.get::<String, _>("status"),
                "created_at": r.get::<String, _>("created_at"),
            })
        })
        .collect();
    Json(items)
}

async fn prowlarr_search_handler(
    State(state): State<AppState>,
    Query(query): Query<BookQuery>,
) -> impl IntoResponse {
    let q = query.q.unwrap_or_default();
    if q.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "Missing query parameter q"}))).into_response();
    }
    let cfg = downloads::DownloadConfig::from_env();
    match downloads::search_prowlarr(&state.http, &cfg, &q).await {
        Ok(hits) => (StatusCode::OK, Json(json!({"query": q, "count": hits.len(), "results": hits}))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct SendDownloadPayload {
    url: String,
    filename: Option<String>,
    #[serde(default)]
    direct: bool,
}

async fn send_download_handler(
    State(state): State<AppState>,
    Json(p): Json<SendDownloadPayload>,
) -> impl IntoResponse {
    let cfg = downloads::DownloadConfig::from_env();
    if p.direct || (!p.url.starts_with("magnet:") && p.filename.is_some()) {
        let fname = p.filename.as_deref().unwrap_or("book.epub");
        match downloads::atomic_download_to_ingest(&state.http, &p.url, fname, &state.ingest_dir).await {
            Ok(path) => (StatusCode::OK, Json(json!({"status": "downloaded", "path": path.to_string_lossy()}))).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))).into_response(),
        }
    } else {
        match downloads::send_to_qbittorrent(&state.http, &cfg, &p.url).await {
            Ok(()) => (StatusCode::OK, Json(json!({"status": "sent_to_qbittorrent", "category": cfg.qbit_category}))).into_response(),
            Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))).into_response(),
        }
    }
}

async fn downloads_status_handler(State(state): State<AppState>) -> impl IntoResponse {
    let cfg = downloads::DownloadConfig::from_env();
    match downloads::list_qbit_book_torrents(&state.http, &cfg).await {
        Ok(items) => (StatusCode::OK, Json(json!({"count": items.len(), "torrents": items}))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))).into_response(),
    }
}

async fn upstream_update_handler(State(state): State<AppState>) -> impl IntoResponse {
    let repos = [
        ("calibre-web-automated", "crocodilestick/Calibre-Web-Automated"),
        ("shelfmark", "calibrain/shelfmark"),
    ];
    let mut out = Vec::new();
    for (name, repo) in repos {
        let url = format!("https://api.github.com/repos/{repo}/releases/latest");
        let latest = match state
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            Ok(r) => r
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("tag_name").and_then(|t| t.as_str()).map(str::to_string)),
            Err(_) => None,
        };
        out.push(json!({"name": name, "repo": repo, "latest": latest}));
    }
    Json(json!({"upstreams": out}))
}
