"""Small, repo-scoped lessons and matching across shard path patterns."""

from __future__ import annotations

from functools import lru_cache
import hashlib
import json
import re
from pathlib import Path
from typing import Any
from uuid import uuid4

from .guard import GuardError, RUN_ID_RE, _match_segment, _normalize_posix_path, assert_safe_local_path
from .leases import atomic_write_json

LESSON_KINDS = ("dead_end", "review_finding", "safeguard", "perf_insight", "process")
LESSONS_DIR = ".autoloop/lessons"
DRAFTS_DIR = ".autoloop/tmp/lessons"
DEFAULT_BRIEF_LIMIT = 12


def _tokens(pattern: str) -> list[str]:
    tokens = []
    start = 0
    while start < len(pattern):
        end = pattern.find("]", start + 1) if pattern[start] == "[" else -1
        stop = end + 1 if end != -1 else start + 1
        tokens.append(pattern[start:stop])
        start = stop
    return tokens


@lru_cache(maxsize=2048)
def _segments_overlap(left: str, right: str) -> bool:
    # Literal and bracket predicates only change at character/range boundaries.
    # Test one representative from each interval, excluding path separators.
    boundaries = {1, ord("/"), ord("/") + 1, ord("\\"), ord("\\") + 1}
    for char in left + right:
        boundaries.update((ord(char), ord(char) + 1))
    alphabet = [chr(n) for n in sorted(boundaries) if 0 < n <= 0x10FFFF and chr(n) not in "/\\"]
    a, b = _tokens(left), _tokens(right)

    @lru_cache(None)
    def visit(i: int, j: int, consumed: bool) -> bool:
        if i == len(a) or j == len(b):
            return consumed and all(t == "*" for t in a[i:] + b[j:])
        x, y = a[i], b[j]
        if x == "*" and visit(i + 1, j, consumed):
            return True
        if y == "*" and visit(i, j + 1, consumed):
            return True
        if x == y == "*":
            return not consumed and visit(i, j, True)
        return any(_match_segment(c, x) and _match_segment(c, y) for c in alphabet) and visit(
            i + (x != "*"), j + (y != "*"), True
        )

    return visit(0, 0, False)


def globs_overlap(left: str, right: str) -> bool:
    """Whether the guard's segment glob syntax admits a common path."""
    left, right = _normalize_posix_path(left), _normalize_posix_path(right)
    if not left or not right:
        return False
    a, b = left.split("/"), right.split("/")

    @lru_cache(None)
    def visit(i: int, j: int) -> bool:
        if i == len(a) or j == len(b):
            return all(p == "**" for p in a[i:] + b[j:])
        x, y = a[i], b[j]
        if x == y == "**":
            return visit(i + 1, j) or visit(i, j + 1)
        if x == "**":
            return visit(i + 1, j) or (_segments_overlap("*", y) and visit(i, j + 1))
        if y == "**":
            return visit(i, j + 1) or (_segments_overlap(x, "*") and visit(i + 1, j))
        return _segments_overlap(x, y) and visit(i + 1, j + 1)

    return visit(0, 0)


LESSON_STATUSES = ("active", "guarded", "superseded", "retired")
_THEME_RE = re.compile(r"[^a-z0-9]+")


def lesson_id(run_id: str, summary: str, created_at: str) -> str:
    """Stable lesson id (ADR 0012 §1): sha256 of run_id, summary and created_at."""
    digest = hashlib.sha256("\0".join((run_id, summary, created_at)).encode("utf-8")).hexdigest()
    return f"L-{digest[:12]}"


def slug(text: str) -> str:
    return _THEME_RE.sub("-", text.lower()).strip("-")


def derived_theme(lesson: dict[str, Any]) -> str:
    """Theme for lessons recorded without one: kind plus the top path of the first glob."""
    first = (lesson.get("applies_to") or [""])[0]
    top = "/".join(part for part in first.split("/")[:2] if part and "*" not in part)
    return slug(f"{lesson.get('kind', 'lesson')} {top}") or "lesson"


def normalize_lesson(data: dict[str, Any]) -> dict[str, Any]:
    """Return a v1 or v2 lesson as v2 (in memory only; files are rewritten only on change)."""
    lesson = dict(data)
    lesson.setdefault("id", lesson_id(lesson.get("run_id", ""), lesson.get("summary", ""), lesson.get("created_at", "")))
    if not lesson.get("theme"):
        lesson["theme"] = derived_theme(lesson)
        lesson["theme_derived"] = True
    lesson.setdefault("invariant", "")
    lesson.setdefault("status", "active")
    lesson.setdefault("guards", [])
    lesson.setdefault(
        "occurrences",
        [{"run_id": lesson.get("run_id", ""), "evidence": lesson.get("evidence", ""), "created_at": lesson.get("created_at", "")}],
    )
    return lesson


def iter_lessons(repo: Path, *, drafts: bool = True) -> list[tuple[Path, dict[str, Any]]]:
    """Every lesson file (published, then drafts) normalized to v2."""
    found = []
    for relative_dir in (LESSONS_DIR, DRAFTS_DIR) if drafts else (LESSONS_DIR,):
        directory = assert_safe_local_path(repo, repo / relative_dir)
        for path in sorted(directory.glob("*.json")):
            if path.name.startswith("."):
                continue
            assert_safe_local_path(repo, path, allow_missing_leaf=False)
            found.append((path, normalize_lesson(json.loads(path.read_text(encoding="utf-8")))))
    return found


def guard_summary(lesson: dict[str, Any], *, names_only: bool = False) -> str:
    proven = [g for g in lesson.get("guards") or [] if g.get("status") == "proven" and g.get("type") != "none"]
    names = []
    for guard in proven:
        ref = guard.get("ref", "")
        if names_only and "::" in ref:
            ref = ref.split("::", 1)[1]
        names.append(f"{guard['type']} {ref}".strip())
    return ", ".join(names)


def record_lesson(
    repo: Path, run_id: str, *, kind: str, summary: str, evidence: str,
    applies_to: list[str], created_at: str, draft: bool = False,
    theme: str = "", invariant: str = "",
) -> dict[str, Any]:
    if not RUN_ID_RE.fullmatch(run_id) or ".." in run_id or kind not in LESSON_KINDS:
        raise GuardError("invalid lesson run_id or kind")
    if not summary.strip() or not evidence.strip() or not applies_to or any(not p.strip() for p in applies_to):
        raise GuardError("lesson requires summary, evidence, and at least one applies_to glob")
    directory = DRAFTS_DIR if draft else LESSONS_DIR
    path = assert_safe_local_path(repo, repo / directory / f"{run_id}-{uuid4().hex}.json")
    path.parent.mkdir(parents=True, exist_ok=True)
    lesson = {
        "schema": 2,
        "id": lesson_id(run_id, summary.strip(), created_at),
        "run_id": run_id, "kind": kind, "summary": summary.strip(), "evidence": evidence.strip(),
        "applies_to": applies_to, "created_at": created_at, "draft": draft,
        "theme": slug(theme) if theme.strip() else "",
        "invariant": invariant.strip(),
        "status": "active",
        "occurrences": [{"run_id": run_id, "evidence": evidence.strip(), "created_at": created_at}],
        "guards": [],
    }
    atomic_write_json(path, lesson)
    from .consolidate import consolidation_due

    return {**lesson, "file": path.relative_to(repo).as_posix(), "consolidation_due": consolidation_due(repo)["due"]}


def distinct_run_count(lesson: dict[str, Any]) -> int:
    """Count the recorded runs that reported this lesson."""
    run_ids = (occurrence.get("run_id") for occurrence in lesson["occurrences"])
    return len({run_id.strip() for run_id in run_ids if isinstance(run_id, str) and run_id.strip()})


def _brief_rank(lesson: dict[str, Any]) -> tuple:
    # Unguarded before guarded; within each, most recurrent and newest first.
    return (lesson["status"] == "guarded", -distinct_run_count(lesson), _desc(lesson["created_at"]), lesson["file"])


def _desc(text: str) -> tuple[int, ...]:
    return tuple(-ord(ch) for ch in text)


def matching_lessons(
    repo: Path, paths: list[str], *, include_all: bool = False, unguarded_only: bool = False,
    drafts: bool = True,
) -> list[dict[str, Any]]:
    """Lessons whose globs overlap *paths* (ADR 0012 §5).

    Active lessons come first (most recurrent, newest), guarded lessons after them
    with ``guarded_by`` naming their proven guards. Superseded and retired lessons
    are omitted unless *include_all*.
    """
    from .consolidation_writes import read_consolidation

    with read_consolidation(repo):
        recorded = iter_lessons(repo, drafts=drafts)
    lessons = []
    for path, lesson in recorded:
        if not include_all and lesson["status"] in ("superseded", "retired"):
            continue
        if unguarded_only and lesson["status"] != "active":
            continue
        if not paths or any(globs_overlap(a, b) for a in lesson["applies_to"] for b in paths):
            entry = {**lesson, "file": path.relative_to(repo).as_posix()}
            if lesson["status"] == "guarded":
                entry["guarded_by"] = guard_summary(lesson)
            lessons.append(entry)
    return sorted(lessons, key=_brief_rank)


def format_brief(repo: Path, paths: list[str], *, limit: int = DEFAULT_BRIEF_LIMIT) -> str:
    """Render published lessons for the worker's brief in applicability rank order."""
    if limit < 1:
        raise GuardError("--max must be a positive integer")
    if not paths or any(not path.strip() for path in paths):
        raise GuardError("brief requires at least one non-empty --paths glob")
    lessons = matching_lessons(repo, paths, drafts=False)
    lines = ["MUST FOLLOW (Autoloop lessons)"]
    if not lessons:
        lines.append("- No published lessons match these paths.")
    for lesson in lessons[:limit]:
        guards = guard_summary(lesson, names_only=True)
        if lesson["status"] == "guarded" and guards:
            lines.append(f"- {lesson['id']} guarded by {guards}")
        else:
            instruction = " ".join((lesson["invariant"] or lesson["summary"]).split())
            guard_note = f" [proven guard: {guards}]" if guards else ""
            lines.append(f"- {lesson['id']} {instruction}{guard_note}")
    if len(lessons) > limit:
        lines.append(f"- {len(lessons) - limit} more matching lessons. Increase --max to include them.")
    return "\n".join(lines)
