#!/usr/bin/env bash
set -euo pipefail
umask 077
lane=${1:-all}
case "$lane" in all|books|cashier) ;; *) echo 'expected all, books, or cashier' >&2; exit 2 ;; esac
root=$(cd -- "$(dirname -- "$0")/../../.." && pwd)
source_bench=khitmee-verify-bench-1
[[ $(docker inspect -f '{{index .Config.Labels "com.docker.compose.project"}}' "$source_bench") == khitmee-verify ]]
stage=$(mktemp -d /tmp/verify-pilot-XXXXXXXX)
id=${stage##*/}
id=${id,,}
site=$id.localhost
echo "Private drill: $id"
frappe_image=$(docker inspect -f '{{.Config.Image}}' "$source_bench")
db_image=$(docker inspect -f '{{.Config.Image}}' khitmee-verify-db-1)
redis_image=$(docker inspect -f '{{.Config.Image}}' khitmee-verify-redis-queue-1)
[[ $frappe_image == *@sha256:* && $db_image == *@sha256:* && $redis_image == *@sha256:* ]]
dbpw=$(openssl rand -hex 24)
rootpw=$(openssl rand -hex 24)
printf 'MARIADB_DATABASE=verify_e1\nMARIADB_USER=verify_e1\nMARIADB_PASSWORD=%s\nMARIADB_ROOT_PASSWORD=%s\n' "$dbpw" "$rootpw" > "$stage/db.env"
printf '%s' "$dbpw" > "$stage/site.pw"
docker network create --internal "$id" >/dev/null
started=()
cleanup() {
  for container in "${started[@]}"; do docker stop -t 2 "$container" >/dev/null 2>&1 || true; done
  docker network rm "$id" >/dev/null 2>&1 || true
  rm -f "$stage/db.env" "$stage/site.pw" "$stage/template.sql.gz" "$stage/import.sql" "$stage/probe.py"
  rmdir "$stage"
}
trap cleanup EXIT
start() {
  local role=$1
  shift
  docker run -d --rm --name "$id-$role" --network "$id" --network-alias "$role" "$@" >/dev/null
  started+=("$id-$role")
}
start db --env-file "$stage/db.env" --memory=640m "$db_image" --innodb-buffer-pool-size=128M --character-set-server=utf8mb4 --collation-server=utf8mb4_unicode_ci
start redis-cache --memory=64m "$redis_image"
start redis-queue --memory=64m "$redis_image"
for ((i=0;i<90;i++)); do
  if docker exec "$id-db" healthcheck.sh --connect --innodb_initialized >/dev/null 2>&1; then break; fi
  sleep 1
done
sql=(docker exec -i "$id-db" sh -ec 'exec mariadb --protocol=socket -uroot -p"$MARIADB_ROOT_PASSWORD" -N verify_e1')
[[ $("${sql[@]}" <<< "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema=DATABASE()") == 0 ]]
bench=/home/frappe/frappe-bench
template="$bench/sites/.verify/template.sql.gz"
docker cp "$source_bench:$template" "$stage/template.sql.gz"
[[ $(sha256sum "$stage/template.sql.gz" | cut -d' ' -f1) == "$(docker exec "$source_bench" sha256sum "$template" | cut -d' ' -f1)" ]]
gzip -dc "$stage/template.sql.gz" | LC_ALL=C sed -E 's/DEFINER=`verify_e1`@`[^`]*`/DEFINER=`verify_e1`@`%`/g' >"$stage/import.sql"
docker cp "$stage/import.sql" "$id-db:/tmp/pilot-import.sql"
[[ $(sha256sum "$stage/import.sql" | cut -d' ' -f1) == "$(docker exec "$id-db" sha256sum /tmp/pilot-import.sql | cut -d' ' -f1)" ]]
docker exec "$id-db" sh -ec 'mariadb --protocol=socket -uroot -p"$MARIADB_ROOT_PASSWORD" verify_e1 </tmp/pilot-import.sql 2>/tmp/pilot-import.err ||
  { sed -n "/^ERROR [0-9]/s/:.*/: private template import failed/p" /tmp/pilot-import.err >&2; exit 1; }'
common=(-e "PILOT_SITE=$site" -e "PYTHONPATH=$bench/apps/khitmee_ops:$bench/tools" -e PYTHONDONTWRITEBYTECODE=1
  -v "$root/apps/khitmee_ops:$bench/apps/khitmee_ops:ro" -v "$root/tools:$bench/tools:ro")
start bench "${common[@]}" -v "$bench/sites" --memory=512m "$frappe_image" sleep infinity
docker exec -i "$id-bench" env/bin/python -c '
import json,os,sys
from pathlib import Path
d=Path("sites"); s=d/os.environ["PILOT_SITE"]; s.mkdir()
for folder in ("private/files","public/files","logs","locks"): (s/folder).mkdir(parents=True)
(d/"apps.txt").write_text("frappe\nerpnext\nkhitmee_ops\n")
(d/"common_site_config.json").write_text(json.dumps(dict(db_host="db",db_port=3306,redis_cache="redis://redis-cache:6379",redis_queue="redis://redis-queue:6379",redis_socketio="redis://redis-queue:6379",bench_id=s.name,workers={"sale-posting":{"timeout":120}},scheduler_tick_interval=5)))
config=s/"site_config.json"; config.write_text(json.dumps(dict(db_type="mariadb",db_name="verify_e1",db_password=sys.stdin.read(),khitmee_background_sales=1))); config.chmod(0o600)' < "$stage/site.pw"
case_step() {
  docker exec -w "$bench/sites" "$id-bench" "$bench/env/bin/python" "$bench/tools/verify/bench/${2:-worker_pilot_case}.py" "$site" "$1"
}
worker() {
  local role=$1 cap=$2
  shift 2
  start "$role" --volumes-from "$id-bench" -e "PYTHONPATH=$bench/apps/khitmee_ops:$bench/tools" \
    -e PYTHONDONTWRITEBYTECODE=1 --memory="$cap" "$frappe_image" bench "$@"
}
case_step seed
if [[ $lane == all ]]; then
  case_step accept worker_faults
  death=0
  case_step die worker_faults || death=$?
  [[ $death == 86 ]]
  case_step check worker_faults
fi
worker sale-posting 256m worker --queue sale-posting
if [[ $lane == all ]]; then
  case_step lost
  case_step pending
fi
worker queue 256m worker --queue short,default,long
worker scheduler 96m schedule
if [[ $lane == all ]]; then
  case_step recover
  case_step normal
  case_step confirm
  case_step race worker_faults
fi
if [[ $lane != cashier ]]; then
  case_step books worker_faults
fi
if [[ $lane != books ]]; then
  web=(--volumes-from "$id-bench" -e "PYTHONPATH=$bench/apps/khitmee_ops" -e PYTHONDONTWRITEBYTECODE=1)
  gunicorn=("$bench/env/bin/gunicorn" "--chdir=$bench/sites" --bind=0.0.0.0:8000 --workers=1
    --preload --worker-tmp-dir=/dev/shm --timeout=120 frappe.app:application)
  start backend "${web[@]}" --memory=224m "$frappe_image" "${gunicorn[@]}" --worker-class=sync
  start cashier "${web[@]}" --memory=416m "$frappe_image" "${gunicorn[@]}" --threads=3 --worker-class=gthread
  start websocket "${web[@]}" --memory=72m -e NODE_OPTIONS=--max-old-space-size=56 "$frappe_image" node "$bench/apps/frappe/socketio.js"
  start frontend --volumes-from "$id-bench:ro" --memory=24m --entrypoint bash \
    -v "$root/perf-suite/docker/nginx-guest.conf:/etc/nginx/nginx.conf:ro" \
    -v "$root/perf-suite/docker/nginx-frappe-guest.conf.template:/templates/nginx/frappe.conf.template:ro" \
    -v "$root/perf-suite/scripts/guest_nginx_entrypoint.sh:/opt/khitmee/guest_nginx_entrypoint.sh:ro" \
    -e BACKEND=backend:8000 -e SOCKETIO=websocket:9000 -e "FRAPPE_SITE_NAME_HEADER=$site" \
    -e NGINX_LISTEN_PORT=8080 -e TRUST_UPSTREAM_FORWARDED_PROTO=off -e UPSTREAM_REAL_IP_ADDRESS=127.0.0.1 \
    -e UPSTREAM_REAL_IP_RECURSIVE=off -e UPSTREAM_REAL_IP_HEADER=X-Forwarded-For \
    -e PROXY_READ_TIMEOUT=120 -e CLIENT_MAX_BODY_SIZE=50m "$frappe_image" /opt/khitmee/guest_nginx_entrypoint.sh
  case_step cashier worker_faults
fi
for role in sale-posting queue scheduler; do
  [[ $(docker inspect -f '{{.State.Running}} {{.State.OOMKilled}}' "$id-$role") == 'true false' ]]
done
sed -n "/<<'PY_WORKER_PROBE'/,/^PY_WORKER_PROBE$/{ /<<'PY_WORKER_PROBE'/d; /^PY_WORKER_PROBE$/d; p; }" \
  "$root/perf-suite/scripts/up.sh" > "$stage/probe.py"
[[ -s $stage/probe.py ]]
docker exec -i -w "$bench/sites" "$id-bench" "$bench/env/bin/python" - "$site" < "$stage/probe.py"
echo "PASS: worker drill ($lane) on private clone"
