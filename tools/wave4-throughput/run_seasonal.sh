#!/usr/bin/env bash
set -Eeuo pipefail
if (($# < 2)); then
  echo "usage: $0 TARGET_VOUCHERS_PER_MINUTE LABEL [DURATION]" >&2
  exit 2
fi
TARGET_RATE="$1"
LABEL="$2"
DURATION="${3:-10m}"
REPO="${W4_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-a77c299b-68e30c530b8bf360}"
ACTORS="/srv/khitmee-lab/operator/year-actors/8f17a82b728ccb5b5720c805ac84f0e0986fd497b204652e782296ee2b81e20a/seasonal-actor-env.json"
MANIFEST="/srv/khitmee-lab/operator/year-actors/8f17a82b728ccb5b5720c805ac84f0e0986fd497b204652e782296ee2b81e20a/seed_manifest.json"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
RUN_ID="w4t-${LABEL}-r${TARGET_RATE}-${STAMP}"
REGULAR="$(python3 - "$TARGET_RATE" <<'PY'
import sys
rate=float(sys.argv[1])
value=rate*88.0/100.0
print(str(int(value)) if value.is_integer() else f"{value:.6f}".rstrip('0').rstrip('.'))
PY
)"
ENV_EXPORTS="$(mktemp)"
chmod 600 "$ENV_EXPORTS"
python3 - "$ACTORS" >"$ENV_EXPORTS" <<'PY'
import json, shlex, sys
allowed={"PERF_USER","PERF_PASSWORD","SEASONAL_MANAGER_WAREHOUSE_USER","SEASONAL_MANAGER_WAREHOUSE_PASSWORD","SEASONAL_MANAGER_MONTHLY_USER","SEASONAL_MANAGER_MONTHLY_PASSWORD","SEASONAL_MANAGER_DETAIL_USER","SEASONAL_MANAGER_DETAIL_PASSWORD","SEASONAL_MANAGER_EXPORT_USER","SEASONAL_MANAGER_EXPORT_PASSWORD"}
data=json.load(open(sys.argv[1], encoding='utf-8'))
missing=sorted(allowed-set(data))
if missing:
    raise SystemExit('actor environment missing keys: '+','.join(missing))
for key in sorted(allowed):
    print(f"{key}={shlex.quote(str(data[key]))}")
PY
set -a
. "$ENV_EXPORTS"
set +a
rm -f "$ENV_EXPORTS"
export RUN_ID
export TARGET_URL="http://127.0.0.1:39186"
export SITE_NAME="bench-loadtest.localhost"
export COMPOSE_PROJECT_NAME="khitmee-w4-throughput"
export PERF_DOCKER_DIR="/srv/khitmee-w4-throughput/docker"
export SEASONAL_PREAUTHENTICATE_ACTORS="${SEASONAL_PREAUTHENTICATE_ACTORS:-1}"
export SEASONAL_VOUCHER_PREALLOCATED_VUS="${SEASONAL_VOUCHER_PREALLOCATED_VUS:-16}"
export SEASONAL_SEARCH_PREALLOCATED_VUS="${SEASONAL_SEARCH_PREALLOCATED_VUS:-4}"
export K6_RUNTIME=docker
export K6_NETWORK="khitmee-w4-throughput_default"
export STATS_COLLECTOR="/srv/khitmee-w4-throughput/stats-collector.sh"
export STATS_INTERVAL_SECONDS=2
export MEMORY_BUDGET_GB=2
export SEED_MANIFEST_PATH="$MANIFEST"
export SEASONAL_PROFILE=acceptance
export SEASONAL_SEED="${SEASONAL_SEED:-w2-cashier-throughput-v1}"
export SEASONAL_BASELINE_ONLY=1
export SEASONAL_BASELINE_DURATION="$DURATION"
export SEASONAL_REGULAR_VOUCHERS_PER_MINUTE="$REGULAR"
export SEASONAL_ENABLE_MANAGERS="${SEASONAL_ENABLE_MANAGERS:-0}"
export SEASONAL_ENABLE_EXPORT="${SEASONAL_ENABLE_EXPORT:-0}"
export REPORT_TO_DATE="2026-11-26"
export REPORT_FROM_DATE="2026-01-01"
export EXPORT_FROM_DATE="2025-11-27"
export SEASONAL_EXPORT_TIMEOUT_SECONDS="${SEASONAL_EXPORT_TIMEOUT_SECONDS:-3500}"
ATTR_OUT="/srv/khitmee-w4-throughput/runs/${RUN_ID}-engine-attribution.jsonl"
python3 -B /srv/khitmee-w4-throughput/engine_attribution.py   --output "$ATTR_OUT"   --docker-dir "$PERF_DOCKER_DIR"   --compose-project "$COMPOSE_PROJECT_NAME"   --edge-url "http://127.0.0.1:39188/metrics"   --interval 2.0 &
ATTR_PID=$!
LOCK_PID=""
if [[ "${W4_LOCKPROBE:-0}" == "1" ]]; then
  LOCK_OUT="/srv/khitmee-w4-throughput/runs/${RUN_ID}-lockprobe.jsonl"
  python3 /srv/khitmee-w4-throughput/lock_probe.py "$LOCK_OUT" "$COMPOSE_PROJECT_NAME" "$PERF_DOCKER_DIR" >/dev/null 2>&1 &
  LOCK_PID=$!
fi
stop_attr() {
  kill "$ATTR_PID" $LOCK_PID >/dev/null 2>&1 || true
  wait "$ATTR_PID" $LOCK_PID >/dev/null 2>&1 || true
}
trap stop_attr EXIT
cd "$REPO"
DRIVER_LOG="/srv/khitmee-w4-throughput/runs/${RUN_ID}-driver.log"
echo "seasonal run $RUN_ID target_rate=$TARGET_RATE regular_rate=$REGULAR duration=$DURATION"
exec 9>/tmp/khitmee-wave2-heavy.lock
flock -x 9
printf 'lock_acquired %s run_id=%s\n' "$(date -u +%FT%TZ)" "$RUN_ID" >> /srv/khitmee-w4-throughput/runs/lock-sequence.log
set +e
bash perf-suite/k6/run_k6.sh seasonal >"$DRIVER_LOG" 2>&1 &
runner_pid=$!
lock_released=0
while kill -0 "$runner_pid" 2>/dev/null; do
  if grep -q 'Running independent seasonal database verifier' "$DRIVER_LOG" 2>/dev/null; then
    flock -u 9
    lock_released=1
    printf 'lock_release verifier_start %s run_id=%s\n' "$(date -u +%FT%TZ)" "$RUN_ID" >> /srv/khitmee-w4-throughput/runs/lock-sequence.log
    break
  fi
  sleep 0.2
done
wait "$runner_pid"
rc=$?
if [[ "$lock_released" != "1" ]]; then
  flock -u 9
  printf 'lock_release runner_exit %s run_id=%s rc=%s\n' "$(date -u +%FT%TZ)" "$RUN_ID" "$rc" >> /srv/khitmee-w4-throughput/runs/lock-sequence.log
fi
exec 9>&-
set -e
cat "$DRIVER_LOG"
stop_attr
trap - EXIT
echo "engine attribution: $ATTR_OUT"
exit "$rc"
