#!/usr/bin/env bash
set -euo pipefail

repo=/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-30903884-b8be6a3d58935a89
out=/srv/khitmee-w2-large-transfer
avail=$(free -m | awk '/Mem:/ {print $7}')
echo "available:${avail}"
if [ "$avail" -lt 2500 ]; then
  echo "insufficient memory" >&2
  exit 2
fi

cleanup() {
  docker stop khitmee-w2-large-transfer-edge-guard khitmee-w2-large-transfer-edge-native >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker rm -f khitmee-w2-large-transfer-edge-guard khitmee-w2-large-transfer-edge-native >/dev/null 2>&1 || true

start_edge() {
  local name=$1 alias=$2 port=$3 binary=$4
  docker run -d \
    --name "$name" \
    --network khitmee-perf_default \
    --network-alias "$alias" \
    -p "127.0.0.1:${port}:8088" \
    --memory 128m --memory-swap 128m \
    --read-only --user 1000:1000 \
    -v khitmee-perf_perf-db-sock:/run/mysqld:rw \
    -v perf-sites:/home/frappe/frappe-bench/sites:ro \
    -v "$binary:/opt/edge:ro" \
    -e KHITMEE_EDGE_BIND=0.0.0.0:8088 \
    -e KHITMEE_SITE_NAME=bench-loadtest.localhost \
    -e KHITMEE_SITES_DIR=/home/frappe/frappe-bench/sites \
    -e KHITMEE_DB_SOCKET=/run/mysqld/mysqld.sock \
    -e KHITMEE_STOCK_LOCK_PROTOCOL=legacy \
    -e KHITMEE_ORACLE_URL=http://backend:8000 \
    -e KHITMEE_REDIS_URL=redis://redis-cache:6379/0 \
    -e KHITMEE_PARITY_TOKEN=khitmee-local-parity \
    -e KHITMEE_PARITY_INTERNAL_ENABLED=1 \
    -e KHITMEE_SCHEDULER_ENABLED=0 \
    -e KHITMEE_DB_POOL_MAX=2 \
    -e RUST_LOG=info \
    python:3.12-slim /opt/edge >/dev/null
}

start_edge khitmee-w2-large-transfer-edge-guard w2-large-transfer-guard 18191 "$out/bin/khitmee-edge-guard-eaca07fc"
start_edge khitmee-w2-large-transfer-edge-native w2-large-transfer-native 18192 "$out/bin/khitmee-edge-native-preguard"

for port in 18191 18192; do
  ok=0
  for _ in $(seq 1 80); do
    body=$(curl -fsS --max-time 2 "http://127.0.0.1:${port}/healthz" 2>/dev/null || true)
    if printf '%s' "$body" | grep -q '"db_ok":true'; then
      echo "edge-${port}-healthy"
      ok=1
      break
    fi
    sleep 0.25
  done
  if [ "$ok" != 1 ]; then
    echo "edge on ${port} did not become healthy" >&2
    exit 3
  fi
done

start=$(date +%s)
docker run --rm -i \
  --network khitmee-perf_default \
  --volumes-from khitmee-perf-backend-1 \
  -v "$repo/tools:/opt/khitmee-tools:ro" \
  -v "$repo/tmp-wave2:/opt/khitmee-out:rw" \
  --memory 1536m --memory-swap 1536m \
  -w /home/frappe/frappe-bench/sites \
  -e PYTHONDONTWRITEBYTECODE=1 \
  -e PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops:/opt/khitmee-tools \
  --entrypoint /home/frappe/frappe-bench/env/bin/python \
  frappe/erpnext:v16.60.0 \
  /opt/khitmee-tools/measure_transfer_fallback.py \
  --seeds 43 44 42 \
  --line-counts 20 50 200 \
  --iterations 8 \
  --warmups 2 \
  --proxy-iterations 8 \
  --json-out /opt/khitmee-out/cost-measurement.json \
  > "$repo/tmp-wave2/cost-measurement.stdout" \
  2> "$repo/tmp-wave2/cost-measurement.stderr"
rc=$?
echo "measurement_rc:${rc} seconds:$(( $(date +%s) - start ))"
exit "$rc"
