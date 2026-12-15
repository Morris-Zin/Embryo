#!/usr/bin/env bash
set -Eeuo pipefail
ROOT=/srv/khitmee-w4-throughput
"$ROOT/stop_stack.sh"
clear_volume() {
  local mountpoint="$1"
  [[ -d "$mountpoint" ]] || { echo "missing volume mountpoint $mountpoint" >&2; exit 1; }
  find "$mountpoint" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
}
copy_volume() {
  local source_dir="$1" mountpoint="$2"
  clear_volume "$mountpoint"
  cp -a "$source_dir/." "$mountpoint/"
}
copy_volume "${PRISTINE_SOURCE:-/srv/khitmee-w4-throughput/pristine-inventory}/db" /var/lib/docker/volumes/w4t-db-data/_data
copy_volume "${PRISTINE_SOURCE:-/srv/khitmee-w4-throughput/pristine-inventory}/sites" /var/lib/docker/volumes/w4t-sites/_data
copy_volume "${PRISTINE_SOURCE:-/srv/khitmee-w4-throughput/pristine-inventory}/redis-queue" /var/lib/docker/volumes/w4t-redis-queue-data/_data
chown 1000:0 /var/lib/docker/volumes/w4t-sites/_data
"$ROOT/start_stack.sh" "${1:-baseline}"
