#!/usr/bin/env bash
# Build baseline (Slint only), +blitz and +litehtml with the app's release profile.
# usage: ./build.sh [baseline blitz litehtml]
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p out/bin
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
for v in "${@:-baseline blitz litehtml}"; do
  for name in $v; do
    feat=""; [ "$name" != baseline ] && feat="--features $name"
    echo "== $name $(date +%T)"
    cmd.exe //c "..\..\desktop-frontend\cargo-msvc.cmd cargo build --release $feat"
    cp target/release/html-render-spike.exe "out/bin/$name.exe"
    ls -l "out/bin/$name.exe"
  done
done
