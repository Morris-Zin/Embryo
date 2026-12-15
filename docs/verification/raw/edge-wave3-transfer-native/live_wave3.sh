#!/usr/bin/env bash
set -euo pipefail

phase="${1:-all}"
repo=/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-4d6386a5-244efed02375fefe
out=/srv/khitmee-w3-transfer
results="$out/results"
bindir="$out/bin"
mkdir -p "$results"
chmod 777 "$out" "$results" 2>/dev/null || true

candidate_container=khitmee-w3-transfer-edge-candidate
baseline_container=khitmee-w3-transfer-edge-wave2
candidate_alias=w3-transfer-candidate
baseline_alias=w3-transfer-wave2
label_key=khitmee-wave3-worker
label_value=transfer-native

cleanup() {
  for name in "$candidate_container" "$baseline_container"; do
    if docker ps -a --format '{{.Names}}' | grep -Fxq "$name"; then
      docker stop "$name" >/dev/null 2>&1 || true
    fi
  done
}
trap cleanup EXIT

remove_existing_if_ours() {
  local name=$1 label=''
  if docker ps -a --format '{{.Names}}' | grep -Fxq "$name"; then
    label=$(docker inspect -f "{{ index .Config.Labels \"$label_key\" }}" "$name" 2>/dev/null || true)
    if [ "$label" != "$label_value" ]; then
      echo "refusing to remove foreign container $name" >&2
      exit 2
    fi
    docker rm -f "$name" >/dev/null
  fi
}

start_edge() {
  local name=$1 alias=$2 port=$3 binary=$4
  remove_existing_if_ours "$name"
  docker run -d \
    --name "$name" \
    --label "$label_key=$label_value" \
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

wait_edge() {
  local port=$1 name=$2 body='' ok=0
  for _ in $(seq 1 100); do
    body=$(curl -fsS --max-time 2 "http://127.0.0.1:${port}/healthz" 2>/dev/null || true)
    if printf '%s' "$body" | grep -q '"db_ok":true'; then
      echo "$name healthy on $port"
      return 0
    fi
    sleep 0.25
  done
  echo "$name did not become healthy" >&2
  docker logs "$name" --tail 100 >&2 || true
  return 3
}

start_edges() {
  start_edge "$candidate_container" "$candidate_alias" 18193 "$bindir/khitmee-edge-w3"
  start_edge "$baseline_container" "$baseline_alias" 18194 "$bindir/khitmee-edge-wave2"
  wait_edge 18193 "$candidate_container"
  wait_edge 18194 "$baseline_container"
  echo "candidate_sha256=$(sha256sum "$bindir/khitmee-edge-w3" | awk '{print $1}')"
  echo "baseline_sha256=$(sha256sum "$bindir/khitmee-edge-wave2" | awk '{print $1}')"
  echo "candidate_container_sha256=$(docker exec "$candidate_container" sha256sum /opt/edge | awk '{print $1}')"
  echo "baseline_container_sha256=$(docker exec "$baseline_container" sha256sum /opt/edge | awk '{print $1}')"
}

run_diff_matrix() {
  local seed lines json_out stdout rc=0
  local seed_list="${1:-42 43 44}"
  local line_list="${2:-3 20 50 200}"
  for seed in $seed_list; do
    for lines in $line_list; do
      json_out="$results/rust-oracle-diff-s${seed}-t${lines}.json"
      stdout="$results/rust-oracle-diff-s${seed}-t${lines}.stdout.txt"
      echo "rust_oracle_diff seed=$seed transfer_lines=$lines"
      if python3 "$repo/tools/rust_oracle_diff.py" \
        --mode rollback \
        --sections voucher \
        --sizes 3 \
        --transfer-lines "$lines" \
        --seed "$seed" \
        --edge-url "http://$candidate_alias:8088" \
        --parity-token khitmee-local-parity \
        --require-rust-handled \
        --json-out "$json_out" \
        >"$stdout" 2>&1; then
        echo "  pass"
      else
        rc=$?
        echo "  FAIL rc=$rc; tail follows" >&2
        tail -80 "$stdout" >&2 || true
        return "$rc"
      fi
    done
  done
}

run_perf_parity() {
  echo "perf_parity voucher"
  python3 "$repo/tools/perf_parity.py" --require-db --only voucher \
    >"$results/perf-parity-voucher.stdout.txt" 2>&1
  echo "  pass"
}

run_abba() {
  echo "abba latency: acquiring heavy lock only for timed window"
  exec 9>/tmp/khitmee-wave2-heavy.lock
  flock 9
  set +e
  docker run --rm -i \
    --network khitmee-perf_default \
    --volumes-from khitmee-perf-backend-1 \
    -v "$repo/tools:/opt/khitmee-tools:ro" \
    -v "$repo/tmp-wave3:/opt/khitmee-w3:ro" \
    -v "$results:/opt/khitmee-out:rw" \
    --memory 1536m --memory-swap 1536m \
    -w /home/frappe/frappe-bench/sites \
    -e PYTHONDONTWRITEBYTECODE=1 \
    -e PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops:/opt/khitmee-tools \
    --entrypoint /home/frappe/frappe-bench/env/bin/python \
    frappe/erpnext:v16.60.0 \
    /opt/khitmee-w3/measure_transfer_abba.py \
    --seeds 43 42 \
    --line-counts 20 200 \
    --iterations 4 \
    --warmups 2 \
    --proxy-iterations 8 \
    --baseline-edge-url "http://$baseline_alias:8088" \
    --candidate-edge-url "http://$candidate_alias:8088" \
    --json-out /opt/khitmee-out/transfer-abba.json \
    >"$results/transfer-abba.stdout.txt" 2>&1
  rc=$?
  set -e
  flock -u 9
  exec 9>&-
  if [ "$rc" -ne 0 ]; then
    echo "abba FAIL rc=$rc; tail follows" >&2
    tail -80 "$results/transfer-abba.stdout.txt" >&2 || true
    return "$rc"
  fi
  echo "  pass"
}

case "$phase" in
  diff)
    start_edges
    run_diff_matrix
    ;;
  diff-smoke)
    start_edges
    run_diff_matrix 42 3
    ;;
  perf)
    run_perf_parity
    ;;
  abba)
    start_edges
    run_abba
    ;;
  all)
    start_edges
    run_diff_matrix
    run_perf_parity
    run_abba
    ;;
  *)
    echo "usage: $0 [diff|perf|abba|all]" >&2
    exit 2
    ;;
esac

echo "live_wave3 phase=$phase complete"
