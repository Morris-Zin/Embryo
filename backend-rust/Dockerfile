FROM rust:slim AS builder

WORKDIR /src

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --locked --release --bin khitmee-edge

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
