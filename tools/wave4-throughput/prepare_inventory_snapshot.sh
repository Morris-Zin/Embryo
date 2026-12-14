#!/usr/bin/env bash
set -Eeuo pipefail
ROOT=/srv/khitmee-w4-throughput
"$ROOT/ensure_slice.sh"
"$ROOT/ensure_volumes.sh"
mkdir -p "$ROOT/pristine-inventory"
PRISTINE_SOURCE=/srv/khitmee-w2-throughput/pristine "$ROOT/reset_pristine.sh" baseline
"$ROOT/stop_stack.sh"
for pair in 'db w4t-db-data' 'sites w4t-sites' 'redis-queue w4t-redis-queue-data'; do
  set -- $pair
  logical="$1"; volume="$2"
  src="/var/lib/docker/volumes/$volume/_data"
  dst="$ROOT/pristine-inventory/$logical"
  [[ -d "$src" ]] || { echo "missing $src" >&2; exit 1; }
  rm -rf "$dst"
  mkdir -p "$dst"
  cp -a "$src/." "$dst/"
done
cat > "$ROOT/pristine-inventory/METADATA.json" <<EOF
{"created_utc":"$(date -u +%FT%TZ)","source":"wave2 pristine plus committed replenish_stock.py opening Material Receipts","stock_floors":{"distribution":1500,"retail":400,"rank":"all manifest items"}}
EOF
echo inventory-snapshot-complete
