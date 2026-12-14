#!/usr/bin/env bash
set -Eeuo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
PRISTINE="${S471_PRISTINE_SOURCE:-/srv/khitmee-w3-cashier/pristine-inventory}"
"$SCRIPT_DIR/stop_stack.sh" || true
for volume in s471-db-data s471-sites s471-redis-queue-data; do
  docker volume create --label com.docker.compose.project=khitmee-s471-serial "$volume" >/dev/null
done
clear_volume() {
  local mountpoint="$1"
  [[ -d "$mountpoint" ]] || { echo "missing volume mountpoint $mountpoint" >&2; exit 1; }
  find "$mountpoint" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
}
copy_volume() {
  local source_dir="$1" mountpoint="$2"
  [[ -d "$source_dir" ]] || { echo "missing pristine source $source_dir" >&2; exit 1; }
  clear_volume "$mountpoint"
  cp -a "$source_dir/." "$mountpoint/"
}
copy_volume "$PRISTINE/db" /var/lib/docker/volumes/s471-db-data/_data
copy_volume "$PRISTINE/sites" /var/lib/docker/volumes/s471-sites/_data
copy_volume "$PRISTINE/redis-queue" /var/lib/docker/volumes/s471-redis-queue-data/_data
chown 1000:0 /var/lib/docker/volumes/s471-sites/_data
"$SCRIPT_DIR/start_stack.sh"
