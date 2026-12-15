#!/usr/bin/env bash
set -Eeuo pipefail

ROOT="${W5_ROOT:-/srv/khitmee-w5-ceiling}"
REPO="${W5_REPO:-/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-47aac85e-7e8f8d29f420f07e}"
TARGET_VOLUME=edge-w5-ceiling-rust-target
SOURCE_TARGET_VOLUME=edge-wave2-rust-target

mkdir -p "$ROOT" "$ROOT/docker" "$ROOT/runs"
cp "$REPO"/tools/wave4-throughput/*.sh "$REPO"/tools/wave4-throughput/*.py "$ROOT/"

python3 - "$ROOT" "$REPO" <<'PY'
import pathlib
import sys

root = pathlib.Path(sys.argv[1])
repo = sys.argv[2]
replacements = [
    ("edge-w4-throughput", "edge-w5-ceiling"),
    ("khitmeew4throughput", "khitmeew5ceiling"),
    ("khitmee-w4-throughput", "khitmee-w5-ceiling"),
    ("khitmee-w4", "khitmee-w5"),
    ("w4t", "w5t"),
    ("wave4 private", "wave5 private"),
    ("39186", "39286"),
    ("39188", "39288"),
    ("/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-a77c299b-68e30c530b8bf360", repo),
]
for path in root.iterdir():
    if not path.is_file() or path.suffix not in {".sh", ".py"}:
        continue
    text = path.read_text()
    for old, new in replacements:
        text = text.replace(old, new)
    path.write_text(text)
PY

cp "$REPO/tools/wave5-ceiling/start_stack.sh" "$ROOT/start_stack.sh"
cp "$REPO/tools/wave5-ceiling/run_abba.sh" "$ROOT/run_abba.sh"
cp "$REPO/tools/wave5-ceiling/run_decomposition.sh" "$ROOT/run_decomposition.sh"
cp "$REPO/tools/wave5-ceiling/run_required_gates.sh" "$ROOT/run_required_gates.sh"
cp "$REPO/tools/wave5-ceiling/copy_phase2_artifacts.sh" "$ROOT/copy_phase2_artifacts.sh"
cp "$REPO/tools/wave5-ceiling/engine_attribution.py" "$ROOT/engine_attribution.py"
cp "$REPO/tools/wave5-ceiling/analyze_python_locks.py" "$ROOT/analyze_python_locks.py"
chmod +x "$ROOT"/*.sh

if [[ ! -f "$ROOT/docker/.env" ]]; then
  cp "$REPO/perf-suite/docker/.env" "$ROOT/docker/.env"
  chmod 600 "$ROOT/docker/.env" 2>/dev/null || true
fi
python3 - "$ROOT/docker/.env" /srv/khitmee-w3-cashier/docker/.env <<'PY_ENV'
import pathlib
import sys

target = pathlib.Path(sys.argv[1])
fixture_env = pathlib.Path(sys.argv[2])
if target.exists() and fixture_env.exists():
    def db_password(path):
        for line in path.read_text().splitlines():
            if line.startswith("DB_PASSWORD="):
                return line.split("=", 1)[1]
        return ""
    fixture_password = db_password(fixture_env)
    if fixture_password:
        lines = target.read_text().splitlines()
        replaced = False
        for index, line in enumerate(lines):
            if line.startswith("DB_PASSWORD="):
                lines[index] = "DB_PASSWORD=" + fixture_password
                replaced = True
        if not replaced:
            lines.append("DB_PASSWORD=" + fixture_password)
        target.write_text("\n".join(lines) + "\n")
PY_ENV
ln -sfn /srv/khitmee-w3-cashier/pristine-inventory "$ROOT/pristine-inventory"

"$ROOT/ensure_slice.sh"
"$ROOT/ensure_volumes.sh"

docker volume create "$TARGET_VOLUME" >/dev/null
if docker volume inspect "$SOURCE_TARGET_VOLUME" >/dev/null 2>&1; then
  docker run --rm \
    -v "$SOURCE_TARGET_VOLUME:/from:ro" \
    -v "$TARGET_VOLUME:/to" \
    khitmee-rust-builder:local \
    bash -lc 'if [ -z "$(ls -A /to 2>/dev/null)" ]; then cp -a /from/. /to/; fi'
fi

printf 'wave5 harness ready root=%s\n' "$ROOT"
