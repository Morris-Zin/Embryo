#!/usr/bin/env bash
set -u
ROOT=/srv/khitmee-w5-ceiling
REPO="${W5_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-47aac85e-7e8f8d29f420f07e}"
OUT="$ROOT/runs/required-gates"
mkdir -p "$OUT"
chmod 0777 "$OUT"
cd "$REPO"
export KHITMEE_PERF_PROJECT=khitmee-w5-ceiling
export PYTHONUNBUFFERED=1
if [[ -f "$ROOT/docker/.env" ]]; then
  KHITMEE_DIFF_ADMIN_PWD="$(sed -n 's/^ADMIN_PASSWORD=//p' "$ROOT/docker/.env" | tail -n 1 | tr -d '\r')"
  export KHITMEE_DIFF_ADMIN_PWD
fi
SEQ="$OUT/gates-sequence.log"
: > "$SEQ"
ACTIVE_BINARY="$ROOT/bin/khitmee-edge-active"
ACTIVE_SHA256=""
if [[ -x "$ACTIVE_BINARY" ]]; then
  ACTIVE_SHA256="$(sha256sum "$ACTIVE_BINARY" | awk '{print $1}')"
fi
ACTIVE_FASTPATH_BIN_FIRST=""
if [[ -f "$ROOT/docker/.env" ]]; then
  ACTIVE_FASTPATH_BIN_FIRST="$(sed -n 's/^KHITMEE_EDGE_FASTPATH_BIN_FIRST=//p' "$ROOT/docker/.env" | tail -n 1 | tr -d '\r')"
fi
python3 - "$OUT/gate-environment.json" "$ACTIVE_BINARY" "$ACTIVE_SHA256" "$ACTIVE_FASTPATH_BIN_FIRST" <<'PY_ENV'
import json
import sys

out, binary, sha256, bin_first = sys.argv[1:5]
with open(out, "w", newline="\n") as handle:
    json.dump(
        {
            "active_binary": binary,
            "active_binary_sha256": sha256,
            "khitmee_edge_fastpath_bin_first": bin_first,
        },
        handle,
        indent=2,
        sort_keys=True,
    )
    handle.write("\n")
PY_ENV
if [[ -n "${W5_REQUIRED_EDGE_SHA256:-}" && "$ACTIVE_SHA256" != "$W5_REQUIRED_EDGE_SHA256" ]]; then
  printf 'active edge binary sha256 mismatch expected=%s actual=%s\n' "$W5_REQUIRED_EDGE_SHA256" "$ACTIVE_SHA256" >&2
  exit 2
fi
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
  -v edge-w5-ceiling-rust-target:/target \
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
