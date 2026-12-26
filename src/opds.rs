//! OPDS 1.2 catalogue for reading apps. Links are relative, so they work
//! behind any host name, port or HTTPS proxy.

use axum::{
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use rusqlite::params;
use serde::Deserialize;

use crate::calibre::{self, xml, Book};
use crate::store::{User, ROLE_DOWNLOAD};
use crate::{App, Error};

const NAV: &str = "application/atom+xml;profile=opds-catalog;kind=navigation";
const ACQ: &str = "application/atom+xml;profile=opds-catalog;kind=acquisition";
const PER_PAGE: i64 = 60;

fn feed(id: &str, title: &str, me: &str, body: &str) -> Response {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let s = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<feed xmlns=\"http://www.w3.org/2005/Atom\" xmlns:dc=\"http://purl.org/dc/terms/\" xmlns:opds=\"http://opds-spec.org/2010/catalog\">\n<id>urn:rustedlibrary:{}</id>\n<title>{}</title>\n<updated>{now}</updated>\n<author><name>RustedLibrary</name></author>\n<link rel=\"self\" href=\"{}\" type=\"{ACQ}\"/>\n<link rel=\"start\" href=\"/opds\" type=\"{NAV}\"/>\n<link rel=\"search\" href=\"/opds/osd\" type=\"application/opensearchdescription+xml\"/>\n<link rel=\"search\" href=\"/opds/search/{{searchTerms}}\" type=\"application/atom+xml\"/>\n{body}</feed>\n",
        xml(id), xml(title), xml(me)
    );
    ([(header::CONTENT_TYPE, "application/atom+xml;charset=utf-8")], s).into_response()
}

fn nav(title: &str, href: &str, text: &str) -> String {
    format!(
        "<entry><title>{}</title><id>urn:rustedlibrary:{}</id><updated>2026-01-01T00:00:00Z</updated><content type=\"text\">{}</content><link rel=\"subsection\" href=\"{}\" type=\"{ACQ}\"/></entry>\n",
        xml(title), xml(href), xml(text), xml(href)
    )
}

pub fn mime(format: &str) -> &'static str {
    match format {
        "epub" => "application/epub+zip",
        "kepub" => "application/kepub+zip",
        "pdf" => "application/pdf",
        "mobi" | "prc" | "azw" => "application/x-mobipocket-ebook",
        "azw3" => "application/vnd.amazon.ebook",
        "cbz" => "application/vnd.comicbook+zip",
        "cbr" => "application/vnd.comicbook-rar",
        "fb2" => "application/fb2+xml",
        "djvu" => "image/vnd.djvu",
        "txt" => "text/plain; charset=utf-8",
        "m4b" | "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn entry(b: &Book, can_download: bool) -> String {
    let m = &b.meta;
    let mut s = format!(
        "<entry><title>{}</title><id>urn:uuid:{}</id><updated>{}</updated>",
        xml(&m.title), xml(&b.uuid), xml(&b.modified.replacen(' ', "T", 1))
    );
    for a in &m.authors {
        s += &format!("<author><name>{}</name></author>", xml(a));
    }
    for l in &m.languages {
        s += &format!("<dc:language>{}</dc:language>", xml(l));
    }
    for t in &m.tags {
        s += &format!("<category term=\"{0}\" label=\"{0}\"/>", xml(t));
    }
    if !m.publisher.is_empty() {
        s += &format!("<dc:publisher>{}</dc:publisher>", xml(&m.publisher));
    }
    let mut about = m.description.clone();
    if !m.series.is_empty() {
        about = format!("{} [{}]\n{about}", m.series, m.series_index);
    }
    if !about.is_empty() {
        s += &format!("<summary>{}</summary>", xml(&about));
    }
    if b.has_cover {
        s += &format!("<link rel=\"http://opds-spec.org/image\" href=\"/opds/cover/{0}\" type=\"image/jpeg\"/><link rel=\"http://opds-spec.org/image/thumbnail\" href=\"/opds/cover/{0}?size=thumb\" type=\"image/jpeg\"/>", b.id);
    }
    if can_download {
        for f in &b.formats {
            s += &format!("<link rel=\"http://opds-spec.org/acquisition\" href=\"/opds/download/{}/{}\" length=\"{}\" type=\"{}\"/>", b.id, f.format, f.size, mime(&f.format));
        }
    }
    s + "</entry>\n"
}

#[derive(Deserialize)]
pub struct Page {
    #[serde(default)]
    page: i64,
    #[serde(default)]
    q: String,
}

async fn books(app: &App, user: &User, title: &str, base: &str, mut q: calibre::Query, page: i64) -> Result<Response, Error> {
    q.page = page.max(1);
    q.per_page = PER_PAGE;
    let page = q.page;
    let lib = app.cfg.library_dir.clone();
    let (total, list) = app.lib(move |c| calibre::list(c, &lib, &q)).await?;
    let mut body = String::new();
    let url = |p: i64| format!("{base}?page={p}");
    if page > 1 {
        body += &format!("<link rel=\"previous\" href=\"{}\" type=\"{ACQ}\"/>\n", xml(&url(page - 1)));
    }
    if page * PER_PAGE < total {
        body += &format!("<link rel=\"next\" href=\"{}\" type=\"{ACQ}\"/>\n", xml(&url(page + 1)));
    }
    let can = user.can(ROLE_DOWNLOAD);
    body.extend(list.iter().map(|b| entry(b, can)));
    Ok(feed(base, title, &url(page), &body))
}

pub async fn root() -> Response {
    let b = [
        ("Recently added", "/opds/new", "Newest books first"),
        ("All books", "/opds/books", "Every book, by title"),
        ("Authors", "/opds/browse/authors", "Browse by author"),
        ("Series", "/opds/browse/series", "Browse by series"),
        ("Tags", "/opds/browse/tags", "Browse by tag"),
        ("Languages", "/opds/browse/languages", "Browse by language"),
        ("Shelves", "/opds/shelves", "Your shelves"),
        ("Unread", "/opds/unread", "Books you have not finished"),
    ];
    feed("root", "RustedLibrary", "/opds", &b.iter().map(|x| nav(x.0, x.1, x.2)).collect::<String>())
}

pub async fn osd() -> Response {
    ([(header::CONTENT_TYPE, "application/opensearchdescription+xml")], "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<OpenSearchDescription xmlns=\"http://a9.com/-/spec/opensearch/1.1/\"><ShortName>RustedLibrary</ShortName><Description>Search the library</Description><InputEncoding>UTF-8</InputEncoding><OutputEncoding>UTF-8</OutputEncoding><Url type=\"application/atom+xml\" template=\"/opds/search?q={searchTerms}\"/></OpenSearchDescription>").into_response()
}

pub async fn new(State(app): State<App>, user: User, Query(p): Query<Page>) -> Result<Response, Error> {
    books(&app, &user, "Recently added", "/opds/new", Default::default(), p.page).await
}

pub async fn all(State(app): State<App>, user: User, Query(p): Query<Page>) -> Result<Response, Error> {
    books(&app, &user, "All books", "/opds/books", calibre::Query { sort: "title".into(), ..Default::default() }, p.page).await
}

pub async fn unread(State(app): State<App>, user: User, Query(p): Query<Page>) -> Result<Response, Error> {
    let uid = user.id;
    let read = app
        .db(move |c| {
            Ok(c.prepare("SELECT book_id FROM reading WHERE user_id = ? AND status = 'read'")?
                .query_map([uid], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?)
        })
        .await?;
    books(&app, &user, "Unread", "/opds/unread", calibre::Query { exclude: Some(read), ..Default::default() }, p.page).await
}

pub async fn search_q(State(app): State<App>, user: User, Query(p): Query<Page>) -> Result<Response, Error> {
    search(app, user, p.q, p.page).await
}

pub async fn search_path(State(app): State<App>, user: User, Path(q): Path<String>, Query(p): Query<Page>) -> Result<Response, Error> {
    search(app, user, q, p.page).await
}

async fn search(app: App, user: User, q: String, page: i64) -> Result<Response, Error> {
    let base = format!("/opds/search/{}", urlencoding::encode(&q));
    books(&app, &user, &format!("Search: {q}"), &base, calibre::Query { q, ..Default::default() }, page).await
}

pub async fn browse(State(app): State<App>, Path(kind): Path<String>) -> Result<Response, Error> {
    let k = kind.clone();
    let v = app.lib(move |c| calibre::browse(c, &k)).await?;
    let body: String = v.iter().map(|(id, n, c)| nav(n, &format!("/opds/browse/{kind}/{id}"), &format!("{c} books"))).collect();
    Ok(feed(&kind, &kind, &format!("/opds/browse/{kind}"), &body))
}

pub async fn browse_one(State(app): State<App>, user: User, Path((kind, id)): Path<(String, i64)>, Query(p): Query<Page>) -> Result<Response, Error> {
    let mut q = calibre::Query { sort: "title".into(), ..Default::default() };
    match kind.as_str() {
        "authors" => q.author = Some(id),
        "series" => (q.series, q.sort) = (Some(id), "series".into()),
        "tags" => q.tag = Some(id),
        "publishers" => q.publisher = Some(id),
        "languages" => q.language = Some(id),
        _ => return Err(Error::not_found()),
    }
    books(&app, &user, &kind, &format!("/opds/browse/{kind}/{id}"), q, p.page).await
}

pub async fn shelves(State(app): State<App>, user: User) -> Result<Response, Error> {
    let v = app
        .db(move |c| {
            Ok(c.prepare("SELECT id, name FROM shelves WHERE user_id = ? OR is_public = 1 ORDER BY name")?
                .query_map([user.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(i64, String)>>>()?)
        })
        .await?;
    let body: String = v.iter().map(|(id, n)| nav(n, &format!("/opds/shelves/{id}"), "Shelf")).collect();
    Ok(feed("shelves", "Shelves", "/opds/shelves", &body))
}

pub async fn shelf(State(app): State<App>, user: User, Path(id): Path<i64>, Query(p): Query<Page>) -> Result<Response, Error> {
    let uid = user.id;
    let ids = app
        .db(move |c| {
            Ok(c.prepare("SELECT b.book_id FROM shelf_books b JOIN shelves s ON s.id = b.shelf_id WHERE s.id = ? AND (s.user_id = ? OR s.is_public = 1)")?
                .query_map(params![id, uid], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?)
        })
        .await?;
    books(&app, &user, "Shelf", &format!("/opds/shelves/{id}"), calibre::Query { ids: Some(ids), ..Default::default() }, p.page).await
}
