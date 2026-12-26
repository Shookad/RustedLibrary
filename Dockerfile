# Two images from one file:
#   docker build -t rusted-library .                  full: converts formats, reads CBR covers (~1.3 GB)
#   docker build --target lean -t rusted-library .    no converter (~50 MB)
FROM rust:1-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /app
# Dependencies first, so source edits do not rebuild them.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY src ./src
COPY static ./static
RUN touch src/main.rs && cargo build --release --locked

FROM alpine:3.21 AS lean
RUN apk add --no-cache ca-certificates tzdata poppler-utils libarchive-tools
COPY --from=builder /app/target/release/rusted-library /usr/local/bin/rusted-library
ENV RL_PORT=8083 RL_SECONDARY_PORT=8084 RL_LIBRARY_DIR=/calibre-library RL_INGEST_DIR=/cwa-book-ingest RL_CONFIG_DIR=/config
EXPOSE 8083 8084
HEALTHCHECK --interval=30s --timeout=5s CMD wget -qO- http://127.0.0.1:8083/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/rusted-library"]

FROM debian:trixie-slim AS full
RUN apt-get update && apt-get install -y --no-install-recommends calibre ca-certificates tzdata poppler-utils libarchive-tools curl \
    && rm -rf /var/lib/apt/lists/*
# ebook-convert needs these to run without a display.
ENV QT_QPA_PLATFORM=offscreen QTWEBENGINE_CHROMIUM_FLAGS=--no-sandbox QTWEBENGINE_DISABLE_SANDBOX=1 LANG=C.UTF-8
COPY --from=builder /app/target/release/rusted-library /usr/local/bin/rusted-library
ENV RL_PORT=8083 RL_SECONDARY_PORT=8084 RL_LIBRARY_DIR=/calibre-library RL_INGEST_DIR=/cwa-book-ingest RL_CONFIG_DIR=/config
EXPOSE 8083 8084
HEALTHCHECK --interval=30s --timeout=5s CMD curl -fsS -o /dev/null http://127.0.0.1:8083/healthz || exit 1
ENTRYPOINT ["/usr/local/bin/rusted-library"]
