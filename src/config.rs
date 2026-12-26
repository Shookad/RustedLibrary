use std::path::PathBuf;

/// Deployment settings from the environment. Everything a user would change at
/// runtime lives in the `settings` table instead (see `store.rs`).
#[derive(Clone)]
pub struct Config {
    pub port: u16,
    pub secondary_port: Option<u16>,
    pub library_dir: PathBuf,
    pub ingest_dir: PathBuf,
    pub config_dir: PathBuf,
    /// Calibre-Web `app.db` whose accounts are imported on first start.
    pub import_app_db: PathBuf,
    /// Prowlarr `config.xml`; its API key is read from there when none is set.
    pub prowlarr_config: Option<PathBuf>,
    /// Prowlarr and qBittorrent defaults; the settings page can override them.
    pub download: crate::downloads::DownloadConfig,
    /// qBittorrent's download folder as mounted in this container.
    pub downloads_dir: PathBuf,
    /// Uploads and imports stop when the library disk has less than this free.
    pub min_free_bytes: u64,
}

fn var(k: &str, default: &str) -> String {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string())
}

impl Config {
    pub fn from_env() -> Self {
        let port = var("RL_PORT", "8083").parse().unwrap_or(8083);
        let config_dir = PathBuf::from(var("RL_CONFIG_DIR", "/config"));
        Self {
            port,
            secondary_port: var("RL_SECONDARY_PORT", "").parse().ok().filter(|p| *p != port),
            library_dir: var("RL_LIBRARY_DIR", "/calibre-library").into(),
            ingest_dir: var("RL_INGEST_DIR", "/cwa-book-ingest").into(),
            import_app_db: std::env::var("RL_IMPORT_APP_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|_| config_dir.join("app.db")),
            config_dir,
            prowlarr_config: std::env::var("PROWLARR_CONFIG").ok().map(PathBuf::from),
            download: crate::downloads::DownloadConfig::from_env(),
            downloads_dir: var("RL_DOWNLOADS_DIR", "/downloads").into(),
            min_free_bytes: var("RL_MIN_FREE_MB", "2048").parse::<u64>().unwrap_or(2048) * 1024 * 1024,
        }
    }
}
