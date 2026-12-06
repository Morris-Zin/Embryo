#!/usr/bin/env bash
set -Eeuo pipefail

PROJECT="khitmee-perf"
FORBIDDEN_PROJECT="khitmee-erpnext"
BUILDER_IMAGE="khitmee-rust-builder:local"
CARGO_VOL="khitmee-cargo-registry"
TARGET_VOL="khitmee-rust-target"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"

usage() {
  cat <<'EOF'
Usage: bash tools/dev_fast_sync.sh <subcommand> [options]

Fast inner-loop sync & build tool for the isolated khitmee-perf stack.
Never targets khitmee-erpnext.

Subcommands:
  setup-rust-builder                   Build cached Linux Rust builder image (lld+clang) & volumes
  rust [--profile dev|dev-fast|release] [--bin NAME] [--no-restart]
                                       Incremental Linux x86_64 cargo build + copy to /srv/khitmee-perf/bin
  rust-test [cargo test args...]       Run cargo test --workspace inside cached Linux Rust builder
  docker-build [--tag IMAGE:TAG]       Build production multi-stage backend-rust/Dockerfile image
  python [--services "cashier backend"] [--no-reload]
                                       Fast rsync apps/khitmee_ops -> /srv/khitmee-perf + HUP/restart
EOF
}

assert_isolated_project() {
  if [[ -n "${COMPOSE_PROJECT_NAME:-}" && "$COMPOSE_PROJECT_NAME" != "$PROJECT" ]]; then
    echo "Refusing to run: COMPOSE_PROJECT_NAME='$COMPOSE_PROJECT_NAME', expected '$PROJECT'" >&2
    exit 2
  fi
  if [[ "$PROJECT" == "$FORBIDDEN_PROJECT" ]]; then
    echo "Refusing to target $FORBIDDEN_PROJECT" >&2
    exit 2
  fi
}

verify_perf_container() {
  local container="$1"
  local label
  label="$(docker inspect -f '{{ index .Config.Labels "com.docker.compose.project" }}' "$container" 2>/dev/null || true)"
  [[ "$label" == "$PROJECT" ]]
}

ensure_rust_volumes() {
  docker volume create "$CARGO_VOL" >/dev/null
  docker volume create "$TARGET_VOL" >/dev/null
}

cmd_setup_rust_builder() {
  ensure_rust_volumes
  docker build -t "$BUILDER_IMAGE" - <<'DOCKERFILE'
FROM rust:slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev lld clang ca-certificates \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=clang \
    RUSTFLAGS="-C link-arg=-fuse-ld=lld"
WORKDIR /work
DOCKERFILE
  docker run --rm "$BUILDER_IMAGE" bash -c 'rustc --version && cargo --version && ld.lld --version'
}

ensure_builder_image() {
  if ! docker image inspect "$BUILDER_IMAGE" >/dev/null 2>&1; then
    echo "Builder image $BUILDER_IMAGE missing; building once..."
    cmd_setup_rust_builder
  else
    ensure_rust_volumes
  fi
}

cmd_rust() {
  local profile="release"
  local bin_name="khitmee-edge"
  local no_restart=0
  while (($#)); do
    case "$1" in
      --profile) profile="${2:?}"; shift 2 ;;
      --profile=*) profile="${1#*=}"; shift ;;
      --bin) bin_name="${2:?}"; shift 2 ;;
      --bin=*) bin_name="${1#*=}"; shift ;;
      --no-restart) no_restart=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) echo "Unknown rust option: $1" >&2; exit 2 ;;
    esac
  done

  local workspace="$REPO_ROOT/backend-rust"
  if [[ ! -f "$workspace/Cargo.toml" ]]; then
    echo "Missing $workspace/Cargo.toml" >&2
    exit 2
  fi
  ensure_builder_image

  local cargo_args=(build --bin "$bin_name")
  local target_subdir="debug"
  case "$profile" in
    dev|debug) target_subdir="debug" ;;
    release) cargo_args+=(--release); target_subdir="release" ;;
    *) cargo_args+=(--profile "$profile"); target_subdir="$profile" ;;
  esac

  mkdir -p /srv/khitmee-perf/bin
  local t0 t1
  t0="$(date +%s)"
  docker run --rm -i \
    -v "$workspace:/work:ro" \
    -v "$CARGO_VOL:/usr/local/cargo/registry" \
    -v "$TARGET_VOL:/target" \
    -v "/srv/khitmee-perf/bin:/out" \
    -e CARGO_TARGET_DIR=/target \
    -e CARGO_INCREMENTAL=1 \
    "$BUILDER_IMAGE" \
    bash -se -- "$target_subdir" "$bin_name" "${cargo_args[@]}" <<'BUILD'
set -euo pipefail
target_subdir="$1"
bin_name="$2"
shift 2
cargo "$@"
cp -f "/target/$target_subdir/$bin_name" "/out/$bin_name.tmp"
chmod 755 "/out/$bin_name.tmp"
mv -f "/out/$bin_name.tmp" "/out/$bin_name"
ls -lh "/out/$bin_name"
BUILD
  t1="$(date +%s)"
  echo "Built $bin_name ($profile) -> /srv/khitmee-perf/bin/$bin_name in $((t1 - t0))s"

  if [[ "$no_restart" == "0" ]]; then
    local edge_container edge_port attempt
    edge_port="${PERF_EDGE_PORT:-18088}"
    for edge_container in "${PROJECT}-khitmee-edge-1" "${PROJECT}-edge-1"; do
      if verify_perf_container "$edge_container"; then
        docker restart "$edge_container" >/dev/null
        echo "Restarted $edge_container"
        for ((attempt=1; attempt<=30; attempt++)); do
          if curl -fsS --max-time 2 "http://127.0.0.1:${edge_port}/healthz" 2>/dev/null | grep -q '"db_ok":true'; then
            break
          fi
          sleep 0.5
        done
        if verify_perf_container "${PROJECT}-frontend-1"; then
          docker exec "${PROJECT}-frontend-1" nginx -s reload >/dev/null 2>&1 || true
          echo "Reloaded ${PROJECT}-frontend-1 (nginx upstream refresh)"
        fi
        break
      fi
    done
  fi
}

cmd_rust_test() {
  local workspace="$REPO_ROOT/backend-rust"
  if [[ ! -f "$workspace/Cargo.toml" ]]; then
    echo "Missing $workspace/Cargo.toml" >&2
    exit 2
  fi
  ensure_builder_image
  docker run --rm \
    -v "$workspace:/work:ro" \
    -v "$CARGO_VOL:/usr/local/cargo/registry" \
    -v "$TARGET_VOL:/target" \
    -e CARGO_TARGET_DIR=/target \
    -e CARGO_INCREMENTAL=1 \
    "$BUILDER_IMAGE" \
    cargo test --workspace "$@"
}

cmd_docker_build() {
  local tag="khitmee-edge:local"
  while (($#)); do
    case "$1" in
      --tag) tag="${2:?}"; shift 2 ;;
      --tag=*) tag="${1#*=}"; shift ;;
      -h|--help) usage; exit 0 ;;
      *) echo "Unknown docker-build option: $1" >&2; exit 2 ;;
    esac
  done
  local dockerfile="$REPO_ROOT/backend-rust/Dockerfile"
  if [[ ! -f "$dockerfile" ]]; then
    echo "Missing $dockerfile" >&2
    exit 2
  fi
  local t0 t1
  t0="$(date +%s)"
  docker build -t "$tag" -f "$dockerfile" "$REPO_ROOT/backend-rust"
  t1="$(date +%s)"
  echo "Built $tag from $dockerfile in $((t1 - t0))s"
}

cmd_python() {
  local services="cashier backend"
  local no_reload=0
  while (($#)); do
    case "$1" in
      --services) services="${2:?}"; shift 2 ;;
      --services=*) services="${1#*=}"; shift ;;
      --no-reload) no_reload=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) echo "Unknown python option: $1" >&2; exit 2 ;;
    esac
  done

  local src="$REPO_ROOT/apps/khitmee_ops/"
  local dst="/srv/khitmee-perf/apps/khitmee_ops/"
  mkdir -p "$dst"
  local t0 t1 changes
  t0="$(date +%s)"
  local rsync_args=(
    -a --delete --checksum
    --no-owner --no-group
    --chmod=D755,F644
    --exclude='.git/'
    --exclude='__pycache__/'
    --exclude='*.pyc'
    --exclude='node_modules/'
    --exclude='.venv/'
  )
  changes="$(rsync "${rsync_args[@]}" --itemize-changes "$src" "$dst")"
  if [[ "$(id -u)" == "0" ]]; then
    chown -R 1000:0 "$dst"
  fi
  t1="$(date +%s)"
  if [[ -z "$changes" ]]; then
    echo "python sync: no changes (${t1-t0}s)"
    return 0
  fi
  echo "python sync: updated $(printf '%s\n' "$changes" | wc -l) path(s) in $((t1 - t0))s"

  if [[ "$no_reload" == "1" ]]; then
    return 0
  fi
  local svc container
  for svc in $services; do
    container="${PROJECT}-${svc}-1"
    if ! verify_perf_container "$container"; then
      continue
    fi
    if [[ "$svc" == "cashier" || "$svc" == "backend" || "$svc" == "counter-read" ]]; then
      docker kill -s HUP "$container" >/dev/null 2>&1 || docker restart "$container" >/dev/null
      echo "Reloaded $container (SIGHUP)"
    else
      docker restart "$container" >/dev/null
      echo "Restarted $container"
    fi
  done
}

assert_isolated_project
if (($# < 1)); then
  usage
  exit 2
fi
sub="$1"
shift
case "$sub" in
  setup-rust-builder) cmd_setup_rust_builder "$@" ;;
  rust) cmd_rust "$@" ;;
  rust-test) cmd_rust_test "$@" ;;
  docker-build) cmd_docker_build "$@" ;;
  python) cmd_python "$@" ;;
  -h|--help) usage ;;
  *) echo "Unknown subcommand: $sub" >&2; usage >&2; exit 2 ;;
esac
