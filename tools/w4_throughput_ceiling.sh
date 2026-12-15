#!/usr/bin/env bash
set -Eeuo pipefail

ROOT=/srv/khitmee-w4-throughput
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
TEMPLATE_DIR="$REPO_ROOT/tools/wave4-throughput"
DEFAULT_PRISTINE=/srv/khitmee-w3-cashier/pristine-inventory

usage() {
  cat <<'EOF_USAGE'
Usage: bash tools/w4_throughput_ceiling.sh <command> [args]

Commands:
  install --edge-binary PATH [--candidate-binary PATH]
  run RATE LABEL DURATION [baseline|candidate]
  abba RATE LABEL DURATION
  gates
  capture-cgroup OUTPUT.json
  teardown

Environment overrides:
  W4_REPO                  Repository path as seen by WSL (default: this checkout)
  W4_ENV_SOURCE            perf-suite/docker/.env source (default: /srv/khitmee-w3-cashier/docker/.env)
  W4_PRISTINE_SOURCE       Restored inventory source (default: /srv/khitmee-w3-cashier/pristine-inventory when present)
EOF_USAGE
}

copy_harness() {
  mkdir -p "$ROOT/docker" "$ROOT/bin" "$ROOT/runs"
  cp "$TEMPLATE_DIR"/*.sh "$TEMPLATE_DIR"/*.py "$ROOT/"
  chmod +x "$ROOT"/*.sh
}

install_stack() {
  local edge_binary="" candidate_binary=""
  while (($#)); do
    case "$1" in
      --edge-binary)
        [[ $# -ge 2 ]] || { echo "missing value for --edge-binary" >&2; exit 2; }
        edge_binary="$2"; shift 2 ;;
      --edge-binary=*)
        edge_binary="${1#--edge-binary=}"; shift ;;
      --candidate-binary)
        [[ $# -ge 2 ]] || { echo "missing value for --candidate-binary" >&2; exit 2; }
        candidate_binary="$2"; shift 2 ;;
      --candidate-binary=*)
        candidate_binary="${1#--candidate-binary=}"; shift ;;
      *) echo "unknown install argument: $1" >&2; exit 2 ;;
    esac
  done
  copy_harness
  export W4_REPO="${W4_REPO:-$REPO_ROOT}"
  if [[ -n "$edge_binary" ]]; then
    [[ -x "$edge_binary" ]] || { echo "edge binary is not executable: $edge_binary" >&2; exit 2; }
    cp "$edge_binary" "$ROOT/bin/khitmee-edge-baseline"
    chmod +x "$ROOT/bin/khitmee-edge-baseline"
  fi
  if [[ -n "$candidate_binary" ]]; then
    [[ -x "$candidate_binary" ]] || { echo "candidate binary is not executable: $candidate_binary" >&2; exit 2; }
    cp "$candidate_binary" "$ROOT/bin/khitmee-edge-candidate"
    chmod +x "$ROOT/bin/khitmee-edge-candidate"
  elif [[ -n "$edge_binary" && ! -e "$ROOT/bin/khitmee-edge-candidate" ]]; then
    cp "$ROOT/bin/khitmee-edge-baseline" "$ROOT/bin/khitmee-edge-candidate"
    chmod +x "$ROOT/bin/khitmee-edge-candidate"
  fi
  [[ -x "$ROOT/bin/khitmee-edge-baseline" ]] || { echo "missing $ROOT/bin/khitmee-edge-baseline; pass --edge-binary" >&2; exit 2; }
  [[ -x "$ROOT/bin/khitmee-edge-candidate" ]] || { echo "missing $ROOT/bin/khitmee-edge-candidate; pass --candidate-binary or --edge-binary" >&2; exit 2; }
  if [[ ! -e "$ROOT/pristine-inventory" ]]; then
    local pristine="${W4_PRISTINE_SOURCE:-$DEFAULT_PRISTINE}"
    [[ -d "$pristine/db" && -d "$pristine/sites" && -d "$pristine/redis-queue" ]] || {
      echo "missing pristine inventory; set W4_PRISTINE_SOURCE" >&2
      exit 2
    }
    ln -s "$pristine" "$ROOT/pristine-inventory"
  fi
  "$ROOT/ensure_slice.sh"
  "$ROOT/ensure_volumes.sh"
  "$ROOT/sync_infra.sh"
  docker volume create edge-w4-throughput-rust-target >/dev/null
  if docker volume inspect edge-wave2-rust-target >/dev/null 2>&1; then
    if ! docker run --rm -v edge-w4-throughput-rust-target:/target alpine sh -c 'test -n "$(ls -A /target 2>/dev/null)"' >/dev/null 2>&1; then
      docker run --rm -v edge-wave2-rust-target:/from:ro -v edge-w4-throughput-rust-target:/to alpine sh -c 'cp -a /from/. /to/' >/dev/null
    fi
  fi
  printf 'wave4 harness installed at %s\n' "$ROOT"
}

require_installed() {
  [[ -x "$ROOT/run_timed.sh" ]] || { echo "run install first" >&2; exit 2; }
}

if (($# < 1)); then
  usage >&2
  exit 2
fi
command_name="$1"
shift
case "$command_name" in
  install)
    install_stack "$@"
    ;;
  run)
    require_installed
    (($# >= 3)) || { echo "usage: run RATE LABEL DURATION [baseline|candidate]" >&2; exit 2; }
    export W4_REPO="${W4_REPO:-$REPO_ROOT}"
    "$ROOT/run_timed.sh" "$@"
    ;;
  abba)
    require_installed
    (($# == 3)) || { echo "usage: abba RATE LABEL DURATION" >&2; exit 2; }
    export W4_REPO="${W4_REPO:-$REPO_ROOT}"
    "$ROOT/run_abba.sh" "$@"
    ;;
  gates)
    require_installed
    export W4_REPO="${W4_REPO:-$REPO_ROOT}"
    "$ROOT/run_required_gates.sh"
    ;;
  capture-cgroup)
    require_installed
    (($# == 1)) || { echo "usage: capture-cgroup OUTPUT.json" >&2; exit 2; }
    "$ROOT/capture_cgroup.sh" "$1"
    ;;
  teardown)
    require_installed
    "$ROOT/teardown.sh"
    ;;
  -h|--help|help)
    usage
    ;;
  *)
    echo "unknown command: $command_name" >&2
    usage >&2
    exit 2
    ;;
esac
