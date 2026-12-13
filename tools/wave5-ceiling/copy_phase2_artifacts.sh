#!/usr/bin/env bash
set -Eeuo pipefail
repo="${W5_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-47aac85e-7e8f8d29f420f07e}"
out="$repo/docs/verification/wave5-ceiling-200"
mkdir -p "$out/required-gates" "$out/teardown"
copy_run() {
  local runid="$1"
  cp "/srv/khitmee-w5-ceiling/runs/${runid}-analysis.json" "$out/" 2>/dev/null || true
  cp "/srv/khitmee-w5-ceiling/runs/${runid}-admission-final.json" "$out/" 2>/dev/null || true
  cp "/srv/khitmee-w5-ceiling/runs/${runid}-engine-attribution.jsonl" "$out/" 2>/dev/null || true
  cp "/srv/khitmee-w5-ceiling/runs/${runid}-purchase-overlap-analysis.json" "$out/" 2>/dev/null || true
  cp "/srv/khitmee-w5-ceiling/runs/${runid}-python-lock-analysis.json" "$out/" 2>/dev/null || true
  cp "/srv/khitmee-w5-ceiling/runs/${runid}-edge.log" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-container-stats.csv" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-seasonal-verification.json" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-scorecard.md" "$out/" 2>/dev/null || true
  cp "$repo/perf-suite/results/${runid}-k6-summary.json" "$out/" 2>/dev/null || true
}
for runid in "$@"; do
  copy_run "$runid"
done
cp /srv/khitmee-w5-ceiling/runs/abba-r*-sequence.log "$out/" 2>/dev/null || true
cp /srv/khitmee-w5-ceiling/runs/abba-r*-driver.log "$out/" 2>/dev/null || true
cp /srv/khitmee-w5-ceiling/runs/edge-binary-sha256.json "$out/" 2>/dev/null || true
cp /srv/khitmee-w5-ceiling/runs/effective-cgroup-limits*.json "$out/" 2>/dev/null || true
cp /srv/khitmee-w5-ceiling/runs/required-gates/* "$out/required-gates/" 2>/dev/null || true
cp /srv/khitmee-w5-ceiling/runs/final-gates*.log "$out/required-gates/" 2>/dev/null || true
cp /srv/khitmee-w5-ceiling/runs/teardown/* "$out/teardown/" 2>/dev/null || true
printf 'copied wave5 artifacts\n'
