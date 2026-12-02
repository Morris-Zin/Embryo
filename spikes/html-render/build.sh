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
    # litehtml-sys omits Gumbo's MSVC compatibility include on Windows.
    if [ "$name" = litehtml ]; then
      LITEHTML_SPIKE_INCLUDE="$(cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc --features litehtml |
        python -c 'import json,sys,pathlib; p=next(p for p in json.load(sys.stdin)["packages"] if p["name"]=="litehtml-sys"); print(pathlib.Path(p["manifest_path"]).parent / "vendor/litehtml/include/litehtml")')"
      export LITEHTML_SPIKE_INCLUDE
    fi
    CL="${CL:-} /utf-8 /I\"$(pwd -W)/msvc-compat\"" \
      CXXFLAGS="${CXXFLAGS:-} /permissive- /Zc:__cplusplus" \
      cmd.exe //c "..\..\desktop-frontend\cargo-msvc.cmd cargo build --locked --release $feat"
    cp target/release/html-render-spike.exe "out/bin/$name.exe"
    ls -l "out/bin/$name.exe"
  done
done
