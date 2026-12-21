ARG RUST_IMAGE=rust:1.88-slim-trixie
ARG RUNTIME_IMAGE=debian:trixie-slim

FROM ${RUST_IMAGE} AS builder

WORKDIR /src

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --locked --release --bin khitmee-edge

FROM ${RUNTIME_IMAGE} AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 frappe \
    && useradd -m -u 1000 -g 1000 -s /usr/sbin/nologin frappe \
    && mkdir -p /home/frappe/frappe-bench/sites /run/khitmee-sock /run/mysqld \
    && chown -R 1000:1000 /home/frappe /run/khitmee-sock \
    && chmod 0750 /run/khitmee-sock

COPY --from=builder /src/target/release/khitmee-edge /usr/local/bin/khitmee-edge
RUN chmod 0755 /usr/local/bin/khitmee-edge

USER 1000:1000
EXPOSE 8088

ENV KHITMEE_EDGE_BIND=0.0.0.0:8088 \
    KHITMEE_SITES_DIR=/home/frappe/frappe-bench/sites \
    KHITMEE_EDGE_SOCKET_MODE=0660 \
    RUST_LOG=info

HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
    CMD ["curl", "-fsS", "http://127.0.0.1:8088/livez"]

ENTRYPOINT ["/usr/local/bin/khitmee-edge"]
