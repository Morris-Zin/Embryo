#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
umask 077
state="${HOME}/.local/state/embryo-reliability"
mkdir -p "$state"
test -f "$state/key" || openssl rand 32 > "$state/key"
backend=khitmee-perf-backend-1
test "$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project"}}' "$backend")" = khitmee-perf
for volume in perf-db-data perf-sites; do
  test "$(docker volume inspect -f '{{index .Labels "com.docker.compose.project"}}' "$volume")" = khitmee-perf
  if docker volume inspect "reliability-$volume" >/dev/null 2>&1 ||
     docker volume inspect "reliability-stock-template-$volume" >/dev/null 2>&1; then
    echo "Refusing to overwrite existing reliability-$volume" >&2
    exit 1
  fi
done
docker cp employees.py "$backend:/tmp/employees.py"
docker exec -i -w /home/frappe/frappe-bench/sites "$backend" /home/frappe/frappe-bench/env/bin/python /tmp/employees.py < "$state/key"
compose=(docker compose --env-file ../docker/.env -f ../docker/compose.base.yaml -f ../docker/profile-4gb.yaml)
"${compose[@]}" -p khitmee-perf stop -t 15
for volume in perf-db-data perf-sites; do
  for prefix in reliability reliability-stock-template; do
    docker volume create "$prefix-$volume"
    docker run --rm -v "$volume:/seed:ro" -v "$prefix-$volume:/oracle" python:3.12-slim cp -a /seed/. /oracle/
  done
done
PERF_HTTP_PORT=18087 "${compose[@]}" -p reliability-oracle -f oracle.yaml up -d
docker exec reliability-oracle-backend-1 bench --site bench-loadtest.localhost list-apps
