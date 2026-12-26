//! RustedLibrary's own database: accounts, sessions, settings, shelves,
//! reading state and downloads. Books live in Calibre's `metadata.db`.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub const ROLE_ADMIN: i64 = 1;
pub const ROLE_DOWNLOAD: i64 = 2;
pub const ROLE_UPLOAD: i64 = 4;
pub const ROLE_EDIT: i64 = 8;
pub const ROLE_DELETE: i64 = 128;
/// May start downloads directly; others file requests for an admin to approve.
pub const ROLE_ACQUIRE: i64 = 4096;
const ROLE_ALL: i64 = ROLE_ADMIN | ROLE_DOWNLOAD | ROLE_UPLOAD | ROLE_EDIT | ROLE_DELETE | ROLE_ACQUIRE;

#[derive(Clone, Debug)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub role: i64,
    pub ereader_email: String,
    /// The account still has Calibre-Web's well-known default password.
    pub default_password: bool,
}

impl User {
    pub fn can(&self, role: i64) -> bool {
        self.role & (role | ROLE_ADMIN) != 0
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password TEXT NOT NULL,
    role INTEGER NOT NULL DEFAULT 2,
    ereader_email TEXT NOT NULL DEFAULT '',
    default_password INTEGER NOT NULL DEFAULT 0,
    api_key_hash TEXT UNIQUE,
    kosync_hash TEXT
);
CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS shelves (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    is_public INTEGER NOT NULL DEFAULT 0,
    UNIQUE(user_id, name)
);
CREATE TABLE IF NOT EXISTS shelf_books (
    shelf_id INTEGER NOT NULL REFERENCES shelves(id) ON DELETE CASCADE,
    book_id INTEGER NOT NULL,
    PRIMARY KEY (shelf_id, book_id)
);
CREATE TABLE IF NOT EXISTS reading (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    book_id INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'unread',
    position TEXT NOT NULL DEFAULT '',
    percent REAL NOT NULL DEFAULT 0,
    updated INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, book_id)
);
CREATE TABLE IF NOT EXISTS kosync (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    document TEXT NOT NULL,
    progress TEXT NOT NULL, percentage REAL NOT NULL,
    device TEXT NOT NULL, device_id TEXT NOT NULL, timestamp INTEGER NOT NULL,
    PRIMARY KEY (user_id, document)
);
CREATE TABLE IF NOT EXISTS downloads (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL,
    title TEXT NOT NULL,
    author TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL,
    format TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    release TEXT NOT NULL,
    status TEXT NOT NULL,
    progress REAL NOT NULL DEFAULT 0,
    message TEXT NOT NULL DEFAULT '',
    book_id INTEGER,
    created INTEGER NOT NULL,
    updated INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, level TEXT NOT NULL, message TEXT NOT NULL
);
"#;

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn open(config_dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(config_dir)?;
    let c = Connection::open(config_dir.join("rustedlibrary.db"))?;
    c.busy_timeout(std::time::Duration::from_secs(10))?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    c.pragma_update(None, "foreign_keys", true)?;
    c.execute_batch(SCHEMA)?;
    Ok(c)
}

pub fn row_user(r: &rusqlite::Row) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get("id")?,
        name: r.get("name")?,
        role: r.get("role")?,
        ereader_email: r.get("ereader_email")?,
        default_password: r.get("default_password")?,
    })
}

pub fn user_count(c: &Connection) -> Result<i64> {
    Ok(c.query_row("SELECT count(*) FROM users", [], |r| r.get(0))?)
}

/// Create or update an account. Changing a password ends its sessions.
pub fn set_password(c: &Connection, name: &str, hash: &str, make_admin: bool) -> Result<bool> {
    let id: Option<i64> =
        c.query_row("SELECT id FROM users WHERE name = ?", [name], |r| r.get(0)).optional()?;
    match id {
        Some(id) => {
            c.execute("UPDATE users SET password = ?, default_password = 0 WHERE id = ?", params![hash, id])?;
            if make_admin {
                c.execute("UPDATE users SET role = ? WHERE id = ?", params![ROLE_ALL, id])?;
            }
            c.execute("DELETE FROM sessions WHERE user_id = ?", [id])?;
            Ok(true)
        }
        None if make_admin => {
            c.execute("INSERT INTO users (name, password, role) VALUES (?, ?, ?)", params![name, hash, ROLE_ALL])?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Carry accounts over from Calibre-Web on first start. Hashes are kept, so
/// everyone signs in with the password they already have.
pub fn import_calibre_web_users(c: &Connection, app_db: &Path) -> Result<usize> {
    if user_count(c)? > 0 || !app_db.exists() {
        return Ok(0);
    }
    let src = Connection::open_with_flags(app_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = src.prepare("SELECT name, password, role, coalesce(kindle_mail, '') FROM user WHERE role & 32 = 0")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut n = 0;
    for (name, pw, role, mail) in rows {
        let Some(pw) = pw.filter(|p| !p.is_empty()) else { continue };
        let role = if role & ROLE_ADMIN != 0 { ROLE_ALL } else { role };
        let default_pw = crate::auth::verify_password(&pw, "admin123");
        n += c.execute(
            "INSERT OR IGNORE INTO users (name, password, role, ereader_email, default_password) VALUES (?, ?, ?, ?, ?)",
            params![name, pw, role, mail, default_pw],
        )?;
    }
    Ok(n)
}

pub fn setting(c: &Connection, key: &str) -> Option<String> {
    c.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional().ok().flatten()
}

pub fn set_setting(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub fn event(c: &Connection, level: &str, message: &str) {
    match level {
        "error" => tracing::warn!("{message}"),
        _ => tracing::info!("{message}"),
    }
    let _ = c.execute("INSERT INTO events (ts, level, message) VALUES (?, ?, ?)", params![now(), level, message]);
    let _ = c.execute("DELETE FROM events WHERE id <= (SELECT max(id) - 1000 FROM events)", []);
}
