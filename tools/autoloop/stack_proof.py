"""ADR 0010 shard 2 — Git proofs for stacked runs (FROZEN INTERFACE).

This module's public names and signatures are frozen so shards 3 (lifecycle),
4 (doctor) and 5 (CI) can code against them concurrently. Shard 2 replaces the
``NotImplementedError`` bodies; it may add private helpers and extra optional
keyword arguments, but must not rename, remove or reorder anything below.

All functions are read-only over Git objects. None of them execute candidate
code, touch the network, or mutate refs. GitHub-derived facts (parent PR state)
are passed in already collected, as ``ParentLanding``.

Legacy rule: callers only use this module when
``stack_model.decode_stack_contract(contract.get("stack"))`` is not None.
Without a stack contract the legacy guard path is unchanged.

Attribution rule for scoped changes: first verify every two-parent merge in the
measured history as an exact clean merge of its recorded parents. Then diff the
scope anchor against the candidate head. If a verified integration brought a
declared parent tip into that history, a path whose final head state (presence,
mode and object id) is byte-for-byte identical to that integrated parent tip is
parent-only and is removed from the anchor-to-head diff. Any path whose final
state differs from the integrated parent tip remains in scope in full. In
particular, paths are never removed merely because the parent also touched
them: a same-path edit by B produces a different final blob/mode and therefore
remains B-attributed. If multiple unrelated integration tips are present, or an
integration side is outside the declared parent lineage, attribution is
ambiguous and replay is required.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal

from autoloop import guard
from autoloop.stack_model import (
    Binding,
    Finding,
    FindingStage,
    FindingStatus,
    ReviewIdentity,
    ScopedChange,
    StackContract,
    scoped_change_digest,
)

DeltaKind = Literal["added", "modified", "deleted", "mode_changed", "unsafe_type", "collision"]
TrustedSource = Literal["target", "parent"]
ParentState = Literal["open", "merged", "closed_unmerged", "repinned", "missing"]

# Stable check IDs emitted by the predicates below (doctor renders them verbatim).
CHECK_CHECKPOINT_CARDINALITY = "checkpoint.cardinality"
CHECK_CHECKPOINT_INVENTORY = "checkpoint.inventory"
CHECK_BASE_BINDING = "base.binding"
CHECK_DEPENDENCY_PIN = "dependency.pin"
CHECK_DEPENDENCY_LANDED = "dependency.landed"
CHECK_SCOPE = "scope.paths"
CHECK_REVIEW_IDENTITY = "review.identity"

_RUNS_DIR = ".autoloop/runs"
_ZERO_MODES = {"000000", "00000", ""}
_ZERO_OID = "0" * 40


@dataclass(frozen=True)
class CheckpointDelta:
    """One entry under ``.autoloop/runs/`` that differs from its trusted source."""

    path: str
    kind: DeltaKind
    observed_oid: str | None
    expected_oid: str | None
    trusted_source: TrustedSource | None  # where the expected blob comes from; None if no source


@dataclass(frozen=True)
class CheckpointInventory:
    expected_path: str  # canonical path of B's own checkpoint
    active_path: str | None  # B's checkpoint if present at head
    inherited: tuple[str, ...]  # other checkpoints verified byte-equal to target or pinned parent
    deltas: tuple[CheckpointDelta, ...]  # unexplained differences (empty == clean)

    @property
    def ok(self) -> bool:
        return self.active_path == self.expected_path and not self.deltas


@dataclass(frozen=True)
class ParentLanding:
    """Collected GitHub facts about the declared parent PR (supplied by caller)."""

    state: ParentState
    live_head_sha: str | None
    merged_head_sha: str | None  # GitHub's final head at merge time
    landing_sha: str | None  # merge/squash/rebase commit on the final target
    base_ref: str | None  # parent's target ref when merged
    landed_on_target: bool  # landing_sha reachable from the final target tip


@dataclass(frozen=True)
class StackProof:
    contract: StackContract
    live_base: Binding  # kind == "live_base"
    scope_anchor: Binding  # kind == "scope_anchor"
    scoped_changes: tuple[ScopedChange, ...]  # B's own delta only (parent contributions removed)
    inventory: CheckpointInventory
    code_tree_sha256: str  # versioned stack hash (runs dir excluded only after inventory passes)
    review_identity: ReviewIdentity
    parent: ParentLanding | None


def expected_checkpoint_path(run_id: str) -> str:
    """Canonical repo-relative path of a run's checkpoint (must match state.py)."""
    if type(run_id) is not str or guard.RUN_ID_RE.fullmatch(run_id) is None:
        raise StackProofError(f"invalid run_id for checkpoint path: {run_id!r}")
    return f"{_RUNS_DIR}/{run_id}.json"


def _in_runs_dir(path: str) -> bool:
    return path == _RUNS_DIR or path.startswith(f"{_RUNS_DIR}/")


@dataclass(frozen=True)
class _RawTreeEntry:
    mode: str
    obj_type: str
    sha: str
    path_bytes: bytes

    @property
    def path(self) -> str:
        return self.path_bytes.decode("utf-8", errors="surrogateescape")


def _raw_path_bytes(path: str) -> bytes:
    return path.encode("utf-8", errors="surrogateescape")


def _raw_in_runs_dir(path: bytes) -> bool:
    return path == _RUNS_DIR.encode("ascii") or path.startswith(_RUNS_DIR.encode("ascii") + b"/")


def _raw_ls_tree(repo: Path, tree_ish: str) -> list[_RawTreeEntry]:
    proc = guard._run_git(repo, ["ls-tree", "-r", "-z", tree_ish])
    entries: list[_RawTreeEntry] = []
    for record in proc.stdout.split(b"\0"):
        if not record:
            continue
        tab = record.find(b"\t")
        if tab < 0:
            raise StackProofError(f"malformed raw git ls-tree record for {tree_ish!r}")
        parts = record[:tab].split(b" ")
        if len(parts) < 3:
            raise StackProofError(f"malformed raw git ls-tree header for {tree_ish!r}")
        try:
            mode = parts[0].decode("ascii")
            obj_type = parts[1].decode("ascii")
            sha = parts[2].decode("ascii")
        except UnicodeDecodeError as exc:
            raise StackProofError(f"non-ASCII raw git ls-tree header for {tree_ish!r}") from exc
        entries.append(_RawTreeEntry(mode=mode, obj_type=obj_type, sha=sha, path_bytes=record[tab + 1 :]))
    return entries


def _normalized_raw_path(path: bytes) -> bytes:
    text = path.decode("utf-8", errors="surrogateescape")
    return guard._normalize_posix_path(text).encode("utf-8", errors="surrogateescape")


def _is_noncanonical_raw_path(path: bytes) -> bool:
    return b"\\" in path or _normalized_raw_path(path) != path


def _tree_entries(repo: Path, tree_ish: str) -> dict[bytes, _RawTreeEntry]:
    return {
        entry.path_bytes: entry
        for entry in _raw_ls_tree(repo, tree_ish)
        if _raw_in_runs_dir(entry.path_bytes)
    }


def _entry_identity(entry: Any) -> tuple[str, str, str]:
    return (entry.mode, entry.sha, entry.obj_type)


def _is_safe_run_entry(entry: _RawTreeEntry) -> bool:
    return entry.obj_type == "blob" and entry.mode not in guard.FORBIDDEN_GIT_MODES


def _matching_source(
    entry: _RawTreeEntry,
    target: dict[bytes, _RawTreeEntry],
    parent: dict[bytes, _RawTreeEntry],
) -> TrustedSource | None:
    target_entry = target.get(entry.path_bytes)
    if target_entry is not None:
        if _entry_identity(target_entry) == _entry_identity(entry):
            return "target"
        return None
    parent_entry = parent.get(entry.path_bytes)
    if parent_entry is not None and _entry_identity(parent_entry) == _entry_identity(entry):
        return "parent"
    return None


def _expected_source_entry(
    path: bytes,
    target: dict[bytes, _RawTreeEntry],
    parent: dict[bytes, _RawTreeEntry],
) -> tuple[_RawTreeEntry | None, TrustedSource | None]:
    if path in target:
        return target[path], "target"
    if path in parent:
        return parent[path], "parent"
    return None, None


def _target_deleted_parent_paths(
    repo: Path,
    trusted_target_sha: str,
    pinned_parent_sha: str | None,
    target: dict[bytes, _RawTreeEntry],
    parent: dict[bytes, _RawTreeEntry],
) -> set[bytes]:
    if pinned_parent_sha is None or not parent:
        return set()
    merge_base = guard.git_merge_base(repo, trusted_target_sha, pinned_parent_sha)
    merge_base_entries = _tree_entries(repo, merge_base)
    return {
        path
        for path in parent
        if path not in target and path in merge_base_entries
    }


def inventory_checkpoints(
    repo: Path,
    head_sha: str,
    *,
    run_id: str,
    trusted_target_sha: str,
    pinned_parent_sha: str | None = None,
    pinned_parent_run_id: str | None = None,
) -> CheckpointInventory:
    """Inventory every path under the runs directory at ``head_sha``.

    Each non-B entry must equal (path, mode, blob) the trusted target tip or the
    verified pinned parent head, including expected presence/absence.

    ADR 0010: a parent may contribute ordinary code but cannot introduce an
    unauthenticated checkpoint. A checkpoint that exists only in the parent pin
    (absent from the trusted target) is trusted solely at the path of the parent
    run named by the owner-authenticated stack contract (``pinned_parent_run_id``).
    Any other parent-only entry is an unexplained addition. Default None trusts no
    parent-only checkpoint (fail closed).
    """

    expected_path = expected_checkpoint_path(run_id)
    expected_path_bytes = _raw_path_bytes(expected_path)
    head_entries = _raw_ls_tree(repo, head_sha)
    head = {
        entry.path_bytes: entry
        for entry in head_entries
        if _raw_in_runs_dir(entry.path_bytes)
    }
    target = _tree_entries(repo, trusted_target_sha)
    parent = _tree_entries(repo, pinned_parent_sha) if pinned_parent_sha is not None else {}
    parent_checkpoint = (
        _raw_path_bytes(expected_checkpoint_path(pinned_parent_run_id)) if pinned_parent_run_id else None
    )
    # Target deletions are judged against the full parent tree first, so a parent
    # checkpoint the target removed must stay absent even if it is untrusted.
    target_deleted = _target_deleted_parent_paths(repo, trusted_target_sha, pinned_parent_sha, target, parent)
    parent = {
        path: entry
        for path, entry in parent.items()
        if path in target or (parent_checkpoint is not None and path == parent_checkpoint)
    }

    deltas: list[CheckpointDelta] = []
    inherited: set[str] = set()
    active_path = expected_path if expected_path_bytes in head else None

    for path in sorted(head):
        entry = head[path]
        deleted_on_target = path in target_deleted
        if deleted_on_target:
            expected_entry, expected_source = None, "target"
        else:
            expected_entry, expected_source = _expected_source_entry(path, target, parent)
        expected_oid = expected_entry.sha if expected_entry is not None else None
        path_text = entry.path

        if not _is_safe_run_entry(entry):
            deltas.append(
                CheckpointDelta(
                    path=path_text,
                    kind="unsafe_type",
                    observed_oid=entry.sha,
                    expected_oid=expected_oid,
                    trusted_source=expected_source,
                )
            )
            continue

        if path == expected_path_bytes:
            continue

        source = None if deleted_on_target else _matching_source(entry, target, parent)
        if source is not None:
            inherited.add(path_text)
            continue

        if expected_entry is None:
            kind: DeltaKind = "added"
        elif entry.mode != expected_entry.mode and entry.sha == expected_entry.sha:
            kind = "mode_changed"
        else:
            kind = "modified"
        deltas.append(
            CheckpointDelta(
                path=path_text,
                kind=kind,
                observed_oid=entry.sha,
                expected_oid=expected_oid,
                trusted_source=expected_source,
            )
        )

    for path in sorted(set(target) | set(parent)):
        if path == expected_path_bytes or path in head or path in target_deleted:
            continue
        expected_entry, expected_source = _expected_source_entry(path, target, parent)
        path_text = path.decode("utf-8", errors="surrogateescape")
        deltas.append(
            CheckpointDelta(
                path=path_text,
                kind="deleted",
                observed_oid=None,
                expected_oid=expected_entry.sha if expected_entry is not None else None,
                trusted_source=expected_source,
            )
        )

    collision_paths: list[str] = []
    for entry in head_entries:
        if _is_noncanonical_raw_path(entry.path_bytes):
            collision_paths.append(entry.path)
    for collision in guard.detect_case_collisions(entry.path for entry in head.values()):
        collision_paths.append(collision)
    for collision in collision_paths:
        deltas.append(
            CheckpointDelta(
                path=collision,
                kind="collision",
                observed_oid=None,
                expected_oid=None,
                trusted_source=None,
            )
        )

    return CheckpointInventory(
        expected_path=expected_path,
        active_path=active_path,
        inherited=tuple(sorted(inherited)),
        deltas=tuple(deltas),
    )


def _git_stdout(repo: Path, args: list[str]) -> str:
    return guard._run_git(repo, args).stdout.decode("utf-8", errors="replace").strip()


def _commit_parents(repo: Path, commit_sha: str) -> list[str]:
    text = _git_stdout(repo, ["show", "-s", "--format=%P", commit_sha])
    return [part for part in text.split() if part]


def _commit_tree(repo: Path, commit_sha: str) -> str:
    return _git_stdout(repo, ["rev-parse", "--verify", f"{commit_sha}^{{tree}}"])


def _merge_commits_in_range(repo: Path, base_sha: str, head_sha: str) -> list[str]:
    text = _git_stdout(repo, ["rev-list", "--topo-order", "--reverse", "--merges", f"{base_sha}..{head_sha}"])
    return [line.strip() for line in text.splitlines() if line.strip()]


def _verify_integration_merges(repo: Path, scope_anchor_sha: str, head_sha: str) -> list[str]:
    """Verify merges and return newly integrated second-parent tips."""

    integrated: list[str] = []
    for merge_sha in _merge_commits_in_range(repo, scope_anchor_sha, head_sha):
        parents = _commit_parents(repo, merge_sha)
        if len(parents) != 2:
            raise StackProofError("ambiguous attribution: replay required")
        clean_tree = guard.git_merge_tree(repo, parents[0], parents[1])
        if clean_tree != _commit_tree(repo, merge_sha):
            raise StackProofError("ambiguous attribution: replay required")
        if not guard.git_is_ancestor(repo, parents[1], parents[0]):
            integrated.append(parents[1])
    return integrated


def _single_integration_tip(repo: Path, integrated: list[str]) -> str | None:
    unique = list(dict.fromkeys(integrated))
    if not unique:
        return None
    tips = [
        candidate
        for candidate in unique
        if not any(
            candidate != other and guard.git_is_ancestor(repo, candidate, other)
            for other in unique
        )
    ]
    if len(tips) != 1:
        raise StackProofError("ambiguous attribution: replay required")
    return tips[0]


def _full_tree_state(repo: Path, tree_ish: str) -> dict[str, tuple[str, str, str]]:
    return {
        entry.path: _entry_identity(entry)
        for entry in guard.git_ls_tree(repo, tree_ish)
    }


def _diff_side(mode: str, oid: str) -> tuple[str | None, str | None]:
    if mode in _ZERO_MODES or not oid or set(oid) == {"0"}:
        return None, None
    return mode, oid


def _first_parent_touched_paths(repo: Path, anchor: str, head: str) -> set[str]:
    if anchor != head and not guard.git_is_ancestor(repo, anchor, head):
        raise StackProofError("ambiguous attribution: replay required")
    text = _git_stdout(repo, ["rev-list", "--first-parent", "--reverse", f"{anchor}..{head}"])
    touched: set[str] = set()
    for commit_sha in [line.strip() for line in text.splitlines() if line.strip()]:
        parents = _commit_parents(repo, commit_sha)
        if len(parents) == 2:
            continue
        if len(parents) != 1:
            raise StackProofError("ambiguous attribution: replay required")
        for entry in guard.git_diff_tree_entries(repo, parents[0], commit_sha):
            touched.add(entry.path)
    return touched


def compute_scoped_changes(
    repo: Path,
    scope_anchor_sha: str,
    head_sha: str,
    *,
    run_id: str,
    parent_head_sha: str | None = None,
) -> tuple[ScopedChange, ...]:
    """B's own change set (both sides: paths, modes, oids) measured from the anchor.

    Handles an existing integration merge of the parent into B by verifying its
    tree equals a clean trusted merge of its recorded parents and attributing
    each side independently. Never subtracts by filename: B's edits to files the
    parent also touched still count. Raises ``StackProofError`` if attribution is
    ambiguous (caller must replay B's commits on the pin).
    """

    anchor = guard.git_rev_parse(repo, scope_anchor_sha)
    head = guard.git_rev_parse(repo, head_sha)
    integrated = _verify_integration_merges(repo, anchor, head)

    if parent_head_sha is not None:
        parent_head = guard.git_rev_parse(repo, parent_head_sha)
        for tip in integrated:
            if not guard.git_is_ancestor(repo, tip, parent_head):
                raise StackProofError("ambiguous attribution: replay required")
    else:
        parent_head = None
        if integrated:
            raise StackProofError("ambiguous attribution: replay required")

    reference_tip = parent_head if parent_head is not None else _single_integration_tip(repo, integrated)
    reference_state = _full_tree_state(repo, reference_tip) if reference_tip is not None else None
    head_state = _full_tree_state(repo, head)
    own_checkpoint = expected_checkpoint_path(run_id)
    first_parent_touched: set[str] | None = None

    changes: list[ScopedChange] = []
    for entry in guard.git_diff_tree_entries(repo, anchor, head):
        if entry.path == own_checkpoint or entry.path.startswith(".autoloop/runs/"):
            continue
        if reference_state is not None and head_state.get(entry.path) == reference_state.get(entry.path):
            if first_parent_touched is None:
                first_parent_touched = _first_parent_touched_paths(repo, anchor, head)
            if entry.path not in first_parent_touched:
                continue
        old_mode, old_oid = _diff_side(entry.old_mode, entry.old_sha)
        new_mode, new_oid = _diff_side(entry.new_mode, entry.new_sha)
        if old_mode is None and new_mode is None:
            continue
        changes.append(
            ScopedChange(
                path=entry.path,
                old_mode=old_mode,
                new_mode=new_mode,
                old_oid=old_oid,
                new_oid=new_oid,
            )
        )
    if parent_head is not None and anchor != head:
        if first_parent_touched is None:
            first_parent_touched = _first_parent_touched_paths(repo, anchor, head)
        changed_paths = {change.path for change in changes}
        anchor_state = _full_tree_state(repo, anchor)
        for path in sorted(first_parent_touched - changed_paths):
            if path == own_checkpoint or path.startswith(".autoloop/runs/"):
                continue
            identity = head_state.get(path)
            if identity is None or anchor_state.get(path) != identity:
                continue
            mode, oid, _obj_type = identity
            changes.append(
                ScopedChange(
                    path=path,
                    old_mode=mode,
                    new_mode=mode,
                    old_oid=oid,
                    new_oid=oid,
                )
            )
    changes.sort(key=lambda change: change.path)
    return tuple(changes)


def compute_stack_code_tree_sha256(
    repo: Path,
    head_sha: str,
    *,
    run_id: str,
    inventory: CheckpointInventory,
    scoped_changes: tuple[ScopedChange, ...],
) -> str:
    """Hash the run's independently attributed post-image, bound to a clean inventory.

    The trusted base SHA is verified separately, so base-only changes must not
    change this hash; otherwise every unrelated target advance would invalidate
    an unchanged stacked delta.  Deletions and net-zero touches remain explicit
    scoped entries.  Raises ``StackProofError`` if the inventory is not clean.
    """

    expected_path = expected_checkpoint_path(run_id)
    if inventory.expected_path != expected_path:
        raise StackProofError(
            f"checkpoint inventory is for {inventory.expected_path!r}, not this run's {expected_path!r}"
        )
    if not inventory.ok:
        raise StackProofError("cannot compute stack code tree hash: checkpoint inventory is not clean")

    import hashlib

    entries = _raw_ls_tree(repo, head_sha)
    for entry in entries:
        if _is_noncanonical_raw_path(entry.path_bytes):
            raise StackProofError(f"noncanonical path in stacked run tree: {entry.path!r}")

    inventory_paths = {
        _raw_path_bytes(path)
        for path in (inventory.active_path, *inventory.inherited)
        if path is not None
    }
    seen: set[str] = set()
    hasher = hashlib.sha256()
    hasher.update(b"stack-v1-scoped-postimage\0")
    for change in sorted(scoped_changes, key=lambda item: item.path):
        if change.path in seen:
            raise StackProofError(f"duplicate scoped path in stack code tree hash: {change.path!r}")
        seen.add(change.path)
        path_bytes = change.path.encode("utf-8", errors="surrogateescape")
        if _is_noncanonical_raw_path(path_bytes):
            raise StackProofError(f"noncanonical path in stacked scoped delta: {change.path!r}")
        if path_bytes in inventory_paths:
            raise StackProofError(f"checkpoint path may not participate in the stack code hash: {change.path!r}")
        new_mode = change.new_mode or "0"
        new_oid = change.new_oid or _ZERO_OID
        record = (
            f"{new_mode} {new_oid}\t".encode("ascii")
            + path_bytes
            + b"\0"
        )
        hasher.update(record)
    return hasher.hexdigest()


def scope_anchor_for_base(
    contract: StackContract,
    *,
    base_ref: str,
    base_sha: str,
    head_sha: str,
    parent: ParentLanding | None = None,
    repo: Path | None = None,
) -> str:
    """Anchor scoped attribution at the pin until it lands on the final target.

    Once the pinned parent contribution is part of the trusted final-target base,
    use that base as the anchor.  This is what permits a refreshed publication to
    be a single-parent replay commit rather than an unattributed merge.
    """
    if repo is not None:
        base_sha = guard.git_rev_parse(repo, base_sha)
        head_sha = guard.git_rev_parse(repo, head_sha)
    if contract.parent is None:
        if repo is not None:
            return guard.git_merge_base(repo, base_sha, head_sha)
        return base_sha

    pin = contract.parent.reviewed_head_sha
    if _normalize_branch_ref(base_ref) != _normalize_branch_ref(contract.final_target_ref):
        return pin
    if parent is not None:
        if not (parent.landed_on_target and parent.landing_sha):
            return pin
        if repo is None:
            return base_sha
        if (
            guard.git_is_ancestor(repo, parent.landing_sha, base_sha)
            and guard.git_is_ancestor(repo, base_sha, head_sha)
        ):
            return base_sha
        return pin

    if repo is not None and guard.git_is_ancestor(repo, base_sha, head_sha):
        pin_in_head = guard.git_is_ancestor(repo, pin, head_sha)
        pin_in_base = guard.git_is_ancestor(repo, pin, base_sha)
        if not pin_in_head or pin_in_base:
            return base_sha
    return pin


def build_stack_proof(
    repo: Path,
    *,
    contract: StackContract,
    contract_digest: str,
    base_ref: str,
    base_sha: str,
    head_sha: str,
    parent: ParentLanding | None,
    tree_hash_algorithm: str = "stack-v1",
) -> StackProof:
    resolved_base = guard.git_rev_parse(repo, base_sha)
    resolved_head = guard.git_rev_parse(repo, head_sha)
    scope_anchor_sha = scope_anchor_for_base(
        contract,
        base_ref=base_ref,
        base_sha=resolved_base,
        head_sha=resolved_head,
        parent=parent,
        repo=repo,
    )
    parent_head_sha = contract.parent.reviewed_head_sha if contract.parent is not None else None

    inventory = inventory_checkpoints(
        repo,
        resolved_head,
        run_id=contract.run_id,
        trusted_target_sha=resolved_base,
        pinned_parent_sha=parent_head_sha,
        pinned_parent_run_id=contract.parent.run_id if contract.parent is not None else None,
    )
    scoped_changes = compute_scoped_changes(
        repo,
        scope_anchor_sha,
        resolved_head,
        run_id=contract.run_id,
        parent_head_sha=parent_head_sha,
    )
    if inventory.ok:
        code_hash = compute_stack_code_tree_sha256(
            repo,
            resolved_head,
            run_id=contract.run_id,
            inventory=inventory,
            scoped_changes=scoped_changes,
        )
    else:
        # Keep the proof inspectable so doctor can report the concrete checkpoint
        # repair instead of dying while constructing evidence.  The zero sentinel
        # cannot match a real SHA-256-produced identity in practice, and guard
        # still fails closed on the checkpoint predicates.
        code_hash = "0" * 64
    identity = ReviewIdentity(
        run_id=contract.run_id,
        contract_digest=contract_digest,
        tree_hash_algorithm=tree_hash_algorithm,
        candidate_code_hash=code_hash,
        scoped_change_digest=scoped_change_digest(scoped_changes),
    )
    return StackProof(
        contract=contract,
        live_base=Binding.live_base(base_ref, resolved_base),
        scope_anchor=Binding.scope_anchor(scope_anchor_sha),
        scoped_changes=scoped_changes,
        inventory=inventory,
        code_tree_sha256=code_hash,
        review_identity=identity,
        parent=parent,
    )


# ---- pure predicates (no I/O); doctor and guard both call these -------------


def _delta_observed(delta: CheckpointDelta) -> dict[str, str | None]:
    return {
        "path": delta.path,
        "kind": delta.kind,
        "observed_oid": delta.observed_oid,
        "expected_oid": delta.expected_oid,
        "trusted_source": delta.trusted_source,
    }


def _repair_for_delta(delta: CheckpointDelta) -> str:
    source = f" from {delta.trusted_source}" if delta.trusted_source is not None else ""
    if delta.kind in {"modified", "deleted", "mode_changed"} and delta.expected_oid is not None:
        return (
            f"restore {delta.path} to blob {delta.expected_oid}{source} "
            f"with the trusted mode and content"
        )
    if delta.kind == "added":
        return f"remove unexplained run-inventory file {delta.path} (observed blob {delta.observed_oid})"
    if delta.kind == "unsafe_type":
        return f"replace unsafe non-regular-file entry {delta.path} with trusted blob {delta.expected_oid or '<none>'}{source} or remove it"
    if delta.kind == "collision":
        return f"resolve case-insensitive checkpoint collision: {delta.path}"
    return f"repair checkpoint inventory entry {delta.path}"


def predicate_checkpoint(inventory: CheckpointInventory) -> list[Finding]:
    """CHECK_CHECKPOINT_CARDINALITY and CHECK_CHECKPOINT_INVENTORY findings with concrete repairs."""

    cardinality_ok = inventory.active_path == inventory.expected_path
    cardinality_repair = (
        "no action required"
        if cardinality_ok
        else (
            f"restore exactly one active checkpoint at {inventory.expected_path}; "
            f"observed active checkpoint {inventory.active_path or '<missing>'}"
        )
    )
    cardinality = Finding(
        check_id=CHECK_CHECKPOINT_CARDINALITY,
        stage=FindingStage.PRE_REVIEW,
        status=FindingStatus.PASS if cardinality_ok else FindingStatus.BLOCK,
        observed=inventory.active_path,
        expected=inventory.expected_path,
        repair=cardinality_repair,
    )

    inventory_ok = not inventory.deltas
    repairs = [_repair_for_delta(delta) for delta in inventory.deltas]
    inventory_finding = Finding(
        check_id=CHECK_CHECKPOINT_INVENTORY,
        stage=FindingStage.PRE_REVIEW,
        status=FindingStatus.PASS if inventory_ok else FindingStatus.BLOCK,
        observed=[_delta_observed(delta) for delta in inventory.deltas],
        expected="every non-active runs entry byte/mode-equal to target or pinned parent",
        repair="no action required" if inventory_ok else "; ".join(repairs),
    )
    return [cardinality, inventory_finding]


def _normalize_branch_ref(ref: str | None) -> str | None:
    if ref is None:
        return None
    text = ref.strip()
    if text.startswith("refs/heads/"):
        return text
    return f"refs/heads/{text}" if text else text


def _base_repair(contract: StackContract | None, parent_pr: int | None = None) -> str:
    if contract is None:
        return "run `autoloop refresh-base <run>` against the live PR base and republish the checkpoint evidence"
    suffix = f" after PR #{parent_pr} merges" if parent_pr is not None else ""
    return f"run `autoloop refresh-base {contract.run_id} --stack` against the live PR base{suffix}"


def predicate_base(
    contract: StackContract | None,
    *,
    pr_base_ref: str,
    pr_base_sha: str,
    run_base_sha: str | None,
    parent: ParentLanding | None,
) -> list[Finding]:
    """CHECK_BASE_BINDING, CHECK_DEPENDENCY_PIN, CHECK_DEPENDENCY_LANDED.

    Legacy (contract None): reproduce today's rule run_base_sha == pr_base_sha.
    Stack: open declared parent with live head == pin => review allowed, merge PENDING;
    merged & landed => pass; closed_unmerged/repinned/missing => block.
    """

    base_ok = bool(run_base_sha) and run_base_sha == pr_base_sha
    expected_base: object = pr_base_sha
    observed_base: object = run_base_sha
    repair = _base_repair(contract, contract.parent.pr_number if contract is not None and contract.parent is not None else None)

    if contract is not None:
        normalized_actual = _normalize_branch_ref(pr_base_ref)
        normalized_expected = _normalize_branch_ref(contract.final_target_ref)
        dependency_open = (
            contract.parent is not None
            and parent is not None
            and parent.state == "open"
            and parent.live_head_sha == contract.parent.reviewed_head_sha
        )
        ref_ok = normalized_actual == normalized_expected or dependency_open
        base_ok = base_ok and ref_ok
        expected_base = {"ref": normalized_expected, "sha": pr_base_sha}
        observed_base = {"ref": normalized_actual, "sha": run_base_sha}

    findings = [
        Finding(
            check_id=CHECK_BASE_BINDING,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.PASS if base_ok else FindingStatus.BLOCK,
            observed=observed_base,
            expected=expected_base,
            repair="no action required" if base_ok else repair,
        )
    ]

    if contract is None or contract.parent is None:
        return findings

    dependency = contract.parent
    pin = dependency.reviewed_head_sha
    if parent is None:
        pin_status = FindingStatus.ERROR
        landed_status = FindingStatus.ERROR
        observed_head = None
    else:
        if parent.state == "merged":
            observed_head = parent.merged_head_sha or parent.live_head_sha
        else:
            observed_head = parent.live_head_sha
        pin_ok = observed_head == pin and parent.state not in {"closed_unmerged", "repinned", "missing"}
        pin_status = FindingStatus.PASS if pin_ok else FindingStatus.BLOCK
        landed_status = FindingStatus.PASS  # refined below

    pin_ok = pin_status == FindingStatus.PASS
    findings.append(
        Finding(
            check_id=CHECK_DEPENDENCY_PIN,
            stage=FindingStage.PRE_REVIEW,
            status=pin_status,
            observed={"pr_number": dependency.pr_number, "head_sha": observed_head, "state": None if parent is None else parent.state},
            expected={"pr_number": dependency.pr_number, "reviewed_head_sha": pin},
            repair=(
                "no action required"
                if pin_ok
                else (
                    f"restore PR #{dependency.pr_number} head to reviewed pin {pin}, or publish an authenticated "
                    f"contract amendment for run {contract.run_id} naming the new reviewed head"
                )
            ),
        )
    )

    if parent is None:
        landed_status = FindingStatus.ERROR
        landed_observed = "missing parent landing evidence"
    elif parent.state == "open" and pin_ok:
        landed_status = FindingStatus.PENDING
        landed_observed = "open"
    elif parent.state == "merged":
        merged_ok = (
            pin_ok
            and parent.merged_head_sha == pin
            and parent.landing_sha is not None
            and parent.landed_on_target
        )
        landed_status = FindingStatus.PASS if merged_ok else FindingStatus.BLOCK
        landed_observed = {
            "state": parent.state,
            "merged_head_sha": parent.merged_head_sha,
            "landing_sha": parent.landing_sha,
            "landed_on_target": parent.landed_on_target,
        }
    else:
        landed_status = FindingStatus.BLOCK
        landed_observed = parent.state

    findings.append(
        Finding(
            check_id=CHECK_DEPENDENCY_LANDED,
            stage=FindingStage.MERGE,
            status=landed_status,
            observed=landed_observed,
            expected=f"PR #{dependency.pr_number} merged at {pin} with landing commit reachable from {contract.final_target_ref}",
            repair=(
                "no action required"
                if landed_status == FindingStatus.PASS
                else (
                    f"merge PR #{dependency.pr_number}, retarget run {contract.run_id} to {contract.final_target_ref}, "
                    f"then run `autoloop refresh-base {contract.run_id} --stack`"
                )
            ),
        )
    )
    return findings


def _contract_allowed_globs(contract: dict) -> list[str]:
    allowed = list(contract.get("allowed_paths") or [])
    shards = contract.get("shards") or {}
    if isinstance(shards, dict):
        for shard in shards.values():
            if isinstance(shard, dict):
                allowed.extend(list(shard.get("allowed_paths") or []))
    return allowed


def predicate_scope(
    scoped_changes: tuple[ScopedChange, ...],
    contract: dict,
    *,
    run_id: str,
) -> list[Finding]:
    """CHECK_SCOPE: every scoped path (both rename sides) inside the contract's allowed globs."""

    allowed = _contract_allowed_globs(contract)
    outside = sorted({change.path for change in scoped_changes if not guard.matches_any_glob(change.path, allowed)})
    ok = not outside
    return [
        Finding(
            check_id=CHECK_SCOPE,
            stage=FindingStage.REVIEW,
            status=FindingStatus.PASS if ok else FindingStatus.BLOCK,
            observed=outside,
            expected=allowed,
            repair=(
                "no action required"
                if ok
                else (
                    f"revert out-of-scope path(s) {', '.join(outside)} or publish an owner-approved scope amendment "
                    f"for run {run_id}"
                )
            ),
        )
    ]


def predicate_review_identity(
    current: ReviewIdentity,
    reviewed: ReviewIdentity | None,
) -> list[Finding]:
    """CHECK_REVIEW_IDENTITY: reviews carry forward only for an identical identity digest."""

    current_digest = current.digest()
    if reviewed is None:
        status = FindingStatus.PENDING
        observed = None
    else:
        observed = reviewed.digest()
        status = FindingStatus.PASS if observed == current_digest else FindingStatus.PENDING
    ok = status == FindingStatus.PASS
    return [
        Finding(
            check_id=CHECK_REVIEW_IDENTITY,
            stage=FindingStage.MERGE,
            status=status,
            observed=observed,
            expected=current_digest,
            repair=(
                "no action required"
                if ok
                else (
                    f"collect a fresh review for run {current.run_id} bound to review identity {current_digest}; "
                    "do not carry forward evidence from a different identity"
                )
            ),
        )
    ]


class StackProofError(RuntimeError):
    pass
