use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Runtime configuration for book search & download backends.
/// All secrets are read from environment variables and never hardcoded.
#[derive(Debug, Clone)]
pub struct DownloadConfig {
    pub prowlarr_url: Option<String>,
    pub prowlarr_api_key: Option<String>,
    pub qbit_url: Option<String>,
    pub qbit_category: String,
    pub qbit_save_path: String,
    pub flaresolverr_url: Option<String>,
}

impl DownloadConfig {
    pub fn from_env() -> Self {
        Self {
            prowlarr_url: std::env::var("PROWLARR_URL")
                .ok()
                .map(|s| s.trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
            prowlarr_api_key: std::env::var("PROWLARR_API_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            qbit_url: std::env::var("QBIT_URL")
                .ok()
                .map(|s| s.trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
            qbit_category: std::env::var("QBIT_CATEGORY")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "books".to_string()),
            qbit_save_path: std::env::var("QBIT_SAVE_PATH")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "/cwa-book-ingest".to_string()),
            flaresolverr_url: std::env::var("FLARESOLVERR_URL")
                .ok()
                .map(|s| s.trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn prowlarr_enabled(&self) -> bool {
        self.prowlarr_url.is_some() && self.prowlarr_api_key.is_some()
    }

    pub fn qbit_enabled(&self) -> bool {
        self.qbit_url.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BookSearchHit {
    pub title: String,
    pub indexer: String,
    pub size: u64,
    pub seeders: u64,
    pub leechers: u64,
    pub format: Option<String>,
    pub download_url: Option<String>,
    pub magnet_url: Option<String>,
    pub guid: String,
    pub protocol: String,
    pub publish_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QbitTorrentStatus {
    pub hash: String,
    pub name: String,
    pub state: String,
    pub progress: f64,
    pub size: u64,
    pub dlspeed: u64,
    pub eta: i64,
    pub save_path: String,
}

/// Detect common ebook format from a release title.
pub fn detect_format(title: &str) -> Option<String> {
    let lower = title.to_ascii_lowercase();
    for ext in ["epub", "kepub", "pdf", "azw3", "mobi", "cbz", "cbr"] {
        // Match as standalone token or file extension
        let padded = format!(" {lower} ");
        let dot = format!(".{ext}");
        let tok = format!(" {ext} ");
        let bracket = format!("[{ext}]");
        let paren = format!("({ext})");
        if padded.contains(&tok)
            || lower.contains(&dot)
            || lower.contains(&bracket)
            || lower.contains(&paren)
        {
            return Some(ext.to_string());
        }
    }
    None
}

/// Strip path separators and control characters from a download filename.
pub fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "book.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Return a non-colliding destination path inside `dir` (never silently overwrites).
pub fn unique_dest_path(dir: &Path, filename: &str) -> PathBuf {
    let safe = sanitize_filename(filename);
    let candidate = dir.join(&safe);
    if !candidate.exists() {
        return candidate;
    }

    let p = Path::new(&safe);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("book");
    let ext = p.extension().and_then(|s| s.to_str());

    for i in 1..10_000u32 {
        let next_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem}-{i}.{e}"),
            _ => format!("{stem}-{i}"),
        };
        let next = dir.join(next_name);
        if !next.exists() {
            return next;
        }
    }

    dir.join(format!("{stem}-copy"))
}

/// Sort search hits best-first (seeders descending, then preferred format, then smaller size).
pub fn rank_search_hits(hits: &mut [BookSearchHit]) {
    hits.sort_by(|a, b| {
        b.seeders
            .cmp(&a.seeders)
            .then_with(|| format_rank(&a.format).cmp(&format_rank(&b.format)))
            .then_with(|| a.size.cmp(&b.size))
    });
}

fn format_rank(fmt: &Option<String>) -> u8 {
    match fmt.as_deref() {
        Some("epub") | Some("kepub") => 0,
        Some("pdf") => 1,
        Some("azw3") | Some("mobi") => 2,
        Some("cbz") | Some("cbr") => 3,
        _ => 4,
    }
}

/// Search Prowlarr across Books (7000), EBook (7020), and Comics (7030) categories.
#[allow(dead_code)]
pub async fn search_prowlarr(
    http: &reqwest::Client,
    cfg: &DownloadConfig,
    query: &str,
) -> Result<Vec<BookSearchHit>, String> {
    let base = cfg
        .prowlarr_url
        .as_deref()
        .ok_or_else(|| "PROWLARR_URL is not configured".to_string())?;
    let api_key = cfg
        .prowlarr_api_key
        .as_deref()
        .ok_or_else(|| "PROWLARR_API_KEY is not configured".to_string())?;

    let q = urlencoding::encode(query.trim());
    let url = format!(
        "{base}/api/v1/search?query={q}&categories=7000&categories=7020&categories=7030&type=search"
    );

    let resp = http
        .get(&url)
        .header("X-Api-Key", api_key)
        .send()
        .await
        .map_err(|e| format!("Prowlarr request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Prowlarr returned HTTP {}", resp.status()));
    }

    let items: Vec<Value> = resp
        .json()
        .await
        .map_err(|e| format!("Invalid Prowlarr JSON: {e}"))?;

    let mut hits: Vec<BookSearchHit> = items
        .into_iter()
        .map(|v| {
            let title = v
                .get("title")
                .and_then(|x| x.as_str())
                .unwrap_or("Untitled")
                .to_string();
            let format = detect_format(&title);
            BookSearchHit {
                title,
                indexer: v
                    .get("indexer")
                    .and_then(|x| x.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                size: v.get("size").and_then(|x| x.as_u64()).unwrap_or(0),
                seeders: v.get("seeders").and_then(|x| x.as_u64()).unwrap_or(0),
                leechers: v.get("leechers").and_then(|x| x.as_u64()).unwrap_or(0),
                format,
                download_url: v
                    .get("downloadUrl")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                magnet_url: v
                    .get("magnetUrl")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                guid: v
                    .get("guid")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                protocol: v
                    .get("protocol")
                    .and_then(|x| x.as_str())
                    .unwrap_or("torrent")
                    .to_string(),
                publish_date: v
                    .get("publishDate")
                    .and_then(|x| x.as_str())
                    .map(str::to_string),
            }
        })
        .collect();

    rank_search_hits(&mut hits);
    Ok(hits)
}

/// Add a magnet link or torrent URL to qBittorrent (using LAN/Docker trusted auth).
#[allow(dead_code)]
pub async fn send_to_qbittorrent(
    http: &reqwest::Client,
    cfg: &DownloadConfig,
    url_or_magnet: &str,
) -> Result<(), String> {
    let base = cfg
        .qbit_url
        .as_deref()
        .ok_or_else(|| "QBIT_URL is not configured".to_string())?;

    let add_url = format!("{base}/api/v2/torrents/add");
    let body = format!(
        "urls={}&category={}&savepath={}",
        urlencoding::encode(url_or_magnet),
        urlencoding::encode(&cfg.qbit_category),
        urlencoding::encode(&cfg.qbit_save_path)
    );

    let resp = http
        .post(&add_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| format!("qBittorrent request failed: {e}"))?;

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() || text.trim().eq_ignore_ascii_case("Fails.") {
        return Err(format!("qBittorrent rejected torrent ({status}): {text}"));
    }

    Ok(())
}

/// Query active/recent torrents in qBittorrent under the configured books category.
#[allow(dead_code)]
pub async fn list_qbit_book_torrents(
    http: &reqwest::Client,
    cfg: &DownloadConfig,
) -> Result<Vec<QbitTorrentStatus>, String> {
    let base = cfg
        .qbit_url
        .as_deref()
        .ok_or_else(|| "QBIT_URL is not configured".to_string())?;

    let url = format!(
        "{base}/api/v2/torrents/info?category={}",
        urlencoding::encode(&cfg.qbit_category)
    );

    let resp = http
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("qBittorrent status failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("qBittorrent returned HTTP {}", resp.status()));
    }

    let items: Vec<Value> = resp
        .json()
        .await
        .map_err(|e| format!("Invalid qBittorrent JSON: {e}"))?;

    Ok(items
        .into_iter()
        .map(|v| QbitTorrentStatus {
            hash: v.get("hash").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            name: v.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            state: v.get("state").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            progress: v.get("progress").and_then(|x| x.as_f64()).unwrap_or(0.0),
            size: v.get("size").and_then(|x| x.as_u64()).unwrap_or(0),
            dlspeed: v.get("dlspeed").and_then(|x| x.as_u64()).unwrap_or(0),
            eta: v.get("eta").and_then(|x| x.as_i64()).unwrap_or(0),
            save_path: v
                .get("save_path")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

/// Download a direct ebook URL atomically into `ingest_dir` using a `.part` temp file
/// so the ingest watcher never moves a half-written file. Never overwrites existing files.
#[allow(dead_code)]
pub async fn atomic_download_to_ingest(
    http: &reqwest::Client,
    url: &str,
    filename: &str,
    ingest_dir: &Path,
) -> Result<PathBuf, String> {
    tokio::fs::create_dir_all(ingest_dir)
        .await
        .map_err(|e| format!("Failed to create ingest dir: {e}"))?;

    let final_path = unique_dest_path(ingest_dir, filename);
    let part_name = format!(
        ".{}.part",
        final_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("download")
    );
    let part_path = ingest_dir.join(part_name);

    let resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Download request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Download returned HTTP {}", resp.status()));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading download body: {e}"))?;

    tokio::fs::write(&part_path, &bytes)
        .await
        .map_err(|e| format!("Failed writing temp file: {e}"))?;

    tokio::fs::rename(&part_path, &final_path)
        .await
        .map_err(|e| format!("Failed finalizing download: {e}"))?;

    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_format() {
        assert_eq!(detect_format("Dune - Frank Herbert.epub"), Some("epub".into()));
        assert_eq!(detect_format("The Hobbit [PDF]"), Some("pdf".into()));
        assert_eq!(detect_format("Saga Vol 1 (cbz)"), Some("cbz".into()));
        assert_eq!(detect_format("Unknown Release"), None);
    }

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("../evil/book:1.epub"), "_evil_book_1.epub");
        assert_eq!(sanitize_filename("   ...  "), "book.bin");
        assert_eq!(sanitize_filename("مفاتيح الجنان.epub"), "مفاتيح الجنان.epub");
    }

    #[test]
    fn test_unique_dest_path_avoids_overwrite() {
        let dir = std::env::temp_dir().join("rl_dl_test_unique");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = unique_dest_path(&dir, "book.epub");
        std::fs::write(&first, b"x").unwrap();
        let second = unique_dest_path(&dir, "book.epub");
        assert_ne!(first, second);
        assert!(second.file_name().unwrap().to_str().unwrap().starts_with("book-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_rank_search_hits() {
        let mut hits = vec![
            BookSearchHit {
                title: "A.pdf".into(),
                indexer: "idx".into(),
                size: 500,
                seeders: 5,
                leechers: 0,
                format: Some("pdf".into()),
                download_url: None,
                magnet_url: None,
                guid: "1".into(),
                protocol: "torrent".into(),
                publish_date: None,
            },
            BookSearchHit {
                title: "B.epub".into(),
                indexer: "idx".into(),
                size: 200,
                seeders: 5,
                leechers: 0,
                format: Some("epub".into()),
                download_url: None,
                magnet_url: None,
                guid: "2".into(),
                protocol: "torrent".into(),
                publish_date: None,
            },
            BookSearchHit {
                title: "C.mobi".into(),
                indexer: "idx".into(),
                size: 900,
                seeders: 20,
                leechers: 0,
                format: Some("mobi".into()),
                download_url: None,
                magnet_url: None,
                guid: "3".into(),
                protocol: "torrent".into(),
                publish_date: None,
            },
        ];
        rank_search_hits(&mut hits);
        assert_eq!(hits[0].guid, "3"); // highest seeders
        assert_eq!(hits[1].guid, "2"); // epub beats pdf on tie
        assert_eq!(hits[2].guid, "1");
    }
}
