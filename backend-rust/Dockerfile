# Multi-stage reproducible production Dockerfile for `khitmee-edge`.
# Builder uses rust:slim (Debian 13 Trixie / GLIBC 2.41); runtime uses matching
# debian:trixie-slim (~75 MiB total image, ~7.3 MiB stripped binary, UID 1000:1000).
#
# Build from `backend-rust/`:
#   docker build -t khitmee-edge:latest .

FROM rust:slim AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config clang lld \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# Cache dependency compilation separately from crate sources.
COPY Cargo.toml Cargo.lock ./
COPY crates/khitmee-proto/Cargo.toml crates/khitmee-proto/Cargo.toml
COPY crates/khitmee-core/Cargo.toml crates/khitmee-core/Cargo.toml
COPY crates/khitmee-read/Cargo.toml crates/khitmee-read/Cargo.toml
COPY crates/khitmee-profit/Cargo.toml crates/khitmee-profit/Cargo.toml
COPY crates/khitmee-edge/Cargo.toml crates/khitmee-edge/Cargo.toml

RUN mkdir -p crates/khitmee-proto/src crates/khitmee-core/src crates/khitmee-read/src crates/khitmee-profit/src crates/khitmee-edge/src \
    && echo "" > crates/khitmee-proto/src/lib.rs \
    && echo "" > crates/khitmee-core/src/lib.rs \
    && echo "" > crates/khitmee-read/src/lib.rs \
    && echo "" > crates/khitmee-profit/src/lib.rs \
    && echo "fn main() {}" > crates/khitmee-edge/src/main.rs \
    && RUSTFLAGS="-C link-arg=-fuse-ld=lld" cargo build --release --bin khitmee-edge \
    && rm -rf crates/*/src

COPY crates ./crates

RUN touch crates/khitmee-proto/src/lib.rs crates/khitmee-core/src/lib.rs crates/khitmee-read/src/lib.rs crates/khitmee-profit/src/lib.rs crates/khitmee-edge/src/main.rs \
    && RUSTFLAGS="-C link-arg=-fuse-ld=lld" cargo build --release --bin khitmee-edge

FROM debian:trixie-slim AS runtime

RUN groupadd -g 1000 frappe \
    && useradd -m -u 1000 -g 1000 -s /usr/sbin/nologin frappe \
    && mkdir -p /home/frappe/frappe-bench/sites /run/khitmee-sock /run/mysqld \
    && chown -R 1000:1000 /home/frappe /run/khitmee-sock

COPY --from=builder /src/target/release/khitmee-edge /usr/local/bin/khitmee-edge
RUN chmod 0755 /usr/local/bin/khitmee-edge

USER 1000:1000
EXPOSE 8088

ENV KHITMEE_EDGE_BIND=0.0.0.0:8088 \
    KHITMEE_SITES_DIR=/home/frappe/frappe-bench/sites \
    RUST_LOG=info

ENTRYPOINT ["/usr/local/bin/khitmee-edge"]
