# Worklog — RustedLibrary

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
