#!/usr/bin/env bash
set -u
ROOT=/srv/khitmee-w4-throughput
REPO="${W4_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-a77c299b-68e30c530b8bf360}"
OUT="$ROOT/runs/required-gates"
mkdir -p "$OUT"
chmod 0777 "$OUT"
cd "$REPO"
export KHITMEE_PERF_PROJECT=khitmee-w4-throughput
export PYTHONUNBUFFERED=1
if [[ -f "$ROOT/docker/.env" ]]; then
  KHITMEE_DIFF_ADMIN_PWD="$(sed -n 's/^ADMIN_PASSWORD=//p' "$ROOT/docker/.env" | tail -n 1 | tr -d '\r')"
  export KHITMEE_DIFF_ADMIN_PWD
fi
SEQ="$OUT/gates-sequence.log"
: > "$SEQ"
printf '%s rust_oracle_diff start\n' "$(date -u +%FT%TZ)" | tee -a "$SEQ"
python3 tools/rust_oracle_diff.py --mode rollback --sections voucher --require-rust-handled --json-out "$OUT/rust-oracle-diff-rollback.json" > "$OUT/rust-oracle-diff-rollback.log" 2>&1
rc1=$?
echo "$rc1" > "$OUT/rust-oracle-diff-rollback.rc"
printf '%s rust_oracle_diff rc=%s perf_parity start\n' "$(date -u +%FT%TZ)" "$rc1" | tee -a "$SEQ"
python3 tools/perf_parity.py --require-db --only voucher > "$OUT/perf-parity-voucher.log" 2>&1
rc2=$?
echo "$rc2" > "$OUT/perf-parity-voucher.rc"
printf '%s perf_parity rc=%s fastcheck start\n' "$(date -u +%FT%TZ)" "$rc2" | tee -a "$SEQ"
if command -v python.exe >/dev/null 2>&1; then
  python.exe tools/khitmee_dev.py fast-check > "$OUT/fast-check.log" 2>&1
else
  python3 tools/khitmee_dev.py fast-check > "$OUT/fast-check.log" 2>&1
fi
rc3=$?
echo "$rc3" > "$OUT/fast-check.rc"
printf '%s fastcheck rc=%s cargo_test start\n' "$(date -u +%FT%TZ)" "$rc3" | tee -a "$SEQ"
docker run --rm \
  -v "$REPO/backend-rust:/work:ro" \
  -v edge-w4-throughput-rust-target:/target \
  -e CARGO_TARGET_DIR=/target \
  -e CARGO_BUILD_JOBS=1 \
  -e CARGO_INCREMENTAL=1 \
  khitmee-rust-builder:local \
  bash -lc 'cd /work && /usr/local/cargo/bin/cargo test --locked --release --workspace' > "$OUT/cargo-test-release.log" 2>&1
rc4=$?
echo "$rc4" > "$OUT/cargo-test-release.rc"
printf '%s cargo_test rc=%s done\n' "$(date -u +%FT%TZ)" "$rc4" | tee -a "$SEQ"
printf 'diff_rc=%s parity_rc=%s fastcheck_rc=%s cargo_rc=%s\n' "$rc1" "$rc2" "$rc3" "$rc4"
exit $(( rc1 != 0 || rc2 != 0 || rc3 != 0 || rc4 != 0 ))
