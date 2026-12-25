use axum::{
    extract::{Query, State},
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::AppState;

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: String,
}

/// Searches OpenLibrary (and optionally Prowlarr if `PROWLARR_URL` is configured).
pub async fn search_books(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> impl IntoResponse {
    let encoded = urlencoding::encode(query.q.trim());
    let url = format!("https://openlibrary.org/search.json?q={encoded}&limit=20");

    let mut results = Vec::new();
    if let Ok(resp) = state.http.get(&url).send().await {
        if let Ok(body) = resp.json::<Value>().await {
            if let Some(docs) = body.get("docs").and_then(|v| v.as_array()) {
                for d in docs {
                    let title = d.get("title").and_then(|v| v.as_str()).unwrap_or("Untitled");
                    let author = d
                        .get("author_name")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown");
                    let year = d.get("first_publish_year").and_then(|v| v.as_i64());
                    let isbn = d
                        .get("isbn")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let cover_id = d.get("cover_i").and_then(|v| v.as_i64());
                    let cover_url = cover_id
                        .map(|cid| format!("https://covers.openlibrary.org/b/id/{cid}-M.jpg"))
                        .unwrap_or_default();
                    let key = d.get("key").and_then(|v| v.as_str()).unwrap_or("");

                    results.push(json!({
                        "title": title,
                        "author": author,
                        "year": year,
                        "isbn": isbn,
                        "cover_url": cover_url,
                        "source": "openlibrary",
                        "key": key
                    }));
                }
            }
        }
    }

    Json(json!({
        "query": query.q,
        "count": results.len(),
        "results": results
    }))
}

#[derive(Deserialize)]
pub struct RequestPayload {
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default = "default_source")]
    pub source: String,
}
fn default_source() -> String {
    "openlibrary".to_string()
}

pub async fn create_request(
    State(state): State<AppState>,
    Json(p): Json<RequestPayload>,
) -> impl IntoResponse {
    let res = sqlx::query(
        "INSERT INTO requests (title, author, isbn, source, status) VALUES (?, ?, ?, ?, 'queued')",
    )
    .bind(&p.title)
    .bind(&p.author)
    .bind(&p.isbn)
    .bind(&p.source)
    .execute(&state.db)
    .await;

    match res {
        Ok(r) => Json(json!({
            "id": r.last_insert_rowid(),
            "title": p.title,
            "author": p.author,
            "isbn": p.isbn,
            "status": "queued"
        })),
        Err(e) => Json(json!({"error": e.to_string()})),
    }
}
