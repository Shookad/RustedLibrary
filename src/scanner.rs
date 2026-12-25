use sqlx::SqlitePool;
use std::path::Path;
use walkdir::WalkDir;

const BOOK_EXTS: &[&str] = &["epub", "pdf", "mobi", "azw3", "cbz", "cbr", "kepub"];

pub fn is_book_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| BOOK_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Guess `(title, author)` from filename like `Title - Author.pdf` or folder structure.
pub fn parse_title_author(path: &Path, library_dir: &Path) -> (String, String) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .trim()
        .to_string();

    if let Some((title, author)) = stem.split_once(" - ") {
        let t = title.trim();
        let a = author.trim();
        if !t.is_empty() && !a.is_empty() {
            return (t.to_string(), a.to_string());
        }
    }

    // Try parent folder as author if inside a subdirectory of library_dir
    if let Ok(rel) = path.strip_prefix(library_dir) {
        let comps: Vec<_> = rel.components().collect();
        if comps.len() >= 2 {
            if let Some(author) = comps[0].as_os_str().to_str() {
                if !author.is_empty() {
                    return (stem, author.to_string());
                }
            }
        }
    }

    (stem, "Unknown".to_string())
}

/// Recursively scan `library_dir` and upsert every ebook into SQLite.
pub async fn scan_library(pool: &SqlitePool, library_dir: &Path) -> Result<usize, sqlx::Error> {
    if !library_dir.exists() {
        return Ok(0);
    }

    let mut count = 0usize;
    for entry in WalkDir::new(library_dir).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_file() || !is_book_file(path) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let format = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("bin")
            .to_ascii_lowercase();
        let (title, author) = parse_title_author(path, library_dir);
        let path_str = path.to_string_lossy().to_string();
        let size = meta.len() as i64;

        sqlx::query(
            "INSERT INTO books (title, author, format, file_path, file_size)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(file_path) DO UPDATE SET file_size = excluded.file_size, format = excluded.format",
        )
        .bind(&title)
        .bind(&author)
        .bind(&format)
        .bind(&path_str)
        .bind(size)
        .execute(pool)
        .await?;
        count += 1;
    }

    Ok(count)
}

/// Watch `ingest_dir`, moving new ebooks into `library_dir` and indexing them.
pub async fn ingest_once(pool: &SqlitePool, ingest_dir: &Path, library_dir: &Path) -> usize {
    if !ingest_dir.exists() {
        return 0;
    }
    let _ = std::fs::create_dir_all(library_dir);
    let mut moved = 0usize;

    let entries: Vec<_> = WalkDir::new(ingest_dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_file() && is_book_file(e.path()))
        .collect();

    for entry in entries {
        let src = entry.path();
        let Some(fname) = src.file_name() else {
            continue;
        };
        let dst = library_dir.join(fname);
        if std::fs::rename(src, &dst).is_err() {
            // Cross-device move (e.g. /storage -> /media): copy + delete
            if std::fs::copy(src, &dst).is_ok() {
                let _ = std::fs::remove_file(src);
            } else {
                continue;
            }
        }
        moved += 1;
    }

    if moved > 0 {
        let _ = scan_library(pool, library_dir).await;
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_is_book_file() {
        assert!(is_book_file(Path::new("book.epub")));
        assert!(is_book_file(Path::new("موسوعة.PDF")));
        assert!(!is_book_file(Path::new("metadata.db")));
    }

    #[test]
    fn test_parse_title_author_split() {
        let lib = PathBuf::from("/calibre-library");
        let (t, a) = parse_title_author(Path::new("/calibre-library/Dune - Frank Herbert.epub"), &lib);
        assert_eq!(t, "Dune");
        assert_eq!(a, "Frank Herbert");
    }

    #[test]
    fn test_parse_title_author_folder() {
        let lib = PathBuf::from("/calibre-library");
        let (t, a) = parse_title_author(Path::new("/calibre-library/Unknown/MyBook.pdf"), &lib);
        assert_eq!(t, "MyBook");
        assert_eq!(a, "Unknown");
    }
}
