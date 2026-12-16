#!/usr/bin/env bash
# Install the pinned Code Proof toolchain outside Embryo's application dependency trees.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=tools/code-proof/pins.env
source "$here/pins.env"
CODE_PROOF_HOME="${CODE_PROOF_HOME:-$HOME/.cache/embryo-code-proof}"
export CODE_PROOF_HOME
# shellcheck source=tools/code-proof/env.sh
source "$here/env.sh"

skip_lake_cache=0
skip_pin_tools=0
for arg in "$@"; do
  case "$arg" in
    --skip-lake-cache) skip_lake_cache=1 ;;
    --skip-pin-tools) skip_pin_tools=1 ;;
    -h|--help)
      cat <<'USAGE'
usage: bash tools/code-proof/setup.sh [--skip-lake-cache] [--skip-pin-tools]

Installs an isolated, pinned Code Proof environment in CODE_PROOF_HOME
(default ~/.cache/embryo-code-proof). It never edits Embryo's Python, Rust,
Node, package, runtime, or production dependency manifests.
USAGE
      exit 0
      ;;
    *) echo "setup.sh: unknown option $arg" >&2; exit 2 ;;
  esac
done

need() { command -v "$1" >/dev/null 2>&1 || { echo "setup.sh: missing required host tool: $1" >&2; exit 1; }; }
for tool in bash curl git jq gcc make tar xz sha256sum flock timeout python3; do need "$tool"; done

mkdir -p "$CODE_PROOF_HOME/downloads" "$CODE_PROOF_HOME/src" "$PIN_TOOLS_DIR" "$MEMGUARD_LOCK_DIR" "$LEANSEM_RESULTS"

download() {
  local out=$1 url=$2 sha=$3
  if [[ ! -f $out ]] || ! sha256sum --check --status <(echo "$sha  $out"); then
    local tmp="$out.tmp.$$"
    rm -f "$tmp"
    curl -fsSL --retry 3 --connect-timeout 20 -o "$tmp" "$url"
    mv "$tmp" "$out"
  fi
  echo "$sha  $out" | sha256sum --check --status
}

log() { printf 'code-proof setup: %s\n' "$*"; }

install_elan() {
  local archive="$CODE_PROOF_HOME/downloads/elan-$ELAN_VERSION.tar.gz"
  download "$archive" "https://github.com/leanprover/elan/releases/download/v$ELAN_VERSION/elan-x86_64-unknown-linux-gnu.tar.gz" "$ELAN_ARCHIVE_SHA256"
  if [[ ! -x $ELAN_HOME/bin/elan ]] || ! "$ELAN_HOME/bin/elan" --version 2>/dev/null | grep -q "elan $ELAN_VERSION"; then
    local unpack="$CODE_PROOF_HOME/bootstrap-elan"
    rm -rf "$unpack"
    mkdir -p "$unpack"
    tar -xzf "$archive" -C "$unpack"
    "$unpack/elan-init" -y --no-modify-path --default-toolchain none >/dev/null
  fi
  if ! lean --version 2>/dev/null | grep -q '4\.35\.0'; then
    elan toolchain install "$LEAN_TOOLCHAIN"
  fi
  elan default "$LEAN_TOOLCHAIN" >/dev/null
}

install_python() {
  local prefix="$CODE_PROOF_HOME/python-$PYTHON_VERSION"
  if [[ -x $prefix/bin/python3 ]] && [[ $($prefix/bin/python3 -c 'import sys; print(sys.version.split()[0])') == "$PYTHON_VERSION" ]]; then
    return
  fi
  local archive="$CODE_PROOF_HOME/downloads/Python-$PYTHON_VERSION.tgz"
  local build="$CODE_PROOF_HOME/build-python-$PYTHON_VERSION"
  download "$archive" "https://www.python.org/ftp/python/$PYTHON_VERSION/Python-$PYTHON_VERSION.tgz" "$PYTHON_ARCHIVE_SHA256"
  rm -rf "$build" "$prefix"
  mkdir -p "$build" "$prefix"
  tar -xzf "$archive" -C "$build" --strip-components=1
  (cd "$build" && ./configure --prefix="$prefix" --disable-shared --without-ensurepip >/dev/null && make -j"$(nproc)" >/dev/null && make install >/dev/null)
  rm -rf "$build"
  [[ $($prefix/bin/python3 -c 'import sys,tomllib; print(sys.version.split()[0])') == "$PYTHON_VERSION" ]]
}

install_rust() {
  local installer="$CODE_PROOF_HOME/downloads/rustup-init"
  download "$installer" "https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init" "$RUSTUP_INIT_SHA256"
  chmod +x "$installer"
  if [[ ! -x $CARGO_HOME/bin/rustup ]]; then
    "$installer" -y --no-modify-path --profile minimal --default-toolchain none >/dev/null
  fi
  if [[ ! -x $RUSTUP_HOME/toolchains/$RUST_VERSION-x86_64-unknown-linux-gnu/bin/rustc ]]; then
    rustup toolchain install "$RUST_VERSION" --profile minimal >/dev/null
  fi
  [[ $(rustc --version) == "rustc $RUST_VERSION "* ]]
}

install_go() {
  if [[ -x $CODE_PROOF_HOME/go/bin/go ]] && [[ $($CODE_PROOF_HOME/go/bin/go version) == "go version go$GO_VERSION linux/amd64" ]]; then
    return
  fi
  local archive="$CODE_PROOF_HOME/downloads/go$GO_VERSION.linux-amd64.tar.gz"
  download "$archive" "https://go.dev/dl/go$GO_VERSION.linux-amd64.tar.gz" "$GO_ARCHIVE_SHA256"
  rm -rf "$CODE_PROOF_HOME/go"
  mkdir -p "$CODE_PROOF_HOME/go"
  tar -xzf "$archive" -C "$CODE_PROOF_HOME/go" --strip-components=1
}

fetch_repo() { # directory url commit
  local dir=$1 url=$2 commit=$3
  if [[ ! -d $dir/.git ]]; then
    rm -rf "$dir"
    mkdir -p "$dir"
    git -C "$dir" init -q
    git -C "$dir" remote add origin "$url"
  fi
  if ! git -C "$dir" cat-file -e "$commit^{commit}" 2>/dev/null; then
    git -C "$dir" fetch --depth 1 origin "$commit"
  fi
  git -C "$dir" checkout -q -f --detach "$commit"
  [[ $(git -C "$dir" rev-parse HEAD) == "$commit" ]]
}

install_code_proof() {
  fetch_repo "$CODE_PROOF_HOME/src/code-proof" "$CODE_PROOF_UPSTREAM_URL" "$CODE_PROOF_COMMIT"
  local pins="$CODE_PROOF_SKILL/PINS.toml"
  grep -q "commit = \"$CODE_PROOF_SKILL_COMMIT\"" "$pins"
  grep -q "source_commit = \"$CODE_PROOF_SEMANTICS_SOURCE_COMMIT\"" "$pins"
  grep -q "source_commit = \"$CODE_PROOF_PROOFCERT_SOURCE_COMMIT\"" "$pins"
  grep -q "leanified_hl_commit = \"$CODE_PROOF_BREEZE_LEANIFIED_HL_COMMIT\"" "$pins"
  grep -q "tree = \"$CODE_PROOF_SEMANTICS_TREE\"" "$pins"
  grep -q "tree = \"$CODE_PROOF_PROOFCERT_TREE\"" "$pins"
  grep -q "mathlib = \"$MATHLIB_COMMIT\"" "$pins"
  grep -q "floatlib = \"$FLOATLIB_COMMIT\"" "$pins"
  grep -q "lean_toolchain = \"$LEAN_TOOLCHAIN\"" "$pins"
}

prepare_tagged_pin_tool() { # directory url commit tag
  local dir=$1 url=$2 commit=$3 tag=$4
  fetch_repo "$PIN_TOOLS_DIR/$dir" "$url" "$commit"
  if [[ $(git -C "$PIN_TOOLS_DIR/$dir" rev-parse "$tag" 2>/dev/null || true) != "$commit" ]]; then
    git -C "$PIN_TOOLS_DIR/$dir" tag -f "$tag" "$commit" >/dev/null
  fi
}

prepare_pin_tool_repos() {
  prepare_tagged_pin_tool comparator "https://github.com/leanprover/comparator" "$COMPARATOR_COMMIT" "$COMPARATOR_REV"
  prepare_tagged_pin_tool lean4export "https://github.com/leanprover/lean4export" "$LEAN4EXPORT_COMMIT" "$LEAN4EXPORT_REV"
  fetch_repo "$PIN_TOOLS_DIR/landrun" "https://github.com/Zouuup/landrun" "$LANDRUN_COMMIT"
  if [[ ! -x $PIN_TOOLS_DIR/landrun/landrun ]]; then
    (cd "$PIN_TOOLS_DIR/landrun" && go build -o landrun ./cmd/landrun)
  fi
}

validate_lake_pins() {
  python3 - "$CODE_PROOF_SKILL/semantics/lake-manifest.json" "$MATHLIB_COMMIT" "$FLOATLIB_COMMIT" <<'PY'
import json
import sys

manifest_path, mathlib_rev, floatlib_rev = sys.argv[1:]
manifest = json.load(open(manifest_path))
revisions = {package["name"]: package["rev"] for package in manifest["packages"]}
expected = {"mathlib": mathlib_rev, "FloatLib": floatlib_rev}
for name, rev in expected.items():
    if revisions.get(name) != rev:
        raise SystemExit(f"setup.sh: lake manifest pin mismatch for {name}: {revisions.get(name)} != {rev}")
PY
  local pair name rev package_dir
  for pair in "mathlib $MATHLIB_COMMIT" "FloatLib $FLOATLIB_COMMIT"; do
    read -r name rev <<<"$pair"
    package_dir="$CODE_PROOF_SKILL/semantics/.lake/packages/$name"
    if [[ -d $package_dir/.git ]] && [[ $(git -C "$package_dir" rev-parse HEAD) != "$rev" ]]; then
      echo "setup.sh: $name checkout does not match pinned revision $rev" >&2
      exit 1
    fi
  done
}

ensure_systemd_user() {
  export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
  if "$CODE_PROOF_SKILL/scripts/memguard.sh" --probe >/dev/null 2>&1; then
    return
  fi
  if command -v sudo >/dev/null && sudo -n true 2>/dev/null; then
    sudo loginctl enable-linger "$(id -un)" >/dev/null 2>&1 || true
    sudo systemctl start "user@$(id -u).service" >/dev/null 2>&1 || true
  fi
  if ! "$CODE_PROOF_SKILL/scripts/memguard.sh" --probe >/dev/null 2>&1; then
    echo "setup.sh: systemd user cgroup scopes are unavailable; flight and heavy proof gates refuse to run uncapped" >&2
    echo "setup.sh: on a systemd cloud VM, enable a user session for uid $(id -u), then rerun setup" >&2
    exit 1
  fi
}

validate() {
  [[ $(python3 -c 'import sys; print(sys.version.split()[0])') == "$PYTHON_VERSION" ]]
  [[ $(rustc --version) == "rustc $RUST_VERSION "* ]]
  [[ $(go version) == "go version go$GO_VERSION linux/amd64" ]]
  [[ $(lean --version 2>/dev/null) == *"4.35.0"* ]]
  [[ $(lean --version 2>/dev/null) == *"$LEAN_COMMIT"* ]]
  [[ $(rustc --version --verbose 2>/dev/null) == *"commit-hash: $RUST_COMMIT"* ]]
  [[ $(git -C "$CODE_PROOF_HOME/src/code-proof" rev-parse HEAD) == "$CODE_PROOF_COMMIT" ]]
}

validate_pin_tool_revisions() {
  local pair name rev
  for pair in "comparator $COMPARATOR_COMMIT" "lean4export $LEAN4EXPORT_COMMIT" "landrun $LANDRUN_COMMIT"; do
    read -r name rev <<<"$pair"
    [[ $(git -C "$PIN_TOOLS_DIR/$name" rev-parse HEAD 2>/dev/null) == "$rev" ]] || {
      echo "setup.sh: $name is not at pinned commit $rev" >&2
      exit 1
    }
  done
}

log "installing elan $ELAN_VERSION and $LEAN_TOOLCHAIN"
install_elan
log "installing CPython $PYTHON_VERSION"
install_python
log "installing Rust $RUST_VERSION"
install_rust
log "installing Go $GO_VERSION"
install_go
log "fetching facebookresearch/code-proof at ${CODE_PROOF_COMMIT:0:12}"
install_code_proof
validate
validate_lake_pins
ensure_systemd_user

if [[ $skip_pin_tools == 0 ]]; then
  log "building statement pinning tools ($COMPARATOR_REV, landrun ${LANDRUN_COMMIT:0:12})"
  prepare_pin_tool_repos
  (cd "$CODE_PROOF_SKILL" && bash scripts/setup-pin-tools.sh "$CODE_PROOF_SKILL/semantics" >/dev/null)
  validate_pin_tool_revisions
fi

if [[ $skip_lake_cache == 0 ]]; then
  log "fetching pinned Lake dependencies and mathlib cache"
  (cd "$CODE_PROOF_SKILL/semantics" && lake exe cache get >/dev/null)
  validate_lake_pins
fi

log "running common preflight"
(cd "$CODE_PROOF_SKILL" && bash scripts/preflight.sh >/dev/null)
log "ready; source tools/code-proof/env.sh or use tools/code-proof/smoke.sh"
