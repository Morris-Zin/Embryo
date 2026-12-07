#!/usr/bin/env bash
set -euo pipefail
umask 077
root=$(cd -- "$(dirname -- "$0")/../../.." && pwd)
old=${1:?old WSL release binary}
new=${2:?new WSL release binary}
output=${3:?fresh output directory}
[[ -x $old && -x $new && ! -e $output ]]
backend=khitmee-perf-backend-1
net=khitmee-perf_default
[[ $(docker inspect -f '{{index .Config.Labels "com.docker.compose.project"}}' "$backend") == khitmee-perf ]]
[[ $(docker network inspect -f '{{index .Labels "com.docker.compose.project"}}' "$net") == khitmee-perf ]]
mkdir "$output"
stage=$(mktemp -d /tmp/pr264-read-app.XXXXXXXX)
mkdir "$stage/old" "$stage/new"
git -C "$root" archive 8975a4ce:apps/khitmee_ops | tar -x -C "$stage/old"
tar -C "$root/apps/khitmee_ops" --exclude=__pycache__ -cf - . | tar -x -C "$stage/new"
chmod -R a+rX "$stage/old" "$stage/new"
prefix=pr264-pair-$(date +%s)
created=()
cleanup() {
  for container in "${created[@]}"; do docker stop -t 1 "$container" >/dev/null 2>&1 || true; done
}
trap cleanup EXIT
start() {
  local name=$prefix-$1; shift
  docker run --rm -d --name "$name" --network "$net" "$@" >/dev/null
  created+=("$name")
}
for arm in old new; do
  bin=$new; mode=1
  if [[ $arm == old ]]; then bin=$old; mode=0; fi
  start "$arm-rust" --memory=96m --read-only --user 1000:1000 --cap-drop ALL --security-opt no-new-privileges \
    -v "$bin:/opt/edge:ro" -v perf-sites:/home/frappe/frappe-bench/sites:ro \
    -e KHITMEE_SEARCH_ONLY="$mode" -e KHITMEE_DB_POOL_MAX=4 -e KHITMEE_SCHEDULER_ENABLED=0 \
    -e KHITMEE_PARITY_INTERNAL_ENABLED=0 -e KHITMEE_REDIS_URL=redis://redis-cache:6379/0 \
    python:3.12-slim /opt/edge
done
bench=/home/frappe/frappe-bench
for arm in stock-python new-python python-with-rust; do
  code=new
  opts=()
  if [[ $arm == stock-python ]]; then code=old; fi
  if [[ $arm == python-with-rust ]]; then
    opts+=(-e "KHITMEE_EDGE_URL=http://$prefix-new-rust:8088" -e KHITMEE_EDGE_SECTIONS=search
      -e KHITMEE_EDGE_SEARCH_PILOT=1 -e KHITMEE_EDGE_TIMEOUT=1)
  fi
  start "$arm" --memory=360m -v "perf-sites:$bench/sites" -v "$stage/$code:$bench/apps/khitmee_ops:ro" \
    -e "PYTHONPATH=$bench/apps/khitmee_ops" -e PYTHONDONTWRITEBYTECODE=1 "${opts[@]}" \
    "$(docker inspect -f '{{.Image}}' "$backend")" "$bench/env/bin/gunicorn" \
    --chdir="$bench/sites" --bind=0.0.0.0:8000 --workers=1 --threads=2 --worker-class=gthread --timeout=100 frappe.app:application
done
docker run --rm --network "$net" --memory=128m -v "$root/tools:/tools:ro" -v "$root/perf-suite/docker/.env:/fixture.env:ro" \
  -v "$(realpath "$output"):/evidence" -e PYTHONPATH=/tools -e PYTHONDONTWRITEBYTECODE=1 python:3.12-slim \
  python /tools/verify/bench/search_pilot_pair.py "$prefix" /evidence/search.json
sha256sum "$old" "$new" "$stage"/{old,new}/khitmee_ops/api/{search,edge_bridge}.py > "$output/inputs.sha256"
