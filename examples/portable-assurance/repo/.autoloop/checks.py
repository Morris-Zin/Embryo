"""Repository-owned checks that Autoloop reads from the frozen base."""

import subprocess
import sys
from pathlib import Path


def check(worktree, _timings):
    subprocess.run([sys.executable, "-B", "-m", "unittest", "test_overlap"], cwd=worktree, check=True)
    verify = Path(sys.executable).with_name("embryo-verify")
    subprocess.run(
        [str(verify), "--project", ".embryo/verify.toml", "run", "--tier", "edit"],
        cwd=worktree,
        check=True,
    )
