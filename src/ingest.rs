//! Getting files into the library: the watched folder, uploads, finished
//! downloads and conversions.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use walkdir::WalkDir;

use crate::{calibre, extract, App};

pub enum Outcome {
    Added(i64),
    /// Joined an existing book as a new format.
    Merged(i64),
    /// The library already holds this exact file.
    Duplicate(i64),
}

impl Outcome {
    pub fn id(&self) -> i64 {
        match self {
            Outcome::Added(i) | Outcome::Merged(i) | Outcome::Duplicate(i) => *i,
        }
    }
}

pub fn free_bytes(p: &Path) -> u64 {
    rustix::fs::statvfs(p).map(|s| s.f_bavail * s.f_frsize).unwrap_or(u64::MAX)
}

pub fn check_space(app: &App, incoming: u64) -> Result<()> {
    let free = free_bytes(&app.cfg.library_dir);
    if free < app.cfg.min_free_bytes.saturating_add(incoming) {
        bail!("not enough disk space in the library: {} MB free, {} MB kept in reserve", free >> 20, app.cfg.min_free_bytes >> 20);
    }
    Ok(())
}

fn file_hash(p: &Path) -> Result<Vec<u8>> {
    let mut h = Sha256::new();
    std::io::copy(&mut std::fs::File::open(p)?, &mut h)?;
    Ok(h.finalize().to_vec())
}

/// Known details that override what the file says (e.g. from a download).
#[derive(Default, Clone)]
pub struct Hint {
    pub title: String,
    pub author: String,
    /// Trust the file name over embedded metadata.
    pub prefer_name: bool,
}

/// Import one file. `src` is consumed on success, including for duplicates.
pub async fn import(app: &App, src: &Path, name: &str, hint: Hint) -> Result<Outcome> {
    let format = extract::format_of(name).context("unsupported file type")?;
    let size = tokio::fs::metadata(src).await?.len();
    if size == 0 {
        bail!("the file is empty");
    }
    // PDFs without an end marker often still open, so only the watcher waits for it.
    if format != "pdf" && !extract::is_complete(src, &format) {
        bail!("the file is damaged or incomplete");
    }
    check_space(app, size)?;
    let (mut m, cover) = extract::read(src, name, &format).await;
    if hint.prefer_name {
        let n = extract::from_name(name);
        m.title = n.title;
        if n.authors[0] != "Unknown" {
            m.authors = n.authors;
        }
    }
    if !hint.title.is_empty() {
        m.title = hint.title;
    }
    if !hint.author.is_empty() {
        m.authors = vec![hint.author];
    }
    // One import at a time, so two copies of a file cannot both be "new".
    let _one = app.import_lock.lock().await;
    let (lib, src2, fmt) = (app.cfg.library_dir.clone(), src.to_path_buf(), format.clone());
    let title = m.title.clone();
    let out = app
        .lib(move |c| {
            let hash = file_hash(&src2)?;
            let same_size: Vec<i64> = c
                .prepare("SELECT book FROM data WHERE uncompressed_size = ? AND format = ?")?
                .query_map(rusqlite::params![size as i64, fmt.to_uppercase()], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for id in same_size {
                if let Some(b) = calibre::get(c, &lib, id)? {
                    let f = b.formats.iter().find(|f| f.format == fmt);
                    if f.is_some_and(|f| f.file != src2 && file_hash(&f.file).is_ok_and(|h| h == hash)) {
                        std::fs::remove_file(&src2)?;
                        return Ok(Outcome::Duplicate(id));
                    }
                }
            }
            let author = m.authors.first().cloned().unwrap_or_default();
            if !author.is_empty() && author != "Unknown" {
                if let Some(id) = calibre::find_same(c, &m.title, &author)? {
                    let has = calibre::get(c, &lib, id)?.is_some_and(|b| b.formats.iter().any(|f| f.format == fmt));
                    if !has {
                        calibre::add_format(c, &lib, id, &src2, &fmt)?;
                        return Ok(Outcome::Merged(id));
                    }
                }
            }
            Ok(Outcome::Added(calibre::add(c, &lib, &m, &src2, &fmt, cover.as_deref())?))
        })
        .await?;
    app.event("info", match &out {
        Outcome::Added(_) => format!("Added “{title}” ({format})"),
        Outcome::Merged(_) => format!("Added {format} to “{title}”"),
        Outcome::Duplicate(_) => format!("Skipped “{title}”: already in the library"),
    });
    if !matches!(out, Outcome::Duplicate(_)) {
        maybe_auto_convert(app, out.id(), &format);
    }
    Ok(out)
}

/// PDFs and comics convert badly, so only reflowable formats are automatic.
fn maybe_auto_convert(app: &App, id: i64, format: &str) {
    if !matches!(format, "mobi" | "azw" | "azw3" | "prc" | "fb2" | "docx" | "odt" | "rtf" | "txt" | "html" | "lit") || !app.has_converter {
        return;
    }
    let app = app.clone();
    let from = format.to_string();
    tokio::spawn(async move {
        if app.setting("auto_convert").await.as_deref() == Some("0") {
            return;
        }
        if let Err(e) = convert(&app, id, &from, "epub").await {
            app.event("error", format!("Automatic conversion of book {id} failed: {e:#}"));
        }
    });
}

pub const CONVERT_TO: &[&str] = &["epub", "azw3", "mobi", "pdf", "txt", "docx", "fb2"];

/// Convert with Calibre's `ebook-convert` and add the result to the book.
pub async fn convert(app: &App, id: i64, from: &str, to: &str) -> Result<()> {
    if !CONVERT_TO.contains(&to) {
        bail!("cannot convert to {to}");
    }
    if !app.has_converter {
        bail!("the Calibre converter is not installed; use the \"full\" image");
    }
    let lib = app.cfg.library_dir.clone();
    let b = app.lib(move |c| calibre::get(c, &lib, id)).await?.context("no such book")?;
    if b.formats.iter().any(|f| f.format == to) {
        bail!("this book already has a {} file", to.to_uppercase());
    }
    let src = b.formats.iter().find(|f| f.format == from).context("no such format")?.file.clone();
    check_space(app, 0)?;
    let _slot = app.convert_slot.acquire().await?;
    let out = std::env::temp_dir().join(format!("rl-{}.{to}", uuid::Uuid::new_v4()));
    let r = extract::run("ebook-convert", &[src.as_os_str(), out.as_os_str()], Duration::from_secs(900)).await;
    let r = match r {
        Ok(_) => {
            let (lib, o, t) = (app.cfg.library_dir.clone(), out.clone(), to.to_string());
            app.lib(move |c| calibre::add_format(c, &lib, id, &o, &t)).await
        }
        Err(e) => Err(e),
    };
    let _ = tokio::fs::remove_file(&out).await;
    r?;
    app.event("info", format!("Converted “{}” to {}", b.meta.title, to.to_uppercase()));
    Ok(())
}

/// Watch the ingest folder. A file is imported once its size and time have
/// stayed the same for two passes and its end is there, so half-copied files are
/// left alone. One that never completes is set aside after an hour.
pub async fn watch(app: App) {
    let mut seen: HashMap<PathBuf, (u64, SystemTime)> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_secs(10));
    loop {
        tick.tick().await;
        let dir = app.cfg.ingest_dir.clone();
        let files = tokio::task::spawn_blocking(move || {
            WalkDir::new(&dir)
                .into_iter()
                .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
                .flatten()
                .filter(|e| e.file_type().is_file() && extract::format_of(&e.file_name().to_string_lossy()).is_some())
                .filter_map(|e| {
                    let m = e.metadata().ok()?;
                    Some((e.into_path(), (m.len(), m.modified().ok()?)))
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let ready: Vec<PathBuf> = files.iter().filter(|(p, s)| s.0 > 0 && seen.get(p) == Some(s)).map(|f| f.0.clone()).collect();
        seen = files.into_iter().collect();
        for p in ready {
            seen.remove(&p);
            let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let recent = p.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|a| a < Duration::from_secs(3600));
            if recent && !extract::is_complete(&p, &extract::format_of(&name).unwrap_or_default()) {
                continue;
            }
            if let Err(e) = import(&app, &p, &name, Hint::default()).await {
                app.event("error", format!("Could not import {name}: {e:#}"));
                // Set aside so it is not retried forever; nothing is deleted.
                let failed = app.cfg.ingest_dir.join(".failed");
                let _ = std::fs::create_dir_all(&failed);
                let _ = calibre::move_file(&p, &failed.join(&name));
            } else if let Some(parent) = p.parent().filter(|d| *d != app.cfg.ingest_dir) {
                let _ = std::fs::remove_dir(parent);
            }
        }
    }
}

/// Book files inside the library folder that Calibre's database does not know.
pub async fn loose_files(app: &App) -> Result<Vec<PathBuf>> {
    let lib = app.cfg.library_dir.clone();
    app.lib(move |c| {
        let known: std::collections::HashSet<PathBuf> = c
            .prepare("SELECT path FROM books")?
            .query_map([], |r| r.get::<_, String>(0))?
            .map(|p| p.map(|p| lib.join(p)))
            .collect::<rusqlite::Result<_>>()?;
        Ok(WalkDir::new(&lib)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || (!e.file_name().to_string_lossy().starts_with('.') && !known.contains(e.path())))
            .flatten()
            .filter(|e| e.file_type().is_file() && extract::format_of(&e.file_name().to_string_lossy()).is_some())
            .map(|e| e.into_path())
            .collect())
    })
    .await
}

/// Empty trash older than two weeks, like Calibre.
pub fn purge_trash(library: &Path) {
    for kind in ["b", "f"] {
        let Ok(rd) = std::fs::read_dir(library.join(".caltrash").join(kind)) else { continue };
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(14 * 86400));
            if old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}
