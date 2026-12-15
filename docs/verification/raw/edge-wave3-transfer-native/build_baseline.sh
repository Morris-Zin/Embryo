#!/usr/bin/env bash
set -euo pipefail

repo=/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-4d6386a5-244efed02375fefe
base=/srv/khitmee-w3-transfer/baseline-src
out=/srv/khitmee-w3-transfer/bin

mkdir -p "$out"
if [ ! -f "$base/backend-rust/Cargo.toml" ]; then
  rm -rf "$base"
  mkdir -p "$base"
  cd /mnt/e/Khitmee-ERPNext
  git archive 7966264e35ed21145839993a892dfa70a1c69943 backend-rust | tar -x -C "$base"
fi
test -f "$base/backend-rust/Cargo.toml"

docker run --rm -i \
  -v "$base/backend-rust:/work:ro" \
  -v khitmee-cargo-registry:/usr/local/cargo/registry \
  -v khitmee-w3-transfer-baseline-target:/target \
  -v "$out:/out" \
  -e CARGO_TARGET_DIR=/target \
  -e CARGO_INCREMENTAL=1 \
  -e CARGO_BUILD_JOBS=1 \
  -w /work \
  khitmee-rust-builder:local \
  bash -lc '/usr/local/cargo/bin/cargo build --release --bin khitmee-edge --locked && cp -f /target/release/khitmee-edge /out/khitmee-edge-wave2.tmp && chmod 755 /out/khitmee-edge-wave2.tmp && mv -f /out/khitmee-edge-wave2.tmp /out/khitmee-edge-wave2 && sha256sum /out/khitmee-edge-wave2'
