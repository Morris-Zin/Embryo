#!/usr/bin/env bash
set -Eeuo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO="${S471_REPO:-$(cd "$SCRIPT_DIR/../.." && pwd)}"
ROOT="${S471_ROOT:-/srv/khitmee-s471-serial}"
DOCKER_DIR="$ROOT/docker"
PROJECT="khitmee-s471-serial"
ENV_SOURCE="${S471_ENV_SOURCE:-$REPO/perf-suite/docker/.env}"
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
sed -i \
  -e 's/^name: khitmee-perf$/name: khitmee-s471-serial/' \
  -e 's/perf-db-data/s471-db-data/g' \
  -e 's/perf-sites/s471-sites/g' \
  -e 's/perf-redis-queue-data/s471-redis-queue-data/g' \
  "$DOCKER_DIR/compose.base.yaml"
sed -i \
  -e '/cgroup_parent:/d' \
  -e 's|/srv/khitmee-perf/apps|/srv/khitmee-s471-serial/apps|g' \
  -e 's|/srv/khitmee-perf/bin/khitmee-edge|/srv/khitmee-s471-serial/bin/khitmee-edge|g' \
  -e 's/perf-sites/s471-sites/g' \
  -e 's/perf-db-sock/s471-db-sock/g' \
  -e 's/perf-edge-sock/s471-edge-sock/g' \
  "$DOCKER_DIR/profile-2gb-radical.yaml"
if grep -q '^COMPOSE_PROJECT_NAME=' "$DOCKER_DIR/.env"; then
  sed -i "s/^COMPOSE_PROJECT_NAME=.*/COMPOSE_PROJECT_NAME=$PROJECT/" "$DOCKER_DIR/.env"
else
  printf 'COMPOSE_PROJECT_NAME=%s\n' "$PROJECT" >> "$DOCKER_DIR/.env"
fi
