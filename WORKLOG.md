# Worklog — RustedLibrary

## 2026-12-26 — `v0.3.0` (One search over all open sources)

- New `src/search.rs`: Project Gutenberg, Wikisource, Internet Archive, OpenAlex and custom OPDS 1 catalogues searched together, scored, and merged when title, author and language agree. Copies in an unknown language are not merged with known ones, so a spare copy is never a translation.
- Titles are compared without accents, Arabic vowel marks and the letter variants people type interchangeably.
- Downloads are checked (real EPUB with text, no copy protection, complete PDF) and fall back to the next copy.
- DOAB and OAPEN refuse automated requests from home addresses, so OpenAlex is used instead, limited to books with an open licence. It allows about 100 searches a day per address without a key.
- Links from OpenAlex, and catalogue links to other sites, go through a client that cannot reach the local network.
- The Internet Archive is limited to partner-library scans and books dated 1930 or earlier; its user uploads include copyrighted books labelled as free.
- OPDS logins use Basic authentication; Digest and OPDS 2 (JSON) are not supported.

## 2026-12-25 — `v0.2.0` (Full replacement for Calibre-Web Automated and Shelfmark)

Builds on 1.1 (`feat/prowlarr-qbit-downloads`): the Prowlarr search, ranking and format detection in `src/downloads.rs` and its environment names are kept. The rest changed because it needed logins and a writable library.

- Every route needs an account. In 0.1.0 and 1.1 anyone who could reach the port could list, download, upload and delete books, and `/api/downloads/send` fetched any URL it was given. Downloads now use server-side release ids.
- Calibre's `metadata.db` is the library, read and written directly, instead of a copy synced into a second database. This needs SQL functions that `sqlx` cannot register, hence `rusqlite`.
- Torrents save to qBittorrent's own folder and finished books are copied. Saving into the ingest folder would have moved files away from a seeding torrent, and qBittorrent cannot see that path.
- New: accounts, shelves, reading progress, EPUB and comic readers, editing, trash, duplicates, uploads with checks, conversion, email to e-reader, KOReader sync, download queue with approval, OPDS search and paging.
- Tests: unit tests plus an end-to-end run against a copy of the real library and stand-ins for Prowlarr, qBittorrent and a mail server.

## 2026-12-25 — `v0.1.0` (Initial Unified Rust Rewrite of CWA + Shelfmark & Live Migration)

- **Analysis (`ct105`):**
  - `calibre-web-automated`: **2.44 GB** disk, **160.6 MiB** RAM (`:8083`).
  - `shelfmark`: **1.77 GB** disk, **130.3 MiB** RAM (`:8084`).
  - Combined: **4.21 GB** disk, **290.9 MiB** RAM.
  - Library `/media/jellyfin/books` holds 8 ebooks (including Arabic RTL PDFs and a 115 MB EPUB).
- **Implementation:**
  - Single-binary Rust service (`axum`, `tokio`, `sqlx` SQLite WAL, `reqwest` rustls, `zip`, `walkdir`).
  - Dual listeners on `:8083` and `:8084`.
  - Embedded dark-mode SPA with Library, Discover (OpenLibrary), Requests, Upload, OPDS link, inline PDF reader, and RTL (`dir="auto"`) support.
  - Background auto-ingest folder watcher (`/cwa-book-ingest` → `/calibre-library` with cross-device copy fallback).
  - OPDS 1.2 feed (`/opds`, `/opds/books`).
  - Pure-Rust `EPUB → KEPUB` converter (`/api/books/{id}/kepub`).
  - Upstream GitHub release checker (`/api/upstream-update`) for both `Calibre-Web-Automated` and `shelfmark`.
- **Verification & Live Cutover (`ct105`):**
  - Local `cargo test`: **4/4 passed, 0 warnings**.
  - Backed up `/opt/books-stack/docker-compose.yml` → `docker-compose.yml.pre-rust`.
  - Replaced both `calibre-web-automated` and `shelfmark` with `rusted-library:latest` and removed the old 4.21 GB images.
  - All **8 / 8** real ebooks indexed, OPDS `200 OK`, both `:8083` and `:8084` live.
- **Final Measured Results (`ct105`):**
  - Binary size: **7.4 MB**.
  - Image size: **4.21 GB → 26.8 MB** (`7.86 MB` compressed) — **99.4% smaller**.
  - Live RAM: **290.9 MiB → 2.09 MiB** (`0.02%`) — **99.3% less RAM**.
