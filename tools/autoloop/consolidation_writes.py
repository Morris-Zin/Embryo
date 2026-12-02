"""Resume interrupted consolidation writes from a local worktree journal."""

from __future__ import annotations

import hashlib
import json
import re
from contextlib import contextmanager
from pathlib import Path

from .guard import GuardError, assert_safe_local_path, contract_sha256
from .leases import acquire_mutex, atomic_write_json, default_lock_dir, json_file_bytes, resource_key_hash
from .lessons import LESSONS_DIR

_RESUME = "Re-run consolidate-lessons --apply with the original plan"
_SHA256 = re.compile(r"[0-9a-f]{64}")


def consolidation_mutex_path(repo: Path, lock_dir: Path | None = None) -> Path:
    return (lock_dir or default_lock_dir(repo)) / f"{resource_key_hash('lessons:consolidate')}.state.lock"


def _journal_path(repo: Path) -> Path:
    lock_dir = default_lock_dir(repo)
    key = resource_key_hash(f"lessons:consolidate:{repo.resolve()}")
    return assert_safe_local_path(lock_dir, lock_dir / f"{key}.pending.json")


@contextmanager
def read_consolidation(repo: Path):
    """Read lessons without observing a partly applied plan."""
    with acquire_mutex(consolidation_mutex_path(repo)):
        if _journal_path(repo).exists():
            raise GuardError(f"Consolidation has unfinished writes. {_RESUME}")
        yield


def _target(repo: Path, name: str) -> Path:
    if not isinstance(name, str) or Path(name).name != name or "\\" in name or ":" in name or not name.endswith(".json"):
        raise GuardError("invalid lesson path in consolidation journal")
    return assert_safe_local_path(repo, repo / LESSONS_DIR / name)


def _read(path: Path) -> bytes | None:
    try:
        return path.read_bytes()
    except FileNotFoundError:
        return None


def _digest(raw: bytes | None) -> str | None:
    return hashlib.sha256(raw).hexdigest() if raw is not None else None


def lesson_set_digest(repo: Path) -> str:
    """Digest the bytes of every published lesson."""
    directory = assert_safe_local_path(repo, repo / LESSONS_DIR)
    digest = hashlib.sha256()
    for path in sorted(directory.glob("*.json")):
        if path.name.startswith("."):
            continue
        digest.update(path.name.encode("utf-8") + b"\n" + hashlib.sha256(_target(repo, path.name).read_bytes()).digest())
    return digest.hexdigest()


def _pending_writes(repo: Path, writes: list[dict]) -> list[tuple[Path, str | None, dict]]:
    pending = []
    seen = set()
    for item in writes:
        if not isinstance(item, dict) or set(item) != {"path", "before", "after"} or not isinstance(item["after"], dict):
            raise GuardError("invalid consolidation journal write")
        before = item["before"]
        if before is not None and (not isinstance(before, str) or not _SHA256.fullmatch(before)):
            raise GuardError("invalid consolidation journal digest")
        path = _target(repo, item["path"])
        if path in seen:
            raise GuardError("duplicate path in consolidation journal")
        seen.add(path)
        raw = _read(path)
        if raw == json_file_bytes(item["after"]):
            continue
        if _digest(raw) != before:
            raise GuardError(f"consolidation recovery conflicts with edits to {path.relative_to(repo.absolute())}")
        pending.append((path, before, item["after"]))
    return pending


def _finish(repo: Path, journal: Path, pending: list[tuple[Path, str | None, dict]], result: dict) -> dict:
    for path, before, payload in pending:
        if _digest(_read(path)) != before:
            raise GuardError(f"consolidation recovery conflicts with edits to {path.relative_to(repo.absolute())}")
        atomic_write_json(path, payload)
    journal.unlink()
    return result


def resume_transaction(repo: Path, plan_data: dict) -> dict | None:
    """Resume the exact reviewed plan. The caller holds the consolidation mutex."""
    journal = _journal_path(repo)
    raw = _read(journal)
    if raw is None:
        return None
    try:
        envelope = json.loads(raw)
        body = envelope["body"]
        if (
            body["version"] != 1 or body["worktree"] != str(repo.resolve())
            or envelope["sha256"] != contract_sha256(body)
            or not isinstance(body["writes"], list) or not body["writes"]
            or not isinstance(body["result"], dict)
        ):
            raise ValueError("invalid journal")
    except (KeyError, TypeError, ValueError) as exc:
        raise GuardError("invalid consolidation journal") from exc
    if body.get("plan_sha256") != contract_sha256(plan_data):
        raise GuardError(f"A different consolidation plan has unfinished writes. {_RESUME}")
    return _finish(repo, journal, _pending_writes(repo, body["writes"]), body["result"])


def write_transaction(repo: Path, plan_data: dict, changes: list[tuple[Path, dict]], result: dict) -> dict:
    """Save the validated writes before changing lesson files. The caller holds the mutex."""
    journal = _journal_path(repo)
    if journal.exists():
        raise GuardError(f"Consolidation has unfinished writes. {_RESUME}")
    writes = []
    for path, payload in changes:
        target = _target(repo, path.name)
        if target != path.absolute():
            raise GuardError("invalid lesson path in consolidation write")
        writes.append({"path": path.name, "before": _digest(_read(path)), "after": payload})
    if lesson_set_digest(repo) != plan_data.get("lesson_set_digest"):
        raise GuardError("stale consolidation plan: lessons changed while preparing writes")
    pending = _pending_writes(repo, writes)
    body = {
        "version": 1, "worktree": str(repo.resolve()), "plan_sha256": contract_sha256(plan_data),
        "writes": writes, "result": result,
    }
    atomic_write_json(journal, {"body": body, "sha256": contract_sha256(body)})
    return _finish(repo, journal, pending, result)
