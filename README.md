# RustedLibrary

Unified, ultra-lightweight Rust replacement for **Calibre-Web Automated** (`2.44 GB` / `160.6 MiB RAM`) and **Shelfmark** (`1.77 GB` / `130.3 MiB RAM`) combined into a single static binary.

## Features

- **Single binary, zero Node.js / zero Python / zero Calibre bloat**
- **Dual-port drop-in:** listens on `:8083` (CWA) and `:8084` (Shelfmark)
- **Unified dark-mode Web UI:** Library (RTL/Arabic supported), Discover (OpenLibrary search), Requests queue, Upload & Ingest
- **Auto-ingest folder watcher:** watches `/cwa-book-ingest` every 10s, moves new ebooks (`.epub`, `.pdf`, `.mobi`, `.azw3`, `.cbz`, `.cbr`, `.kepub`) into `/calibre-library`, and indexes them automatically
- **OPDS 1.2 Catalog Feed:** `/opds` and `/opds/books` (for KOReader, Kobo, Kindle, Moon+, Apple Books)
- **Pure-Rust EPUB → KEPUB converter:** `/api/books/{id}/kepub` (for Kobo devices without Calibre)
- **In-browser PDF reader:** `/api/books/{id}/read`
- **Upstream release watcher:** `GET /api/upstream-update` (checks both `Calibre-Web-Automated` and `shelfmark` on GitHub)

## Quick Start (Docker)

```bash
docker build -t rusted-library:latest .
docker run -d \
  --name rusted-library \
  -p 8083:8083 -p 8084:8084 \
  -v /path/to/config:/config \
  -v /path/to/library:/calibre-library \
  -v /path/to/ingest:/cwa-book-ingest \
  rusted-library:latest
```

## Tradeoff Note

This build intentionally omits Calibre's heavy `ebook-convert` (Python + Qt + Poppler) binary, so legacy format conversions (`PDF → EPUB`, `EPUB → AZW3/MOBI`) are not included. Native `EPUB → KEPUB` conversion and serving/downloading `EPUB/PDF/CBZ/CBR/MOBI/AZW3` directly are built in.
