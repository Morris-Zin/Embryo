#!/usr/bin/env bash
set -u
if (($# < 3)); then
  echo "usage: $0 RATE LABEL DURATION" >&2
  exit 2
fi
RATE="$1"
LABEL="$2"
DURATION="$3"
ROOT=/srv/khitmee-w4-throughput
mkdir -p "$ROOT/runs"
LOG="$ROOT/runs/probe-${LABEL}-r${RATE}.log"
DONE="$ROOT/runs/probe-${LABEL}-r${RATE}.done"
rm -f "$DONE"
"$ROOT/run_seasonal.sh" "$RATE" "$LABEL" "$DURATION" >"$LOG" 2>&1
rc=$?
runid=$(sed -n 's/^seasonal run \([^ ]*\).*/\1/p' "$LOG" | tail -n 1)
if [[ -n "$runid" ]]; then
  python3 "$ROOT/analyze_w2_run.py" "$runid" >>"$LOG" 2>&1 || true
fi
printf 'runid=%s rc=%s\n' "$runid" "$rc" > "$DONE"
exit "$rc"
