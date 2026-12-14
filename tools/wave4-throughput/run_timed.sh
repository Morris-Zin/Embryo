#!/usr/bin/env bash
set -Eeuo pipefail
if (($# < 3)); then
  echo "usage: $0 RATE LABEL DURATION [arm]" >&2
  exit 2
fi
RATE="$1"; LABEL="$2"; DURATION="$3"; ARM="${4:-baseline}"
ROOT=/srv/khitmee-w4-throughput
PRISTINE_SOURCE="$ROOT/pristine-inventory" "$ROOT/reset_pristine.sh" "$ARM"
rc=0
"$ROOT/run_one.sh" "$RATE" "$LABEL" "$DURATION" || rc=$?
exit "$rc"
