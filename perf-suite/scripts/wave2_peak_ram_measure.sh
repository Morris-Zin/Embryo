#!/usr/bin/env bash
set -Eeuo pipefail

REPO=/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-966fe61d-457d604d8d83b6ac
STACK="$REPO/perf-suite/scripts/wave2_peak_ram_stack.sh"
RESULTS=/var/tmp/khitmee-w2-peak-ram-results
LOCK=/tmp/khitmee-wave2-heavy.lock

if [ "${WAVE2_PEAK_RAM_INNER:-0}" != "1" ]; then
    exec env WAVE2_PEAK_RAM_INNER=1 flock "$LOCK" bash "$0" "$@"
fi

label="${1:-baseline}"
edgebin="${2:-khitmee-edge-base}"
port="${3:-18130}"
mkdir -p "$RESULTS"

avail=$(free -m | awk '/^Mem:/{print $7}')
if [ "$avail" -lt 2500 ]; then
    echo "insufficient memory: ${avail} MiB available, need at least 2500 MiB" >&2
    exit 9
fi

if [ "${PEAK_RAM_RESTORE_PRISTINE:-1}" = "1" ]; then
    stamp=$(date +%s)
    pristine=/srv/khitmee-w2-throughput/pristine
    export PEAK_RAM_DBVOL="khitmee-w2-peak-ram-db-data-$label-$stamp"
    export PEAK_RAM_SITE_ROOT="/var/tmp/khitmee-w2-peak-ram-sites-$label-$stamp"
    echo "copying pristine fixture for $label"
    docker volume create "$PEAK_RAM_DBVOL" >/dev/null
    dbmount=$(docker volume inspect -f '{{ .Mountpoint }}' "$PEAK_RAM_DBVOL")
    cp -a "$pristine/db/." "$dbmount/"
    mkdir -p "$PEAK_RAM_SITE_ROOT"
    cp -a "$pristine/sites/." "$PEAK_RAM_SITE_ROOT/"
fi
SITE_ROOT_EFF="${PEAK_RAM_SITE_ROOT:-/var/tmp/khitmee-w2-peak-ram-sites}"

capture_db_status() {
    local output="$1"
    local cfg="$SITE_ROOT_EFF/bench-loadtest.localhost/site_config.json"
    local db_name db_user db_pass
    db_name=$(python3 -c "import json; print(json.load(open('$cfg'))['db_name'])")
    db_user=$(python3 -c "import json; print(json.load(open('$cfg'))['db_user'])")
    db_pass=$(python3 -c "import json; print(json.load(open('$cfg'))['db_password'])")
    docker exec -e MYSQL_PWD="$db_pass" khitmee-w2-peak-ram-db mariadb -u"$db_user" -NB "$db_name" -e "SELECT VARIABLE_NAME,VARIABLE_VALUE FROM INFORMATION_SCHEMA.GLOBAL_STATUS WHERE VARIABLE_NAME IN ('Innodb_buffer_pool_pages_data','Innodb_buffer_pool_pages_dirty','Innodb_buffer_pool_pages_free','Innodb_buffer_pool_pages_total','Innodb_buffer_pool_read_requests','Innodb_buffer_pool_reads','Innodb_data_fsyncs','Innodb_row_lock_waits','Innodb_row_lock_time','Threads_connected','Max_used_connections','Created_tmp_tables','Created_tmp_disk_tables','Questions','Slow_queries','Com_commit','Com_rollback') ORDER BY VARIABLE_NAME" >"$output" 2>&1 || true
}

cleanup() {
    logdir="$RESULTS/$label-container-logs"
    mkdir -p "$logdir"
    for c in khitmee-w2-peak-ram-db khitmee-w2-peak-ram-backend khitmee-w2-peak-ram-edge khitmee-w2-peak-ram-frontend khitmee-w2-peak-ram-redis-cache khitmee-w2-peak-ram-redis-queue; do
        docker logs --tail 500 "$c" >"$logdir/$c.log" 2>&1 || true
    done
    bash "$STACK" stop >/dev/null 2>&1 || true
}
trap cleanup EXIT

SEGMENTS="$SITE_ROOT_EFF/bench-loadtest.localhost/private/files/khitmee_profit_segments"
if [ -d "$SEGMENTS" ]; then
    mv "$SEGMENTS" "$RESULTS/disabled-segments-$label-$(date +%s)"
fi

bash "$STACK" start-all "$edgebin" "$port"
capture_db_status "$RESULTS/$label-db-status-before.tsv"
export ADMIN_PASSWORD
ADMIN_PASSWORD=$(python3 "$REPO/tools/perf_env.py" /mnt/e/Khitmee-ERPNext/perf-suite/docker/.env ADMIN_PASSWORD)
ACTORS_FILE=${SEASONAL_ACTOR_ENV:-/srv/khitmee-lab/operator/year-actors/8f17a82b728ccb5b5720c805ac84f0e0986fd497b204652e782296ee2b81e20a/seasonal-actor-env.json}
if [ -f "$ACTORS_FILE" ]; then
    while IFS='=' read -r key value; do
        case "$key" in
            PERF_USER|PERF_PASSWORD|SEASONAL_MANAGER_WAREHOUSE_USER|SEASONAL_MANAGER_WAREHOUSE_PASSWORD|SEASONAL_MANAGER_MONTHLY_USER|SEASONAL_MANAGER_MONTHLY_PASSWORD|SEASONAL_MANAGER_EXPORT_USER|SEASONAL_MANAGER_EXPORT_PASSWORD)
                export "$key=$value"
                ;;
        esac
    done < <(python3 - "$ACTORS_FILE" <<'ACTOR_PY'
import json
import sys
for key, value in sorted(json.load(open(sys.argv[1])).items()):
    print(f"{key}={value}")
ACTOR_PY
)
fi
export SEASONAL_MANAGER_WAREHOUSE_PASSWORD="$ADMIN_PASSWORD"
export SEASONAL_MANAGER_MONTHLY_PASSWORD="$ADMIN_PASSWORD"
export SEASONAL_MANAGER_EXPORT_PASSWORD="$ADMIN_PASSWORD"
set +e
python3 "$REPO/tools/edge_memory_probe.py" \
    --base-url "http://127.0.0.1:$port" \
    --site bench-loadtest.localhost \
    --summary-warehouse-user Administrator \
    --summary-monthly-user Administrator \
    --export-user Administrator \
    --manifest "$SITE_ROOT_EFF/bench-loadtest.localhost/private/files/seed_manifest.json" \
    --output "$RESULTS/$label-summary.json" \
    --samples-output "$RESULTS/$label-samples.json" \
    --edge-metrics-url "http://127.0.0.1:18138/metrics" \
    --run-id "$label"

probe_rc=$?
set -e
capture_db_status "$RESULTS/$label-db-status-after.tsv"
exit "$probe_rc"
