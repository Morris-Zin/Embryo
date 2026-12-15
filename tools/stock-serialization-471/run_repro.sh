#!/usr/bin/env bash
set -Eeuo pipefail
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO="${S471_REPO:-$(cd "$SCRIPT_DIR/../.." && pwd)}"
OUT="${1:-$REPO/docs/verification/stock-serialization-471.json}"
python3 "$SCRIPT_DIR/stock_serialization_471.py" --json-out "$OUT"
