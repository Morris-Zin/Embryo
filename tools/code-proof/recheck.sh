#!/usr/bin/env bash
# Independently re-run kernel and project gates for committed Code Proof artifacts.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
# shellcheck source=tools/code-proof/env.sh
source "$here/env.sh"
skill=${CODE_PROOF_SKILL:?}

usage() {
  cat <<'USAGE'
usage: bash tools/code-proof/recheck.sh [PROOF_OR_PROJECT ...]

With no argument, validates the pinned installation, rechecks the bundled Breeze
kernel proof, and runs .code-proof/flight/check.sh or .code-proof/cert/check.sh
when those committed projects exist. A file named Verify*.lean is checked with
breeze_check.py; a directory containing check.sh is checked with that project gate.
USAGE
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
  usage
  exit 0
fi
[[ -x $skill/scripts/preflight.sh ]] || {
  echo "recheck: Code Proof is not installed; run bash tools/code-proof/setup.sh" >&2
  exit 1
}

check_one() {
  local target=$1
  if [[ -f $target && $(basename "$target") =~ ^Verify(_(wp|sc))?\.lean$ ]]; then
    python3 "$skill/breeze/bin/breeze_check.py" "$target"
  elif [[ -d $target && -x $target/check.sh ]]; then
    (cd "$target" && ./check.sh)
  elif [[ -d $target && -f $target/check.sh ]]; then
    (cd "$target" && bash ./check.sh)
  else
    echo "recheck: unsupported target $target (want Verify*.lean or a project containing check.sh)" >&2
    return 2
  fi
}

bash "$skill/scripts/preflight.sh" >/dev/null
echo "recheck: pinned toolchain preflight OK"

if [[ $# -gt 0 ]]; then
  for target in "$@"; do
    check_one "$target"
  done
  exit 0
fi

python3 "$skill/breeze/bin/breeze_check.py" "$skill/breeze/examples/max3-python/Verify.lean"
found=0
for project in "$repo/.code-proof/flight" "$repo/.code-proof/cert"; do
  if [[ -f $project/check.sh ]]; then
    found=1
    check_one "$project"
  fi
done
if [[ $found == 0 ]]; then
  echo "recheck: no Embryo flight/cert proof project exists yet; infrastructure and bundled proof rechecked"
fi
