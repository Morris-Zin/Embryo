#!/usr/bin/env bash
set -Eeuo pipefail

NAME=khitmee-w2-peak-ram
NET="$NAME-net"
SITE_ROOT=${PEAK_RAM_SITE_ROOT:-/var/tmp/khitmee-w2-peak-ram-sites}
APP_ROOT=/var/tmp/khitmee-w2-peak-ram-apps/khitmee_ops
BIN_ROOT=/var/tmp/khitmee-w2-peak-ram-bin
SOCK_ROOT=/var/tmp/khitmee-w2-peak-ram-edge-sock
DBSOCK_ROOT=/var/tmp/khitmee-w2-peak-ram-db-sock
DBVOL=${PEAK_RAM_DBVOL:-khitmee-w2-peak-ram-db-data}
CGROUP_PARENT=khitmeew2peakram.slice
REPO=/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-966fe61d-457d604d8d83b6ac

usage() {
    echo "usage: $0 start-base|start-edge <edge-binary> [frontend-port]|stop" >&2
    exit 2
}

wait_for_db() {
    echo -n "waiting db"
    for _ in $(seq 1 120); do
        if docker exec "$NAME-db" sh -lc "mariadb-admin ping --silent" >/dev/null 2>&1; then
            echo " ready"
            return 0
        fi
        echo -n .
        sleep 1
    done
    echo " timeout"
    docker logs "$NAME-db" 2>&1 | tail -80
    return 4
}

wait_for_backend() {
    echo -n "waiting backend"
    for _ in $(seq 1 90); do
        if docker exec "$NAME-backend" python -c "import urllib.request; urllib.request.urlopen(urllib.request.Request('http://127.0.0.1:8000/api/method/ping', headers={'X-Frappe-Site-Name': 'bench-loadtest.localhost'}), timeout=2).read()" >/dev/null 2>&1; then
            echo " ready"
            return 0
        fi
        echo -n .
        sleep 1
    done
    echo " timeout"
    docker logs "$NAME-backend" 2>&1 | tail -100
    return 4
}

wait_for_edge() {
    echo -n "waiting edge"
    for _ in $(seq 1 80); do
        if docker exec "$NAME-edge" python -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:8088/healthz', timeout=2).read()" >/dev/null 2>&1; then
            echo " ready"
            return 0
        fi
        echo -n .
        sleep 0.5
    done
    echo " timeout"
    docker logs "$NAME-edge" 2>&1 | tail -100
    return 4
}




grant_manager_roles() {
    local admin_password
    admin_password=$(python3 "$REPO/tools/perf_env.py" /mnt/e/Khitmee-ERPNext/perf-suite/docker/.env ADMIN_PASSWORD)
    docker exec -i -e PEAKRAM_ADMIN_PASSWORD="$admin_password" -w /home/frappe/frappe-bench/sites "$NAME-backend" /home/frappe/frappe-bench/env/bin/python - bench-loadtest.localhost <<'ROLE_PY' >/dev/null
import os
import sys

import frappe
from frappe.utils.password import update_password

frappe.init(site=sys.argv[1], sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
try:
    for email in (
        "summary-warehouse@seasonal.invalid",
        "summary-monthly@seasonal.invalid",
        "detail-reader@seasonal.invalid",
        "export-requester@seasonal.invalid",
    ):
        frappe.get_doc("User", email).add_roles("Accounts User", "Accounts Manager")
    update_password("Administrator", os.environ["PEAKRAM_ADMIN_PASSWORD"], logout_all_sessions=True)
    frappe.db.commit()
finally:
    frappe.destroy()
ROLE_PY
}

wait_for_frontend() {
    local port="$1"
    echo -n "waiting frontend"
    for _ in $(seq 1 80); do
        if curl -sS --max-time 2 -o /dev/null -H "Host: bench-loadtest.localhost" "http://127.0.0.1:$port/" 2>/dev/null; then
            echo " ready"
            return 0
        fi
        echo -n .
        sleep 0.5
    done
    echo " timeout"
    docker logs "$NAME-frontend" 2>&1 | tail -100
    return 4
}

start_base() {
    if [ ! -f /etc/systemd/system/khitmeew2peakram.slice ]; then
        cat >/etc/systemd/system/khitmeew2peakram.slice <<'EOF'
[Unit]
Description=Khitmee wave-2 peak-RAM private measurement boundary

[Slice]
CPUQuota=200%
MemoryMax=2G
MemorySwapMax=0
EOF
        systemctl daemon-reload
    fi
    systemctl start khitmeew2peakram.slice

    docker network inspect "$NET" >/dev/null 2>&1 || docker network create "$NET" >/dev/null
    mkdir -p "$SOCK_ROOT" "$DBSOCK_ROOT"
    chown -R 1000:1000 "$SOCK_ROOT"
    chmod 1777 "$DBSOCK_ROOT"
    for c in "$NAME-db" "$NAME-redis-cache" "$NAME-redis-queue" "$NAME-backend" "$NAME-frontend"; do
        docker rm -f "$c" >/dev/null 2>&1 || true
    done

    docker run -d --name "$NAME-db" --network "$NET" --network-alias db \
        --memory 384m --memory-swap 768m \
        --cgroup-parent "$CGROUP_PARENT" \
        -e LD_PRELOAD=${PEAK_RAM_DB_LD_PRELOAD-/usr/lib/x86_64-linux-gnu/libjemalloc.so.2} \
        -e MALLOC_CONF=${PEAK_RAM_DB_MALLOC_CONF-background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:0} \
        -v "$DBVOL:/var/lib/mysql" \
        -v "$DBSOCK_ROOT:/run/mysqld" mariadb:11.8 \
        --socket=/run/mysqld/mysqld.sock \
        --character-set-server=utf8mb4 \
        --collation-server=utf8mb4_unicode_ci \
        --skip-character-set-client-handshake \
        --innodb-snapshot-isolation=OFF \
        --innodb-buffer-pool-size=${PEAK_RAM_DB_INNODB_BUFFER_POOL_SIZE:-96M} \
        --innodb-adaptive-hash-index=OFF \
        --innodb-log-file-size=128M \
        --innodb-buffer-pool-dump-pct=${PEAK_RAM_DB_INNODB_BUFFER_POOL_DUMP_PCT:-100} \
        --innodb-buffer-pool-load-at-startup=${PEAK_RAM_DB_INNODB_BUFFER_POOL_LOAD_AT_STARTUP:-ON} \
        --innodb-buffer-pool-dump-at-shutdown=${PEAK_RAM_DB_INNODB_BUFFER_POOL_DUMP_AT_SHUTDOWN:-ON} \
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
        --tmp-table-size=${PEAK_RAM_DB_TMP_TABLE_SIZE:-8M} \
        --max-heap-table-size=${PEAK_RAM_DB_MAX_HEAP_TABLE_SIZE:-8M} \
        --sort-buffer-size=${PEAK_RAM_DB_SORT_BUFFER_SIZE:-512K} \
        --join-buffer-size=${PEAK_RAM_DB_JOIN_BUFFER_SIZE:-256K} \
        --innodb-lock-wait-timeout=20 \
        --performance-schema=OFF \
        --slow-query-log=ON \
        --log-slow-query-file=/var/lib/mysql/mariadb-slow.log \
        --long-query-time=1 >/dev/null

    docker run -d --name "$NAME-redis-cache" --network "$NET" --network-alias redis-cache \
        --memory 40m --memory-swap 80m --cgroup-parent "$CGROUP_PARENT" redis:8.6-alpine \
        redis-server --maxmemory 16mb --maxmemory-policy allkeys-lru --save "" --tcp-keepalive 60 >/dev/null

    docker run -d --name "$NAME-redis-queue" --network "$NET" --network-alias redis-queue \
        --memory 24m --memory-swap 48m --cgroup-parent "$CGROUP_PARENT" redis:8.6-alpine \
        redis-server --maxmemory 8mb --maxmemory-policy noeviction --tcp-keepalive 60 >/dev/null

    wait_for_db

    db_name=$(python3 -c "import json; print(json.load(open('$SITE_ROOT/bench-loadtest.localhost/site_config.json'))['db_name'])")
    db_user=$(python3 -c "import json; print(json.load(open('$SITE_ROOT/bench-loadtest.localhost/site_config.json'))['db_user'])")
    db_pass=$(python3 -c "import json; print(json.load(open('$SITE_ROOT/bench-loadtest.localhost/site_config.json'))['db_password'])")
    if ! docker exec -e MYSQL_PWD="$db_pass" "$NAME-db" mariadb -u"$db_user" -NB "$db_name" -e "SHOW TABLES LIKE 'tabKhitmee Profit Export Log'" 2>/dev/null | grep -q .; then
        echo "migrating private fixture schema"
        docker run --rm --name "$NAME-migrate" --network "$NET" --memory 1200m --memory-swap 1200m \
            --cgroup-parent "$CGROUP_PARENT" \
            -e PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops \
            -v "$SITE_ROOT:/home/frappe/frappe-bench/sites" \
            -v "$APP_ROOT:/home/frappe/frappe-bench/apps/khitmee_ops:ro" \
            frappe/erpnext:v16.60.0 bash -lc "cd /home/frappe/frappe-bench && bench --site bench-loadtest.localhost migrate"
    fi

    docker run -d --name "$NAME-backend" --network "$NET" --network-alias backend \
        --memory 256m --memory-swap 512m \
        --cgroup-parent "$CGROUP_PARENT" \
        -e PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops \
        -e FORWARDED_ALLOW_IPS=127.0.0.1,::1 \
        -e MALLOC_ARENA_MAX=2 \
        -e MALLOC_MMAP_THRESHOLD_=131072 \
        -e MALLOC_TRIM_THRESHOLD_=131072 \
        -v "$SITE_ROOT:/home/frappe/frappe-bench/sites" \
        -v "$APP_ROOT:/home/frappe/frappe-bench/apps/khitmee_ops:ro" \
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

    wait_for_backend
    grant_manager_roles
}

start_edge() {
    local edgebin="$1"
    local port="$2"
    docker rm -f "$NAME-edge" "$NAME-frontend" >/dev/null 2>&1 || true
    rm -f "$SOCK_ROOT/edge.sock"

    docker run -d --name "$NAME-edge" --network "$NET" --network-alias edge \
        --memory 128m --memory-swap 256m \
        --cgroup-parent "$CGROUP_PARENT" \
        --user 1000:1000 \
        -p "127.0.0.1:18138:8088" \
        -e KHITMEE_SITES_DIR=/home/frappe/frappe-bench/sites \
        -e KHITMEE_ORACLE_URL=http://backend:8000 \
        -e KHITMEE_EDGE_BIND=0.0.0.0:8088 \
        -e KHITMEE_SITE_NAME=bench-loadtest.localhost \
        -e KHITMEE_PARITY_TOKEN=khitmee-local-parity \
        -e KHITMEE_DB_SOCKET=/run/mysqld/mysqld.sock \
        -e KHITMEE_SCHEDULER_ENABLED=1 \
        -e KHITMEE_DB_POOL_MAX=12 \
        -e KHITMEE_EDGE_SOCKET=/run/khitmee-sock/edge.sock \
        -e KHITMEE_REDIS_URL=redis://redis-cache:6379/0 \
        -e KHITMEE_PARITY_INTERNAL_ENABLED=1 \
        -e KHITMEE_STOCK_LOCK_PROTOCOL=legacy \
        -e KHITMEE_ORACLE_REPORT_PERMITS=${KHITMEE_ORACLE_REPORT_PERMITS:-1} \
        -e KHITMEE_ORACLE_REPORT_QUEUE=${KHITMEE_ORACLE_REPORT_QUEUE:-1} \
        -e KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS=${KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS:-30} \
        -e KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS=${KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS:-5} \
        -e RUST_LOG=info \
        -v "$SITE_ROOT:/home/frappe/frappe-bench/sites" \
        -v "$SOCK_ROOT:/run/khitmee-sock" \
        -v "$DBSOCK_ROOT:/run/mysqld" \
        -v "$BIN_ROOT/$edgebin:/usr/local/bin/khitmee-edge:ro" \
        --entrypoint /usr/local/bin/khitmee-edge \
        python:3.12-slim >/dev/null

    wait_for_edge

    docker run -d --name "$NAME-frontend" --network "$NET" --network-alias frontend \
        --memory 16m --memory-swap 32m \
        --cgroup-parent "$CGROUP_PARENT" \
        -p "127.0.0.1:$port:8080" \
        -e TRUST_UPSTREAM_FORWARDED_PROTO=off \
        -e PROXY_READ_TIMEOUT=720 \
        -e NGINX_LISTEN_PORT=8080 \
        -e FRAPPE_SITE_NAME_HEADER=bench-loadtest.localhost \
        -e UPSTREAM_REAL_IP_HEADER=X-Forwarded-For \
        -e UPSTREAM_REAL_IP_ADDRESS=127.0.0.1 \
        -e CLIENT_MAX_BODY_SIZE=50m \
        -e BACKEND=backend:8000 \
        -e SOCKETIO=backend:9000 \
        -e UPSTREAM_REAL_IP_RECURSIVE=off \
        -v "$SITE_ROOT:/home/frappe/frappe-bench/sites" \
        -v "$SOCK_ROOT:/run/khitmee-sock" \
        -v "$REPO/perf-suite/docker/nginx-guest.conf:/etc/nginx/nginx.conf:ro" \
        -v "$REPO/perf-suite/docker/nginx-radical.conf.template:/templates/nginx/frappe.conf.template:ro" \
        frappe/erpnext:v16.60.0 nginx-entrypoint.sh >/dev/null

    wait_for_frontend "$port"
}

stop_all() {
    for c in "$NAME-frontend" "$NAME-edge" "$NAME-backend" "$NAME-redis-cache" "$NAME-redis-queue" "$NAME-db"; do
        docker rm -f "$c" >/dev/null 2>&1 || true
    done
    docker network rm "$NET" >/dev/null 2>&1 || true
}

cmd="${1:-}"
case "$cmd" in
    start-base)
        start_base
        ;;
    start-edge)
        edgebin="${2:-khitmee-edge-base}"
        port="${3:-18130}"
        start_edge "$edgebin" "$port"
        ;;
    start-all)
        edgebin="${2:-khitmee-edge-base}"
        port="${3:-18130}"
        start_base
        start_edge "$edgebin" "$port"
        ;;
    stop)
        stop_all
        ;;
    *)
        usage
        ;;
esac
