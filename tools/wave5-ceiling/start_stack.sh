#!/usr/bin/env bash
set -Eeuo pipefail
PROJECT="khitmee-w5-ceiling"
ROOT="/srv/khitmee-w5-ceiling"
DOCKER_DIR="$ROOT/docker"
REPO="${W5_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-47aac85e-7e8f8d29f420f07e}"
SITE="bench-loadtest.localhost"
HTTP_PORT=39286
EDGE_PORT=39288
ARM="${1:-control}"
case "$ARM" in
  control|baseline|lock-only|admit1|admit2|both|both1|candidate|both2) ;;
  *) echo "usage: $0 [control|lock-only|admit1|admit2|both1|both2]" >&2; exit 2 ;;
esac
mkdir -p "$ROOT/apps" "$ROOT/bin" "$ROOT/runs"
"$ROOT/sync_infra.sh"
rsync -a --delete --checksum --no-owner --no-group --chmod=D755,F644 \
  --exclude='.git/' --exclude='__pycache__/' --exclude='*.pyc' --exclude='node_modules/' --exclude='.venv/' \
  "$REPO/apps/khitmee_ops/" "$ROOT/apps/khitmee_ops/"
EDGE_BINARY="${W5_EDGE_BINARY:-khitmee-edge-w5}"
case "$ARM" in
  lock-only)
    LOCK_PROTOCOL=adr0003
    STOCK_WRITE_PERMITS=0
    ;;
  baseline|admit1)
    LOCK_PROTOCOL=legacy
    STOCK_WRITE_PERMITS=1
    FASTPATH_BIN_FIRST=0
    ;;
  admit2)
    LOCK_PROTOCOL=legacy
    STOCK_WRITE_PERMITS=2
    ;;
  both|both1)
    LOCK_PROTOCOL=adr0003
    STOCK_WRITE_PERMITS=1
    FASTPATH_BIN_FIRST=0
    ;;
  candidate)
    LOCK_PROTOCOL=legacy
    STOCK_WRITE_PERMITS=1
    FASTPATH_BIN_FIRST=1
    ;;
  both2)
    LOCK_PROTOCOL=adr0003
    STOCK_WRITE_PERMITS=2
    ;;
  *)
    LOCK_PROTOCOL=legacy
    STOCK_WRITE_PERMITS=0
    ;;
esac
FASTPATH_BIN_FIRST="${FASTPATH_BIN_FIRST:-0}"
SAVEDOCS_ROUTE=direct-oracle
if (( STOCK_WRITE_PERMITS > 0 )); then
  python3 - "$DOCKER_DIR/nginx-radical.conf.template" <<'PY_NGINX'
import sys

path = sys.argv[1]
text = open(path).read()
marker = "\tlocation = /api/method/frappe.desk.form.save.savedocs {\n"
start = text.find(marker)
if start < 0 or text.find(marker, start + 1) >= 0:
    raise SystemExit(f"expected exactly one savedocs location in {path}")
end = text.find("\n\t}\n", start)
if end < 0:
    raise SystemExit("savedocs location is not terminated")
block = text[start:end]
block = block.replace("\t\tlimit_conn rad_oracle_savedocs 3;\n", "")
if "proxy_pass http://$oracle_backend;" in block:
    block = block.replace("proxy_pass http://$oracle_backend;", "proxy_pass http://edge-server;", 1)
elif "proxy_pass http://edge-server;" not in block:
    raise SystemExit("savedocs location has no recognized proxy_pass target")
open(path, "w", newline="\n").write(text[:start] + block + text[end:])
PY_NGINX
  SAVEDOCS_ROUTE=edge-admission
fi
EMBEDDED_SCHEDULER=0
SCHEDULER_SERVICE=1
test -x "$ROOT/bin/$EDGE_BINARY"
ln -sf "$ROOT/bin/$EDGE_BINARY" "$ROOT/bin/khitmee-edge-active"
sed -i '/^PERF_HTTP_PORT=/d;/^PERF_EDGE_PORT=/d;/^COMPOSE_PROJECT_NAME=/d;/^KHITMEE_STOCK_LOCK_PROTOCOL=/d;/^KHITMEE_ORACLE_STOCK_WRITE_PERMITS=/d;/^KHITMEE_ORACLE_STOCK_WRITE_QUEUE=/d;/^KHITMEE_ORACLE_STOCK_WRITE_QUEUE_TIMEOUT_SECS=/d;/^KHITMEE_ORACLE_REPORT_PERMITS=/d;/^KHITMEE_ORACLE_REPORT_QUEUE=/d;/^KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS=/d;/^KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS=/d;/^KHITMEE_EDGE_FASTPATH_BIN_FIRST=/d;/^KHITMEE_DB_POOL_MAX=/d;/^KHITMEE_SCHEDULER_ENABLED=/d;/^KHITMEE_SCHEDULER_SERVICE_ENABLED=/d' "$DOCKER_DIR/.env"
printf 'PERF_HTTP_PORT=%s
PERF_EDGE_PORT=%s
COMPOSE_PROJECT_NAME=%s
KHITMEE_STOCK_LOCK_PROTOCOL=%s
KHITMEE_DB_POOL_MAX=2
KHITMEE_ORACLE_REPORT_PERMITS=1
KHITMEE_ORACLE_REPORT_QUEUE=1
KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS=30
KHITMEE_ORACLE_STOCK_WRITE_PERMITS=%s
KHITMEE_ORACLE_STOCK_WRITE_QUEUE=8
KHITMEE_ORACLE_STOCK_WRITE_QUEUE_TIMEOUT_SECS=30
KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS=5
KHITMEE_EDGE_FASTPATH_BIN_FIRST=%s
KHITMEE_SCHEDULER_ENABLED=%s
KHITMEE_SCHEDULER_SERVICE_ENABLED=%s
' "$HTTP_PORT" "$EDGE_PORT" "$PROJECT" "$LOCK_PROTOCOL" "$STOCK_WRITE_PERMITS" "$FASTPATH_BIN_FIRST" "$EMBEDDED_SCHEDULER" "$SCHEDULER_SERVICE" >> "$DOCKER_DIR/.env"
echo "arm=$ARM edge_binary=$EDGE_BINARY lock_protocol=$LOCK_PROTOCOL stock_write_permits=$STOCK_WRITE_PERMITS fastpath_bin_first=$FASTPATH_BIN_FIRST savedocs_route=$SAVEDOCS_ROUTE embedded_scheduler=$EMBEDDED_SCHEDULER scheduler_service=$SCHEDULER_SERVICE"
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
  while (( elapsed < 180 )); do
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

echo "Starting private $PROJECT"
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

missing_table="$(compose exec -T -w /home/frappe/frappe-bench/sites backend /home/frappe/frappe-bench/env/bin/python - "$SITE" <<"PY" 2>/dev/null | tail -n 1 | tr -d '\r'
import sys
import frappe
frappe.init(site=sys.argv[1], sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
try:
    print(0 if frappe.db.sql("SHOW TABLES LIKE 'tabKhitmee Sale Posting Request'") else 1)
finally:
    frappe.destroy()
PY
)"
if [[ "$missing_table" != "0" ]]; then
  echo "Running bench migrate for current khitmee_ops schema with temporary setup memory"
  docker update --memory 536870912 "$PROJECT-backend-1" >/dev/null 2>&1 || true
  migrate_rc=0
  compose exec -T backend bench --site "$SITE" migrate < /dev/null || migrate_rc=$?
  docker update --memory 268435456 "$PROJECT-backend-1" >/dev/null 2>&1 || true
  if [[ "$migrate_rc" != 0 ]]; then
    exit "$migrate_rc"
  fi
fi

echo "Ensuring khitmee_ops indexes/settings"
compose exec -T -w /home/frappe/frappe-bench/sites backend /home/frappe/frappe-bench/env/bin/python - "$SITE" <<"PY" >/dev/null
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
PY

echo "Granting seasonal manager roles"
MANAGERS="$(python3 - <<'PY'
import json
p='/srv/khitmee-lab/operator/year-actors/8f17a82b728ccb5b5720c805ac84f0e0986fd497b204652e782296ee2b81e20a/seasonal-actor-env.json'
d=json.load(open(p))
print(json.dumps([d[k] for k in ('SEASONAL_MANAGER_WAREHOUSE_USER','SEASONAL_MANAGER_MONTHLY_USER','SEASONAL_MANAGER_DETAIL_USER','SEASONAL_MANAGER_EXPORT_USER')]))
PY
)"
ADMIN_PASSWORD_VALUE="$(sed -n 's/^ADMIN_PASSWORD=//p' "$DOCKER_DIR/.env" | tail -n 1 | tr -d '\r')"
compose exec -T -e MANAGER_EMAILS="$MANAGERS" -e PEAKRAM_ADMIN_PASSWORD="$ADMIN_PASSWORD_VALUE" -w /home/frappe/frappe-bench/sites backend /home/frappe/frappe-bench/env/bin/python - "$SITE" <<"PY" >/dev/null
import json, os, sys
import frappe
from frappe.utils.password import update_password
frappe.init(site=sys.argv[1], sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
try:
    for email in json.loads(os.environ["MANAGER_EMAILS"]):
        frappe.get_doc("User", email).add_roles("Accounts User", "Accounts Manager")
    if os.environ.get("PEAKRAM_ADMIN_PASSWORD"):
        update_password("Administrator", os.environ["PEAKRAM_ADMIN_PASSWORD"], logout_all_sessions=True)
    frappe.db.commit()
finally:
    frappe.destroy()
PY

echo "Ensuring inventory-valid opening stock"
REPLENISH_JSON="$ROOT/runs/replenish-${ARM}-$(date -u +%Y%m%dT%H%M%SZ).json"
docker update --memory 536870912 "$PROJECT-backend-1" >/dev/null 2>&1 || true
replenish_rc=0
compose exec -T -e PYTHONDONTWRITEBYTECODE=1 -w /home/frappe/frappe-bench/sites backend /home/frappe/frappe-bench/env/bin/python - --apply --site "$SITE" --manifest /home/frappe/frappe-bench/sites/bench-loadtest.localhost/private/files/seed_manifest.json --min-hub-hot-qty 1500 --hub-hot-rank 100000 --min-shop-hot-qty 400 --shop-hot-rank 100000 < "$REPO/perf-suite/seeder/replenish_stock.py" > "$REPLENISH_JSON" || replenish_rc=$?
docker update --memory 268435456 "$PROJECT-backend-1" >/dev/null 2>&1 || true
if [[ "$replenish_rc" != 0 ]]; then
  echo "inventory replenishment failed rc=$replenish_rc; see $REPLENISH_JSON" >&2
  exit 1
fi
python3 - "$REPLENISH_JSON" <<'PY_SUMMARY'
import json, sys
payload=json.load(open(sys.argv[1]))
print('inventory_replenishment applied=%s deficits=%s vouchers=%s' % (payload.get('applied'), payload.get('total_deficits'), payload.get('voucher_count', 0)))
PY_SUMMARY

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
  compose logs --tail 80 backend khitmee-edge frontend >&2 || true
  exit 1
fi

echo "PRIVATE_STACK_READY http=http://127.0.0.1:$HTTP_PORT edge=http://127.0.0.1:$EDGE_PORT"
