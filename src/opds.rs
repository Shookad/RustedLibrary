use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
};
use sqlx::Row;

use crate::AppState;

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn host_from(headers: &HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:8083")
        .to_string()
}

pub async fn opds_root(headers: HeaderMap) -> impl IntoResponse {
    let host = host_from(&headers);
    let now = chrono::Utc::now().to_rfc3339();
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <id>urn:rusted-library:root</id>
  <title>RustedLibrary</title>
  <updated>{now}</updated>
  <link rel="self" href="http://{host}/opds" type="application/atom+xml;profile=opds-catalog;kind=navigation"/>
  <entry>
    <title>All Books</title>
    <id>urn:rusted-library:books</id>
    <updated>{now}</updated>
    <content type="text">Browse all books in RustedLibrary</content>
    <link rel="subsection" href="http://{host}/opds/books" type="application/atom+xml;profile=opds-catalog;kind=acquisition"/>
  </entry>
</feed>"#
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/atom+xml; charset=utf-8")],
        xml,
    )
}

pub async fn opds_books(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let host = host_from(&headers);
    let now = chrono::Utc::now().to_rfc3339();
    let rows = sqlx::query(
        "SELECT id, title, author, format, file_size, added_at FROM books ORDER BY id DESC LIMIT 500",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();

    let mut xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <id>urn:rusted-library:books</id>
  <title>RustedLibrary — All Books</title>
  <updated>{now}</updated>
  <link rel="self" href="http://{host}/opds/books" type="application/atom+xml;profile=opds-catalog;kind=acquisition"/>
  <link rel="start" href="http://{host}/opds" type="application/atom+xml;profile=opds-catalog;kind=navigation"/>
"#
    );

    for r in rows {
        let id: i64 = r.get("id");
        let title: String = r.get("title");
        let author: String = r.get("author");
        let format: String = r.get("format");
        let added: String = r.get("added_at");
        let mime = match format.as_str() {
            "epub" | "kepub" => "application/epub+zip",
            "pdf" => "application/pdf",
            "cbz" => "application/vnd.comicbook+zip",
            "mobi" => "application/x-mobipocket-ebook",
            _ => "application/octet-stream",
        };
        xml.push_str(&format!(
            r#"  <entry>
    <title>{}</title>
    <id>urn:rusted-library:book:{id}</id>
    <updated>{}</updated>
    <author><name>{}</name></author>
    <link rel="http://opds-spec.org/acquisition" href="http://{host}/api/books/{id}/download" type="{mime}"/>
  </entry>
"#,
            xml_escape(&title),
            xml_escape(&added),
            xml_escape(&author),
        ));
    }
    xml.push_str("</feed>\n");

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/atom+xml; charset=utf-8")],
        xml,
    )
}
