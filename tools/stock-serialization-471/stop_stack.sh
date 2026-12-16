#!/usr/bin/env bash
set -Eeuo pipefail
PROJECT="khitmee-s471-serial"
ROOT="${S471_ROOT:-/srv/khitmee-s471-serial}"
DOCKER_DIR="$ROOT/docker"
if [[ -f "$DOCKER_DIR/.env" ]]; then
  docker compose --project-name "$PROJECT" --project-directory "$DOCKER_DIR" --env-file "$DOCKER_DIR/.env" \
    -f "$DOCKER_DIR/compose.base.yaml" -f "$DOCKER_DIR/profile-2gb-radical.yaml" down --remove-orphans
fi
