"""ADR 0010 shard 3 — stack-aware refresh-base lifecycle (FROZEN INTERFACE).

Public names and signatures are frozen so shard 4 (CLI wiring) and shard 5
(reconciliation workflow) can call them concurrently. Shard 3 replaces the
``NotImplementedError`` bodies and may add private helpers / optional kwargs.

Inputs come from ``stack_proof`` (shard 2). Legacy runs (no stack contract)
keep using ``state.refresh_base`` unchanged.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Literal

from autoloop.stack_proof import ParentLanding, StackProof

RefreshAction = Literal["noop", "retarget", "replay", "conflict", "blocked"]


@dataclass(frozen=True)
class RefreshPlan:
    action: RefreshAction
    run_id: str
    old_base_ref: str
    old_base_sha: str
    new_base_ref: str
    new_base_sha: str
    old_head_sha: str
    replay_tree_sha: str | None  # tree of B's delta replayed on the new base; None for noop/conflict/blocked
    review_identity_unchanged: bool  # True => code-review verdicts carry forward
    preserved_evidence: tuple[str, ...]  # evidence keys kept (verdicts, resolved findings, shard evidence)
    invalidated_evidence: tuple[str, ...]  # evidence keys that must be recollected
    reason: str


def plan_refresh(
    repo: Path,
    run_state: dict[str, Any],
    proof: StackProof,
    *,
    landing: ParentLanding | None,
    current_target_ref: str,
    current_target_sha: str,
) -> RefreshPlan:
    """Pure planning over Git objects: decide retarget/replay and which evidence survives.

    Base-dependent safeguards, external check runs, final integrity, SHA-bound
    attestations and owner labels are ALWAYS invalidated by a refresh that moves
    the base or head. Code-review verdicts survive only if the review identity
    is identical. A duplicate event whose bindings already match yields ``noop``.
    """
    raise NotImplementedError


def apply_refresh(
    repo: Path,
    run_id: str,
    plan: RefreshPlan,
    *,
    expected_old_base_sha: str,
    expected_head_sha: str,
    expected_contract_digest: str,
    push: Callable[[str, str, str], None] | None = None,
    now: str | None = None,
) -> dict[str, Any]:
    """Apply a plan under compare-and-swap on (base, head, contract digest).

    Records old/new bindings and the proof in checkpoint history, updates the
    branch via ``push(branch, new_head_sha, expected_old_head_sha)`` (a lease;
    ``None`` = local only), and is idempotent: re-applying after interruption
    resumes from observed state; a duplicate is a no-op. Respects the existing
    pending-amendment restriction. Returns the updated run state.
    """
    raise NotImplementedError


class StackRefreshError(RuntimeError):
    pass
