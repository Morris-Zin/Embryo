"""Smoke-test a built Embryo assurance wheel outside its source checkout."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import tempfile
import venv
from pathlib import Path
from zipfile import ZipFile

_PROJECT = """\
schema_version = 1
inventory = ["checks.py"]
fixtures = ".embryo/fixtures"

[packs.checks]
all_tiers = ["example.answer"]
canaries = ".embryo/canaries"
"""

_CHECKS = """\
from verify.kernel.model import LawKind


class Answer:
    def reset(self):
        pass

    def snapshot(self):
        return 42


class IncorrectAnswer(Answer):
    def snapshot(self):
        return 0


def register(registry):
    registry.register_world("answer", Answer)
    registry.register_world("wrong_answer", IncorrectAnswer)

    @registry.law("example.answer", LawKind.INVARIANT, world="answer")
    def verify_answer(ctx):
        ctx.check_equal(ctx.world.snapshot(), 42)
"""


def _run(*command: str | Path, cwd: Path, env: dict[str, str], expected: int = 0) -> str:
    process = subprocess.run(command, cwd=cwd, env=env, capture_output=True, text=True, timeout=120, check=False)
    if process.returncode != expected:
        raise RuntimeError(f"{command!r} exited {process.returncode}, expected {expected}\n{process.stdout}{process.stderr}")
    return process.stdout


def _check_contents(wheel: Path) -> None:
    with ZipFile(wheel) as archive:
        contents = set(archive.namelist())
    required = {"autoloop/cli.py", "verify/__main__.py", "verify/cli.py", "verify/kernel/runner.py"}
    missing = required - contents
    if missing:
        raise RuntimeError(f"wheel lacks runtime modules {sorted(missing)}")
    excluded = ("verify/packs/erpnext/", "verify/bench/", "verify/campaigns/", "apps/", "frappe-config/")
    if any(path.startswith(excluded) for path in contents):
        raise RuntimeError("wheel includes repository-specific application or bench code")


def _make_project(repo: Path) -> Path:
    (repo / ".embryo/canaries").mkdir(parents=True)
    (repo / ".autoloop").mkdir()
    project = repo / ".embryo/verify.toml"
    project.write_text(_PROJECT, encoding="utf-8")
    (repo / "checks.py").write_text(_CHECKS, encoding="utf-8")
    (repo / ".embryo/canaries/wrong-answer.json").write_text(
        json.dumps({"case_id": "wrong-answer", "law_ids": ["example.answer"], "world": "wrong_answer",
                    "description": "Return an incorrect answer"}),
        encoding="utf-8",
    )
    (repo / ".autoloop/config.json").write_text(
        json.dumps({"schema_version": 1, "default_branch": "main", "trusted_owners": ["owner"],
                    "critical_policy_globs": [".autoloop/**"]}),
        encoding="utf-8",
    )
    return project


def _commit(repo: Path, env: dict[str, str]) -> None:
    _run("git", "add", "-A", cwd=repo, env=env)
    _run("git", "-c", "user.name=Wheel Smoke", "-c", "user.email=smoke@example.invalid", "-c", "commit.gpgsign=false",
         "commit", "-qm", "Portable wheel smoke fixture", cwd=repo, env=env)


def smoke(wheel: Path, demo: Path | None = None) -> None:
    _check_contents(wheel)
    env = os.environ.copy()
    for name in ("PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV"):
        env.pop(name, None)
    env["PYTHONNOUSERSITE"] = "1"

    with tempfile.TemporaryDirectory(prefix="embryo-wheel-smoke-") as directory:
        root = Path(directory)
        virtualenv = root / "venv"
        venv.EnvBuilder(with_pip=True).create(virtualenv)
        scripts = virtualenv / ("Scripts" if os.name == "nt" else "bin")
        suffix = ".exe" if os.name == "nt" else ""
        python = scripts / f"python{suffix}"
        verify = scripts / f"embryo-verify{suffix}"
        autoloop = scripts / f"autoloop{suffix}"
        _run(python, "-m", "pip", "install", "--quiet", wheel, cwd=root, env=env)

        repo = root / "foreign-repo"
        project = _make_project(repo)
        _run("git", "init", "--quiet", "--initial-branch=main", cwd=repo, env=env)
        _commit(repo, env)
        verdict = root / "verdict.json"
        command = (verify, "--project", project, "run", "--tier", "edit", "--json", verdict)
        _run(*command, cwd=root, env=env)
        result = json.loads(verdict.read_text(encoding="utf-8"))
        if result["verdict"] != "pass" or result["required_ids"] != ["example.answer"]:
            raise RuntimeError("installed kernel failed to verify the foreign project's required law")
        report = _run(verify, "--project", project, "report", "--verdict", verdict, cwd=root, env=env)
        if "example.answer" not in report:
            raise RuntimeError("installed kernel report omitted the foreign project's law")

        (repo / "checks.py").write_text(_CHECKS.replace("return 42", "return 41"), encoding="utf-8")
        _commit(repo, env)
        _run(*command, cwd=root, env=env, expected=1)
        result = json.loads(verdict.read_text(encoding="utf-8"))
        if result["results"][0]["outcome"] != "fail":
            raise RuntimeError("installed kernel failed to produce a law violation for the incorrect answer")
        _run(verify, "--project", project, "replay", "--pack", "checks", "--law", "example.answer",
             cwd=root, env=env, expected=1)

        _run(autoloop, "--repo", repo, "init", "--run-id", "wheel-smoke", "--goal", "Verify the portable installation",
             cwd=root, env=env)
        if not (repo / ".autoloop/runs/wheel-smoke.json").is_file():
            raise RuntimeError("installed Autoloop failed to initialize a checkpoint in the foreign project")
        if demo is not None:
            print(_run(python, "-I", "-B", demo, cwd=root, env=env), end="")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wheel", type=Path)
    parser.add_argument("--demo", type=Path, help="Run the portable example with the installed interpreter")
    args = parser.parse_args()
    demo = args.demo.resolve(strict=True) if args.demo is not None else None
    smoke(args.wheel.resolve(strict=True), demo)
    print("Portable wheel smoke passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
