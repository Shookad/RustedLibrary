FROM rust:alpine AS builder
RUN apk add --no-cache musl-dev pkgconfig
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
RUN cargo build --release

FROM alpine:3.21
RUN apk add --no-cache ca-certificates tzdata
COPY --from=builder /app/target/release/rusted-library /usr/local/bin/rusted-library
EXPOSE 8083 8084
ENV RL_PORT=8083
ENV RL_LIBRARY_DIR=/calibre-library
ENV RL_INGEST_DIR=/cwa-book-ingest
ENV RL_CONFIG_DIR=/config
ENTRYPOINT ["/usr/local/bin/rusted-library"]
