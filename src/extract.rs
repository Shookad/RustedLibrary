//! Metadata and covers from book files.

use anyhow::{bail, Context, Result};
use quick_xml::events::Event;
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use crate::calibre::Meta;

pub const FORMATS: &[&str] = &[
    "epub", "kepub", "pdf", "mobi", "azw", "azw3", "cbz", "cbr", "cb7", "fb2", "djvu", "txt", "rtf", "docx", "odt", "html", "lit", "prc",
    "m4b", "mp3", "m4a",
];

/// Lower-case format for a supported file name, or `None`.
pub fn format_of(name: &str) -> Option<String> {
    let l = name.to_lowercase();
    if l.ends_with(".kepub.epub") {
        return Some("kepub".into());
    }
    let ext = l.rsplit_once('.')?.1.to_string();
    FORMATS.contains(&ext.as_str()).then_some(ext)
}

/// Run a helper program with a time limit, returning its stdout.
pub async fn run(cmd: &str, args: &[&std::ffi::OsStr], limit: Duration) -> Result<Vec<u8>> {
    let child = tokio::process::Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("{cmd} is not installed"))?;
    let out = tokio::time::timeout(limit, child.wait_with_output()).await.with_context(|| format!("{cmd} timed out"))??;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        bail!("{cmd} failed: {}", e.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("unknown error"));
    }
    Ok(out.stdout)
}

pub fn has_program(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

const MAX_ENTRY: u64 = 64 * 1024 * 1024;

/// Whether the end of the file is there. A copy that stalls looks finished from
/// its size and time alone. Formats without an end marker always pass.
pub fn is_complete(p: &Path, format: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(p) else { return false };
    let mut head = [0u8; 4];
    let n = f.read(&mut head).unwrap_or(0);
    match format {
        // Comics are sometimes RAR files named .cbz.
        "cbz" if &head[..n] == b"Rar!" => true,
        "epub" | "kepub" | "cbz" | "docx" | "odt" => zip::ZipArchive::new(f).is_ok(),
        "pdf" => {
            let len = f.seek(SeekFrom::End(0)).unwrap_or(0);
            let mut tail = Vec::new();
            let ok = f.seek(SeekFrom::Start(len.saturating_sub(4096))).is_ok() && f.read_to_end(&mut tail).is_ok();
            ok && tail.windows(5).any(|w| w == b"%%EOF")
        }
        _ => true,
    }
}

pub fn zip_entry(z: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Result<Vec<u8>> {
    let f = z.by_name(name)?;
    let mut v = Vec::new();
    // Bounded, so a crafted archive cannot expand without limit.
    f.take(MAX_ENTRY + 1).read_to_end(&mut v)?;
    if v.len() as u64 > MAX_ENTRY {
        bail!("{name} is too large");
    }
    Ok(v)
}

fn resolve(base: &str, href: &str) -> String {
    let href = urlencoding::decode(href).map(|c| c.into_owned()).unwrap_or_else(|_| href.to_string());
    let mut parts: Vec<&str> = base.split('/').collect();
    parts.pop();
    for p in href.split('/') {
        match p {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            p => parts.push(p),
        }
    }
    parts.join("/")
}

fn attr(e: &quick_xml::events::BytesStart, name: &str) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.local_name().as_ref() == name.as_bytes()).map(|a| {
        a.unescape_value().map(|v| v.into_owned()).unwrap_or_else(|_| String::from_utf8_lossy(&a.value).into_owned())
    })
}

/// Parse an OPF package: metadata and the cover's href.
pub fn parse_opf(data: &[u8]) -> (Meta, Option<String>) {
    let mut m = Meta::default();
    let (mut cover_id, mut cover) = (None, None);
    let mut items: Vec<(String, String, String)> = vec![];
    let mut r = quick_xml::Reader::from_reader(data);
    r.config_mut().check_end_names = false;
    let (mut buf, mut cur, mut text) = (Vec::new(), None::<(String, Option<String>)>, String::new());
    loop {
        let ev = r.read_event_into(&mut buf);
        match &ev {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                match e.local_name().as_ref() {
                    b"meta" => {
                        let (n, v) = (attr(e, "name").unwrap_or_default(), attr(e, "content").unwrap_or_default());
                        match n.as_str() {
                            "cover" => cover_id = Some(v),
                            "calibre:series" => m.series = v,
                            "calibre:series_index" => m.series_index = v.parse().unwrap_or(1.0),
                            "calibre:rating" => m.rating = v.parse::<f64>().unwrap_or(0.0) / 2.0,
                            _ => {}
                        }
                    }
                    b"item" => {
                        let (id, href) = (attr(e, "id").unwrap_or_default(), attr(e, "href").unwrap_or_default());
                        if attr(e, "properties").is_some_and(|p| p.split_whitespace().any(|x| x == "cover-image")) {
                            cover = Some(href.clone());
                        }
                        items.push((id, href, attr(e, "media-type").unwrap_or_default()));
                    }
                    _ => {}
                }
                if let Ok(Event::Start(e)) = &ev {
                    cur = Some((String::from_utf8_lossy(e.local_name().as_ref()).into_owned(), attr(e, "scheme")));
                    text.clear();
                }
            }
            Ok(Event::Text(t)) => text.push_str(&t.unescape().map(|c| c.into_owned()).unwrap_or_default()),
            Ok(Event::CData(t)) => text.push_str(&String::from_utf8_lossy(t)),
            Ok(Event::End(_)) => {
                let t = text.trim().to_string();
                if let (Some((tag, scheme)), false) = (cur.take(), t.is_empty()) {
                    match tag.as_str() {
                        "title" if m.title.is_empty() => m.title = t,
                        "creator" => m.authors.push(t),
                        "subject" => m.tags.push(t),
                        "publisher" => m.publisher = t,
                        "language" => m.languages.push(t),
                        "description" => m.description = strip_scripts(&t),
                        "date" if m.pubdate.is_empty() => m.pubdate = date(&t),
                        "identifier" => {
                            let isbn: String = t.trim_start_matches("urn:isbn:").chars().filter(|c| c.is_ascii_alphanumeric()).collect();
                            let is_isbn = scheme.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("isbn")) || t.to_lowercase().starts_with("urn:isbn:");
                            if is_isbn && matches!(isbn.len(), 10 | 13) {
                                m.identifiers.insert("isbn".into(), isbn);
                            }
                        }
                        _ => {}
                    }
                }
                text.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    let cover = cover.or_else(|| {
        let id = cover_id?;
        items.iter().find(|i| i.0 == id && i.2.starts_with("image/")).map(|i| i.1.clone())
    });
    let cover = cover.or_else(|| {
        items.iter().find(|i| i.2.starts_with("image/") && format!("{}{}", i.0, i.1).to_lowercase().contains("cover")).map(|i| i.1.clone())
    });
    (m, cover)
}

/// `YYYY-MM-DD` from the date styles found in book metadata.
pub fn date(s: &str) -> String {
    let d: String = s.trim().chars().take(10).collect();
    match d.len() {
        10 if chrono::NaiveDate::parse_from_str(&d, "%Y-%m-%d").is_ok() => d,
        _ => match s.trim().get(..4).filter(|y| y.chars().all(|c| c.is_ascii_digit()) && *y > "1000") {
            Some(y) => format!("{y}-01-01"),
            None => String::new(),
        },
    }
}

/// Descriptions are HTML from untrusted files; the UI also renders them as
/// text only, so this just drops the noise.
pub fn strip_scripts(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = false;
    for c in s.replace("</p>", "\n").replace("<br>", "\n").replace("<br/>", "\n").chars() {
        match c {
            '<' => depth = true,
            '>' if depth => depth = false,
            c if !depth => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ").replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").trim().to_string()
}

/// Title and author from a file name: `Title - Author.ext`.
pub fn from_name(name: &str) -> Meta {
    let mut stem = name.rsplit_once('.').map(|x| x.0).unwrap_or(name);
    stem = stem.strip_suffix(".kepub").unwrap_or(stem);
    let clean = stem
        .chars()
        .filter(|c| !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{2066}'..='\u{2069}' | '\u{202a}'..='\u{202e}'))
        .collect::<String>()
        .replace('_', " ");
    let (t, a) = match clean.split_once(" - ") {
        Some((t, a)) if !t.trim().is_empty() && !a.trim().is_empty() => (t.trim(), a.split(" - ").next().unwrap_or(a).trim()),
        _ => (clean.trim(), "Unknown"),
    };
    Meta { title: t.into(), authors: vec![a.into()], ..Default::default() }
}

fn usable(s: &str) -> bool {
    let l = s.trim().to_lowercase();
    l.chars().count() > 1
        && !s.contains('\u{fffd}')
        && !["untitled", "unknown", "microsoft word", "powerpoint", "layout 1", "doc1", "document"].iter().any(|b| l.starts_with(b))
        && !l.ends_with(".doc") && !l.ends_with(".docx") && !l.ends_with(".indd") && !l.ends_with(".pdf")
}

/// Best metadata for a file, and its cover as JPEG if it has one.
pub async fn read(path: &Path, name: &str, format: &str) -> (Meta, Option<Vec<u8>>) {
    let named = from_name(name);
    let (mut m, cover) = match format {
        "epub" | "kepub" => {
            let p = path.to_path_buf();
            tokio::task::spawn_blocking(move || epub(&p)).await.ok().and_then(|r| r.ok()).unwrap_or_default()
        }
        "pdf" => pdf(path).await,
        "cbz" => {
            let p = path.to_path_buf();
            let c = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                let first = comic_zip_pages(&p)?.into_iter().next().context("no pages")?;
                zip_entry(&mut zip::ZipArchive::new(std::fs::File::open(&p)?)?, &first)
            });
            (Meta::default(), c.await.ok().and_then(|r| r.ok()))
        }
        "cbr" | "cb7" => {
            let c = match comic_pages(path, format).await {
                Ok(p) if !p.is_empty() => comic_page(path, format, &p[0]).await.ok(),
                _ => None,
            };
            (Meta::default(), c)
        }
        _ => calibre_meta(path).await.unwrap_or_default(),
    };
    m.authors.retain(|a| usable(a));
    if !usable(&m.title) {
        m.title = named.title;
        if m.authors.is_empty() {
            m.authors = named.authors;
        }
    } else if m.authors.is_empty() {
        m.authors = named.authors;
    }
    let cover = match cover {
        Some(b) => tokio::task::spawn_blocking(move || jpeg(&b, 1400).ok()).await.ok().flatten(),
        None => None,
    };
    (m, cover)
}

fn epub(p: &Path) -> Result<(Meta, Option<Vec<u8>>)> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(p)?)?;
    let container = String::from_utf8_lossy(&zip_entry(&mut z, "META-INF/container.xml")?).into_owned();
    let opf = container.split("full-path=").nth(1).and_then(|s| s.get(1..)?.split(['"', '\'']).next()).context("no OPF")?.to_string();
    let (m, cover) = parse_opf(&zip_entry(&mut z, &opf)?);
    let cover = cover.and_then(|h| zip_entry(&mut z, &resolve(&opf, &h)).ok());
    Ok((m, cover))
}

async fn pdf(p: &Path) -> (Meta, Option<Vec<u8>>) {
    let mut m = Meta::default();
    if let Ok(o) = run("pdfinfo", &["-enc".as_ref(), "UTF-8".as_ref(), "-isodates".as_ref(), p.as_os_str()], Duration::from_secs(30)).await {
        for l in String::from_utf8_lossy(&o).lines() {
            match l.split_once(':').map(|(k, v)| (k, v.trim())) {
                Some(("Title", v)) => m.title = v.into(),
                Some(("Author", v)) if !v.is_empty() => m.authors = v.split([';', '&']).map(|s| s.trim().to_string()).collect(),
                Some(("CreationDate", v)) => m.pubdate = date(v),
                _ => {}
            }
        }
    }
    let args = ["-f", "1", "-l", "1", "-singlefile", "-jpeg", "-scale-to", "1200"].map(std::ffi::OsStr::new);
    let mut args = args.to_vec();
    args.push(p.as_os_str());
    (m, run("pdftoppm", &args, Duration::from_secs(60)).await.ok().filter(|b| !b.is_empty()))
}

/// MOBI, AZW3, DOCX and the rest go through Calibre's `ebook-meta` when present.
async fn calibre_meta(p: &Path) -> Result<(Meta, Option<Vec<u8>>)> {
    let tmp = std::env::temp_dir().join(format!("rl-{}", uuid::Uuid::new_v4()));
    let (opf, cov) = (tmp.with_extension("opf"), tmp.with_extension("jpg"));
    let (a, b) = (format!("--to-opf={}", opf.display()), format!("--get-cover={}", cov.display()));
    let r = run("ebook-meta", &[p.as_os_str(), a.as_ref(), b.as_ref()], Duration::from_secs(90)).await;
    let data = std::fs::read(&opf);
    let cover = std::fs::read(&cov).ok();
    let _ = std::fs::remove_file(&opf);
    let _ = std::fs::remove_file(&cov);
    r?;
    Ok((parse_opf(&data?).0, cover))
}

/// Re-encode an image as JPEG no larger than `max` pixels a side.
pub fn jpeg(b: &[u8], max: u32) -> Result<Vec<u8>> {
    let mut rd = image::ImageReader::new(std::io::Cursor::new(b)).with_guessed_format()?;
    let mut lim = image::Limits::default();
    lim.max_image_width = Some(12000);
    lim.max_image_height = Some(12000);
    lim.max_alloc = Some(256 * 1024 * 1024);
    rd.limits(lim);
    let mut img = rd.decode()?;
    if img.width() > max || img.height() > max {
        img = img.thumbnail(max, max);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    img.to_rgb8().write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85))?;
    Ok(out.into_inner())
}

fn is_image(n: &str) -> bool {
    let l = n.to_lowercase();
    !l.contains("__macosx") && [".jpg", ".jpeg", ".png", ".webp", ".gif"].iter().any(|e| l.ends_with(e))
}

fn comic_zip_pages(p: &Path) -> Result<Vec<String>> {
    let z = zip::ZipArchive::new(std::fs::File::open(p)?)?;
    let mut v: Vec<String> = z.file_names().filter(|n| is_image(n)).map(str::to_string).collect();
    v.sort_by_key(|n| natural(n));
    Ok(v)
}

/// Sort key that orders `page10` after `page9`.
fn natural(s: &str) -> Vec<(String, u64)> {
    let mut out = vec![];
    let (mut num, mut txt) = (String::new(), String::new());
    for c in s.to_lowercase().chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else {
            if !num.is_empty() {
                out.push((std::mem::take(&mut txt), num.parse().unwrap_or(u64::MAX)));
                num.clear();
            }
            txt.push(c);
        }
    }
    out.push((txt, num.parse().unwrap_or(0)));
    out
}

pub async fn comic_pages(p: &Path, format: &str) -> Result<Vec<String>> {
    if format == "cbz" {
        let p = p.to_path_buf();
        return tokio::task::spawn_blocking(move || comic_zip_pages(&p)).await?;
    }
    let o = run("bsdtar", &["-tf".as_ref(), p.as_os_str()], Duration::from_secs(60)).await?;
    let mut v: Vec<String> = String::from_utf8_lossy(&o).lines().filter(|n| is_image(n)).map(str::to_string).collect();
    v.sort_by_key(|n| natural(n));
    Ok(v)
}

pub async fn comic_page(p: &Path, format: &str, name: &str) -> Result<Vec<u8>> {
    if format == "cbz" {
        let (p, name) = (p.to_path_buf(), name.to_string());
        return tokio::task::spawn_blocking(move || zip_entry(&mut zip::ZipArchive::new(std::fs::File::open(p)?)?, &name)).await?;
    }
    // bsdtar treats names as patterns, so escape its wildcards.
    let pat: String = name.chars().flat_map(|c| if "*?[]\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
    run("bsdtar", &["-xOf".as_ref(), p.as_os_str(), "--".as_ref(), pat.as_ref()], Duration::from_secs(60)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opf_metadata() {
        let (m, c) = parse_opf(br#"<package><metadata xmlns:dc="d" xmlns:opf="o">
          <dc:title>Dune &amp; More</dc:title><dc:creator>Frank Herbert</dc:creator><dc:creator>B</dc:creator>
          <dc:language>en</dc:language><dc:date>1965-08-01T00:00:00</dc:date><dc:identifier opf:scheme="ISBN">978-0441013593</dc:identifier>
          <meta name="cover" content="img1"/><meta name="calibre:series" content="Dune"/><meta name="calibre:series_index" content="2"/></metadata>
          <manifest><item id="img1" href="i/c.jpg" media-type="image/jpeg"/></manifest></package>"#);
        assert_eq!(m.title, "Dune & More");
        assert_eq!(m.authors, ["Frank Herbert", "B"]);
        assert_eq!((m.series.as_str(), m.series_index, m.pubdate.as_str()), ("Dune", 2.0, "1965-08-01"));
        assert_eq!(m.identifiers["isbn"], "9780441013593");
        assert_eq!(c.as_deref(), Some("i/c.jpg"));
        assert_eq!(resolve("OPS/content.opf", "../img/a%20b.jpg"), "img/a b.jpg");
    }

    #[test]
    fn names_and_formats() {
        let m = from_name("مفاتيح الجنان - الشيخ عباس القمي - نسخة ملونة.epub");
        assert_eq!((m.title.as_str(), m.authors[0].as_str()), ("مفاتيح الجنان", "الشيخ عباس القمي"));
        assert_eq!(from_name("FinalSanitized_2.pdf").title, "FinalSanitized 2");
        assert_eq!(format_of("a.kepub.epub").as_deref(), Some("kepub"));
        assert_eq!(format_of("metadata.db"), None);
        let mut v = vec!["p10.jpg", "p9.jpg", "p1.jpg"];
        v.sort_by_key(|n| natural(n));
        assert_eq!(v, ["p1.jpg", "p9.jpg", "p10.jpg"]);
    }
}
