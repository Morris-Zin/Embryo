#!/usr/bin/env bash
set -Eeuo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
printf 'teardown_start %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
docker ps -a --filter 'name=khitmee-s471' --format '{{.Names}} {{.Status}}' 2>/dev/null || true
"$SCRIPT_DIR/stop_stack.sh" || true
docker volume rm -f s471-db-data s471-sites s471-redis-queue-data khitmee-s471-serial_s471-db-sock khitmee-s471-serial_s471-edge-sock >/dev/null 2>&1 || true
printf 'containers_after\n'
docker ps -a --filter 'name=khitmee-s471' --format '{{.Names}} {{.Status}}' 2>/dev/null || true
printf 'volumes_after\n'
docker volume ls --format '{{.Name}}' 2>/dev/null | grep -E '^(s471-|khitmee-s471)' || true
printf 'teardown_end %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
