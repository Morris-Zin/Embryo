"""Native Bash selection and script transport for local tests."""

import os
import shutil
import subprocess
from pathlib import Path


def find_bash() -> str | None:
    if os.name != "nt":
        return shutil.which("bash")

    # Prefer Git for Windows. The System32 bash.exe shim needs WSL and does
    # not accept Git Bash's drive paths or use the native Python environment.
    git = shutil.which("git")
    roots = list(Path(git).parents[:3]) if git else []
    for key in ("ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"):
        if directory := os.environ.get(key):
            roots.append(Path(directory) / "Git")
    for root in roots:
        bash = root / "bin" / "bash.exe"
        if bash.is_file():
            return str(bash)

    windows = Path(os.environ.get("SystemRoot", r"C:\Windows")).resolve()
    for directory in os.get_exec_path():
        bash = Path(directory) / "bash.exe"
        if directory and bash.is_file() and not bash.resolve().is_relative_to(windows):
            return str(bash.resolve())
    return None


def run_script(bash: str, script: str, *, syntax_only=False, **kwargs) -> subprocess.CompletedProcess[str]:
    # Binary stdin keeps the script's LF bytes and avoids Windows argv quoting.
    argv = [bash, "-n" if syntax_only else "-s"]
    result = subprocess.run(argv, input=script.encode("utf-8"), capture_output=True, timeout=15, **kwargs)

    def text(output: bytes) -> str:
        return output.decode("utf-8", errors="replace").replace("\r\n", "\n")

    return subprocess.CompletedProcess(argv, result.returncode, text(result.stdout), text(result.stderr))
