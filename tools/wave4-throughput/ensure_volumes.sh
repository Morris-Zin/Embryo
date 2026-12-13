#!/usr/bin/env bash
set -Eeuo pipefail
for volume in w4t-db-data w4t-sites w4t-redis-queue-data; do
  docker volume create --label com.docker.compose.project=khitmee-w4-throughput "$volume" >/dev/null
done
