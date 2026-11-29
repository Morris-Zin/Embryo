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
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Literal

from autoloop.stack_model import (
    Binding,
    Finding,
    ReviewIdentity,
    ScopedChange,
    StackContract,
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
    raise NotImplementedError


def inventory_checkpoints(
    repo: Path,
    head_sha: str,
    *,
    run_id: str,
    trusted_target_sha: str,
    pinned_parent_sha: str | None = None,
) -> CheckpointInventory:
    """Inventory every path under the runs directory at ``head_sha``.

    Each non-B entry must equal (path, mode, blob) the trusted target tip or the
    verified pinned parent head, including expected presence/absence.
    """
    raise NotImplementedError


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
    raise NotImplementedError


def compute_stack_code_tree_sha256(
    repo: Path,
    head_sha: str,
    *,
    run_id: str,
    inventory: CheckpointInventory,
) -> str:
    """Versioned code hash. Excludes the runs directory only when ``inventory.ok``.

    Raises ``StackProofError`` if the inventory is not clean.
    """
    raise NotImplementedError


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
    raise NotImplementedError


# ---- pure predicates (no I/O); doctor and guard both call these -------------


def predicate_checkpoint(inventory: CheckpointInventory) -> list[Finding]:
    """CHECK_CHECKPOINT_CARDINALITY and CHECK_CHECKPOINT_INVENTORY findings with concrete repairs."""
    raise NotImplementedError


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
    raise NotImplementedError


def predicate_scope(
    scoped_changes: tuple[ScopedChange, ...],
    contract: dict,
    *,
    run_id: str,
) -> list[Finding]:
    """CHECK_SCOPE: every scoped path (both rename sides) inside the contract's allowed globs."""
    raise NotImplementedError


def predicate_review_identity(
    current: ReviewIdentity,
    reviewed: ReviewIdentity | None,
) -> list[Finding]:
    """CHECK_REVIEW_IDENTITY: reviews carry forward only for an identical identity digest."""
    raise NotImplementedError


class StackProofError(RuntimeError):
    pass
