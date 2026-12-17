#!/usr/bin/env bash
# End-to-end infrastructure smoke checks for the pinned Code Proof installation.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
# shellcheck source=tools/code-proof/env.sh
source "$here/env.sh"
skill=${CODE_PROOF_SKILL:?}
out="$repo/.code-proof/smoke"
mkdir -p "$out"

step() { printf '\n== %s\n' "$*"; }
run_logged() {
  local name=$1
  shift
  printf 'running %s\n' "$name"
  "$@" >"$out/$name.log" 2>&1 || {
    rc=$?
    echo "smoke: $name failed (log: $out/$name.log)" >&2
    tail -30 "$out/$name.log" >&2 || true
    exit "$rc"
  }
  echo "ok: $name"
}

[[ -x $skill/scripts/preflight.sh ]] || {
  echo "smoke: Code Proof is not installed; run bash tools/code-proof/setup.sh" >&2
  exit 1
}

step "host build tools"
run_logged host-tool-versions bash -c 'uname -a; gcc --version; git --version; jq --version; make --version | sed -n "1p"'

step "breeze lane: kernel-checked worked proof"
run_logged breeze-preflight bash "$skill/scripts/preflight.sh" --lane breeze --semantics wp
run_logged breeze-proof python3 "$skill/breeze/bin/breeze_check.py" "$skill/breeze/examples/max3-python/Verify.lean"

step "flight lane: Python preflight, translation, oracle, and Lean differential test"
run_logged flight-python-preflight bash "$skill/scripts/preflight.sh" --lane flight "$here/fixtures/python_smoke.py"
run_logged flight-python-difftest python3 "$skill/semantics/tools/langdriver.py" --lang Python --jobs 1 "$here/fixtures/python_smoke.py"

step "flight lane: Rust readiness and Lean unit tests"
run_logged flight-rust-preflight bash "$skill/scripts/preflight.sh" --lane flight "$here/fixtures/rust_smoke.rs"
run_logged rust-pinned-compile rustc --edition 2024 -Copt-level=3 -Cdebug-assertions=off --crate-type lib "$here/fixtures/rust_smoke.rs" -o "$out/librust_smoke.rlib"
(cd "$skill/semantics" && run_logged rust-lean-tests "$skill/scripts/memguard.sh" lake build RustTests)

step "cert lane: C preflight, extraction, and Lean build in a scratch copy"
run_logged cert-preflight bash "$skill/scripts/preflight.sh" --lane cert "$here/fixtures/cert_smoke.c"
cert_work="$CODE_PROOF_HOME/work/cert-smoke"
mkdir -p "$(dirname "$cert_work")"
source_rev=$(git -C "$CODE_PROOF_HOME/src/code-proof" rev-parse HEAD)
if [[ ! -d $cert_work/verifier || ! -d $cert_work/compcert-port || ! -f $cert_work/.embryo-source-rev || $(cat "$cert_work/.embryo-source-rev") != "$source_rev" ]]; then
  rm -rf "$cert_work"
  cp -R "$skill/proofcert" "$cert_work"
  chmod -R u+w "$cert_work"
  printf '%s\n' "$source_rev" >"$cert_work/.embryo-source-rev"
fi
rm -f "$cert_work/verifier/SafeCompCert/Testing/CertSmokeSrc.lean" "$cert_work/verifier/SafeCompCert/Testing/CertSmokeProg.lean" "$cert_work/verifier/SafeCompCert/Testing/CertSmokeNames.lean"
run_logged cert-extraction bash "$cert_work/verifier/tools/csem-extract.sh" --force --prog-module --name-ids --first-unused 100000 "$here/fixtures/cert_smoke.c" CertSmoke

step "muta-assist: deterministic Python mutation campaign"
rm -rf "$out/muta-python"
(cd "$skill/semantics" && run_logged muta-python python3 tools/muta_assist.py --lang Python --out "$out/muta-python" --jobs 1 --ops basic --sample 1 "$here/fixtures/python_smoke.py")

step "pin tools"
run_logged pin-tools bash "$skill/scripts/setup-pin-tools.sh" "$skill/semantics"

printf '\nSMOKE OK\nlogs and generated artifacts: %s\n' "$out"
printf 'limitations: Rust has no upstream conformance oracle/differential driver yet; cert smoke covers extraction/build readiness, not a completed absence proof.\n'
