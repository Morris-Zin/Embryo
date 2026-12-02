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
from pathlib import Path
from typing import Any

from .lessons import iter_lessons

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


class GuardError(Exception):
    """A guard request is invalid or a lesson cannot be found."""


def _lesson_files(repo: Path) -> list[tuple[Path, dict[str, Any]]]:
    # Published lessons only: guards are committed evidence, drafts are local.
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


def _run(argv: list[str], repo: Path, *, cwd: Path | None = None, timeout: int = 300) -> subprocess.CompletedProcess:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    return subprocess.run(
        argv, cwd=cwd or repo, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace",
        timeout=timeout, check=False,
    )


def _verify_static_rule(repo: Path, ref: str) -> dict[str, str]:
    artifact, _, rule_id = ref.partition("::")
    if not artifact or not rule_id:
        raise GuardError("static_rule ref must be '<rule module>::<rule id>'")
    from .guard import GuardError as AutoloopGuardError
    from .static_rules import verify_rule_fixture

    try:
        verify_rule_fixture(repo, "HEAD", artifact, rule_id)
    except AutoloopGuardError as exc:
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


def _verify_canary(repo: Path, ref: str, *, run: bool) -> dict[str, str]:
    """ref = repo path of a canary JSON under tools/verify/packs/<pack>/canaries/."""
    path = (repo / ref).resolve()
    parts = Path(ref).parts
    packs_dir = (repo / "tools" / "verify" / "packs").resolve()
    if (
        len(parts) != 6
        or parts[:3] != ("tools", "verify", "packs")
        or parts[4] != "canaries"
        or not parts[3].isidentifier()
        or not path.is_relative_to(packs_dir)
        or not path.is_file()
    ):
        raise GuardError("canary ref must be tools/verify/packs/<pack>/canaries/<case>.json inside the repo")
    canary = json.loads(path.read_text(encoding="utf-8"))
    law_ids = canary.get("law_ids") if isinstance(canary, dict) else None
    if not isinstance(law_ids, list) or not law_ids or any(not isinstance(law, str) or not law for law in law_ids):
        return {"status": "active", "detail": f"{ref} needs a nonempty list of law IDs"}
    if not run:
        return {"status": "active", "detail": f"use --run to check {', '.join(law_ids)} on the clean and defective worlds"}
    pack = f"verify.packs.{parts[3]}"
    script = """\
import json
import sys

from hypothesis import Phase
from verify.kernel.canaries import Canary, CanaryCorpus, corpus_from_pack, run_canaries
from verify.kernel.model import KernelError, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law

pack, encoded_canary = sys.argv[1:]
canary = Canary(**json.loads(encoded_canary))
registry = Registry()
registry.load_pack(pack)
if canary not in corpus_from_pack(pack).canaries():
    raise KernelError("referenced canary does not match the registered pack corpus")

matrix = run_canaries(CanaryCorpus([canary]), registry, tier=Tier.EDIT, seed=0)
outcomes = {}
for law_id in canary.law_ids:
    spec = registry.get(law_id)
    if spec.world is None or spec.world == canary.world:
        raise KernelError(f"law {law_id} needs a clean world distinct from the canary world")
    control = run_law(spec, registry.world(spec.world), tier=Tier.EDIT, seed=0, phases=(Phase.generate,))
    outcomes[law_id] = {"defective": matrix[(canary.case_id, law_id)], "control": control.outcome.value}
print(json.dumps(outcomes, sort_keys=True))
"""
    result = _run([sys.executable, "-B", "-c", script, pack, json.dumps(canary)], repo, cwd=repo / "tools")
    if result.returncode != 0:
        return {"status": "active", "detail": f"canary run failed: {(result.stderr.strip().splitlines() or [''])[-1]}"}
    outcomes = json.loads(result.stdout.strip().splitlines()[-1])
    expected = {law_id: {"defective": "killed", "control": "pass"} for law_id in law_ids}
    case_id = canary["case_id"]
    if outcomes == expected:
        return {"status": "proven", "detail": f"{', '.join(law_ids)} passed their clean worlds and killed {case_id}"}
    return {"status": "active", "detail": f"{case_id} needs a kill and a passing control for each law: {outcomes}"}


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


def verify_guard(repo: Path, guard: dict[str, Any], *, run: bool = False) -> dict[str, str]:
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
        return _verify_canary(repo, ref, run=run)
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


def _write_lesson(path: Path, lesson: dict[str, Any]) -> None:
    from .leases import atomic_write_json

    atomic_write_json(path, lesson)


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
    guard: dict[str, Any] = {"type": guard_type, "ref": ref.strip(), "status": "proposed", "why_not": why_not.strip()}
    if verify:
        result = verify_guard(repo, guard, run=run)
        guard["status"] = result["status"]
        guard["proof"] = {"detail": result["detail"], "tree": _head(repo)}
    guards = [g for g in lesson["guards"] if (g.get("type"), g.get("ref")) != (guard_type, guard["ref"])]
    guards.append(guard)
    lesson["guards"] = guards
    lesson["schema"] = 2
    lesson["status"] = lesson_status(lesson)
    _write_lesson(path, lesson)
    return {"lesson": lesson["id"], "file": path.relative_to(repo).as_posix(), "guard": guard, "status": lesson["status"]}


def verify_lessons(repo: Path, *, wanted: str | None = None, run: bool = False) -> dict[str, Any]:
    """Re-run every recorded guard proof; a proven guard that fails drops back to active."""
    results, regressions = [], []
    for path, lesson in _lesson_files(repo):
        if wanted and wanted not in (lesson["id"], path.name, path.stem):
            continue
        if not lesson["guards"]:
            continue
        changed = False
        for guard in lesson["guards"]:
            before = guard.get("status")
            try:
                outcome = verify_guard(repo, guard, run=run)
            except Exception as exc:
                # A guard that cannot even be checked (deleted snippet, bad ref) is
                # not proven: demote it and keep verifying the rest of the batch.
                outcome = {"status": "active", "detail": f"guard could not be verified: {exc}"}
            if before == "proven" and outcome["status"] != "proven":
                regressions.append({"lesson": lesson["id"], "guard": guard.get("ref"), "detail": outcome["detail"]})
            if outcome["status"] != before:
                guard["status"] = outcome["status"]
                changed = True
            guard["proof"] = {"detail": outcome["detail"], "tree": _head(repo)}
            results.append({"lesson": lesson["id"], "type": guard.get("type"), "ref": guard.get("ref"), **outcome})
        status = lesson_status(lesson)
        if changed or status != lesson.get("status") or lesson.get("schema") != 2:
            lesson["status"] = status
            lesson["schema"] = 2
            _write_lesson(path, lesson)
    return {"results": results, "regressions": regressions}


def _head(repo: Path) -> str:
    result = _run(["git", "rev-parse", "HEAD"], repo)
    return result.stdout.strip()
