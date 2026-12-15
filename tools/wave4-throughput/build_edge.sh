#!/usr/bin/env bash
set -euo pipefail

if (($# < 2)); then
  echo "usage: $0 GIT_SHA OUTPUT_NAME [TARGET_VOLUME]" >&2
  exit 2
fi

sha="$1"
name="$2"
target_volume="${3:-edge-w4-throughput-rust-target}"
git_repo="${W4_GIT_REPO:-/mnt/e/Khitmee-ERPNext}"
root=/srv/khitmee-w4-throughput
src="$root/build-src/$sha"
out="$root/bin"

mkdir -p "$out"
if [ ! -f "$src/backend-rust/Cargo.toml" ]; then
  rm -rf "$src"
  mkdir -p "$src"
  git -C "$git_repo" archive "$sha" backend-rust | tar -x -C "$src"
fi
test -f "$src/backend-rust/Cargo.toml"

docker run --rm -i \
  -v "$src/backend-rust:/work:ro" \
  -v khitmee-cargo-registry:/usr/local/cargo/registry \
  -v "$target_volume:/target" \
  -v "$out:/out" \
  -e CARGO_TARGET_DIR=/target \
  -e CARGO_INCREMENTAL=1 \
  -e CARGO_BUILD_JOBS=1 \
  -w /work \
  khitmee-rust-builder:local \
  bash -lc '/usr/local/cargo/bin/cargo build --release --bin khitmee-edge --locked && cp -f /target/release/khitmee-edge /out/'"$name"'.tmp && chmod 755 /out/'"$name"'.tmp && mv -f /out/'"$name"'.tmp /out/'"$name"' && sha256sum /out/'"$name"
