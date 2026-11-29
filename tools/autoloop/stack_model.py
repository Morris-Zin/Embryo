"""Immutable shared data model for ADR 0010 stacked runs and doctor.

The module is deliberately pure: it performs no I/O, no network access and no
git invocation. ``Binding`` is a discriminated value rather than two concrete
classes: ``kind="live_base"`` requires ``target_ref`` and ``target_sha`` and
``kind="scope_anchor"`` requires ``scope_anchor_sha``. Fields for the other
kind must be absent (``None``) so a binding cannot carry two competing
identities.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from datetime import datetime
from enum import Enum
import re
from typing import Any

from .verification.digests import canonical_json_bytes, sha256_json

STACK_CONTRACT_VERSION = 1

_SHA40_RE = re.compile(r"[0-9a-f]{40}")
_SHA256_RE = re.compile(r"[0-9a-f]{64}")
_OID_RE = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})")
_MODE_RE = re.compile(r"[0-7]{6}")


class StackModelError(ValueError):
    """Raised when a stack model record or canonical encoding is malformed."""


def _require_str(value: Any, field: str) -> str:
    if type(value) is not str or not value:
        raise StackModelError(f"{field} must be a non-empty string")
    return value


def _require_optional_str(value: Any, field: str) -> str | None:
    if value is None:
        return None
    return _require_str(value, field)


def _require_positive_int(value: Any, field: str) -> int:
    if type(value) is not int or value <= 0:
        raise StackModelError(f"{field} must be a positive integer")
    return value


def _require_sha40(value: Any, field: str) -> str:
    if type(value) is not str or _SHA40_RE.fullmatch(value) is None:
        raise StackModelError(f"{field} must be a 40-character lowercase hex SHA")
    return value


def _require_sha256(value: Any, field: str) -> str:
    if type(value) is not str or _SHA256_RE.fullmatch(value) is None:
        raise StackModelError(f"{field} must be a 64-character lowercase hex digest")
    return value


def _require_oid(value: Any, field: str) -> str:
    if type(value) is not str or _OID_RE.fullmatch(value) is None:
        raise StackModelError(f"{field} must be a 40- or 64-character lowercase hex object id")
    return value


def _require_mode(value: Any, field: str) -> str:
    if type(value) is not str or _MODE_RE.fullmatch(value) is None:
        raise StackModelError(f"{field} must be a six-digit octal git mode")
    return value


def _require_repository(value: Any, field: str = "repository") -> str:
    repository = _require_str(value, field)
    if repository.count("/") != 1:
        raise StackModelError(f"{field} must be in owner/name form with exactly one slash")
    owner, name = repository.split("/", 1)
    if not owner or not name:
        raise StackModelError(f"{field} must include a non-empty owner and name")
    return repository


def _require_iso_datetime(value: Any, field: str) -> str:
    text = _require_str(value, field)
    parse_text = text[:-1] + "+00:00" if text.endswith("Z") else text
    try:
        datetime.fromisoformat(parse_text)
    except ValueError as exc:
        raise StackModelError(f"{field} must be an ISO datetime string") from exc
    return text


def _require_mapping(value: Any, name: str) -> Mapping[str, Any]:
    if not isinstance(value, Mapping):
        raise StackModelError(f"{name} must be a mapping")
    return value


def _check_keys(
    obj: Mapping[str, Any],
    name: str,
    required: frozenset[str],
    optional: frozenset[str] = frozenset(),
) -> None:
    keys = set(obj)
    missing = sorted(required - keys)
    unknown = sorted(keys - required - optional)
    problems = []
    if missing:
        problems.append("missing " + ", ".join(missing))
    if unknown:
        problems.append("unknown " + ", ".join(unknown))
    if problems:
        raise StackModelError(f"{name} canonical object has {'; '.join(problems)} keys")


def _tuple_value(value: Any, field: str) -> tuple[Any, ...]:
    if isinstance(value, tuple):
        return value
    if isinstance(value, list):
        return tuple(value)
    raise StackModelError(f"{field} must be a tuple")


def _str_tuple(value: Any, field: str) -> tuple[str, ...]:
    items = _tuple_value(value, field)
    for item in items:
        _require_str(item, f"{field} entry")
    return items


@dataclass(frozen=True)
class Dependency:
    repository: str
    pr_number: int
    reviewed_head_sha: str
    run_id: str | None = None

    def __post_init__(self) -> None:
        _require_repository(self.repository)
        _require_positive_int(self.pr_number, "pr_number")
        _require_sha40(self.reviewed_head_sha, "reviewed_head_sha")
        _require_optional_str(self.run_id, "run_id")

    def to_canonical(self) -> dict[str, Any]:
        return {
            "repository": self.repository,
            "pr_number": self.pr_number,
            "reviewed_head_sha": self.reviewed_head_sha,
            "run_id": self.run_id,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> Dependency:
        obj = _require_mapping(obj, "Dependency")
        _check_keys(
            obj,
            "Dependency",
            frozenset({"repository", "pr_number", "reviewed_head_sha"}),
            frozenset({"run_id"}),
        )
        return cls(
            repository=obj["repository"],
            pr_number=obj["pr_number"],
            reviewed_head_sha=obj["reviewed_head_sha"],
            run_id=obj.get("run_id"),
        )


@dataclass(frozen=True)
class StackContract:
    version: int
    repository: str
    pr_number: int
    run_id: str
    final_target_ref: str
    parent: Dependency | None = None

    def __post_init__(self) -> None:
        if type(self.version) is not int or self.version != STACK_CONTRACT_VERSION:
            raise StackModelError(f"version must be {STACK_CONTRACT_VERSION}")
        _require_repository(self.repository)
        _require_positive_int(self.pr_number, "pr_number")
        _require_str(self.run_id, "run_id")
        _require_str(self.final_target_ref, "final_target_ref")
        if not self.final_target_ref.startswith("refs/heads/") or len(self.final_target_ref) == len("refs/heads/"):
            raise StackModelError("final_target_ref must name a branch ref starting with refs/heads/")
        if self.parent is not None:
            if not isinstance(self.parent, Dependency):
                raise StackModelError("parent must be a Dependency or None")
            if self.parent.repository != self.repository:
                raise StackModelError("cross-repository parent dependencies are not supported in v1")
            if self.parent.pr_number == self.pr_number:
                raise StackModelError("a stack contract cannot depend on its own PR number")

    def to_canonical(self) -> dict[str, Any]:
        return {
            "version": self.version,
            "repository": self.repository,
            "pr_number": self.pr_number,
            "run_id": self.run_id,
            "final_target_ref": self.final_target_ref,
            "parent": self.parent.to_canonical() if self.parent is not None else None,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> StackContract:
        obj = _require_mapping(obj, "StackContract")
        _check_keys(
            obj,
            "StackContract",
            frozenset({"version", "repository", "pr_number", "run_id", "final_target_ref"}),
            frozenset({"parent"}),
        )
        parent_obj = obj.get("parent")
        parent = None if parent_obj is None else Dependency.from_canonical(parent_obj)
        return cls(
            version=obj["version"],
            repository=obj["repository"],
            pr_number=obj["pr_number"],
            run_id=obj["run_id"],
            final_target_ref=obj["final_target_ref"],
            parent=parent,
        )


@dataclass(frozen=True)
class Binding:
    """One base identity binding.

    ``kind`` is the discriminator. A ``live_base`` binding carries the live
    target ref and target tip SHA. A ``scope_anchor`` binding carries only the
    pinned parent-head or merge-base SHA used as the review scope anchor.
    """

    kind: str
    target_ref: str | None = None
    target_sha: str | None = None
    scope_anchor_sha: str | None = None

    def __post_init__(self) -> None:
        if self.kind == "live_base":
            _require_str(self.target_ref, "target_ref")
            _require_sha40(self.target_sha, "target_sha")
            if self.scope_anchor_sha is not None:
                raise StackModelError("live_base binding cannot carry scope_anchor_sha")
        elif self.kind == "scope_anchor":
            _require_sha40(self.scope_anchor_sha, "scope_anchor_sha")
            if self.target_ref is not None or self.target_sha is not None:
                raise StackModelError("scope_anchor binding cannot carry live target fields")
        else:
            raise StackModelError('kind must be "live_base" or "scope_anchor"')

    @classmethod
    def live_base(cls, target_ref: str, target_sha: str) -> Binding:
        return cls(kind="live_base", target_ref=target_ref, target_sha=target_sha)

    @classmethod
    def scope_anchor(cls, scope_anchor_sha: str) -> Binding:
        return cls(kind="scope_anchor", scope_anchor_sha=scope_anchor_sha)

    def to_canonical(self) -> dict[str, Any]:
        return {
            "kind": self.kind,
            "target_ref": self.target_ref,
            "target_sha": self.target_sha,
            "scope_anchor_sha": self.scope_anchor_sha,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> Binding:
        obj = _require_mapping(obj, "Binding")
        _check_keys(
            obj,
            "Binding",
            frozenset({"kind"}),
            frozenset({"target_ref", "target_sha", "scope_anchor_sha"}),
        )
        return cls(
            kind=obj["kind"],
            target_ref=obj.get("target_ref"),
            target_sha=obj.get("target_sha"),
            scope_anchor_sha=obj.get("scope_anchor_sha"),
        )


@dataclass(frozen=True)
class ReviewIdentity:
    run_id: str
    contract_digest: str
    tree_hash_algorithm: str
    candidate_code_hash: str
    scoped_change_digest: str

    def __post_init__(self) -> None:
        _require_str(self.run_id, "run_id")
        _require_sha256(self.contract_digest, "contract_digest")
        _require_str(self.tree_hash_algorithm, "tree_hash_algorithm")
        _require_sha256(self.candidate_code_hash, "candidate_code_hash")
        _require_sha256(self.scoped_change_digest, "scoped_change_digest")

    def digest(self) -> str:
        return canonical_digest(self)

    def to_canonical(self) -> dict[str, Any]:
        return {
            "run_id": self.run_id,
            "contract_digest": self.contract_digest,
            "tree_hash_algorithm": self.tree_hash_algorithm,
            "candidate_code_hash": self.candidate_code_hash,
            "scoped_change_digest": self.scoped_change_digest,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> ReviewIdentity:
        obj = _require_mapping(obj, "ReviewIdentity")
        _check_keys(
            obj,
            "ReviewIdentity",
            frozenset({"run_id", "contract_digest", "tree_hash_algorithm", "candidate_code_hash", "scoped_change_digest"}),
        )
        return cls(
            run_id=obj["run_id"],
            contract_digest=obj["contract_digest"],
            tree_hash_algorithm=obj["tree_hash_algorithm"],
            candidate_code_hash=obj["candidate_code_hash"],
            scoped_change_digest=obj["scoped_change_digest"],
        )


@dataclass(frozen=True)
class ScopedChange:
    path: str
    old_mode: str | None
    new_mode: str | None
    old_oid: str | None
    new_oid: str | None

    def __post_init__(self) -> None:
        _require_str(self.path, "path")
        if (self.old_mode is None) != (self.old_oid is None):
            raise StackModelError("old_mode and old_oid must either both be present or both be None")
        if (self.new_mode is None) != (self.new_oid is None):
            raise StackModelError("new_mode and new_oid must either both be present or both be None")
        if self.old_mode is None and self.new_mode is None:
            raise StackModelError("a scoped change must have an old or new side")
        if self.old_mode is not None:
            _require_mode(self.old_mode, "old_mode")
            _require_oid(self.old_oid, "old_oid")
        if self.new_mode is not None:
            _require_mode(self.new_mode, "new_mode")
            _require_oid(self.new_oid, "new_oid")

    def to_canonical(self) -> dict[str, Any]:
        return {
            "path": self.path,
            "old_mode": self.old_mode,
            "new_mode": self.new_mode,
            "old_oid": self.old_oid,
            "new_oid": self.new_oid,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> ScopedChange:
        obj = _require_mapping(obj, "ScopedChange")
        _check_keys(
            obj,
            "ScopedChange",
            frozenset({"path"}),
            frozenset({"old_mode", "new_mode", "old_oid", "new_oid"}),
        )
        return cls(
            path=obj["path"],
            old_mode=obj.get("old_mode"),
            new_mode=obj.get("new_mode"),
            old_oid=obj.get("old_oid"),
            new_oid=obj.get("new_oid"),
        )


def scoped_change_digest(entries: Iterable[ScopedChange]) -> str:
    """Digest a scoped-change set independent of input ordering.

    Entries are first converted to their canonical dictionaries, sorted by
    their canonical JSON bytes, then hashed as ``{"scoped_changes": [...]}``.
    """

    rows = []
    for entry in entries:
        if not isinstance(entry, ScopedChange):
            raise StackModelError("scoped_change_digest entries must be ScopedChange records")
        rows.append(entry.to_canonical())
    rows.sort(key=canonical_json_bytes)
    return sha256_json({"scoped_changes": rows})


@dataclass(frozen=True)
class LabelEvent:
    label: str
    actor: str
    created_at: str
    action: str

    def __post_init__(self) -> None:
        _require_str(self.label, "label")
        _require_str(self.actor, "actor")
        _require_iso_datetime(self.created_at, "created_at")
        if self.action not in ("added", "removed"):
            raise StackModelError('label event action must be "added" or "removed"')

    def to_canonical(self) -> dict[str, Any]:
        return {
            "label": self.label,
            "actor": self.actor,
            "created_at": self.created_at,
            "action": self.action,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> LabelEvent:
        obj = _require_mapping(obj, "LabelEvent")
        _check_keys(obj, "LabelEvent", frozenset({"label", "actor", "created_at", "action"}))
        return cls(label=obj["label"], actor=obj["actor"], created_at=obj["created_at"], action=obj["action"])


def _coerce_check_run(value: Any) -> tuple[str, str | None]:
    if isinstance(value, (tuple, list)) and len(value) == 2:
        context = _require_str(value[0], "check run context")
        conclusion = _require_optional_str(value[1], "check run conclusion")
        return (context, conclusion)
    raise StackModelError("check_runs entries must be (context, conclusion) tuples")


def _coerce_label_event(value: Any) -> LabelEvent:
    if isinstance(value, LabelEvent):
        return value
    if isinstance(value, Mapping):
        return LabelEvent.from_canonical(value)
    if isinstance(value, (tuple, list)) and len(value) == 4:
        return LabelEvent(label=value[0], actor=value[1], created_at=value[2], action=value[3])
    raise StackModelError("label_events entries must be LabelEvent records or four-item tuples")


@dataclass(frozen=True)
class Snapshot:
    pr_number: int
    base_ref: str
    base_sha: str
    head_sha: str
    labels: tuple[str, ...]
    label_events: tuple[LabelEvent, ...]
    head_pushed_at: str | None
    unresolved_thread_urls: tuple[str, ...]
    required_contexts: tuple[str, ...]
    check_runs: tuple[tuple[str, str | None], ...]
    contract: StackContract | None
    collected_at: str

    def __post_init__(self) -> None:
        _require_positive_int(self.pr_number, "pr_number")
        _require_str(self.base_ref, "base_ref")
        _require_sha40(self.base_sha, "base_sha")
        _require_sha40(self.head_sha, "head_sha")
        object.__setattr__(self, "labels", _str_tuple(self.labels, "labels"))
        label_events = tuple(_coerce_label_event(item) for item in _tuple_value(self.label_events, "label_events"))
        object.__setattr__(self, "label_events", label_events)
        if self.head_pushed_at is not None:
            _require_iso_datetime(self.head_pushed_at, "head_pushed_at")
        object.__setattr__(self, "unresolved_thread_urls", _str_tuple(self.unresolved_thread_urls, "unresolved_thread_urls"))
        object.__setattr__(self, "required_contexts", _str_tuple(self.required_contexts, "required_contexts"))
        check_runs = tuple(_coerce_check_run(item) for item in _tuple_value(self.check_runs, "check_runs"))
        object.__setattr__(self, "check_runs", check_runs)
        if self.contract is not None and not isinstance(self.contract, StackContract):
            raise StackModelError("contract must be a StackContract or None")
        _require_iso_datetime(self.collected_at, "collected_at")

    def to_canonical(self) -> dict[str, Any]:
        return {
            "pr_number": self.pr_number,
            "base_ref": self.base_ref,
            "base_sha": self.base_sha,
            "head_sha": self.head_sha,
            "labels": list(self.labels),
            "label_events": [event.to_canonical() for event in self.label_events],
            "head_pushed_at": self.head_pushed_at,
            "unresolved_thread_urls": list(self.unresolved_thread_urls),
            "required_contexts": list(self.required_contexts),
            "check_runs": [list(run) for run in self.check_runs],
            "contract": self.contract.to_canonical() if self.contract is not None else None,
            "collected_at": self.collected_at,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> Snapshot:
        obj = _require_mapping(obj, "Snapshot")
        required = frozenset({
            "pr_number",
            "base_ref",
            "base_sha",
            "head_sha",
            "labels",
            "label_events",
            "head_pushed_at",
            "unresolved_thread_urls",
            "required_contexts",
            "check_runs",
            "contract",
            "collected_at",
        })
        _check_keys(obj, "Snapshot", required)
        return cls(
            pr_number=obj["pr_number"],
            base_ref=obj["base_ref"],
            base_sha=obj["base_sha"],
            head_sha=obj["head_sha"],
            labels=obj["labels"],
            label_events=obj["label_events"],
            head_pushed_at=obj["head_pushed_at"],
            unresolved_thread_urls=obj["unresolved_thread_urls"],
            required_contexts=obj["required_contexts"],
            check_runs=obj["check_runs"],
            contract=decode_stack_contract(obj["contract"]),
            collected_at=obj["collected_at"],
        )


class FindingStage(str, Enum):
    PRE_REVIEW = "pre_review"
    REVIEW = "review"
    MERGE = "merge"
    FINAL = "final"


class FindingStatus(str, Enum):
    PASS = "pass"
    PENDING = "pending"
    BLOCK = "block"
    ERROR = "error"


_FINDING_STAGE_ORDER = {
    FindingStage.PRE_REVIEW: 0,
    FindingStage.REVIEW: 1,
    FindingStage.MERGE: 2,
    FindingStage.FINAL: 3,
}


@dataclass(frozen=True)
class Finding:
    check_id: str
    stage: FindingStage
    status: FindingStatus
    observed: Any
    expected: Any
    repair: str

    def __post_init__(self) -> None:
        _require_str(self.check_id, "check_id")
        if type(self.repair) is not str:
            raise StackModelError("repair must be a string")
        try:
            object.__setattr__(self, "stage", FindingStage(self.stage))
        except (TypeError, ValueError) as exc:
            raise StackModelError(f"unknown finding stage: {self.stage!r}") from exc
        try:
            object.__setattr__(self, "status", FindingStatus(self.status))
        except (TypeError, ValueError) as exc:
            raise StackModelError(f"unknown finding status: {self.status!r}") from exc

    def is_blocking_at(self, stage: FindingStage | str) -> bool:
        try:
            at_stage = FindingStage(stage)
        except (TypeError, ValueError) as exc:
            raise StackModelError(f"unknown finding stage: {stage!r}") from exc
        if self.status in (FindingStatus.BLOCK, FindingStatus.ERROR):
            return True
        if self.status is FindingStatus.PENDING:
            return _FINDING_STAGE_ORDER[at_stage] >= _FINDING_STAGE_ORDER[self.stage]
        return False

    def to_canonical(self) -> dict[str, Any]:
        return {
            "check_id": self.check_id,
            "stage": self.stage.value,
            "status": self.status.value,
            "observed": self.observed,
            "expected": self.expected,
            "repair": self.repair,
        }

    @classmethod
    def from_canonical(cls, obj: Mapping[str, Any]) -> Finding:
        obj = _require_mapping(obj, "Finding")
        _check_keys(obj, "Finding", frozenset({"check_id", "stage", "status", "observed", "expected", "repair"}))
        return cls(
            check_id=obj["check_id"],
            stage=obj["stage"],
            status=obj["status"],
            observed=obj["observed"],
            expected=obj["expected"],
            repair=obj["repair"],
        )


def decode_stack_contract(obj: Mapping[str, Any] | None) -> StackContract | None:
    """Decode a versioned stack contract, returning ``None`` for the legacy path.

    ``None`` and an empty mapping both mean that no versioned contract is
    present. A non-empty object with a missing or unsupported version is
    malformed input and raises ``StackModelError``.
    """

    if obj is None:
        return None
    obj = _require_mapping(obj, "stack contract")
    if not obj:
        return None
    version = obj.get("version")
    if type(version) is not int or version != STACK_CONTRACT_VERSION:
        raise StackModelError(f"unknown stack contract version: {version!r}")
    return StackContract.from_canonical(obj)


def canonical_digest(record: Any) -> str:
    """Return the SHA-256 hex digest of a record's canonical JSON encoding."""

    to_canonical = getattr(record, "to_canonical", None)
    if not callable(to_canonical):
        raise StackModelError("canonical_digest requires a record with to_canonical()")
    return sha256_json(to_canonical())


__all__ = [
    "STACK_CONTRACT_VERSION",
    "Binding",
    "Dependency",
    "Finding",
    "FindingStage",
    "FindingStatus",
    "LabelEvent",
    "ReviewIdentity",
    "ScopedChange",
    "Snapshot",
    "StackContract",
    "StackModelError",
    "canonical_digest",
    "decode_stack_contract",
    "scoped_change_digest",
]
