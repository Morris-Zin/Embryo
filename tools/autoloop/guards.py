"""Guard escalation ladder for autoloop lessons (ADR 0012 §3).

A lesson counts as ``guarded`` while its configured evidence checks succeed.
Test guards check that the selected tests actually pass. Property and
differential guards require the law to pass on its clean world and kill its
canary.

This module plans a guard type for a lesson (deterministic decision table),
verifies recorded guards by type, and attaches guards to lesson files. It reads
lessons through autoloop.lessons (schema v1 and v2), so guards and
consolidation agree on lesson identity.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path, PurePosixPath
from tempfile import TemporaryDirectory
from typing import Any

from .consolidation_writes import read_consolidation
from .guard import GuardError, assert_safe_local_path, contract_sha256
from .leases import atomic_write_json
from .lessons import iter_lessons, normalize_lesson

GUARD_TYPES = (
    "static_rule",
    "type_or_units",
    "unit_test",
    "differential",
    "property_law",
    "model_check",
    "process_guard",
    "none",
)
GUARD_STATUSES = ("proposed", "active", "proven")

# Decision table, strongest/most specific first (ADR 0012 §3). Each entry is
# (guard type, keywords matched as word prefixes in theme/invariant/summary).
PLAN_TABLE: tuple[tuple[str, tuple[str, ...]], ...] = (
    (
        "model_check",
        (
            "concurren", "race", "retry", "retries", "lock", "deadlock", "exactly-once", "exactly once",
            "claim", "fence", "lease", "interleav", "ordering", "duplicate deliver", "crash", "recover",
            "queue", "worker death", "worker-death",
        ),
    ),
    (
        "differential",
        ("oracle", "parity", "gross profit", "stock report", "erpnext report", "reference implementation"),
    ),
    (
        "property_law",
        (
            "conserv", "idempot", "round-trip", "round trip", "additiv", "invariant", "for all", "for every",
            "never", "always", "inverse", "commut", "monoton",
        ),
    ),
    (
        "type_or_units",
        ("float", "decimal", "money", "currency", "qty", "uom", "conversion factor", "rate", "unit mix", "precision"),
    ),
    (
        "static_rule",
        ("must not import", "never import", "do not call", "never call", "forbidden", "import", "pattern", "monkey-patch"),
    ),
)

SAFEGUARD_LAYER_GUARD = {
    "layer_2_type": "type_or_units",
    "layer_3_static_lint": "static_rule",
    "layer_4_runtime_test": "unit_test",
    "layer_5_property": "property_law",
    "layer_6_differential": "differential",
    "layer_7_model_check": "model_check",
}


def _lesson_files(repo: Path) -> list[tuple[Path, dict[str, Any]]]:
    # Published lessons only: guards are committed evidence, drafts are local.
    with read_consolidation(repo):
        return iter_lessons(repo, drafts=False)


def find_lesson(repo: Path, wanted: str) -> tuple[Path, dict[str, Any]]:
    """Find a lesson by id, or by file name / path for convenience."""
    for path, lesson in _lesson_files(repo):
        if wanted in (lesson["id"], path.name, path.stem, path.relative_to(repo).as_posix()):
            return path, lesson
    raise GuardError(f"unknown lesson {wanted!r}")


def _keyword_hit(text: str, keyword: str) -> bool:
    return re.search(r"(?<![a-z0-9])" + re.escape(keyword), text) is not None


def plan_guard(lesson: dict[str, Any]) -> dict[str, str]:
    """Pick the strongest feasible guard type for a lesson (deterministic)."""
    if lesson.get("kind") == "process":
        return {"type": "process_guard", "rationale": "process lesson: make the CLI refuse the wrong step, with a test"}
    if lesson.get("kind") == "perf_insight":
        return {
            "type": "none",
            "rationale": "a measurement, not a mistake: guard it with a perf budget in the evaluator, then record why_not",
        }
    text = " ".join(
        str(lesson.get(field) or "") for field in ("theme", "invariant", "summary")
    ).lower()
    for guard_type, keywords in PLAN_TABLE:
        hits = [keyword for keyword in keywords if _keyword_hit(text, keyword)]
        if hits:
            return {"type": guard_type, "rationale": f"matched {', '.join(hits[:4])}"}
    return {"type": "unit_test", "rationale": "no stronger pattern matched: pin the failing input with a regression test"}


# --- verification -------------------------------------------------------------------------


def _run(
    argv: list[str], repo: Path, *, cwd: Path | None = None, timeout: int = 300, input_text: str | None = None,
) -> subprocess.CompletedProcess:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    return subprocess.run(
        argv, cwd=cwd or repo, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace",
        timeout=timeout, check=False, input=input_text,
    )


def _verify_static_rule(repo: Path, ref: str) -> dict[str, str]:
    artifact, _, rule_id = ref.partition("::")
    if not artifact or not rule_id:
        raise GuardError("static_rule ref must be '<rule module>::<rule id>'")
    from .static_rules import verify_rule_fixture

    try:
        verify_rule_fixture(repo, "HEAD", artifact, rule_id)
    except GuardError as exc:
        return {"status": "active", "detail": str(exc)}
    return {"status": "proven", "detail": f"{rule_id} passes HEAD and flags its bad-example fixture"}


def _test_command(repo: Path, ref: str) -> tuple[list[str], Path]:
    """ref = '<path/to/test_file.py>::<TestCase>.<test_name>' (or ::<TestCase>)."""
    path_text, _, name = ref.partition("::")
    path = (repo / path_text).resolve()
    if (
        not path_text or not name or not path.is_file() or not path.is_relative_to(repo.resolve())
        or not (path.name.startswith("test_") and path.suffix == ".py")
    ):
        raise GuardError("test ref must be '<repo test_*.py file>::<TestCase>[.<test>]' for an existing file")
    script = """\
import sys
import unittest

suite = unittest.defaultTestLoader.loadTestsFromName(sys.argv[1])
result = unittest.TextTestRunner().run(suite)
if not result.testsRun or result.skipped or result.expectedFailures:
    print("selected tests must all run and pass", file=sys.stderr)
    sys.exit(1)
sys.exit(0 if result.wasSuccessful() else 1)
"""
    return [sys.executable, "-B", "-c", script, f"{path.stem}.{name}"], path.parent


def _verify_test(repo: Path, ref: str) -> dict[str, str]:
    argv, cwd = _test_command(repo, ref)
    result = _run(argv, repo, cwd=cwd)
    tail = (result.stdout + result.stderr).strip().splitlines()[-1:] or [""]
    if result.returncode == 0:
        return {"status": "proven", "detail": f"{ref} passes ({tail[0]})"}
    return {"status": "active", "detail": f"{ref} did not pass: {tail[0]}"}


def _verify_canary(
    repo: Path, guard: dict[str, Any], *, run: bool, probe_seed: int | None, discover: bool,
) -> dict[str, Any]:
    ref = PurePosixPath((guard.get("ref") or "").replace("\\", "/"))
    path = repo / ref
    if ref.is_absolute() or ".." in ref.parts or path.suffix != ".json" or not path.is_file():
        raise GuardError("canary ref must name a repository-relative JSON file")
    if path.is_symlink() or path.resolve() != repo.resolve() / ref:
        raise GuardError("canary ref must use ordinary paths within the repository")
    if not (repo / ".embryo" / "verify.toml").is_file():
        parts = ref.parts
        if len(parts) != 6 or parts[:3] != ("tools", "verify", "packs") or parts[4] != "canaries" or not parts[3].isidentifier():
            raise GuardError("canary ref must be tools/verify/packs/<pack>/canaries/<case>.json or configured by .embryo/verify.toml")
    witness = guard.get("witness")
    if "archive_sha256" in guard:
        commitment = guard["archive_sha256"]
        if (
            not isinstance(commitment, str)
            or not re.fullmatch(r"[0-9a-f]{64}", commitment)
            or not isinstance(witness, dict)
            or witness.get("sha256") != commitment
        ):
            return {"status": "active", "detail": "archived law witness is missing or differs from its commitment"}
    if not run:
        status = "proven" if guard.get("status") == "proven" else "active"
        return {"status": status, "detail": "use --run to check the law on the clean and defective worlds", "skipped": True}
    if witness is None and not discover:
        return {"status": "active", "detail": "no law witness is archived; use guard-attach --run to establish a legacy guard"}
    worker = Path(__file__).with_name("law_guard_worker.py").resolve()
    request = json.dumps({"witness": witness, "probe_seed": probe_seed}, allow_nan=False)
    # -B blocks writes, while the empty prefix also keeps old timestamp caches out.
    with TemporaryDirectory(prefix="embryo-guard-pycache-") as cache:
        result = _run(
            [sys.executable, "-I", "-B", "-X", f"pycache_prefix={cache}", str(worker), str(repo.resolve()), ref.as_posix()],
            repo, input_text=request,
        )
    if result.returncode != 0:
        return {"status": "active", "detail": f"canary run failed: {(result.stderr.strip().splitlines() or [''])[-1]}"}
    outcome = json.loads(result.stdout.strip().splitlines()[-1])
    if (
        not isinstance(outcome, dict)
        or outcome.get("status") not in ("proven", "active")
        or not isinstance(outcome.get("detail"), str)
        or (outcome["status"] == "proven" and not isinstance(outcome.get("witness"), dict))
    ):
        raise GuardError("invalid canary witness response")
    return outcome


def _verify_model_check(repo: Path, ref: str) -> dict[str, str]:
    runner = repo / "tools" / "tla" / "check.py"
    if not runner.is_file():
        return {"status": "active", "detail": "tla runner unavailable"}
    result = _run([sys.executable, "-B", str(runner), "--spec", ref], repo, timeout=900)
    tail = (result.stdout + result.stderr).strip().splitlines()[-1:] or [""]
    if result.returncode == 0:
        return {"status": "proven", "detail": f"TLC: spec {ref} passes and every bug config fails ({tail[0]})"}
    return {"status": "active", "detail": f"TLC exit {result.returncode}: {tail[0]}"}


def _verify_units(repo: Path, ref: str) -> dict[str, str]:
    lint = repo / "tools" / "units_lint.py"
    snippet = (repo / ref).resolve()
    if not snippet.is_relative_to(repo.resolve()) or not snippet.is_file():
        raise GuardError("type_or_units ref must be a repo path to the recorded bad snippet")
    if not lint.is_file():
        return {"status": "active", "detail": "units lint unavailable"}
    result = _run([sys.executable, "-B", str(lint), str(snippet)], repo)
    if result.returncode == 1:
        return {"status": "proven", "detail": f"units lint flags {ref}"}
    return {"status": "active", "detail": f"units lint does not flag {ref} (exit {result.returncode})"}


def verify_guard(
    repo: Path, guard: dict[str, Any], *, run: bool = False, probe_seed: int | None = None, discover: bool = True,
) -> dict[str, Any]:
    guard_type, ref = guard.get("type"), guard.get("ref") or ""
    if guard_type not in GUARD_TYPES:
        raise GuardError(f"unknown guard type {guard_type!r}")
    if guard_type == "none":
        if not (guard.get("why_not") or "").strip():
            raise GuardError("a 'none' guard requires why_not")
        return {"status": "active", "detail": f"not mechanized: {guard['why_not']}"}
    if guard_type == "static_rule":
        return _verify_static_rule(repo, ref)
    if guard_type in ("unit_test", "process_guard"):
        return _verify_test(repo, ref)
    if guard_type in ("property_law", "differential"):
        return _verify_canary(repo, guard, run=run, probe_seed=probe_seed, discover=discover)
    if guard_type == "model_check":
        return _verify_model_check(repo, ref)
    return _verify_units(repo, ref)


# --- attaching ----------------------------------------------------------------------------


def lesson_status(lesson: dict[str, Any]) -> str:
    if lesson.get("status") in ("superseded", "retired"):
        return lesson["status"]
    guards = lesson.get("guards") or []
    real = [guard for guard in guards if guard.get("type") != "none"]
    if real and all(guard.get("status") == "proven" for guard in real):
        return "guarded"
    return "active"


def _finish_guard_check(repo: Path, path: Path, observed_digest: str, update: dict[str, Any] | None) -> None:
    """Accept a proof only if its source lesson still matches the snapshot."""
    message = f"lesson changed while checking its guard: {path.relative_to(repo)}; re-run the guard command"
    with read_consolidation(repo):
        current_path = assert_safe_local_path(repo, path)
        try:
            data = json.loads(current_path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as exc:
            raise GuardError(message) from exc
        if not isinstance(data, dict) or contract_sha256(normalize_lesson(data)) != observed_digest:
            raise GuardError(message)
        if update is not None:
            atomic_write_json(current_path, update)


def attach_guard(
    repo: Path, wanted: str, *, guard_type: str, ref: str = "", why_not: str = "", verify: bool = True, run: bool = False,
) -> dict[str, Any]:
    if guard_type not in GUARD_TYPES:
        raise GuardError(f"guard type must be one of {', '.join(GUARD_TYPES)}")
    if guard_type == "none" and not why_not.strip():
        raise GuardError("--why-not is required for a 'none' guard")
    if guard_type != "none" and not ref.strip():
        raise GuardError("--ref is required")
    path, lesson = find_lesson(repo, wanted)
    observed_digest = contract_sha256(lesson)
    guard: dict[str, Any] = {"type": guard_type, "ref": ref.strip(), "status": "proposed", "why_not": why_not.strip()}
    identity = (guard_type, guard["ref"])
    old = next((g for g in lesson["guards"] if (g.get("type"), g.get("ref")) == identity), {})
    for key in ("witness", "archive_sha256"):
        if key in old:
            guard[key] = old[key]
    if verify:
        result = verify_guard(repo, guard, run=run)
        guard["status"] = result["status"]
        guard["proof"] = {"detail": result["detail"], "tree": _head(repo)}
        if "witness" in result:
            guard["witness"] = result["witness"]
            guard["archive_sha256"] = result["witness"]["sha256"]
        if result.get("skipped") and old:
            guard = old
    guards = [g for g in lesson["guards"] if (g.get("type"), g.get("ref")) != identity]
    guards.append(guard)
    lesson["guards"] = guards
    lesson["schema"] = 2
    lesson["status"] = lesson_status(lesson)
    _finish_guard_check(repo, path, observed_digest, lesson)
    return {"lesson": lesson["id"], "file": path.relative_to(repo).as_posix(), "guard": guard, "status": lesson["status"]}


def verify_lessons(
    repo: Path, *, wanted: str | None = None, run: bool = False, probe_seed: int | None = None,
) -> dict[str, Any]:
    """Re-run every recorded guard proof; a proven guard that fails drops back to active."""
    if probe_seed is not None and (not run or probe_seed == 0):
        raise GuardError("--probe-seed requires --run and a seed different from the discovery seed 0")
    results, regressions, probe_failures = [], [], []
    selected = [find_lesson(repo, wanted)] if wanted else _lesson_files(repo)
    for path, lesson in selected:
        if not lesson["guards"]:
            continue
        observed_digest = contract_sha256(lesson)
        changed = False
        for guard in lesson["guards"]:
            before = guard.get("status")
            try:
                outcome = verify_guard(repo, guard, run=run, probe_seed=probe_seed, discover=False)
            except Exception as exc:
                # A guard that cannot even be checked (deleted snippet, bad ref) is
                # not proven: demote it and keep verifying the rest of the batch.
                outcome = {"status": "active", "detail": f"guard could not be verified: {exc}"}
            if before == "proven" and outcome["status"] != "proven":
                regressions.append({"lesson": lesson["id"], "guard": guard.get("ref"), "detail": outcome["detail"]})
            if outcome["status"] != before:
                guard["status"] = outcome["status"]
                changed = True
            if outcome["status"] == "proven" and "witness" in outcome and "archive_sha256" not in guard:
                guard["archive_sha256"] = outcome["witness"]["sha256"]
                changed = True
            if not outcome.get("skipped"):
                guard["proof"] = {"detail": outcome["detail"], "tree": _head(repo)}
            if (
                probe_seed is not None
                and guard["type"] in ("property_law", "differential")
                and outcome.get("probe", {}).get("passed") is not True
            ):
                probe_failures.append({"lesson": lesson["id"], "guard": guard["ref"], "seed": probe_seed})
            results.append({"lesson": lesson["id"], "type": guard.get("type"), "ref": guard.get("ref"), **outcome})
        status = lesson_status(lesson)
        update = None
        if changed or status != lesson.get("status") or lesson.get("schema") != 2:
            lesson["status"] = status
            lesson["schema"] = 2
            update = lesson
        _finish_guard_check(repo, path, observed_digest, update)
    return {"results": results, "regressions": regressions, "probe_failures": probe_failures}


def _head(repo: Path) -> str:
    result = _run(["git", "rev-parse", "HEAD"], repo)
    return result.stdout.strip()
