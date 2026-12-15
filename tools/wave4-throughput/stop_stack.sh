#!/usr/bin/env bash
set -Eeuo pipefail
PROJECT="khitmee-w4-throughput"
DOCKER_DIR="/srv/khitmee-w4-throughput/docker"
if [[ -f "$DOCKER_DIR/.env" ]]; then
  if grep -q '^COMPOSE_PROJECT_NAME=' "$DOCKER_DIR/.env"; then
    sed -i "s/^COMPOSE_PROJECT_NAME=.*/COMPOSE_PROJECT_NAME=$PROJECT/" "$DOCKER_DIR/.env"
  else
    printf 'COMPOSE_PROJECT_NAME=%s\n' "$PROJECT" >> "$DOCKER_DIR/.env"
  fi
  docker compose --project-name "$PROJECT" --project-directory "$DOCKER_DIR" --env-file "$DOCKER_DIR/.env" \
    -f "$DOCKER_DIR/compose.base.yaml" -f "$DOCKER_DIR/profile-2gb-radical.yaml" down --remove-orphans
fi
