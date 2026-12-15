#!/usr/bin/env bash
set -Eeuo pipefail
ROOT=/srv/khitmee-w4-throughput
printf 'teardown_start %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
printf 'containers_before\n'
docker ps -a --filter 'name=khitmee-w4' --format '{{.Names}} {{.Status}}' 2>/dev/null || true
printf 'volumes_before\n'
docker volume ls --format '{{.Name}}' 2>/dev/null | grep -E '^(w4t|khitmee-w4|edge-w4-throughput)' || true
"$ROOT/stop_stack.sh" || true
docker volume rm -f w4t-db-data w4t-sites w4t-redis-queue-data edge-w4-throughput-rust-target khitmee-w4-throughput_w4t-db-sock khitmee-w4-throughput_w4t-edge-sock khitmee-w4t_perf-db-sock khitmee-w4t_perf-edge-sock >/dev/null 2>&1 || true
systemctl stop khitmeew4throughput.slice >/dev/null 2>&1 || true
systemctl revert khitmeew4throughput.slice >/dev/null 2>&1 || true
rm -f /etc/systemd/system/khitmeew4throughput.slice
systemctl daemon-reload
printf 'containers_after\n'
docker ps -a --filter 'name=khitmee-w4' --format '{{.Names}} {{.Status}}' 2>/dev/null || true
printf 'volumes_after\n'
docker volume ls --format '{{.Name}}' 2>/dev/null | grep -E '^(w4t|khitmee-w4|edge-w4-throughput)' || true
printf 'slice_after\n'
systemctl status khitmeew4throughput.slice --no-pager 2>&1 | head -5 || true
printf 'teardown_end %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
printf 'wave4 private stack and volumes removed\n'
