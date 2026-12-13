#!/usr/bin/env bash
set -u
if (($# < 2 || $# > 3)); then
  echo "usage: $0 RATE DURATION [BLOCK_ID]" >&2
  exit 2
fi
RATE="$1"; DURATION="$2"; BLOCK_ID="${3:-}"
ROOT="${W5_ROOT:-/srv/khitmee-w5-ceiling}"
REPO="${W5_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-47aac85e-7e8f8d29f420f07e}"
if [[ -n "$BLOCK_ID" ]]; then
  SEQLOG="$ROOT/runs/abba-r${RATE}-${BLOCK_ID}-sequence.log"
else
  SEQLOG="$ROOT/runs/abba-r${RATE}-sequence.log"
fi
: > "$SEQLOG"

run_arm() {
  local idx="$1" arm="$2"
  local label="abba${idx}${arm}"
  if [[ -n "$BLOCK_ID" ]]; then
    label="abba-${BLOCK_ID}-${idx}-${arm}"
  fi
  echo "$(date -u +%FT%TZ) arm_start idx=$idx arm=$arm" | tee -a "$SEQLOG"
  "$ROOT/run_timed.sh" "$RATE" "$label" "$DURATION" "$arm"
  local rc=$?
  local done_file="$ROOT/runs/probe-${label}-r${RATE}.done"
  local runid=""
  if [[ -f "$done_file" ]]; then
    runid=$(sed -n 's/^runid=//p' "$done_file" | head -n1 | awk '{print $1}')
  fi
  if [[ -n "$runid" ]]; then
    curl -fsS --max-time 3 http://127.0.0.1:39288/metrics 2>/dev/null | python3 -c 'import sys,json; print(json.dumps(json.load(sys.stdin).get("oracle_admission"),sort_keys=True))' > "$ROOT/runs/${runid}-admission-final.json" 2>/dev/null || true
    docker logs khitmee-w5-ceiling-khitmee-edge-1 > "$ROOT/runs/${runid}-edge.log" 2>&1 || true
    if [[ -f "$REPO/perf-suite/results/${runid}-k6.log" ]]; then
      python3 "$ROOT/analyze_purchase_overlap.py" "$REPO/perf-suite/results/${runid}-k6.log" "$ROOT/runs/${runid}-purchase-overlap-analysis.json" >/dev/null 2>&1 || true
      python3 "$ROOT/analyze_python_locks.py" "$ROOT/runs/${runid}-engine-attribution.jsonl" "$REPO/perf-suite/results/${runid}-k6.log" "$ROOT/runs/${runid}-python-lock-analysis.json" >/dev/null 2>&1 || true
    fi
  fi
  echo "$(date -u +%FT%TZ) arm_done idx=$idx arm=$arm rc=$rc runid=$runid" | tee -a "$SEQLOG"
  return 0
}

run_arm 1 candidate
run_arm 2 baseline
run_arm 3 baseline
run_arm 4 candidate
echo "$(date -u +%FT%TZ) sequence_done" | tee -a "$SEQLOG"
