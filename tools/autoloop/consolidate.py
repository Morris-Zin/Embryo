"""Periodic lesson consolidation (ADR 0012 §2).

``plan`` is deterministic and offline: it clusters active lessons that describe
the same mistake, finds lessons whose paths no longer exist, and flags mistakes
that recurred without a proven guard. The coordinator reviews (and may reword)
the plan, then ``apply`` writes one canonical lesson per cluster and marks the
sources ``superseded``. Nothing is deleted, so provenance survives.
"""

from __future__ import annotations

import json
import re
import subprocess
from collections.abc import Iterable
from datetime import datetime, timezone
from itertools import combinations
from pathlib import Path
from typing import Any

from .consolidation_writes import (
    consolidation_mutex_path,
    lesson_set_digest,
    read_consolidation,
    resume_transaction,
    write_transaction,
)
from .guard import GuardError, _GIT_BIN, _normalize_posix_path, assert_safe_local_path, matches_any_glob
from .leases import acquire_mutex
from .lessons import (
    LESSONS_DIR,
    distinct_run_count,
    globs_overlap,
    iter_lessons,
    lesson_id,
    normalize_lesson,
)

PLAN_VERSION = 1
SIMILARITY_THRESHOLD = 0.34
CANDIDATE_THRESHOLD = 0.12
MIN_TOKEN_LENGTH = 3
CONFIG_FILE = ".autoloop/learning.json"
MARKER_FILE = f"{LESSONS_DIR}/.consolidated.json"
RUNS_DIR = ".autoloop/runs"
CLOSED_RUN_STATUSES = frozenset({"ready_to_merge", "terminated"})
DEFAULT_CONFIG = {"consolidate_every_lessons": 8, "consolidate_every_closeouts": 3}
STOPWORDS = frozenset(
    """
    the and for are but not you all any can had her was one our out has have from this that with
    they them then than into when where which while what will would should could must never always
    use uses used using via each per its it's only also more most less same other such been being
    does did done just over under about after before again there their these those your some
    """.split()
)
_WORD_RE = re.compile(r"[a-z0-9]+")
_DISJOINT_SCOPES = "lessons have disjoint scopes"


def _stem(word: str) -> str:
    # Plural folding only, so "merges"/"merge" and "shards"/"shard" match without
    # over-stemming ("process", "class" keep their double s).
    if len(word) > 4 and word.endswith("s") and not word.endswith("ss"):
        return word[:-1]
    return word


def tokens(text: str) -> frozenset[str]:
    return frozenset(
        _stem(word) for word in _WORD_RE.findall(text.lower()) if len(word) >= MIN_TOKEN_LENGTH and word not in STOPWORDS
    )


def jaccard(left: frozenset[str], right: frozenset[str]) -> float:
    if not left or not right:
        return 0.0
    return len(left & right) / len(left | right)


def _lesson_text(lesson: dict[str, Any]) -> str:
    return " ".join((lesson.get("summary", ""), lesson.get("invariant", ""), lesson.get("evidence", "")))


def _explicit_theme(lesson: dict[str, Any]) -> str:
    # Derived themes ("process-autoloop") are too coarse to merge on by themselves.
    return "" if lesson.get("theme_derived") else lesson.get("theme", "")


def _invariant(lesson: dict[str, Any]) -> str:
    return (lesson.get("invariant") or "").strip()


def _same_invariant(left: dict[str, Any], right: dict[str, Any]) -> bool:
    invariant = _invariant(left)
    return bool(invariant and invariant == _invariant(right))


def _scope(lesson: dict[str, Any]) -> frozenset[str]:
    return frozenset(map(_normalize_posix_path, lesson["applies_to"])) - {""}


def _pair_scope_blocker(left: dict[str, Any], right: dict[str, Any]) -> str | None:
    left_scope, right_scope = _scope(left), _scope(right)
    if not any(globs_overlap(a, b) for a in left_scope for b in right_scope):
        return _DISJOINT_SCOPES
    if left_scope != right_scope:
        return "lessons have different scopes"
    left_invariant, right_invariant = _invariant(left), _invariant(right)
    if left_invariant and right_invariant and left_invariant != right_invariant:
        return "lessons state different invariants"
    return None


def _group_scope_blocker(group: list[dict[str, Any]]) -> str | None:
    """Share the scope and explicit invariant checks with reviewed plan application."""
    for left, right in combinations(group, 2):
        if reason := _pair_scope_blocker(left, right):
            return reason
    return None


def _claim_similarity(left: dict[str, Any], right: dict[str, Any]) -> float:
    left_claim = tokens(f"{left['summary']} {_invariant(left)}")
    right_claim = tokens(f"{right['summary']} {_invariant(right)}")
    return jaccard(left_claim, right_claim)


def _same_mistake(left: dict[str, Any], right: dict[str, Any]) -> bool:
    if _pair_scope_blocker(left, right):
        return False
    return _same_invariant(left, right) or _claim_similarity(left, right) >= SIMILARITY_THRESHOLD


def _tracked_files(repo: Path) -> list[str]:
    git = [_GIT_BIN, "-c", f"safe.directory={repo}"]
    tracked = subprocess.run(
        [*git, "ls-files", "--cached", "--with-tree=HEAD", "-z"], cwd=repo, capture_output=True, check=False,
    )
    if tracked.returncode == 0:
        return sorted(set(tracked.stdout.decode("utf-8", errors="surrogateescape").split("\0")) - {""})
    # An unborn HEAD still has a usable index. Preserve the separate queries
    # on the fallback path so other Git errors retain their original behavior.
    output = subprocess.check_output([*git, "ls-files", "-z"], cwd=repo)
    head = subprocess.run(
        [*git, "rev-parse", "--verify", "--quiet", "HEAD^{commit}"], cwd=repo, capture_output=True, check=False,
    )
    if head.returncode == 0:
        commit = head.stdout.decode("ascii").strip()
        output += subprocess.check_output([*git, "ls-tree", "-rz", "--name-only", commit], cwd=repo)
    elif head.returncode != 1:
        head.check_returncode()
    return sorted(set(output.decode("utf-8", errors="surrogateescape").split("\0")) - {""})


def _matches_tracked_path(lesson: dict[str, Any], tracked: Iterable[str]) -> bool:
    return any(matches_any_glob(path, lesson["applies_to"]) for path in tracked)


def _clusters(lessons: list[dict[str, Any]]) -> list[list[dict[str, Any]]]:
    # Stable order resolves ties when a lesson could fit more than one group.
    groups: list[list[dict[str, Any]]] = []
    for lesson in sorted(lessons, key=lambda item: (item["created_at"], item["id"])):
        for group in groups:
            if all(_same_mistake(lesson, member) for member in group):
                group.append(lesson)
                break
        else:
            groups.append([lesson])
    return [group for group in groups if len(group) > 1]


def _merge_blocker(group: list[dict[str, Any]]) -> str | None:
    guards_by_source = [[guard for guard in lesson.get("guards") or [] if guard["type"] != "none"] for lesson in group]
    if len({bool(guards) for guards in guards_by_source}) > 1:
        return "some sources still lack their own guards"
    if any(guards_by_source) and len({_invariant(lesson) or lesson["summary"].strip() for lesson in group}) > 1:
        return "the guards are attached to different recorded claims"
    witnesses: dict[tuple[str, str], Any] = {}
    for guards in guards_by_source:
        for guard in guards:
            key = guard["type"], guard["ref"]
            witness = guard.get("archive_sha256"), guard.get("witness")
            if key in witnesses and witnesses[key] != witness:
                return "the same guard reference has different original witnesses"
            witnesses[key] = witness
    return None


def _canonical(group: list[dict[str, Any]]) -> dict[str, Any]:
    # Strongest summary = the one sharing most vocabulary with the rest of the cluster.
    token_sets = [tokens(_lesson_text(lesson)) for lesson in group]
    scores = [sum(jaccard(token_sets[i], other) for other in token_sets) for i in range(len(group))]
    best = group[max(range(len(group)), key=lambda i: (scores[i], len(group[i]["summary"])))]
    applies_to = sorted({glob for lesson in group for glob in _scope(lesson)})
    occurrences = sorted(
        (occ for lesson in group for occ in lesson["occurrences"]),
        key=lambda occ: (occ.get("created_at", ""), occ.get("run_id", "")),
    )
    guards: dict[tuple[str, str], dict[str, Any]] = {}
    for lesson in group:
        for guard in lesson.get("guards") or []:
            key = guard["type"], guard["ref"]
            if key not in guards or (guards[key].get("status") == "proven" and guard.get("status") != "proven"):
                guards[key] = guard
    kinds = sorted({lesson["kind"] for lesson in group})
    return {
        "kind": best["kind"] if len(kinds) > 1 else kinds[0],
        "summary": best["summary"],
        "invariant": next((lesson["invariant"] for lesson in group if lesson.get("invariant")), ""),
        "theme": best["theme"],
        "applies_to": applies_to,
        "occurrences": occurrences,
        "guards": list(guards.values()),
        "evidence": "; ".join(dict.fromkeys(lesson["evidence"] for lesson in group)),
    }


def plan(repo: Path) -> dict[str, Any]:
    with read_consolidation(repo):
        digest = lesson_set_digest(repo)
        published = [{**lesson, "file": path.relative_to(repo).as_posix()} for path, lesson in iter_lessons(repo, drafts=False)]
        if digest != lesson_set_digest(repo):
            raise GuardError("lessons changed while planning consolidation. Try again.")
    active = [lesson for lesson in published if lesson["status"] in ("active", "guarded")]
    tracked = _tracked_files(repo)
    clusters, blocked = [], []
    for group in _clusters(active):
        sources = [lesson["id"] for lesson in group]
        if reason := _merge_blocker(group):
            blocked.append({"sources": sources, "reason": reason})
        else:
            clusters.append({"sources": sources, "files": [lesson["file"] for lesson in group], "canonical": _canonical(group)})
    clustered = {source: index for index, cluster in enumerate(clusters) for source in cluster["sources"]}
    retire = []
    for lesson in active:
        if lesson["id"] in clustered:
            continue
        if not _matches_tracked_path(lesson, tracked):
            retire.append({"id": lesson["id"], "file": lesson["file"], "reason": "applies_to globs match no file in HEAD or the index"})
    escalate = []
    for lesson in active:
        runs = distinct_run_count(lesson)
        if runs >= 2 and lesson["status"] != "guarded":
            escalate.append({"id": lesson["id"], "file": lesson["file"], "occurrences": len(lesson["occurrences"]), "runs": runs})
    from .guards import lesson_status

    for cluster in clusters:
        canonical = cluster["canonical"]
        runs = distinct_run_count(canonical)
        if runs >= 2 and lesson_status(canonical) != "guarded":
            escalate.append({"cluster": cluster["sources"], "occurrences": len(canonical["occurrences"]), "runs": runs})
    # Keep related pairs visible when their wording, scope or grouping needs review.
    candidates = []
    for left, right in combinations(active, 2):
        group = clustered.get(left["id"])
        if group is not None and group == clustered.get(right["id"]):
            continue
        theme = _explicit_theme(left)
        same_theme = bool(theme and theme == _explicit_theme(right))
        score = _claim_similarity(left, right)
        reason = _pair_scope_blocker(left, right)
        same_mistake = reason is None and _same_mistake(left, right)
        threshold = SIMILARITY_THRESHOLD if reason == _DISJOINT_SCOPES else CANDIDATE_THRESHOLD
        if not (same_theme or same_mistake or _same_invariant(left, right) or score >= threshold):
            continue
        if reason is None:
            if same_mistake:
                reason = _merge_blocker([left, right]) or "pair spans separate planned groups"
            elif same_theme:
                reason = "shared theme needs matching claims"
            else:
                reason = "similar wording needs review"
        candidates.append({
            "sources": [left["id"], right["id"]],
            "similarity": round(score, 3),
            "summaries": [left["summary"], right["summary"]],
            "reason": reason,
        })
    candidates.sort(key=lambda item: (-item["similarity"], item["sources"]))
    return {
        "version": PLAN_VERSION,
        "lesson_set_digest": digest,
        "lesson_count": len(published),
        "active_count": len(active),
        "clusters": clusters,
        "blocked": blocked,
        "candidates": candidates,
        "retire": retire,
        "escalate": escalate,
    }


def _now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _lesson_index(repo: Path) -> dict[str, tuple[Path, dict[str, Any]]]:
    index = {}
    for path, lesson in iter_lessons(repo, drafts=False):
        if lesson["id"] in index:
            raise GuardError(f"duplicate published lesson id: {lesson['id']}")
        index[lesson["id"]] = (path, lesson)
    return index


def _plan_edits(plan_data: dict[str, Any]) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    if not isinstance(plan_data, dict) or type(plan_data.get("version")) is not int or plan_data["version"] != PLAN_VERSION:
        raise GuardError("unsupported consolidation plan version")
    clusters = plan_data.get("clusters", [])
    retirements = plan_data.get("retire", [])
    if not isinstance(clusters, list) or not isinstance(retirements, list):
        raise GuardError("consolidation clusters and retirements must be lists")

    claimed: set[str] = set()
    for cluster in clusters:
        sources = cluster.get("sources") if isinstance(cluster, dict) else None
        if not isinstance(sources, list) or not all(isinstance(source, str) and source for source in sources):
            raise GuardError("each consolidation cluster needs a list of source ids")
        distinct = set(sources)
        if len(sources) < 2 or len(distinct) != len(sources) or claimed & distinct:
            raise GuardError("each cluster needs at least two distinct sources, and no lesson may be in two clusters")
        claimed.update(distinct)
        wording = cluster.get("canonical")
        if not isinstance(wording, dict):
            raise GuardError("consolidation canonical must be an object")
        for field in ("summary", "theme", "invariant"):
            if field in wording and not isinstance(wording[field], str):
                raise GuardError(f"a consolidated lesson's {field} must be text")

    for entry in retirements:
        source = entry.get("id") if isinstance(entry, dict) else None
        if not isinstance(source, str) or not source or source in claimed:
            raise GuardError("retirements need distinct lesson ids outside consolidation clusters")
        if not isinstance(entry.get("reason", ""), str):
            raise GuardError("a retirement reason must be text")
        claimed.add(source)
    return clusters, retirements


def _already_applied(
    index: dict[str, tuple[Path, dict[str, Any]]],
    clusters: list[dict[str, Any]],
    retirements: list[dict[str, Any]],
) -> bool:
    if not clusters and not retirements:
        return False
    for cluster in clusters:
        sources = cluster["sources"]
        if not all(source in index and index[source][1]["status"] == "superseded" for source in sources):
            return False
        targets = {index[source][1].get("superseded_by") for source in sources}
        if len(targets) != 1 or None in targets:
            return False
        target = next(iter(targets))
        if target not in index or sorted(index[target][1].get("consolidates", [])) != sorted(sources):
            return False
        lesson = index[target][1]
        wording = {field: cluster["canonical"][field] for field in ("summary", "theme", "invariant") if field in cluster["canonical"]}
        expected = normalize_lesson({**lesson, **wording})
        if any(lesson[field] != expected[field] for field in ("theme", "invariant")):
            return False
        if lesson["summary"] != expected["summary"].strip():
            return False
    return all(
        entry["id"] in index
        and index[entry["id"]][1]["status"] == "retired"
        and index[entry["id"]][1].get("retired_reason", "") == entry.get("reason", "")
        for entry in retirements
    )


def apply(
    repo: Path, plan_data: dict[str, Any], *, now: str | None = None, lock_dir: Path | None = None,
) -> dict[str, Any]:
    """Validate and apply a reviewed plan under the consolidation mutex."""
    with acquire_mutex(consolidation_mutex_path(repo, lock_dir)):
        resumed = resume_transaction(repo, plan_data)
        if resumed is not None:
            return resumed
        return _apply_unlocked(repo, plan_data, now=now)


def _apply_unlocked(repo: Path, plan_data: dict[str, Any], *, now: str | None = None) -> dict[str, Any]:
    from .guards import lesson_status

    clusters, retirements = _plan_edits(plan_data)
    digest = lesson_set_digest(repo)
    index = _lesson_index(repo)
    if _already_applied(index, clusters, retirements):
        return {"applied": False, "already_applied": True, "written": [], "superseded": [], "retired": []}
    if plan_data.get("lesson_set_digest") != digest or digest != lesson_set_digest(repo):
        raise GuardError("stale consolidation plan: lessons changed since it was computed; re-run --plan")
    stamp = now or _now()
    changes: list[tuple[Path, dict[str, Any]]] = []
    written, superseded, retired = [], [], []
    new_ids = set(index)

    for cluster in clusters:
        sources = cluster["sources"]
        missing = [source for source in sources if source not in index]
        if missing:
            raise GuardError(f"plan names unknown lessons: {', '.join(missing)}")
        group = sorted((index[source][1] for source in sources), key=lambda item: (item["created_at"], item["id"]))
        if any(lesson["status"] not in ("active", "guarded") for lesson in group):
            raise GuardError("consolidation sources must be active or guarded")
        if reason := _group_scope_blocker(group) or _merge_blocker(group):
            raise GuardError(f"consolidation blocked: {reason}")

        canonical = _canonical(group)
        wording = cluster["canonical"]
        invariant = wording.get("invariant", canonical["invariant"])
        summary = wording.get("summary", canonical["summary"]).strip()
        if any(guard["type"] != "none" for guard in canonical["guards"]):
            if invariant != canonical["invariant"] or (not invariant.strip() and summary != canonical["summary"].strip()):
                raise GuardError("cannot change a guarded invariant or its only recorded claim while consolidating evidence")
        if not summary or not canonical["applies_to"]:
            raise GuardError("a consolidated lesson needs a summary and applies_to")
        # Source ids are part of the identity even when two clusters share wording.
        identity = summary + "\0" + ",".join(sorted(sources))
        new_id = lesson_id("consolidated", identity, stamp)
        if new_id in new_ids:
            raise GuardError("plan would write duplicate consolidated lessons")
        new_ids.add(new_id)
        lesson = normalize_lesson({
            **canonical,
            "schema": 2,
            "id": new_id,
            "run_id": "consolidated",
            "summary": summary,
            "theme": wording.get("theme", canonical["theme"]),
            "invariant": invariant,
            "created_at": stamp,
            "draft": False,
            "consolidates": sources,
        })
        lesson["status"] = lesson_status(lesson)
        path = assert_safe_local_path(repo, repo / LESSONS_DIR / f"consolidated-{new_id}.json")
        if path.exists():
            raise GuardError(f"consolidated lesson already exists at {path}")
        changes.append((path, lesson))
        written.append(path.relative_to(repo).as_posix())
        for source in sources:
            source_path, source_lesson = index[source]
            changes.append((source_path, {**source_lesson, "schema": 2, "status": "superseded", "superseded_by": new_id}))
            superseded.append(source)

    if retirements:
        tracked = _tracked_files(repo)
        for entry in retirements:
            source = entry["id"]
            if source not in index:
                raise GuardError(f"plan names unknown lesson {source}")
            source_path, source_lesson = index[source]
            if source_lesson["status"] not in ("active", "guarded"):
                raise GuardError(f"cannot retire {source}: lesson is not active or guarded")
            if _matches_tracked_path(source_lesson, tracked):
                raise GuardError(f"cannot retire {source}: lesson still applies to a tracked path")
            changes.append((source_path, {
                **source_lesson, "schema": 2, "status": "retired", "retired_reason": entry.get("reason", ""),
            }))
            retired.append(source)

    marker = assert_safe_local_path(repo, repo / MARKER_FILE)
    changes.append((marker, {
        "applied_at": stamp,
        "lesson_files": _published_count(repo) + len(written),
        "closeouts": _closeout_count(repo),
    }))
    result = {"applied": True, "written": written, "superseded": superseded, "retired": retired}
    return write_transaction(repo, plan_data, changes, result)


# --- cadence ------------------------------------------------------------------------------


def _config(repo: Path) -> dict[str, int]:
    path = repo / CONFIG_FILE
    config = dict(DEFAULT_CONFIG)
    if path.is_file():
        data = json.loads(path.read_text(encoding="utf-8"))
        for key in DEFAULT_CONFIG:
            if isinstance(data.get(key), int) and data[key] > 0:
                config[key] = data[key]
    return config


def _published_count(repo: Path) -> int:
    directory = repo / LESSONS_DIR
    return sum(1 for path in directory.glob("*.json") if not path.name.startswith(".")) if directory.is_dir() else 0


def _closeout_count(repo: Path) -> int:
    directory = repo / RUNS_DIR
    count = 0
    for path in directory.glob("*.json") if directory.is_dir() else ():
        try:
            status = json.loads(path.read_text(encoding="utf-8")).get("status")
        except (OSError, ValueError, AttributeError):
            continue
        count += status in CLOSED_RUN_STATUSES
    return count


def _marker(repo: Path) -> dict[str, Any]:
    path = repo / MARKER_FILE
    if not path.is_file():
        return {"lesson_files": 0, "closeouts": 0, "applied_at": None}
    return json.loads(path.read_text(encoding="utf-8"))


def consolidation_due(repo: Path) -> dict[str, Any]:
    config = _config(repo)
    marker = _marker(repo)
    new_lessons = max(0, _published_count(repo) - int(marker.get("lesson_files", 0)))
    new_closeouts = max(0, _closeout_count(repo) - int(marker.get("closeouts", 0)))
    reasons = []
    if new_lessons >= config["consolidate_every_lessons"]:
        reasons.append(f"{new_lessons} lessons since last consolidation (every {config['consolidate_every_lessons']})")
    if new_closeouts >= config["consolidate_every_closeouts"]:
        reasons.append(f"{new_closeouts} run closeouts since last consolidation (every {config['consolidate_every_closeouts']})")
    return {
        "due": bool(reasons),
        "reasons": reasons,
        "lessons_since": new_lessons,
        "closeouts_since": new_closeouts,
        "last_applied_at": marker.get("applied_at"),
    }
