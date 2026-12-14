#!/usr/bin/env bash
set -Eeuo pipefail
PROJECT="khitmee-s471-serial"
ROOT="${S471_ROOT:-/srv/khitmee-s471-serial}"
DOCKER_DIR="$ROOT/docker"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO="${S471_REPO:-$(cd "$SCRIPT_DIR/../.." && pwd)}"
SITE="bench-loadtest.localhost"
HTTP_PORT="${S471_HTTP_PORT:-47186}"
EDGE_PORT="${S471_EDGE_PORT:-47188}"
EDGE_BINARY_SOURCE="${S471_EDGE_BINARY:-/var/tmp/khitmee-wave2-stage/bin/dd2f59eb}"
mkdir -p "$ROOT/apps" "$ROOT/bin" "$ROOT/runs"
"$SCRIPT_DIR/sync_infra.sh"
rsync -a --delete --checksum --no-owner --no-group --chmod=D755,F644 \
  --exclude='.git/' --exclude='__pycache__/' --exclude='*.pyc' --exclude='node_modules/' --exclude='.venv/' \
  "$REPO/apps/khitmee_ops/" "$ROOT/apps/khitmee_ops/"
if [[ ! -x "$ROOT/bin/khitmee-edge" ]]; then
  [[ -x "$EDGE_BINARY_SOURCE" ]] || { echo "missing edge binary $EDGE_BINARY_SOURCE" >&2; exit 1; }
  cp -f "$EDGE_BINARY_SOURCE" "$ROOT/bin/khitmee-edge.tmp"
  chmod 755 "$ROOT/bin/khitmee-edge.tmp"
  mv -f "$ROOT/bin/khitmee-edge.tmp" "$ROOT/bin/khitmee-edge"
fi
sha256sum "$ROOT/bin/khitmee-edge" | awk '{print $1}' > "$ROOT/bin/khitmee-edge.sha256"
sed -i '/^PERF_HTTP_PORT=/d;/^PERF_EDGE_PORT=/d;/^COMPOSE_PROJECT_NAME=/d;/^KHITMEE_STOCK_LOCK_PROTOCOL=/d;/^KHITMEE_ORACLE_STOCK_WRITE_PERMITS=/d;/^KHITMEE_ORACLE_STOCK_WRITE_QUEUE=/d;/^KHITMEE_ORACLE_STOCK_WRITE_QUEUE_TIMEOUT_SECS=/d;/^KHITMEE_ORACLE_REPORT_PERMITS=/d;/^KHITMEE_ORACLE_REPORT_QUEUE=/d;/^KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS=/d;/^KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS=/d;/^KHITMEE_DB_POOL_MAX=/d;/^KHITMEE_SCHEDULER_ENABLED=/d;/^KHITMEE_SCHEDULER_SERVICE_ENABLED=/d' "$DOCKER_DIR/.env"
printf 'PERF_HTTP_PORT=%s\nPERF_EDGE_PORT=%s\nCOMPOSE_PROJECT_NAME=%s\nKHITMEE_STOCK_LOCK_PROTOCOL=%s\nKHITMEE_DB_POOL_MAX=3\nKHITMEE_ORACLE_REPORT_PERMITS=1\nKHITMEE_ORACLE_REPORT_QUEUE=1\nKHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS=30\nKHITMEE_ORACLE_STOCK_WRITE_PERMITS=0\nKHITMEE_ORACLE_STOCK_WRITE_QUEUE=8\nKHITMEE_ORACLE_STOCK_WRITE_QUEUE_TIMEOUT_SECS=30\nKHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS=5\nKHITMEE_SCHEDULER_ENABLED=0\nKHITMEE_SCHEDULER_SERVICE_ENABLED=0\n' \
  "$HTTP_PORT" "$EDGE_PORT" "$PROJECT" "${S471_LOCK_PROTOCOL:-legacy}" >> "$DOCKER_DIR/.env"
compose() {
  docker compose \
    --project-name "$PROJECT" \
    --project-directory "$DOCKER_DIR" \
    --env-file "$DOCKER_DIR/.env" \
    -f "$DOCKER_DIR/compose.base.yaml" \
    -f "$DOCKER_DIR/profile-2gb-radical.yaml" \
    "$@"
}
wait_running() {
  local svc="$1" timeout="${2:-120}" elapsed=0 id state
  while (( elapsed < timeout )); do
    id="$(compose ps -q "$svc" 2>/dev/null | tr -d '\r' || true)"
    if [[ -n "$id" ]]; then
      state="$(docker inspect --format '{{.State.Running}}' "$id" 2>/dev/null || true)"
      [[ "$state" == "true" ]] && return 0
    fi
    sleep 2
    elapsed=$((elapsed+2))
  done
  echo "Timed out waiting for $svc" >&2
  compose ps >&2 || true
  return 1
}
wait_healthy_db() {
  local elapsed=0 id status
  while (( elapsed < 240 )); do
    id="$(compose ps -q db 2>/dev/null | tr -d '\r' || true)"
    if [[ -n "$id" ]]; then
      status="$(docker inspect --format '{{.State.Health.Status}}' "$id" 2>/dev/null || true)"
      [[ "$status" == "healthy" ]] && return 0
    fi
    sleep 2
    elapsed=$((elapsed+2))
  done
  echo "Timed out waiting for db health" >&2
  return 1
}

echo "Starting private $PROJECT on ports $HTTP_PORT/$EDGE_PORT"
compose up -d --remove-orphans
wait_healthy_db
wait_running backend 180
wait_running khitmee-edge 120
wait_running frontend 120

if ! compose exec -T backend test -d "sites/$SITE" < /dev/null; then
  echo "site $SITE missing in restored private fixture" >&2
  exit 1
fi

if ! compose exec -T backend bench --site "$SITE" list-apps --format text < /dev/null 2>/dev/null | tr -d '\r' | awk '$1=="khitmee_ops"{found=1} END{exit !found}'; then
  echo "Installing khitmee_ops on private site"
  compose exec -T backend bench --site "$SITE" install-app khitmee_ops < /dev/null
fi

missing_table="$(compose exec -T -w /home/frappe/frappe-bench/sites backend /home/frappe/frappe-bench/env/bin/python - "$SITE" <<"PYFRAPPE" 2>/dev/null | tail -n 1 | tr -d '\r'
import sys
import frappe
frappe.init(site=sys.argv[1], sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
try:
    print(0 if frappe.db.sql("SHOW TABLES LIKE 'tabKhitmee Sale Posting Request'") else 1)
finally:
    frappe.destroy()
PYFRAPPE
)"
if [[ "$missing_table" != "0" ]]; then
  echo "Running bench migrate for current khitmee_ops schema"
  docker update --memory 536870912 "$PROJECT-backend-1" >/dev/null 2>&1 || true
  migrate_rc=0
  compose exec -T backend bench --site "$SITE" migrate < /dev/null || migrate_rc=$?
  docker update --memory 268435456 "$PROJECT-backend-1" >/dev/null 2>&1 || true
  if [[ "$migrate_rc" != 0 ]]; then
    exit "$migrate_rc"
  fi
fi

echo "Ensuring khitmee_ops indexes/settings"
compose exec -T -w /home/frappe/frappe-bench/sites backend /home/frappe/frappe-bench/env/bin/python - "$SITE" <<"PYFRAPPE" >/dev/null
import sys
import frappe
from khitmee_ops.setup import indexes
frappe.init(site=sys.argv[1], sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
try:
    ensure_all = getattr(indexes, "ensure_all", None)
    if ensure_all is not None:
        ensure_all()
    else:
        indexes.setup_database_objects(rebuild_item_search=False)
    if indexes.sync_fast_report_settings() is False:
        raise RuntimeError("sync_fast_report_settings returned False")
    frappe.db.commit()
finally:
    frappe.destroy()
PYFRAPPE

ADMIN_PASSWORD_VALUE="$(sed -n 's/^ADMIN_PASSWORD=//p' "$DOCKER_DIR/.env" | tail -n 1 | tr -d '\r')"
compose exec -T -e S471_ADMIN_PASSWORD="$ADMIN_PASSWORD_VALUE" -w /home/frappe/frappe-bench/sites backend /home/frappe/frappe-bench/env/bin/python - "$SITE" <<"PYFRAPPE" >/dev/null
import os
import sys
import frappe
from frappe.utils.password import update_password
frappe.init(site=sys.argv[1], sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
try:
    if os.environ.get("S471_ADMIN_PASSWORD"):
        update_password("Administrator", os.environ["S471_ADMIN_PASSWORD"], logout_all_sessions=True)
    frappe.db.commit()
finally:
    frappe.destroy()
PYFRAPPE

compose exec -T backend bench --site "$SITE" clear-cache < /dev/null >/dev/null
compose restart backend khitmee-edge >/dev/null
wait_running backend 120
wait_running khitmee-edge 120

ready=0
for _ in $(seq 1 90); do
  if curl -fsS --max-time 4 -H "Host: $SITE" "http://127.0.0.1:$HTTP_PORT/api/method/ping" >/dev/null 2>&1 && \
     curl -fsS --max-time 4 "http://127.0.0.1:$EDGE_PORT/healthz" 2>/dev/null | grep -q '"db_ok":true'; then
    ready=1
    break
  fi
  sleep 1
done
if [[ "$ready" != 1 ]]; then
  echo "private stack did not become ready" >&2
  compose ps >&2 || true
  compose logs --tail 100 backend khitmee-edge frontend >&2 || true
  exit 1
fi

echo "PRIVATE_STACK_READY project=$PROJECT http=http://127.0.0.1:$HTTP_PORT edge=http://127.0.0.1:$EDGE_PORT binary_sha256=$(cat "$ROOT/bin/khitmee-edge.sha256")"
