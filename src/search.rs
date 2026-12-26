//! Searching the open book sources together: one ranked list in which the same
//! book from several places is one result with spare copies.
//!
//! Every source here publishes its books for free download: Project Gutenberg,
//! Wikisource, the Internet Archive's unrestricted texts, openly licensed books
//! indexed by OpenAlex, and OPDS catalogues the administrator has added.

use anyhow::{bail, Context, Result};
use futures::StreamExt;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

use crate::acquire::{first, get_json, s, Fetch, Release, Spare};
use crate::{calibre, extract, App};

const SOURCE_LIMIT: Duration = Duration::from_secs(20);
const MAX_FEED: usize = 10 * 1024 * 1024;

/// ISO 639-3, ISO 639-1, English name and the older bibliographic code.
const LANGS: &[(&str, &str, &str, &str)] = &[
    ("ara", "ar", "Arabic", "ara"), ("eng", "en", "English", "eng"), ("fra", "fr", "French", "fre"), ("deu", "de", "German", "ger"),
    ("spa", "es", "Spanish", "spa"), ("ita", "it", "Italian", "ita"), ("por", "pt", "Portuguese", "por"), ("tur", "tr", "Turkish", "tur"),
    ("fas", "fa", "Persian", "per"), ("rus", "ru", "Russian", "rus"), ("nld", "nl", "Dutch", "dut"), ("lat", "la", "Latin", "lat"),
    ("ell", "el", "Greek", "gre"), ("heb", "he", "Hebrew", "heb"), ("pol", "pl", "Polish", "pol"), ("swe", "sv", "Swedish", "swe"),
    ("zho", "zh", "Chinese", "chi"), ("jpn", "ja", "Japanese", "jpn"),
];

fn lang(code3: &str) -> Option<&'static (&'static str, &'static str, &'static str, &'static str)> {
    LANGS.iter().find(|l| l.0 == code3)
}

/// What the user narrowed the search to. Empty strings mean anything.
#[derive(Default, Clone)]
pub struct Filter {
    pub language: String,
    pub format: String,
}

impl Filter {
    pub fn new(language: &str, format: &str) -> Result<Self> {
        if !language.is_empty() && lang(language).is_none() {
            bail!("unknown language");
        }
        if !matches!(format, "" | "epub" | "pdf") {
            bail!("unknown format");
        }
        Ok(Self { language: language.into(), format: format.into() })
    }
    fn wants(&self, format: &str) -> bool {
        self.format.is_empty() || self.format == format
    }
}

// ---------- Comparing titles and authors ----------

/// Lower case, without accents, Arabic vowel marks or punctuation, and with
/// the Arabic letters that are commonly typed interchangeably unified.
pub fn fold(t: &str) -> String {
    let mut o = String::with_capacity(t.len());
    for c in t.nfkd().flat_map(char::to_lowercase) {
        match c {
            'ـ' => {}
            c if unicode_normalization::char::is_combining_mark(c) => {}
            'ى' => o.push('ي'),
            'ة' => o.push('ه'),
            'œ' => o.push_str("oe"),
            'æ' => o.push_str("ae"),
            c if c.is_alphanumeric() => o.push(c),
            _ => o.push(' '),
        }
    }
    o.split_whitespace().collect::<Vec<_>>().join(" ")
}

const SMALL: &[&str] = &["the", "a", "an", "of", "and", "le", "la", "les", "l", "de", "du", "des", "et", "un", "une", "by"];

fn words(t: &str) -> Vec<String> {
    let f = fold(t);
    let v: Vec<String> = f.split(' ').filter(|w| !w.is_empty() && !SMALL.contains(w)).map(str::to_string).collect();
    if v.is_empty() { f.split(' ').filter(|w| !w.is_empty()).map(str::to_string).collect() } else { v }
}

/// The title without subtitle and edition notes, for recognising the same book.
fn title_key(t: &str) -> String {
    let main = t.split([':', ';', '(', '[']).next().unwrap_or(t);
    let main = main.split(" / ").next().unwrap_or(main);
    words(if fold(main).is_empty() { t } else { main }).join(" ")
}

fn same_author(a: &str, b: &str) -> bool {
    let set = |t: &str| words(t).into_iter().filter(|w| w.chars().count() > 1 && !w.chars().any(|c| c.is_ascii_digit())).collect::<Vec<_>>();
    let (a, b) = (set(a), set(b));
    let need = a.len().min(b.len()).min(2);
    need > 0 && a.iter().filter(|w| b.contains(w)).count() >= need
}

/// How well a result answers the query, 0 when it does not. `extra` is text
/// the source matched on, which counts half.
fn score(q: &[String], title: &str, author: &str, extra: &str) -> i64 {
    let (t, a, x) = (words(title), words(author), words(extra));
    let hit = |w: &String, v: &[String]| v.iter().any(|y| y == w || (w.chars().count() > 3 && y.starts_with(w.as_str())) || y.strip_prefix("ال") == Some(w));
    let pts: usize = q.iter().map(|w| if hit(w, &t) || hit(w, &a) { 2 } else if hit(w, &x) { 1 } else { 0 }).sum();
    if q.is_empty() || pts < q.len() {
        return 0;
    }
    // Prefer titles that are the words asked for over ones that mention them.
    let key: Vec<String> = title_key(title).split(' ').map(str::to_string).collect();
    let cover = key.iter().filter(|w| q.contains(w)).count();
    // A search for an author wants books by them before books about them.
    let bonus = if q.iter().all(|w| a.contains(w)) { 45 } else { cover * 40 / key.len().max(1) };
    (pts * 50 / q.len() + bonus) as i64
}

fn rank(source: &str) -> i64 {
    match source {
        "gutenberg" => 0,
        s if s.starts_with("opds:") => 1,
        "wikisource" => 2,
        "archive" => 3,
        _ => 4,
    }
}

/// One entry per book. Only copies known to be in the same language are joined,
/// so a spare copy is never a translation.
pub fn merge(v: Vec<Release>) -> Vec<Release> {
    let mut v = v;
    v.sort_by_key(|r| (rank(&r.source), r.format != "epub"));
    let mut out: Vec<(String, Release)> = vec![];
    for r in v {
        let key = title_key(&r.title);
        match out.iter_mut().find(|(k, o)| *k == key && o.language == r.language && same_author(&o.author, &r.author)) {
            Some((_, o)) => {
                o.score = o.score.max(r.score);
                if o.alternates.len() < 5 {
                    o.alternates.push(Spare { source: r.source, indexer: r.indexer, format: r.format, fetch: r.fetch });
                }
            }
            None => out.push((key, r)),
        }
    }
    let mut out: Vec<Release> = out.into_iter().map(|x| x.1).collect();
    out.sort_by_key(|r| (-r.score, rank(&r.source)));
    out
}

// ---------- Sources ----------

/// An answer from a source, before scoring.
pub struct Hit {
    pub r: Release,
    /// Text the source matched, shown to the scorer only.
    pub extra: String,
}

fn hit(source: &str, indexer: &str, title: String, author: String, format: &str, language: &str, info_url: String, fetch: Fetch) -> Hit {
    let r = Release {
        source: source.into(), indexer: indexer.into(), title: title.split_whitespace().collect::<Vec<_>>().join(" "), author, format: format.into(),
        size: 0, seeders: None, language: language.into(), info_url, fetch, alternates: vec![], score: 0,
    };
    Hit { r, extra: String::new() }
}

/// Search all open sources. Returns merged results and what went wrong.
pub async fn open(app: &App, q: &str, f: &Filter) -> (Vec<Release>, Vec<String>) {
    let feeds = feeds(app).await;
    let mut jobs: Vec<(String, futures::future::BoxFuture<'_, Result<Vec<Hit>>>)> = vec![
        ("Project Gutenberg".into(), Box::pin(gutenberg(app, q, f))),
        ("Wikisource".into(), Box::pin(wikisource(app, q, f))),
        ("Internet Archive".into(), Box::pin(archive(app, q, f))),
        ("Open-access books".into(), Box::pin(openalex(app, q, f))),
    ];
    for x in &feeds {
        jobs.push((x.name.clone(), Box::pin(opds(app, x, q, f))));
    }
    let done = futures::future::join_all(jobs.into_iter().map(|(n, j)| async move { (n, tokio::time::timeout(SOURCE_LIMIT, j).await) })).await;
    let (mut all, mut errs) = (vec![], vec![]);
    let terms = words(q);
    for (name, r) in done {
        match r {
            Ok(Ok(v)) => all.extend(v.into_iter().filter_map(|mut h| {
                h.r.score = score(&terms, &h.r.title, &h.r.author, &h.extra);
                (h.r.score > 0).then_some(h.r)
            })),
            Ok(Err(e)) => errs.push(format!("{name}: {e:#}")),
            Err(_) => errs.push(format!("{name} did not answer in time")),
        }
    }
    let mut v = merge(all);
    // Matches found only inside a text are noise next to real title matches.
    if v.first().is_some_and(|r| r.score >= 75) {
        v.retain(|r| r.score > 50);
    }
    v.truncate(120);
    (v, errs)
}

/// Read a response, refusing to buffer more than `max` bytes.
async fn body(r: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    let (mut b, mut st) = (vec![], r.bytes_stream());
    while let Some(c) = st.next().await {
        b.extend_from_slice(&c.map_err(|e| e.without_url())?);
        if b.len() > max {
            bail!("the answer is too large");
        }
    }
    Ok(b)
}

async fn gutenberg(app: &App, q: &str, f: &Filter) -> Result<Vec<Hit>> {
    if !f.wants("epub") {
        return Ok(vec![]);
    }
    // Results do not name their language, so ask per language.
    let langs: Vec<&str> = if f.language.is_empty() { vec!["eng", "fra", ""] } else { vec![&f.language] };
    let one = |l: &'static str, code: String| async move {
        let q = if l.is_empty() { q.to_string() } else { format!("{q} l.{l}") };
        let url = format!("https://www.gutenberg.org/ebooks/search.opds/?query={}", urlencoding::encode(&q));
        let r = app.http.get(url).send().await.map_err(|e| e.without_url())?.error_for_status().map_err(|e| e.without_url())?;
        Ok::<_, anyhow::Error>(parse_gutenberg(&String::from_utf8_lossy(&body(r, MAX_FEED).await?), &code))
    };
    let all = futures::future::join_all(langs.iter().map(|c| one(lang(c).map_or("", |l| l.1), c.to_string()))).await;
    let mut out: Vec<Hit> = vec![];
    for r in all {
        for h in r? {
            if !out.iter().any(|o| o.r.info_url == h.r.info_url) {
                out.push(h);
            }
        }
    }
    Ok(out)
}

fn parse_gutenberg(xml: &str, language: &str) -> Vec<Hit> {
    parse_opds(xml).1.into_iter().filter_map(|e| {
        let id: u64 = e.id.strip_prefix("https://www.gutenberg.org/ebooks/")?.trim_end_matches(".opds").parse().ok()?;
        let page = format!("https://www.gutenberg.org/ebooks/{id}");
        // "Candide (French)": the language is shown separately.
        let title = LANGS.iter().find_map(|l| e.title.trim().strip_suffix(&format!(" ({})", l.2))).unwrap_or(&e.title).to_string();
        Some(hit("gutenberg", "Project Gutenberg", title, e.content, "epub", language, page.clone(), Fetch::Http { url: format!("{page}.epub3.images") }))
    }).collect()
}

/// Anyone can upload to the Internet Archive and label it free, so only scans
/// from its partner libraries and books old enough to be out of copyright.
const ARCHIVE_FREE: &str = "(collection:(americana OR toronto OR europeanlibraries OR gutenberg OR library_of_congress OR smithsonian OR biodiversity OR medicalheritagelibrary OR wellcomelibrary) OR date:[0001-01-01 TO 1930-12-31])";

async fn archive(app: &App, q: &str, f: &Filter) -> Result<Vec<Hit>> {
    let words: String = q.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    let formats = match f.format.as_str() { "epub" => "EPUB", "pdf" => "\"Text PDF\"", _ => "(EPUB OR \"Text PDF\")" };
    let mut query = format!("({}) AND mediatype:texts AND format:{formats} AND NOT access-restricted-item:true AND NOT collection:(inlibrary OR printdisabled) AND {ARCHIVE_FREE}", words.split_whitespace().collect::<Vec<_>>().join(" "));
    if let Some(l) = lang(&f.language) {
        query += &format!(" AND language:({} OR {} OR {})", l.0, l.2, l.3);
    }
    let url = format!("https://archive.org/advancedsearch.php?q={}&fl[]=identifier&fl[]=title&fl[]=creator&fl[]=language&fl[]=format&sort[]=downloads+desc&rows=40&output=json", urlencoding::encode(&query));
    let v = get_json(app, &url, 20).await?;
    Ok(v["response"]["docs"].as_array().into_iter().flatten().filter_map(|d| {
        let has = |x: &str| d["format"].as_array().into_iter().flatten().any(|y| y.as_str().is_some_and(|y| y == x));
        let format = if has("EPUB") && f.wants("epub") { "epub" } else if f.wants("pdf") { "pdf" } else { return None };
        let id = s(d, "identifier");
        // Items can list several languages; the one asked for is among them.
        let l = if f.language.is_empty() { calibre::lang3(&first(d, "language")).unwrap_or_default() } else { f.language.clone() };
        Some(hit("archive", "Internet Archive", first(d, "title"), first(d, "creator"), format, &l, format!("https://archive.org/details/{id}"), Fetch::Archive { id, prefer: f.format.clone() }))
    }).collect())
}

// ---------- Wikisource ----------

async fn wikisource(app: &App, q: &str, f: &Filter) -> Result<Vec<Hit>> {
    if !f.wants("epub") {
        return Ok(vec![]);
    }
    let arabic = q.chars().any(|c| ('\u{600}'..='\u{6ff}').contains(&c));
    let wikis: Vec<&str> = match lang(&f.language) {
        Some(l) => vec![l.0],
        None if arabic => vec!["ara"],
        None => vec!["eng", "fra"],
    };
    let mut out = vec![];
    for code in wikis {
        let l = lang(code).context("unknown language")?.1;
        // The categories tell apart pages that only list editions.
        let url = format!("https://{l}.wikisource.org/w/api.php?action=query&generator=search&gsrsearch={}&gsrnamespace=0&gsrlimit=50&prop=categories&cllimit=max&clcategories={}&format=json&formatversion=2",
            urlencoding::encode(q), urlencoding::encode("Category:Versions pages|Category:Disambiguation pages|Category:Translations pages"));
        let v = wiki_json(app, &url).await?;
        let mut pages: Vec<&Value> = v["query"]["pages"].as_array().into_iter().flatten().collect();
        pages.sort_by_key(|p| p["index"].as_i64());
        let lists: Vec<String> = pages.iter().filter(|p| p["categories"].is_array()).map(|p| s(p, "title")).collect();
        for page in works(pages.iter().map(|p| s(p, "title")).collect()).into_iter().filter(|w| !lists.contains(w) && !w.ends_with("(éditions)")).take(12) {
            let title = match page.split_once('/') { Some((t, e)) => format!("{t} ({e})"), None => page.clone() };
            let info = format!("https://{l}.wikisource.org/wiki/{}", page.replace(' ', "_").split('/').map(|p| urlencoding::encode(p).into_owned()).collect::<Vec<_>>().join("/"));
            let url = format!("https://ws-export.wmcloud.org/?lang={l}&format=epub-3&page={}", urlencoding::encode(&page));
            let mut h = hit("wikisource", "Wikisource", title, String::new(), "epub", code, info, Fetch::Http { url });
            // It matched on the text; the author is not part of the answer.
            h.extra = q.to_string();
            out.push(h);
        }
    }
    Ok(out)
}

/// Ask Wikisource, one request at a time, waiting when told to and keeping
/// answers for a while, as its rules for programs ask.
async fn wiki_json(app: &App, url: &str) -> Result<Value> {
    static KEPT: tokio::sync::Mutex<Vec<(std::time::Instant, String, Value)>> = tokio::sync::Mutex::const_new(Vec::new());
    let mut kept = KEPT.lock().await;
    kept.retain(|k| k.0.elapsed() < Duration::from_secs(900));
    if let Some(k) = kept.iter().find(|k| k.1 == url) {
        return Ok(k.2.clone());
    }
    for last in [false, true] {
        let r = app.http.get(url).timeout(Duration::from_secs(15)).send().await.map_err(|e| e.without_url())?;
        if r.status().as_u16() == 429 {
            let wait: u64 = r.headers().get("retry-after").and_then(|h| h.to_str().ok()).and_then(|h| h.parse().ok()).unwrap_or(3);
            if last || wait > 10 {
                bail!("it is limiting searches at the moment; try again in a minute");
            }
            tokio::time::sleep(Duration::from_secs(wait.max(1))).await;
            continue;
        }
        if !r.status().is_success() {
            bail!("HTTP {}", r.status().as_u16());
        }
        let v: Value = serde_json::from_slice(&body(r, MAX_FEED).await?)?;
        if kept.len() >= 50 {
            kept.remove(0);
        }
        kept.push((std::time::Instant::now(), url.to_string(), v.clone()));
        return Ok(v);
    }
    unreachable!()
}

/// Turn page hits into whole works: chapters become their book, and
/// `Book/Edition 1877` pages replace the page that lists the editions.
fn works(found: Vec<String>) -> Vec<String> {
    let year = |t: &str| t.split(|c: char| !c.is_numeric()).any(|n| n.chars().count() == 4);
    let mut out: Vec<String> = vec![];
    for title in found {
        let mut parts = title.split('/');
        let (root, second) = (parts.next().unwrap_or_default(), parts.next());
        let work = match second {
            Some(e) if year(e) && !year(root) => format!("{root}/{e}"),
            _ => root.to_string(),
        };
        if !out.contains(&work) {
            out.push(work);
        }
    }
    let editions: Vec<String> = out.iter().filter_map(|o| o.split_once('/').map(|x| x.0.to_string())).collect();
    out.retain(|o| !editions.contains(o));
    out
}

// ---------- Open-access books ----------

const LICENCES: &str = "cc-by|cc-by-sa|cc-by-nc|cc-by-nd|cc-by-nc-sa|cc-by-nc-nd|public-domain";

/// Academic and non-fiction books from OpenAlex, limited to ones released
/// under an open licence.
async fn openalex(app: &App, q: &str, f: &Filter) -> Result<Vec<Hit>> {
    if !f.wants("pdf") {
        return Ok(vec![]);
    }
    let clean: String = q.chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect();
    let mut filter = format!("type:book,is_oa:true,has_pdf_url:true,best_oa_location.license:{LICENCES}");
    if let Some(l) = lang(&f.language) {
        filter += &format!(",language:{}", l.1);
    }
    let mut url = format!("https://api.openalex.org/works?search={}&filter={}&per-page=40&select=id,display_name,language,authorships,best_oa_location,locations", urlencoding::encode(clean.trim()), urlencoding::encode(&filter));
    if let Some(k) = app.setting("openalex_key").await.filter(|k| !k.is_empty()) {
        url += &format!("&api_key={}", urlencoding::encode(&k));
    }
    match get_json(app, &url, 20).await {
        Ok(v) => Ok(parse_openalex(&v)),
        Err(e) if e.to_string().contains("429") => bail!("today's free searches are used up; add a free OpenAlex key on the Admin page for more"),
        Err(e) => Err(e),
    }
}

fn parse_openalex(v: &Value) -> Vec<Hit> {
    v["results"].as_array().into_iter().flatten().filter_map(|w| {
        let mut urls: Vec<String> = vec![];
        let spots = std::iter::once(&w["best_oa_location"]).chain(w["locations"].as_array().into_iter().flatten());
        for l in spots.filter(|l| l["is_oa"] == true && LICENCES.split('|').any(|x| l["license"] == x)) {
            let u = s(l, "pdf_url");
            let low = u.to_lowercase();
            // Fragments of the book, and a host that refuses automated downloads.
            let bad = ["frontmatter", "front_matter", "toc.", "/toc", "library.oapen.org"].iter().any(|b| low.contains(b));
            if u.starts_with("https://") && !bad && !urls.contains(&u) {
                urls.push(u);
            }
        }
        let mut urls = urls.into_iter();
        let a: Vec<String> = w["authorships"].as_array().into_iter().flatten().take(3).map(|a| s(&a["author"], "display_name")).filter(|a| !a.is_empty()).collect();
        let l = calibre::lang3(&s(w, "language")).unwrap_or_default();
        let mut h = hit("openaccess", "Open access", s(w, "display_name"), a.join(" & "), "pdf", &l, s(w, "id"), Fetch::Public { url: urls.next()? });
        h.r.alternates = urls.take(3).map(|url| Spare { source: "openaccess".into(), indexer: "Open access".into(), format: "pdf".into(), fetch: Fetch::Public { url } }).collect();
        Some(h)
    }).collect()
}

// ---------- OPDS catalogues ----------

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Feed {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
}

pub async fn feeds(app: &App) -> Vec<Feed> {
    app.setting("opds_feeds").await.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
}

#[derive(Default, Debug)]
pub struct Link {
    pub rel: String,
    pub kind: String,
    pub href: String,
    pub length: i64,
}

#[derive(Default, Debug)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub language: String,
    pub content: String,
    pub links: Vec<Link>,
}

/// Read an OPDS 1 (Atom) feed: its own links and its entries.
pub fn parse_opds(xml: &str) -> (Vec<Link>, Vec<Entry>) {
    let mut rd = quick_xml::Reader::from_str(xml);
    rd.config_mut().check_end_names = false;
    let (mut links, mut out) = (vec![], vec![]);
    let mut cur: Option<Entry> = None;
    let mut path: Vec<String> = vec![];
    let mut text = String::new();
    loop {
        let ev = match rd.read_event() { Ok(Event::Eof) | Err(_) => break, Ok(e) => e };
        match ev {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if name == "link" {
                    let mut l = Link::default();
                    for a in e.attributes().flatten() {
                        let v = a.unescape_value().map(|v| v.into_owned()).unwrap_or_default();
                        match a.key.local_name().as_ref() {
                            b"rel" => l.rel = v,
                            b"type" => l.kind = v.to_lowercase(),
                            b"href" => l.href = v,
                            b"length" => l.length = v.parse().unwrap_or(0),
                            _ => {}
                        }
                    }
                    match cur.as_mut() { Some(c) => c.links.push(l), None => links.push(l) }
                }
                if matches!(ev, Event::Start(_)) {
                    if name == "entry" {
                        cur = Some(Entry::default());
                        path.clear();
                    }
                    path.push(name);
                    // Text belongs to the direct children of an entry.
                    if path.len() <= 3 {
                        text.clear();
                    }
                }
            }
            Event::Text(t) => text += &t.unescape().unwrap_or_default(),
            Event::CData(t) => text += &String::from_utf8_lossy(&t),
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if name == "entry" {
                    out.extend(cur.take());
                    path.clear();
                } else if let Some(c) = cur.as_mut() {
                    let t = text.trim().to_string();
                    match (path.len(), path.get(1).map(String::as_str), name.as_str()) {
                        (2, _, "id") => c.id = t,
                        (2, _, "title") => c.title = t,
                        (2, _, "language") => c.language = t,
                        (2, _, "content") => c.content = t,
                        (3, Some("author"), "name") => c.authors.push(t),
                        _ => {}
                    }
                    path.pop();
                }
            }
            _ => {}
        }
    }
    (links, out)
}

/// Request something from a catalogue. The login goes to its own address only.
pub fn feed_request(app: &App, feed: &Feed, url: &str) -> Result<reqwest::RequestBuilder> {
    let (home, u) = (reqwest::Url::parse(&feed.url)?, reqwest::Url::parse(url)?);
    if home.origin() != u.origin() {
        return Ok(app.http_public.get(public_url(url)?));
    }
    let r = app.http.get(u);
    Ok(if feed.user.is_empty() { r } else { r.basic_auth(&feed.user, Some(&feed.password)) })
}

async fn feed_get(app: &App, feed: &Feed, url: &str) -> Result<String> {
    let r = feed_request(app, feed, url)?.header("Accept", "application/atom+xml, application/xml;q=0.9, */*;q=0.5").timeout(SOURCE_LIMIT).send().await.map_err(|e| e.without_url())?;
    match r.status().as_u16() {
        200..=299 => Ok(String::from_utf8_lossy(&body(r, MAX_FEED).await?).into_owned()),
        401 | 403 if feed.user.is_empty() => bail!("it needs a username and password"),
        401 | 403 => bail!("the username or password was refused"),
        n => bail!("HTTP {n}"),
    }
}

fn is_atom(k: &str) -> bool {
    k.contains("atom+xml")
}

/// Fill in an OpenSearch address, dropping the optional parameters.
fn template(t: &str, q: &str) -> String {
    let mut o = String::new();
    let mut rest = t;
    while let Some((a, b)) = rest.split_once('{') {
        let Some((name, after)) = b.split_once('}') else { break };
        o += a;
        if name.trim_end_matches('?') == "searchTerms" {
            o += &urlencoding::encode(q);
        }
        rest = after;
    }
    o + rest
}

async fn opds(app: &App, feed: &Feed, q: &str, f: &Filter) -> Result<Vec<Hit>> {
    let base = reqwest::Url::parse(&feed.url).context("the address is not valid")?;
    let (links, mut entries) = parse_opds(&feed_get(app, feed, &feed.url).await?);
    let mut at = base.clone();
    let mut filter = true;
    let found = match links.iter().filter(|l| l.rel == "search").max_by_key(|l| is_atom(&l.kind)) {
        Some(l) => Some(opds_search(app, feed, &base, &l.href, q).await),
        None => None,
    };
    match found {
        Some(Ok((u, e))) => (at, entries, filter) = (u, e, false),
        // Some catalogues list their newest books openly but keep searching
        // for members; with a login, a failure is worth reporting.
        Some(Err(e)) if !feed.user.is_empty() => return Err(e),
        // No search: look through the first few pages.
        _ => {
            let mut next = links.iter().find(|l| l.rel == "next").and_then(|l| base.join(&l.href).ok());
            for _ in 0..4 {
                let Some(u) = next.take() else { break };
                let (l, e) = parse_opds(&feed_get(app, feed, u.as_str()).await?);
                next = l.iter().find(|l| l.rel == "next").and_then(|l| u.join(&l.href).ok());
                entries.extend(e);
            }
        }
    }
    let terms = words(q);
    Ok(entries.into_iter().filter(|e| !filter || score(&terms, &e.title, &e.authors.join(" "), "") > 0).filter_map(|e| entry_hit(feed, &at, e, f)).take(60).collect())
}

async fn opds_search(app: &App, feed: &Feed, base: &reqwest::Url, href: &str, q: &str) -> Result<(reqwest::Url, Vec<Entry>)> {
    // Joining would escape the braces of a template.
    let (mut t, mut from) = (href.to_string(), base.clone());
    if !t.contains("{searchTerms") {
        from = base.join(&t)?;
        let osd = feed_get(app, feed, from.as_str()).await?;
        t = osd_template(&osd).context("its search is not described in a way this app understands")?;
    }
    let at = from.join(&template(&t, q))?;
    let entries = parse_opds(&feed_get(app, feed, at.as_str()).await?).1;
    Ok((at, entries))
}

fn osd_template(xml: &str) -> Option<String> {
    let mut rd = quick_xml::Reader::from_str(xml);
    let mut best = None;
    loop {
        match rd.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == b"Url" => {
                let get = |k: &[u8]| e.attributes().flatten().find(|a| a.key.as_ref() == k).and_then(|a| a.unescape_value().ok()).map(|v| v.into_owned());
                if get(b"type").is_some_and(|t| is_atom(&t)) {
                    best = best.or(get(b"template"));
                }
            }
            Ok(Event::Eof) | Err(_) => return best,
            _ => {}
        }
    }
}

fn entry_hit(feed: &Feed, base: &reqwest::Url, e: Entry, f: &Filter) -> Option<Hit> {
    // Only free downloads: not buy, borrow, subscribe or sample links.
    let free = |l: &&Link| matches!(l.rel.as_str(), "http://opds-spec.org/acquisition" | "http://opds-spec.org/acquisition/open-access");
    let mut copies: Vec<(String, i64, String)> = e.links.iter().filter(free).filter_map(|l| {
        let kind = l.kind.split(';').next().unwrap_or("");
        let x = match kind {
            "application/epub+zip" => "epub",
            "application/pdf" => "pdf",
            "application/x-mobipocket-ebook" => "mobi",
            "application/vnd.amazon.ebook" | "application/vnd.amazon.mobi8-ebook" => "azw3",
            "application/x-cbz" | "application/vnd.comicbook+zip" => "cbz",
            _ => return None,
        };
        let u = base.join(&l.href).ok()?;
        (f.wants(x) && matches!(u.scheme(), "http" | "https")).then(|| (x.to_string(), l.length, u.to_string()))
    }).collect();
    copies.sort_by_key(|c| ["epub", "azw3", "mobi", "pdf"].iter().position(|x| *x == c.0).unwrap_or(9));
    let l = calibre::lang3(&e.language).unwrap_or_default();
    if !f.language.is_empty() && !l.is_empty() && l != f.language {
        return None;
    }
    let info = e.links.iter().find(|l| l.rel == "alternate" && l.kind.starts_with("text/html")).and_then(|l| base.join(&l.href).ok()).map(|u| u.to_string()).unwrap_or_default();
    let source = format!("opds:{}", feed.id);
    let mut it = copies.into_iter();
    let (format, size, url) = it.next()?;
    let mut h = hit(&source, &feed.name, e.title, e.authors.join(" & "), &format, &l, info, Fetch::Opds { feed: feed.id.clone(), url });
    h.r.size = size;
    h.r.alternates = it.take(2).map(|(format, _, url)| Spare { source: source.clone(), indexer: feed.name.clone(), format, fetch: Fetch::Opds { feed: feed.id.clone(), url } }).collect();
    Some(h)
}

/// Try a catalogue before saving it. Returns how it can be searched.
pub async fn check_feed(app: &App, feed: &Feed) -> Result<&'static str> {
    if !matches!(reqwest::Url::parse(&feed.url).context("that is not a valid address")?.scheme(), "http" | "https") {
        bail!("the address must start with http:// or https://");
    }
    let xml = feed_get(app, feed, &feed.url).await?;
    if !xml.contains("<feed") && !xml.contains(":feed") {
        bail!("there is no OPDS 1 catalogue at that address");
    }
    let (links, _) = parse_opds(&xml);
    Ok(if links.iter().any(|l| l.rel == "search") { "searchable" } else { "no search; only its first pages are looked through" })
}

// ---------- Downloads from addresses other people chose ----------

/// Addresses that must not be reachable through links in search results.
fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_private() || a.is_loopback() || a.is_link_local() || a.is_unspecified() || a.is_broadcast() || a.is_multicast() || a.is_documentation()
                || o[0] == 0 || o[0] >= 240 || (o[0] == 100 && o[1] & 0xc0 == 64) || (o[0] == 198 && o[1] & 0xfe == 18) || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        }
        IpAddr::V6(a) => {
            let g = a.segments();
            if let Some(v4) = a.to_ipv4_mapped() {
                return private(v4.into());
            }
            // Global unicast only, without the ranges that embed an IPv4 address.
            g[0] & 0xe000 != 0x2000 || g[0] == 0x2002 || (g[0] == 0x2001 && g[1] < 0x200)
        }
    }
}

fn public_literal(u: &reqwest::Url) -> bool {
    let h = u.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
    matches!(u.scheme(), "http" | "https") && h.parse::<IpAddr>().map_or(!h.is_empty(), |ip| !private(ip))
}

pub fn public_url(u: &str) -> Result<reqwest::Url> {
    let u = reqwest::Url::parse(u)?;
    if !public_literal(&u) {
        bail!("the source points to a private address");
    }
    Ok(u)
}

struct PublicDns;
impl reqwest::dns::Resolve for PublicDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let v: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.filter(|a| !private(a.ip())).collect();
            if v.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(v.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// A client that cannot reach the local network, also not through a redirect
/// or a DNS name that points inside.
pub fn public_client(b: reqwest::ClientBuilder) -> reqwest::Result<reqwest::Client> {
    b.no_proxy()
        .dns_resolver(std::sync::Arc::new(PublicDns))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() > 10 {
                a.error("too many redirects")
            } else if !public_literal(a.url()) {
                a.error("redirected to a private address")
            } else {
                a.follow()
            }
        }))
        .build()
}

/// Is this download a complete, readable book rather than an error page, a
/// cut-off file or a locked one?
pub fn check_book(p: &std::path::Path, format: &str) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let up = format.to_uppercase();
    let mut f = std::fs::File::open(p)?;
    let len = f.metadata()?.len();
    let mut b = [0u8; 1024];
    let n = f.read(&mut b)?;
    match format {
        "epub" | "kepub" | "cbz" => {
            if !b[..n].starts_with(b"PK") {
                bail!("the source returned something that is not {up}");
            }
            f.seek(SeekFrom::Start(0))?;
            let mut z = zip::ZipArchive::new(f).map_err(|_| anyhow::anyhow!("the {up} file is damaged"))?;
            if format == "cbz" {
                return Ok(());
            }
            let names: Vec<String> = z.file_names().map(|n| n.to_lowercase()).collect();
            if !names.iter().any(|n| n == "meta-inf/container.xml") || !names.iter().any(|n| [".xhtml", ".html", ".htm", ".xml"].iter().any(|x| n.ends_with(x)) && !n.starts_with("meta-inf/")) {
                bail!("the EPUB file has no readable text");
            }
            let locked = names.iter().any(|n| n == "meta-inf/rights.xml" || n == "meta-inf/license.lcpl")
                || extract::zip_entry(&mut z, "META-INF/encryption.xml").is_ok_and(|x| String::from_utf8_lossy(&x).contains("xmlenc#aes"));
            if locked {
                bail!("the EPUB file is copy-protected");
            }
        }
        "pdf" => {
            if !b[..n].windows(5).any(|w| w == b"%PDF-") {
                bail!("the source returned something that is not PDF");
            }
            f.seek(SeekFrom::Start(len.saturating_sub(65536)))?;
            let mut end = vec![];
            f.read_to_end(&mut end)?;
            if !end.windows(5).any(|w| w == b"%%EOF") {
                bail!("the PDF file is cut off");
            }
        }
        _ if n == 0 => bail!("the source returned an empty file"),
        _ if b[..n].to_ascii_lowercase().windows(5).any(|w| w == b"<html") => bail!("the source returned a web page instead of a book"),
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn rel(source: &str, title: &str, author: &str, format: &str, language: &str) -> Release {
        hit(source, source, title.into(), author.into(), format, language, String::new(), Fetch::Http { url: "https://x/".into() }).r
    }

    #[test]
    fn folding() {
        assert_eq!(fold("Les Misérables, l’Œuvre"), "les miserables l oeuvre");
        assert_eq!(fold("أَلْفُ لَيْلَةٍ"), fold("الف ليلة"));
        assert_eq!(fold("المتنبّى"), fold("المتنبي"));
        assert_eq!(title_key("The Time Machine: An Invention"), title_key("Time Machine (Holt text)"));
    }

    #[test]
    fn authors() {
        assert!(same_author("Austen, Jane, 1775-1817", "Jane Austen"));
        assert!(same_author("Voltaire", "François-Marie Arouet Voltaire"));
        assert!(!same_author("Charlotte Brontë", "Emily Brontë"));
        assert!(!same_author("", "Jane Austen"));
    }

    #[test]
    fn scoring() {
        let q = words("candide voltaire");
        let exact = score(&q, "Candide", "Voltaire", "");
        assert!(exact > score(&q, "Voltaire's Candide and the critics of his century", "Smith", ""));
        assert!(score(&q, "Candide, ou l’Optimisme", "", "de Voltaire") > 0);
        assert!(score(&words("victor hugo"), "Les Misérables", "Hugo, Victor, 1802-1885", "") > score(&words("victor hugo"), "À Victor Hugo", "", ""));
        assert_eq!(score(&q, "Cooking for beginners", "Smith", ""), 0);
        assert!(score(&words("متنبي"), "ديوان المتنبي", "", "") > 0);
    }

    #[test]
    fn merging() {
        let v = merge(vec![
            rel("archive", "Pride and prejudice", "Austen, Jane, 1775-1817", "pdf", "eng"),
            rel("gutenberg", "Pride and Prejudice", "Jane Austen", "epub", "eng"),
            rel("archive", "Pride and Prejudice", "Austen, Jane", "epub", "fra"),
            rel("wikisource", "Pride and Prejudice (1817)", "", "epub", "eng"),
        ]);
        assert_eq!(v.len(), 3, "a translation and an unknown author stay separate");
        let g = v.iter().find(|r| r.source == "gutenberg").unwrap();
        assert_eq!(g.alternates.len(), 1);
        assert_eq!(g.alternates[0].format, "pdf");
    }

    #[test]
    fn wikisource_works() {
        let f = |v: &[&str]| works(v.iter().map(|t| t.to_string()).collect());
        assert_eq!(f(&["Candide", "Candide/Garnier 1877/Chapitre 2", "Candide/Garnier 1877", "Candide/Beuchot 1829"]), ["Candide/Garnier 1877", "Candide/Beuchot 1829"]);
        assert_eq!(f(&["Emma (1815)/Chapter 1", "Emma (1815)/Chapter 2"]), ["Emma (1815)"]);
    }

    #[test]
    fn opds_feed() {
        let xml = r#"<?xml version="1.0"?><feed xmlns="http://www.w3.org/2005/Atom" xmlns:dc="http://purl.org/dc/terms/"><title>Cat</title><author><name>Owner</name></author>
<link rel="search" type="application/opensearchdescription+xml" href="/osd"/>
<entry><title>A &amp; B</title><id>1</id><author><name>Jane Doe</name></author><dc:language>en</dc:language><content type="xhtml"><div><p>Title</p></div></content>
<link rel="http://opds-spec.org/acquisition/buy" type="application/epub+zip" href="/buy"/>
<link rel="http://opds-spec.org/acquisition" type="application/pdf" href="/a.pdf"/>
<link rel="http://opds-spec.org/acquisition/open-access" type="application/epub+zip" href="/a.epub" length="12"/></entry>
<entry><title>Paid</title><link rel="http://opds-spec.org/acquisition/borrow" type="application/epub+zip" href="/b"/></entry></feed>"#;
        let (l, e) = parse_opds(xml);
        assert_eq!((l.len(), e.len()), (1, 2));
        assert_eq!((e[0].title.as_str(), e[0].authors.join(",").as_str(), e[0].language.as_str()), ("A & B", "Jane Doe", "en"));
        let base = reqwest::Url::parse("https://books.example/opds/").unwrap();
        let feed = Feed { id: "1".into(), name: "Cat".into(), url: base.to_string(), ..Default::default() };
        let mut hits = e.into_iter().filter_map(|e| entry_hit(&feed, &base, e, &Filter::default())).collect::<Vec<_>>();
        assert_eq!(hits.len(), 1, "paid and borrowed books are left out");
        let h = hits.remove(0).r;
        assert_eq!((h.format.as_str(), h.size, h.language.as_str(), h.alternates.len()), ("epub", 12, "eng", 1));
        assert!(matches!(h.fetch, Fetch::Opds { url, .. } if url == "https://books.example/a.epub"));
    }

    #[test]
    fn gutenberg_opds() {
        let xml = r#"<feed><title>x</title><entry><id>https://www.gutenberg.org/ebooks/subjects/search.opds/?query=a</id><title>Subjects</title></entry>
<entry><id>https://www.gutenberg.org/ebooks/11.opds</id><title>Alice &amp; Co (French)</title><content type="text">Lewis Carroll</content></entry></feed>"#;
        let r = parse_gutenberg(xml, "eng");
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].r.title.as_str(), r[0].r.author.as_str()), ("Alice & Co", "Lewis Carroll"));
    }

    #[test]
    fn templates() {
        assert_eq!(template("/s?q={searchTerms}&p={startPage?}", "a b"), "/s?q=a%20b&p=");
        assert_eq!(osd_template(r#"<O><Url type="text/html" template="/h"/><Url type="application/atom+xml" template="/s?q={searchTerms}&amp;x=1"/></O>"#).unwrap(), "/s?q={searchTerms}&x=1");
    }

    #[test]
    fn openalex_needs_a_licence() {
        let v = serde_json::json!({"results": [
            {"id": "https://openalex.org/W1", "display_name": "Open", "language": "en", "authorships": [{"author": {"display_name": "A B"}}],
             "best_oa_location": {"is_oa": true, "license": "cc-by", "pdf_url": null},
             "locations": [{"is_oa": true, "license": null, "pdf_url": "https://x.org/no.pdf"}, {"is_oa": true, "license": "cc-by", "pdf_url": "https://x.org/yes.pdf"}]},
            {"id": "https://openalex.org/W2", "display_name": "Unclear", "best_oa_location": {"is_oa": true, "license": null, "pdf_url": "https://x.org/a.pdf"}, "locations": []}]});
        let r = parse_openalex(&v);
        assert_eq!(r.len(), 1);
        assert!(matches!(&r[0].r.fetch, Fetch::Public { url } if url.ends_with("yes.pdf")));
    }

    #[test]
    fn private_addresses() {
        for u in ["http://127.0.0.1/", "http://192.168.1.5/x", "http://100.64.0.1/", "http://169.254.169.254/", "http://[::1]/", "http://[fd00::1]/", "http://[::ffff:10.0.0.1]/", "file:///etc/passwd", "http://2130706433/"] {
            assert!(public_url(u).is_err(), "{u}");
        }
        assert!(public_url("https://93.184.216.34/a.pdf").is_ok());
        assert!(public_url("https://example.org/a.pdf").is_ok());
    }

    #[test]
    fn book_checks() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x");
        let zip = |names: &[(&str, &str)]| {
            let mut z = zip::ZipWriter::new(std::fs::File::create(d.path().join("x")).unwrap());
            for (n, c) in names {
                z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
                z.write_all(c.as_bytes()).unwrap();
            }
            z.finish().unwrap();
        };
        let (c, t) = (("META-INF/container.xml", "<c/>"), ("OPS/a.xhtml", "<p/>"));
        zip(&[c, t]);
        assert!(check_book(&p, "epub").is_ok());
        zip(&[c, t, ("META-INF/encryption.xml", "http://www.idpf.org/2008/embedding")]);
        assert!(check_book(&p, "epub").is_ok(), "scrambled fonts are not a lock");
        zip(&[c, t, ("META-INF/rights.xml", "")]);
        assert!(check_book(&p, "epub").is_err());
        zip(&[c]);
        assert!(check_book(&p, "epub").is_err());
        std::fs::write(&p, "<!doctype html><html>").unwrap();
        for f in ["epub", "pdf", "mobi"] {
            assert!(check_book(&p, f).is_err(), "{f}");
        }
        std::fs::write(&p, "%PDF-1.4 cut").unwrap();
        assert!(check_book(&p, "pdf").is_err());
        std::fs::write(&p, "%PDF-1.4 ... %%EOF\n").unwrap();
        assert!(check_book(&p, "pdf").is_ok());
    }
}
