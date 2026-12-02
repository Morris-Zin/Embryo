"""Embryo's repository driver for offline checks and local diagnostics."""

from pathlib import Path
import sys
from typing import Any


def check(worktree, timings):
    from autoloop.check_tools import run_legacy_check

    run_legacy_check(Path(__file__).with_name("fast_check.py"), worktree, timings)


def doctor(_worktree, probe, *, windows) -> dict[str, Any]:
    from fast_check import DEV_BOOTSTRAP_COMMAND, missing_dev_tools

    missing = missing_dev_tools()
    python_fix = (
        "winget install -e --id Python.Python.3.14" if windows else "uv python install 3.14"
    )
    checks = {
        "python": {"ok": sys.version_info[:2] == (3, 14), "version": sys.version.split()[0], "fix": python_fix},
        "dev_group": {"ok": not missing, "missing": missing, "fix": DEV_BOOTSTRAP_COMMAND},
        "uv": {"ok": probe(["uv", "--version"]), "fix": "python -m pip install uv"},
        "docker": {
            "ok": probe(["docker", "info"]),
            "fix": "docker desktop start" if windows else "sudo systemctl start docker",
        },
    }
    if windows:
        wsl = ["wsl.exe", "-d", "KhitmeeERPNext", "--"]
        distro = probe([*wsl, "true"])
        checks["KhitmeeERPNext"] = {
            "ok": distro,
            "fix": 'wsl.exe --import KhitmeeERPNext "<install-directory>" "<KhitmeeERPNext-backup.tar>" --version 2',
        }
        checks["docker_in_KhitmeeERPNext"] = {
            "ok": distro and probe([*wsl, "docker", "info"]),
            "fix": "wsl.exe -d KhitmeeERPNext -u root -- service docker start",
        }
    return {"ok": all(c["ok"] for c in checks.values()), "checks": checks}

