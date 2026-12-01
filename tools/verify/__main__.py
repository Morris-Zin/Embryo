"""Directory execution entry point for ``python tools/verify``."""

from __future__ import annotations

import sys
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.cli import main


if __name__ == "__main__":
	raise SystemExit(main())
