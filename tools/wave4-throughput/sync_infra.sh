#!/usr/bin/env bash
set -Eeuo pipefail
REPO="${W4_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-a77c299b-68e30c530b8bf360}"
DOCKER_DIR="/srv/khitmee-w4-throughput/docker"
PROJECT="khitmee-w4-throughput"
ENV_SOURCE="${W4_ENV_SOURCE:-/srv/khitmee-w3-cashier/docker/.env}"
mkdir -p "$DOCKER_DIR"
cp "$REPO/perf-suite/docker/compose.base.yaml" "$DOCKER_DIR/compose.base.yaml"
cp "$REPO/perf-suite/docker/profile-2gb-radical.yaml" "$DOCKER_DIR/profile-2gb-radical.yaml"
cp "$REPO/perf-suite/docker/nginx-radical.conf.template" "$DOCKER_DIR/nginx-radical.conf.template"
cp "$REPO/perf-suite/docker/nginx-guest.conf" "$DOCKER_DIR/nginx-guest.conf"
if [[ ! -f "$DOCKER_DIR/.env" ]]; then
  [[ -f "$ENV_SOURCE" ]] || { echo "missing env source $ENV_SOURCE" >&2; exit 1; }
  cp "$ENV_SOURCE" "$DOCKER_DIR/.env"
  chmod 600 "$DOCKER_DIR/.env" 2>/dev/null || true
fi
if grep -q '^COMPOSE_PROJECT_NAME=' "$DOCKER_DIR/.env"; then
  sed -i "s/^COMPOSE_PROJECT_NAME=.*/COMPOSE_PROJECT_NAME=$PROJECT/" "$DOCKER_DIR/.env"
else
  printf 'COMPOSE_PROJECT_NAME=%s\n' "$PROJECT" >> "$DOCKER_DIR/.env"
fi
sed -i \
  -e "s/perf-db-data/w4t-db-data/g" \
  -e "s/perf-sites/w4t-sites/g" \
  -e "s/perf-redis-queue-data/w4t-redis-queue-data/g" \
  "$DOCKER_DIR/compose.base.yaml"
sed -i \
  -e "s/khitmeeperf\.slice/khitmeew4throughput.slice/g" \
  -e "s|/srv/khitmee-perf/apps|/srv/khitmee-w4-throughput/apps|g" \
  -e "s|/srv/khitmee-perf/bin/khitmee-edge|/srv/khitmee-w4-throughput/bin/khitmee-edge-active|g" \
  -e "s/perf-sites/w4t-sites/g" \
  -e "s/perf-db-sock/w4t-db-sock/g" \
  -e "s/perf-edge-sock/w4t-edge-sock/g" \
  "$DOCKER_DIR/profile-2gb-radical.yaml"
