# RustedLibrary

One Rust program that replaces **Calibre-Web Automated** and **Shelfmark**: a web library on top of a Calibre library, and a way to find and fetch new books.

## What it does

- **Library:** covers, search (title, author, series, tag, ISBN), browse by author, series, tag, language or publisher, reading status, shelves, right-to-left titles.
- **Works on your Calibre library.** It reads and writes the same `metadata.db` and `Author/Title (id)/` folders, so Calibre can open the library too. Do not write from both at the same moment.
- **Editing:** details and covers, with metadata lookup from Open Library and Google Books. Deleted books go to Calibre's own trash and can be restored.
- **Readers in the browser:** EPUB, PDF, CBZ/CBR. Your place is remembered per user.
- **Import:** drop files in the ingest folder or upload them. Exact duplicates are skipped, a second format joins its book, and half-copied files are left alone.
- **Find books:** one search over Project Gutenberg, Wikisource, library scans and pre-1931 books on the Internet Archive, openly licensed academic books (through OpenAlex) and any OPDS 1 catalogue you add on the Admin page, with language and format filters. The same book from several places is one result, and if a copy fails or is not a real book the next one is tried. Your own indexers work too, through Prowlarr with qBittorrent doing the download. Torrents are copied into the library, so they keep seeding. Users without download rights can send requests for approval.
- **E-readers:** OPDS catalog at `/opds`, KEPUB for Kobo, email to Kindle and others, KOReader progress sync at `/kosync`.
- **Conversion** through Calibre's `ebook-convert` (full image only).
- **Accounts:** per-user rights, lockout after repeated failures, API keys. Calibre-Web accounts are imported on first start with their passwords.

Not included: native Kobo store sync, and scrapers for Anna's Archive or Library Genesis.

## Run it

```yaml
services:
  rusted-library:
    image: rusted-library:latest
    build: .            # add `target: lean` for a small image without conversion
    ports: ["8083:8083", "8084:8084"]
    environment:
      PROWLARR_URL: http://prowlarr:9696
      PROWLARR_CONFIG: /prowlarr/config.xml
      QBIT_URL: http://qbittorrent:8085
      QBIT_SAVE_PATH: /downloads/books
    volumes:
      - ./config:/config
      - /path/to/calibre-library:/calibre-library
      - /path/to/ingest:/cwa-book-ingest
      - /path/to/qbittorrent/downloads:/downloads:ro
      - /path/to/prowlarr/config.xml:/prowlarr/config.xml:ro
    restart: unless-stopped
```

The first visitor creates the administrator account, unless accounts were imported. If you are locked out:

```bash
docker exec -it rusted-library rusted-library set-password <user> --create-admin
```

Put it behind HTTPS if it is reachable from the internet. Accounts still using the old default password `admin123` can only sign in from the local network.

## Settings

Most settings are on the Admin page. These come from the environment:

| Variable | Default | |
|---|---|---|
| `RL_PORT`, `RL_SECONDARY_PORT` | `8083`, `8084` | Listening ports |
| `RL_LIBRARY_DIR` | `/calibre-library` | Folder with `metadata.db`; a new library is created if there is none |
| `RL_INGEST_DIR` | `/cwa-book-ingest` | Watched folder |
| `RL_CONFIG_DIR` | `/config` | Accounts, shelves, settings |
| `RL_IMPORT_APP_DB` | `/config/app.db` | Calibre-Web database to import accounts from |
| `RL_DOWNLOADS_DIR` | `/downloads` | qBittorrent's download folder in this container |
| `RL_MIN_FREE_MB` | `2048` | Stop importing when the library disk has less than this free |
| `PROWLARR_URL`, `PROWLARR_API_KEY` | | Prowlarr; the key can come from `PROWLARR_CONFIG` instead |
| `QBIT_URL`, `QBIT_CATEGORY`, `QBIT_SAVE_PATH` | , `books`, `/downloads/books` | qBittorrent. The save path is as qBittorrent sees it |

## API

Everything needs a login: a session cookie, HTTP Basic (OPDS readers), or an `X-Api-Key` header with a key from the Account page. Writes with a session cookie also need the `X-Requested-With` header.
