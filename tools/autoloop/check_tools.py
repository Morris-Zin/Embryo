"""Run trusted repository checks and collect local diagnostics."""

from __future__ import annotations

from collections import Counter
import concurrent.futures
import importlib.util
import json
import math
import os
from pathlib import Path
import runpy
import subprocess
import sys
from tempfile import TemporaryDirectory
import types
from threading import current_thread
from time import monotonic
from typing import Any


def _run_check_command(
    command: list[str] | str, cwd: Path, *, input_text: str | None = None,
) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(
        command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        encoding="utf-8", errors="replace", input=input_text,
    )
    if result.stdout:
        print(result.stdout, end="", file=sys.stderr)
    return result


def run_shard_check_command(command: str, worktree: Path, *, desktop: bool) -> subprocess.CompletedProcess[str]:
    from autoloop.desktop_checks import desktop_cargo_environment

    with desktop_cargo_environment(worktree, command, desktop=desktop) as env:
        return subprocess.run(
            command, cwd=worktree, shell=True, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            encoding="utf-8", errors="replace", check=False,
        )


def _adapter_args(action: str, tooling: Path, worktree: Path) -> list[str]:
    from autoloop.trusted_tooling import RUNTIME_DIR

    script = tooling / RUNTIME_DIR / "autoloop/check_tools.py"
    if not script.is_file():
        script = Path(__file__).resolve()
    return [sys.executable, "-E", "-P", "-B", str(script), action, str(tooling), str(worktree)]


def verify_with_trusted_tooling(
    tooling: Path, worktree: Path, repo: Path, run_id: str, *,
    shard_id: str | None, base_ref: str | None, head_sha: str, lint_base_sha: str,
    uses_stack_contract: bool = False,
) -> dict[str, Any]:
    from autoloop.guard import GuardError

    request = {
        "run_id": run_id, "shard_id": shard_id, "base_ref": base_ref, "head_ref": head_sha,
        "lint_base_sha": lint_base_sha, "uses_stack_contract": uses_stack_contract,
    }
    proc = subprocess.run(
        [*_adapter_args("verify", tooling, worktree), str(repo)], cwd=tooling,
        input=json.dumps(request), encoding="utf-8", capture_output=True,
    )
    if proc.returncode:
        message = proc.stderr.strip()
        if "changes outside allowed_paths:" in message and "--base-ref" not in message:
            message += ". For an already-integrated dependency PR, pass --base-ref <integration-commit> (or --base-sha)."
        raise GuardError(message or f"trusted verify-untampered failed with exit {proc.returncode}")
    result = json.loads(proc.stdout)
    for warning in result.pop("lint_warnings", []):
        print(f"WARNING: inherited static lint: {warning}", file=sys.stderr)
    return result


def time_check_commands(
    tooling: Path, worktree: Path, commands: list[tuple[str, str]], steps: dict[str, float], *, skip_fast_check: bool,
    lint_scope: dict[str, Any] | None, desktop_shards: frozenset[str] = frozenset(),
) -> bool:
    from autoloop.guard import CheckCommandError, GuardError
    from autoloop.trusted_tooling import RUNTIME_DIR, read_check_profile

    profile = read_check_profile(tooling)
    ran_fast_check = not skip_fast_check and profile.driver is not None
    if not ran_fast_check and not commands and (not skip_fast_check or (tooling / RUNTIME_DIR).is_dir()):
        raise GuardError("check requires a repository verification driver or frozen shard checks")
    if ran_fast_check:
        if not (tooling / profile.driver).is_file():
            raise GuardError(f"trusted tooling is missing {profile.name}")
        request = {"driver": profile.driver, "legacy": profile.legacy, "lint_scope": lint_scope}
        completed = False
        with TemporaryDirectory(prefix="autoloop-timing-") as temp:
            timing_file = Path(temp) / "jobs.json"
            argv = [*_adapter_args("repository-check", tooling, worktree), str(timing_file)]
            started = monotonic()
            try:
                proc = _run_check_command(argv, tooling, input_text=json.dumps(request))
            finally:
                steps[profile.name] = round(monotonic() - started, 3)
                if timing_file.is_file():
                    try:
                        result = json.loads(timing_file.read_text(encoding="utf-8"))
                        timings = result["timings"]
                        if not isinstance(timings, dict) or not all(
                            isinstance(name, str) and name and type(value) in (int, float)
                            and math.isfinite(value) and value >= 0 for name, value in timings.items()
                        ):
                            raise ValueError("invalid job timings")
                        steps.update(timings)
                        completed = result["completed"] is True
                    except (KeyError, TypeError, ValueError) as exc:
                        raise CheckCommandError(
                            profile.name, f"{profile.name} returned invalid check evidence", str(exc),
                        ) from exc
        if proc.returncode:
            raise CheckCommandError(profile.name, f"{profile.name} failed with exit {proc.returncode}", proc.stdout)
        if not completed:
            raise CheckCommandError(profile.name, f"{profile.name} exited without completing its check", proc.stdout)

    for index, (shard_id, command) in enumerate(commands, 1):
        name = f"{shard_id} #{index}: {command}"
        started = monotonic()
        try:
            proc = run_shard_check_command(command, worktree, desktop=shard_id in desktop_shards)
            if proc.stdout:
                print(proc.stdout, end="", file=sys.stderr)
        finally:
            steps[name] = round(monotonic() - started, 3)
        if proc.returncode:
            raise CheckCommandError(
                f"{shard_id}-check-{index}", f"shard {shard_id!r} check {command!r} failed with exit {proc.returncode}",
                proc.stdout,
            )
    return ran_fast_check


def warn_slow_checks(steps: dict[str, float], previous: dict[str, float]) -> None:
    slowest = sorted(
        ((name, seconds) for name, seconds in steps.items() if seconds > 60),
        key=lambda item: item[1], reverse=True,
    )
    if not slowest:
        return
    print("WARNING: check steps exceeded 60s (slowest first)", file=sys.stderr)
    for name, seconds in slowest:
        before = previous.get(name)
        detail = f" (regressed from {before:.1f}s to {seconds:.1f}s)" if before is not None and before < seconds else ""
        print(f"  {seconds:.1f}s {name}{detail}", file=sys.stderr)


def _reachable(command: list[str]) -> bool:
    try:
        return subprocess.run(
            command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            timeout=15, check=False,
        ).returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def doctor(repo: Path, *, windows: bool = os.name == "nt") -> dict[str, Any]:
    from autoloop.guard import GuardError, git_rev_parse
    from autoloop.trusted_tooling import materialize_tooling, read_check_profile

    with TemporaryDirectory(prefix="autoloop-doctor-") as directory:
        tooling = Path(directory)
        materialize_tooling(
            repo, tooling, {"base_sha": git_rev_parse(repo, "HEAD"), "shards": {}}, {}, checking_shard=None,
        )
        profile = read_check_profile(tooling)
        if profile.driver is not None and not profile.legacy:
            script = tooling / profile.driver
            if not script.is_file():
                raise GuardError(f"trusted tooling is missing {profile.name}")
            paths = sys.path[:]
            try:
                sys.path.insert(0, str(tooling))
                sys.path.insert(0, str(script.parent))
                diagnose = runpy.run_path(str(script)).get("doctor")
                if diagnose is not None:
                    return diagnose(repo, _reachable, windows=windows)
            finally:
                sys.path[:] = paths
    checks = {
        "python": {
            "ok": sys.version_info[:2] >= (3, 11),
            "version": sys.version.split()[0],
            "fix": "Install Python 3.11 or later",
        },
        "git": {"ok": _reachable(["git", "--version"]), "fix": "Install Git"},
    }
    return {"ok": all(c["ok"] for c in checks.values()), "checks": checks}

def _trusted_modules(tooling: Path):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    if (tooling / "tools/autoloop/guard.py").is_file() and (tooling / "tools/autoloop/static_rules.py").is_file():
        sys.path.insert(0, str(tooling / "tools"))
    from autoloop import guard, static_rules

    rules = tooling / ".autoloop/rules"
    evaluate = guard.evaluate_file_map
    lint = static_rules.lint_repo
    load_config = guard.load_config

    def trusted_config(_repo):
        config = load_config(tooling)
        config["critical_policy_globs"] = [
            *(config.get("critical_policy_globs") or []),
            ".claude/skills/autoloop/**", ".agents/skills/autoloop/**",
        ]
        return config

    guard.load_config = trusted_config
    guard.evaluate_file_map = lambda _rules, files: evaluate(rules, files)
    static_rules.lint_repo = lambda root, **kwargs: lint(root, **{**kwargs, "rules_dir": rules})
    return guard, static_rules


def _load_coordinator_module(fullname: str, path: Path) -> None:
    spec = importlib.util.spec_from_file_location(fullname, path)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load trusted coordinator module {fullname}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[fullname] = module
    spec.loader.exec_module(module)
    package_name, _, module_name = fullname.rpartition(".")
    package = sys.modules.get(package_name)
    if package is not None:
        setattr(package, module_name, module)


def _ensure_stack_proof_importable() -> None:
    try:
        importlib.import_module("autoloop.stack_model")
        importlib.import_module("autoloop.stack_proof")
        return
    except ModuleNotFoundError as exc:
        if exc.name not in {
            "autoloop.stack_model",
            "autoloop.stack_proof",
            "autoloop.verification",
            "autoloop.verification.digests",
            "autoloop.verification.schemas",
        }:
            raise

    package = sys.modules.get("autoloop")
    coordinator_dir = Path(__file__).resolve().parent
    if package is None or not (coordinator_dir / "stack_proof.py").is_file():
        raise ImportError("trusted stack resolver is unavailable")
    verification_name = "autoloop.verification"
    if verification_name not in sys.modules:
        verification = types.ModuleType(verification_name)
        verification.__path__ = [str(coordinator_dir / "verification")]
        sys.modules[verification_name] = verification
        setattr(package, "verification", verification)
    for name in ("stack_model", "stack_proof"):
        fullname = f"autoloop.{name}"
        if fullname not in sys.modules:
            _load_coordinator_module(fullname, coordinator_dir / f"{name}.py")


def _shard_lint_violations(violations, base_counts, changed_paths):
    counts = Counter(violation.rule_id for violation in violations)
    increased = {rule for rule, count in counts.items() if count > base_counts.get(rule, 0)}
    failures, inherited = [], []
    for violation in violations:
        if violation.path in changed_paths or violation.rule_id in increased:
            failures.append(violation)
        else:
            inherited.append(violation)
    return failures, inherited, dict(sorted(counts.items())), increased


def _format_violation(violation) -> str:
    return f"{violation.rule_id}:{violation.path}:{violation.line}:{violation.message}"


def verify_checked_tree(guard, target: Path, repo: Path, request: dict[str, Any]) -> dict[str, Any]:
    guard.assert_clean_worktree_for_check(target, run_id=request["run_id"])
    lint_base_sha = request.pop("lint_base_sha")
    if request.pop("uses_stack_contract", False):
        _ensure_stack_proof_importable()
    if request["shard_id"] is None:
        result = guard.verify_untampered(repo, git_repo=target, **request)
        return {**result, "static_lint": {"head_counts": {}, "warning_count": 0}, "lint_scope": None}

    evaluate = guard.evaluate_file_map
    # --base-ref can change the allowed-path comparison. The lint ratchet is
    # always bound to the frozen run base and uses the same rules for both trees.
    shard_base = guard.git_merge_base(target, lint_base_sha, request["head_ref"])
    changed_paths = {
        entry.path for entry in guard.git_diff_tree_entries(target, shard_base, request["head_ref"])
    }
    base_counts = Counter()
    head_counts = {}
    warnings = []

    def scoped_evaluate(rules_dir, head_files):
        head_violations = evaluate(rules_dir, head_files)
        if request["head_ref"] == lint_base_sha:
            base_violations = head_violations
        else:
            base_violations = evaluate(rules_dir, guard.git_read_tree_blobs(target, lint_base_sha))
        base_counts.update(violation.rule_id for violation in base_violations)
        failures, inherited, counts, increased = _shard_lint_violations(head_violations, base_counts, changed_paths)
        if failures:
            details = "; ".join(_format_violation(violation) for violation in failures[:5])
            if increased:
                deltas = ", ".join(f"{rule} {base_counts[rule]} -> {counts[rule]}" for rule in sorted(increased))
                details = f"rule counts increased ({deltas}); {details}"
            raise guard.GuardError(f"shard static lint: {details}")
        head_counts.update(counts)
        warnings.extend(_format_violation(violation) for violation in inherited)
        return []

    guard.evaluate_file_map = scoped_evaluate
    result = guard.verify_untampered(repo, git_repo=target, **request)
    return {
        **result,
        "static_lint": {
            "base_sha": lint_base_sha, "base_counts": dict(sorted(base_counts.items())),
            "head_counts": head_counts, "warning_count": len(warnings),
        },
        "lint_scope": {"base_counts": dict(base_counts), "changed_paths": sorted(changed_paths)},
        "lint_warnings": warnings,
    }


def run_timed_repository_check(tooling: Path, repo: Path, timing_file: Path, request: dict[str, Any]) -> None:
    """Run a trusted snapshot driver against the candidate checkout."""
    _, static_rules = _trusted_modules(tooling)
    lint_scope = request["lint_scope"]
    if lint_scope is not None:
        # A project driver may also call lint_repo. Preserve the shard's ratchet.
        lint = static_rules.lint_repo
        changed_paths = set(lint_scope["changed_paths"])

        def scoped_lint(root, **kwargs):
            violations = lint(root, **kwargs)
            if Path(root).resolve() != repo:
                return violations
            failures, _, _, _ = _shard_lint_violations(violations, lint_scope["base_counts"], changed_paths)
            return failures

        static_rules.lint_repo = scoped_lint
    script = tooling / request["driver"]
    sys.path.insert(0, str(tooling))
    sys.path.insert(0, str(script.parent))
    sys.argv = [str(script)]
    timings = {}
    completed = False
    try:
        if request["legacy"]:
            run_legacy_check(script, repo, timings)
        else:
            gate = runpy.run_path(str(script), run_name="_autoloop_repository_check")["check"]
            if gate(repo, timings) is not None:
                raise ValueError("repository driver check must return None on success")
        completed = True
    finally:
        timing_file.write_text(json.dumps({"timings": timings, "completed": completed}), encoding="utf-8")


def run_legacy_check(script: Path, repo: Path, timings: dict[str, float]) -> None:
    """Adapt the existing v1 one-argument check and capture its job timings."""
    check_thread = current_thread()
    names = {
        "python_tests": "python",
        "bash_syntax": "bash",
        "ruff_gate": "ruff_and_dev_deps",
        "zizmor_gate": "zizmor_workflows",
    }

    executor = concurrent.futures.ThreadPoolExecutor

    class TimedExecutor(executor):
        def submit(self, fn, /, *args, **kwargs):
            code = getattr(fn, "__code__", None)
            if current_thread() is not check_thread or code is None or code.co_filename != str(script):
                return super().submit(fn, *args, **kwargs)

            def timed():
                started = monotonic()
                try:
                    return fn(*args, **kwargs)
                finally:
                    name = names.get(fn.__name__, fn.__name__)
                    timings[f"{script.name}/{name}"] = round(monotonic() - started, 3)

            return super().submit(timed)

    concurrent.futures.ThreadPoolExecutor = TimedExecutor
    try:
        gate = runpy.run_path(str(script), run_name="_autoloop_trusted_fast_check")["check"]
        gate(repo)
    finally:
        concurrent.futures.ThreadPoolExecutor = executor


if __name__ == "__main__":
    action, tooling, worktree, extra = sys.argv[1:]
    if action == "verify":
        guard, _ = _trusted_modules(Path(tooling))
        try:
            result = verify_checked_tree(guard, Path(worktree), Path(extra), json.load(sys.stdin))
            print(json.dumps(result))
        except guard.GuardError as exc:
            print(exc, file=sys.stderr)
            sys.exit(exc.exit_code)
    else:
        run_timed_repository_check(Path(tooling), Path(worktree), Path(extra), json.load(sys.stdin))
