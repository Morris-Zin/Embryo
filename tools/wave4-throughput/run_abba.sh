#!/usr/bin/env bash
set -u
if (($# != 2)); then
  echo "usage: $0 RATE DURATION" >&2
  exit 2
fi
RATE="$1"; DURATION="$2"
ROOT=/srv/khitmee-w4-throughput
SEQLOG="$ROOT/runs/abba-r${RATE}-sequence.log"
: > "$SEQLOG"
run_arm() {
  local idx="$1" arm="$2"
  local label="abba${idx}${arm}"
  echo "$(date -u +%FT%TZ) arm_start idx=$idx arm=$arm" | tee -a "$SEQLOG"
  "$ROOT/run_timed.sh" "$RATE" "$label" "$DURATION" "$arm"
  local rc=$?
  local done_file="$ROOT/runs/probe-${label}-r${RATE}.done"
  local runid=""
  if [[ -f "$done_file" ]]; then
    runid=$(sed -n 's/^runid=//p' "$done_file" | head -n1 | awk '{print $1}')
  fi
  if [[ -n "$runid" ]]; then
    curl -fsS --max-time 3 http://127.0.0.1:39188/metrics 2>/dev/null | python3 -c 'import sys,json; print(json.dumps(json.load(sys.stdin).get("oracle_admission"),sort_keys=True))' > "$ROOT/runs/${runid}-admission-final.json" 2>/dev/null || true
  fi
  echo "$(date -u +%FT%TZ) arm_done idx=$idx arm=$arm rc=$rc runid=$runid" | tee -a "$SEQLOG"
  return 0
}
run_arm 1 candidate
run_arm 2 baseline
run_arm 3 baseline
run_arm 4 candidate
echo "$(date -u +%FT%TZ) sequence_done" | tee -a "$SEQLOG"
