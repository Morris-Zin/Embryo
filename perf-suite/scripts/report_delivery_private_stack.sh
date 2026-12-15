#!/usr/bin/env bash
set -Eeuo pipefail

NAME="${KHITMEE_W2_REPORT_NAME:-khitmee-w2-report-delivery}"
SNAPSHOT="${KHITMEE_W2_REPORT_SNAPSHOT:-/srv/khitmee-perf/year-db-runtime-profile-20261128.tar.gz}"
EDGE_BIN="${KHITMEE_W2_REPORT_EDGE_BIN:-/srv/khitmee-perf/bin/khitmee-edge}"
REPO_ROOT="${KHITMEE_W2_REPORT_REPO_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)}"
HTTP_PORT="${KHITMEE_W2_REPORT_HTTP_PORT:-18186}"
EDGE_PORT="${KHITMEE_W2_REPORT_EDGE_PORT:-18188}"
DB_PASSWORD_VALUE="${DB_PASSWORD:-}"
ADMIN_PASSWORD_VALUE="${ADMIN_PASSWORD:-}"
STATE_DIR="${KHITMEE_W2_REPORT_STATE_DIR:-/tmp/khitmee-w2-report-delivery}"

NET="$NAME-net"
DB="$NAME-db"
BACKEND="$NAME-backend"
EDGE="$NAME-edge"
FRONTEND="$NAME-frontend"
REDIS_CACHE="$NAME-redis-cache"
REDIS_QUEUE="$NAME-redis-queue"
DB_VOLUME="$NAME-db-data"
DB_SOCK_VOLUME="$NAME-db-sock"
EDGE_SOCK_VOLUME="$NAME-edge-sock"
SITES_VOLUME="$NAME-sites"

usage() {
  cat <<EOF_USAGE
Usage: bash perf-suite/scripts/report_delivery_private_stack.sh setup|teardown|status

Creates an isolated report-delivery measurement stack. All names carry the
unique prefix khitmee-w2-report-delivery and teardown removes only those
resources. Call setup and measurement under flock /tmp/khitmee-wave2-heavy.lock.
EOF_USAGE
}

require_inputs() {
  if [[ -z "$DB_PASSWORD_VALUE" || -z "$ADMIN_PASSWORD_VALUE" ]]; then
    echo "DB_PASSWORD and ADMIN_PASSWORD must be present in the environment" >&2
    exit 2
  fi
  if [[ ! -f "$SNAPSHOT" ]]; then
    echo "snapshot missing: $SNAPSHOT" >&2
    exit 2
  fi
  if [[ ! -f "$EDGE_BIN" ]]; then
    echo "edge binary missing: $EDGE_BIN" >&2
    exit 2
  fi
}

container_exists() {
  docker container inspect "$1" >/dev/null 2>&1
}

resource_exists() {
  docker "$1" inspect "$2" >/dev/null 2>&1
}

setup() {
  require_inputs
  for container in "$DB" "$BACKEND" "$EDGE" "$FRONTEND" "$REDIS_CACHE" "$REDIS_QUEUE"; do
    if container_exists "$container"; then
      echo "refusing setup because container already exists: $container" >&2
      exit 3
    fi
  done
  mkdir -p "$STATE_DIR/export" "$STATE_DIR/segments" "$STATE_DIR/conf"
  chmod 0777 "$STATE_DIR/export" "$STATE_DIR/segments"
  cp "$REPO_ROOT/perf-suite/docker/nginx-guest.conf" "$STATE_DIR/conf/nginx-guest.conf"
  cp "$REPO_ROOT/perf-suite/docker/nginx-radical.conf.template" "$STATE_DIR/conf/nginx-radical.conf.template"

  docker network create "$NET" >/dev/null
  docker volume create "$DB_VOLUME" >/dev/null
  docker volume create "$DB_SOCK_VOLUME" >/dev/null
  docker volume create "$EDGE_SOCK_VOLUME" >/dev/null
  docker volume create "$SITES_VOLUME" >/dev/null

  docker run --rm -v "$EDGE_SOCK_VOLUME:/sock" alpine sh -c "chown 1000:1000 /sock && chmod 0777 /sock" >/dev/null

  echo "copying private sites volume without retained export artifacts"
  docker run --rm \
    -v perf-sites:/from:ro \
    -v "$SITES_VOLUME:/to" \
    alpine \
    sh -c 'set -e; cd /from; tar cf - --exclude="./bench-loadtest.localhost/private/khitmee_profit_exports" . | (cd /to && tar xf -); mkdir -p /to/bench-loadtest.localhost/private/khitmee_profit_exports; chown -R 1000:1000 /to'

  echo "restoring private database snapshot into $DB_VOLUME"
  docker run --rm \
    -v "$DB_VOLUME:/to" \
    -v "$(dirname "$SNAPSHOT"):/snapshot:ro" \
    mariadb:11.8 \
    sh -c 'set -e; cd /to; tar xzf "/snapshot/'"$(basename "$SNAPSHOT")"'"'

  docker run -d \
    --name "$DB" \
    --network "$NET" \
    --network-alias db \
    --memory 384m \
    --restart no \
    -e MYSQL_ROOT_PASSWORD="$DB_PASSWORD_VALUE" \
    -e MARIADB_AUTO_UPGRADE=1 \
    -v "$DB_VOLUME:/var/lib/mysql" \
    -v "$DB_SOCK_VOLUME:/run/mysqld" \
    mariadb:11.8 \
    --socket=/run/mysqld/mysqld.sock \
    --character-set-server=utf8mb4 \
    --collation-server=utf8mb4_unicode_ci \
    --skip-character-set-client-handshake \
    --innodb-snapshot-isolation=OFF \
    --innodb-buffer-pool-size=96M \
    --innodb-adaptive-hash-index=OFF \
    --innodb-log-file-size=128M \
    --innodb-buffer-pool-dump-pct=100 \
    --innodb-buffer-pool-load-at-startup=ON \
    --innodb-buffer-pool-dump-at-shutdown=ON \
    --innodb-io-capacity=1000 \
    --innodb-io-capacity-max=2000 \
    --innodb-log-buffer-size=4M \
    --aria-pagecache-buffer-size=2M \
    --key-buffer-size=1M \
    --innodb-flush-log-at-trx-commit=1 \
    --innodb-flush-method=O_DIRECT \
    --max-connections=18 \
    --thread-cache-size=8 \
    --table-open-cache=150 \
    --table-definition-cache=150 \
    --tmp-table-size=8M \
    --max-heap-table-size=8M \
    --sort-buffer-size=512K \
    --join-buffer-size=256K \
    --innodb-lock-wait-timeout=20 \
    --performance-schema=OFF \
    --slow-query-log=ON \
    --log-slow-query-file=/var/lib/mysql/mariadb-slow.log \
    --long-query-time=1 >/dev/null

  echo "waiting for private MariaDB"
  for _ in $(seq 1 120); do
    if docker exec "$DB" healthcheck.sh --connect --innodb_initialized >/dev/null 2>&1; then
      break
    fi
    sleep 2
  done
  docker exec "$DB" healthcheck.sh --connect --innodb_initialized >/dev/null

  docker run -d \
    --name "$REDIS_CACHE" \
    --network "$NET" \
    --network-alias redis-cache \
    --memory 40m \
    --restart no \
    redis:8.6-alpine \
    redis-server --maxmemory 16mb --maxmemory-policy allkeys-lru --save "" --tcp-keepalive 60 >/dev/null

  docker run -d \
    --name "$REDIS_QUEUE" \
    --network "$NET" \
    --network-alias redis-queue \
    --memory 24m \
    --restart no \
    redis:8.6-alpine \
    redis-server --maxmemory 8mb --maxmemory-policy noeviction --save "" --tcp-keepalive 60 >/dev/null

  docker run -d \
    --name "$BACKEND" \
    --network "$NET" \
    --network-alias backend \
    --memory 256m \
    --restart no \
    -e PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops \
    -e MALLOC_ARENA_MAX=2 \
    -e MALLOC_MMAP_THRESHOLD_=131072 \
    -e MALLOC_TRIM_THRESHOLD_=131072 \
    -v "$SITES_VOLUME:/home/frappe/frappe-bench/sites" \
    -v /srv/khitmee-perf/apps/khitmee_ops:/home/frappe/frappe-bench/apps/khitmee_ops:ro \
    frappe/erpnext:v16.60.0 \
    /home/frappe/frappe-bench/env/bin/gunicorn \
    --chdir=/home/frappe/frappe-bench/sites \
    --bind=0.0.0.0:8000 \
    --workers=1 \
    --threads=2 \
    --worker-class=gthread \
    --worker-tmp-dir=/dev/shm \
    --timeout=120 \
    --keep-alive=65 \
    --max-requests=1500 \
    --max-requests-jitter=300 \
    frappe.app:application >/dev/null

  docker run -d \
    --name "$EDGE" \
    --network "$NET" \
    --memory 128m \
    --restart no \
    --user 1000:1000 \
    -e KHITMEE_EDGE_BIND=0.0.0.0:8088 \
    -e KHITMEE_EDGE_SOCKET=/run/khitmee-sock/edge.sock \
    -e KHITMEE_DB_SOCKET=/run/mysqld/mysqld.sock \
    -e KHITMEE_SITE_NAME=bench-loadtest.localhost \
    -e KHITMEE_SITES_DIR=/home/frappe/frappe-bench/sites \
    -e KHITMEE_ORACLE_URL=http://backend:8000 \
    -e KHITMEE_REDIS_URL=redis://redis-cache:6379/0 \
    -e KHITMEE_DB_POOL_MAX=12 \
    -e KHITMEE_STOCK_LOCK_PROTOCOL=legacy \
    -e KHITMEE_SCHEDULER_ENABLED=0 \
    -e KHITMEE_PARITY_INTERNAL_ENABLED=1 \
    -e KHITMEE_PARITY_TOKEN=khitmee-local-parity \
    -e KHITMEE_PROFIT_EXPORT_DIR=/export \
    -e KHITMEE_PROFIT_SEGMENT_DIR=/segments \
    -e RUST_LOG=info \
    -v "$SITES_VOLUME:/home/frappe/frappe-bench/sites:ro" \
    -v "$EDGE_BIN:/usr/local/bin/khitmee-edge:ro" \
    -v "$DB_SOCK_VOLUME:/run/mysqld" \
    -v "$EDGE_SOCK_VOLUME:/run/khitmee-sock" \
    -v "$STATE_DIR/export:/export" \
    -v "$STATE_DIR/segments:/segments" \
    -p "127.0.0.1:$EDGE_PORT:8088" \
    python:3.12-slim \
    /usr/local/bin/khitmee-edge >/dev/null

  docker run -d \
    --name "$FRONTEND" \
    --network "$NET" \
    --memory 16m \
    --restart no \
    -e BACKEND=backend:8000 \
    -e SOCKETIO=websocket:9000 \
    -e NGINX_LISTEN_PORT=8080 \
    -e TRUST_UPSTREAM_FORWARDED_PROTO=off \
    -e FRAPPE_SITE_NAME_HEADER=bench-loadtest.localhost \
    -e UPSTREAM_REAL_IP_ADDRESS=127.0.0.1 \
    -e UPSTREAM_REAL_IP_HEADER=X-Forwarded-For \
    -e UPSTREAM_REAL_IP_RECURSIVE=off \
    -e PROXY_READ_TIMEOUT=120 \
    -e CLIENT_MAX_BODY_SIZE=50m \
    -v "$SITES_VOLUME:/home/frappe/frappe-bench/sites" \
    -v /srv/khitmee-perf/apps/khitmee_ops:/home/frappe/frappe-bench/apps/khitmee_ops:ro \
    -v "$STATE_DIR/conf/nginx-guest.conf:/etc/nginx/nginx.conf:ro" \
    -v "$STATE_DIR/conf/nginx-radical.conf.template:/templates/nginx/frappe.conf.template:ro" \
    -v "$EDGE_SOCK_VOLUME:/run/khitmee-sock" \
    -p "127.0.0.1:$HTTP_PORT:8080" \
    frappe/erpnext:v16.60.0 \
    nginx-entrypoint.sh >/dev/null

  echo "waiting for private frontend"
  for _ in $(seq 1 90); do
    if curl -fsS -o /dev/null "http://127.0.0.1:$HTTP_PORT/api/method/ping" 2>/dev/null; then
      break
    fi
    sleep 2
  done
  if ! curl -fsS -o /dev/null "http://127.0.0.1:$HTTP_PORT/api/method/ping" 2>/dev/null; then
    echo "private frontend did not become ready" >&2
    exit 4
  fi

  cat >"$STATE_DIR/runtime.env" <<EOF_RUNTIME
HTTP_URL=http://127.0.0.1:$HTTP_PORT
EDGE_URL=http://127.0.0.1:$EDGE_PORT
FRONTEND_CONTAINER=$FRONTEND
EDGE_CONTAINER=$EDGE
BACKEND_CONTAINER=$BACKEND
DB_CONTAINER=$DB
EXPORT_DIR=$STATE_DIR/export
SEGMENT_DIR=$STATE_DIR/segments
EOF_RUNTIME
  echo "private stack ready: http://127.0.0.1:$HTTP_PORT"
}

teardown() {
  for container in "$FRONTEND" "$EDGE" "$BACKEND" "$REDIS_CACHE" "$REDIS_QUEUE" "$DB"; do
    if container_exists "$container"; then
      docker rm -f "$container" >/dev/null
    fi
  done
  for volume in "$EDGE_SOCK_VOLUME" "$DB_SOCK_VOLUME" "$DB_VOLUME" "$SITES_VOLUME"; do
    if resource_exists volume "$volume"; then
      docker volume rm "$volume" >/dev/null
    fi
  done
  if resource_exists network "$NET"; then
    docker network rm "$NET" >/dev/null
  fi
  echo "removed private stack resources with prefix $NAME"
}

status() {
  docker ps -a --filter "name=$NAME" --format '{{.Names}} {{.Status}} {{.Ports}}'
}

case "${1:-}" in
  setup) setup ;;
  teardown) teardown ;;
  status) status ;;
  -h|--help|help) usage ;;
  *) usage >&2; exit 2 ;;
esac
