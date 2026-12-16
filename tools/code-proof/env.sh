# Source this file for the isolated verification toolchain. It does not alter application dependencies.
code_proof_env_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tools/code-proof/pins.env
source "$code_proof_env_dir/pins.env"
unset code_proof_env_dir
CODE_PROOF_HOME="${CODE_PROOF_HOME:-$HOME/.cache/embryo-code-proof}"
export CODE_PROOF_HOME
export CODE_PROOF_SKILL="$CODE_PROOF_HOME/src/code-proof/skills/code-proof"
export ELAN_HOME="$CODE_PROOF_HOME/elan"
export RUSTUP_HOME="$CODE_PROOF_HOME/rustup"
export CARGO_HOME="$CODE_PROOF_HOME/cargo"
export PIN_TOOLS_DIR="$CODE_PROOF_HOME/pin-tools"
export MEMGUARD_LOCK_DIR="$CODE_PROOF_HOME/memguard"
export LEANSEM_RESULTS="$CODE_PROOF_HOME/leansem-results"
export LEANSEM_PYTHON="$CODE_PROOF_HOME/python-3.12.16/bin/python3"
export COMPARATOR_REV
export LEAN4EXPORT_REV
if [[ -z "${XDG_RUNTIME_DIR:-}" && -d "/run/user/$(id -u)" ]]; then
  export XDG_RUNTIME_DIR="/run/user/$(id -u)"
fi
export PATH="$CODE_PROOF_HOME/python-3.12.16/bin:$ELAN_HOME/bin:$CARGO_HOME/bin:$CODE_PROOF_HOME/go/bin:$PATH"
