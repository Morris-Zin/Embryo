#!/usr/bin/env bash
set -Eeuo pipefail
repo="${W4_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-a77c299b-68e30c530b8bf360}"
out="$repo/docs/verification/wave4-throughput-ceiling"
mkdir -p "$out/required-gates" "$out/teardown"
copy_run() {
  local runid="$1"
  cp "/srv/khitmee-w4-throughput/runs/${runid}-analysis.json" "$out/" 2>/dev/null || true
  cp "/srv/khitmee-w4-throughput/runs/${runid}-admission-final.json" "$out/" 2>/dev/null || true
  cp "/srv/khitmee-w4-throughput/runs/${runid}-engine-attribution.jsonl" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-container-stats.csv" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-seasonal-verification.json" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-scorecard.md" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-k6-summary.json" "$out/" 2>/dev/null || true
}
for runid in "$@"; do
  copy_run "$runid"
done
cp /srv/khitmee-w4-throughput/runs/*sequence*.log "$out/" 2>/dev/null || true
cp /srv/khitmee-w4-throughput/runs/abba-r*-driver.log "$out/" 2>/dev/null || true
cp /srv/khitmee-w4-throughput/runs/edge-binary-sha256.json "$out/" 2>/dev/null || true
cp /srv/khitmee-w4-throughput/runs/effective-cgroup-limits*.json "$out/" 2>/dev/null || true
cp /srv/khitmee-w4-throughput/runs/required-gates/* "$out/required-gates/" 2>/dev/null || true
cp /srv/khitmee-w4-throughput/runs/teardown/* "$out/teardown/" 2>/dev/null || true
printf 'copied wave4 artifacts
'
