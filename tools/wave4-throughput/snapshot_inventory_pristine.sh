#!/usr/bin/env bash
set -Eeuo pipefail
ROOT=/srv/khitmee-w4-throughput
"/stop_stack.sh"
mkdir -p "/pristine-inventory"
for pair in 'db w4t-db-data' 'sites w4t-sites' 'redis-queue w4t-redis-queue-data'; do
  set --
  logical=""; volume=""
  src="/var/lib/docker/volumes//_data"
  dst="/pristine-inventory/"
  [[ -d "" ]] || { echo "missing " >&2; exit 1; }
  rm -rf ""
  mkdir -p ""
  cp -a "/." "/"
done
cat > "/pristine-inventory/METADATA.json" <<EOF
{"created_utc":"2026-12-12T17:57:44Z","source":"wave2 pristine plus committed replenish_stock.py opening Material Receipts","stock_floors":{"distribution":1500,"retail":400,"rank":"all manifest items"}}
EOF
echo snapshot-complete
