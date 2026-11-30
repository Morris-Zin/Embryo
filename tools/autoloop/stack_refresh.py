"""ADR 0010 shard 3 — stack-aware refresh-base lifecycle (FROZEN INTERFACE).

Public names and signatures are frozen so shard 4 (CLI wiring) and shard 5
(reconciliation workflow) can call them concurrently. Shard 3 replaces the
``NotImplementedError`` bodies and may add private helpers / optional kwargs.

Inputs come from ``stack_proof`` (shard 2). Legacy runs (no stack contract)
keep using ``state.refresh_base`` unchanged.
"""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
from collections.abc import Callable, Mapping
from copy import deepcopy
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal

from autoloop.guard import (
    _GIT_BIN,
    GuardError,
    git_current_branch,
    git_diff_tree_entries,
    git_is_ancestor,
    git_rev_parse,
    matches_any_glob,
)
from autoloop.leases import acquire_mutex
from autoloop.stack_model import ReviewIdentity, ScopedChange, StackModelError
from autoloop.stack_proof import ParentLanding, StackProof, StackProofError, inventory_checkpoints
from autoloop.state import (
    IllegalTransitionError,
    _reset_shard_gate,
    _save_run_unlocked,
    _state_mutex_path,
    derive_run_status,
    enumerate_stack_evidence_keys,
    load_run,
    utc_now,
)

RefreshAction = Literal["noop", "retarget", "replay", "conflict", "blocked"]

# These obligations are bound to the exact base/head, to services outside the
# checkpoint, or to branch protection state. A stack refresh never carries
# them forward, even when the candidate tree is byte-for-byte equivalent.
ALWAYS_INVALIDATED_EVIDENCE = (
    "attestations:sha-specific",
    "check-runs:external",
    "integrity:final",
    "labels:owner",
    "safeguards:base-dependent",
)

_ZERO_OID = "0" * 40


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


def _git(
    repo: Path,
    args: list[str],
    *,
    input_bytes: bytes | None = None,
    env_extra: dict[str, str] | None = None,
    check: bool = True,
) -> subprocess.CompletedProcess[bytes]:
    env = None
    if env_extra is not None:
        env = os.environ.copy()
        env.update(env_extra)
    kwargs: dict[str, Any]
    if input_bytes is None:
        kwargs = {"stdin": subprocess.DEVNULL}
    else:
        kwargs = {"input": input_bytes}
    proc = subprocess.run(
        [_GIT_BIN, "-c", f"safe.directory={repo}", *args],
        cwd=repo,
        capture_output=True,
        check=False,
        env=env,
        **kwargs,
    )
    if check and proc.returncode:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise StackRefreshError(f"git {' '.join(args)} failed (exit {proc.returncode}): {err}")
    return proc


def _normalize_branch_ref(ref: str | None) -> str:
    value = (ref or "").strip()
    if value.startswith("refs/heads/"):
        return value[len("refs/heads/"):]
    return value


def _tree_sha(repo: Path, rev: str) -> str:
    proc = _git(repo, ["rev-parse", "--verify", "--end-of-options", f"{rev}^{{tree}}"])
    return proc.stdout.decode("utf-8").strip()


def _tree_entries(repo: Path, treeish: str) -> dict[str, tuple[str, str, str]]:
    """Return path -> (mode, object type, oid) for one tree or commit-ish."""
    proc = _git(repo, ["ls-tree", "-r", "-z", treeish])
    entries: dict[str, tuple[str, str, str]] = {}
    for token in proc.stdout.split(b"\0"):
        if not token:
            continue
        try:
            meta, raw_path = token.split(b"\t", 1)
            mode, obj_type, oid = meta.split(b" ", 2)
        except ValueError as exc:
            raise StackRefreshError(f"malformed git ls-tree record for {treeish!r}") from exc
        path = raw_path.decode("utf-8", errors="surrogateescape")
        entries[path] = (mode.decode("ascii"), obj_type.decode("ascii"), oid.decode("ascii"))
    return entries


def _recorded_head_sha(run_state: Mapping[str, Any]) -> str | None:
    for key in ("head_sha", "last_integrated_sha"):
        value = run_state.get(key)
        if isinstance(value, str) and value:
            return value
    shards = run_state.get("shards") or {}
    if len(shards) == 1:
        value = next(iter(shards.values())).get("last_green_sha")
        if isinstance(value, str) and value:
            return value
    return None


def _current_or_recorded_head(repo: Path, run_state: Mapping[str, Any]) -> str:
    recorded = _recorded_head_sha(run_state)
    if recorded is not None:
        return recorded
    proc = _git(repo, ["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"])
    return proc.stdout.decode("utf-8").strip()


def _coerce_review_identity(value: Any) -> ReviewIdentity | None:
    if isinstance(value, ReviewIdentity):
        return value
    if not isinstance(value, Mapping):
        return None
    try:
        return ReviewIdentity.from_canonical(value)
    except (StackModelError, TypeError, ValueError):
        return None


def _last_recorded_review_identity(run_state: Mapping[str, Any]) -> ReviewIdentity | None:
    for review in reversed(run_state.get("reviews") or []):
        if not isinstance(review, Mapping) or review.get("verdict") != "pass":
            continue
        identity = _coerce_review_identity(
            review.get("review_identity") or review.get("stack_review_identity")
        )
        if identity is not None:
            return identity
    return None


def _side_matches(
    entry: tuple[str, str, str] | None,
    mode: str | None,
    oid: str | None,
) -> bool:
    if oid is None:
        return entry is None
    return entry is not None and entry[0] == mode and entry[2] == oid


def _change_is_clean(
    base_entries: dict[str, tuple[str, str, str]],
    change: ScopedChange,
) -> bool:
    entry = base_entries.get(change.path)
    # A change may apply either literally (the new base still has the old side)
    # or be already present (the new base already has the new side). Compare
    # both mode and object id: a same-blob entry whose mode was independently
    # changed is not an unambiguous replay.
    return _side_matches(entry, change.old_mode, change.old_oid) or _side_matches(
        entry, change.new_mode, change.new_oid
    )


def _replay_scoped_changes(
    repo: Path,
    new_base_sha: str,
    scoped_changes: tuple[ScopedChange, ...],
) -> tuple[str | None, list[str]]:
    """Apply an independently attributed delta to a base tree using a temporary index.

    Returns ``(tree_sha, [])`` on success or ``(None, conflict_paths)``. The
    algorithm deliberately compares object ids rather than ancestry, so merge,
    squash and rebase landings are handled identically.
    """
    base_entries = _tree_entries(repo, new_base_sha)
    conflicts: list[str] = []
    seen: set[str] = set()
    for change in scoped_changes:
        if change.path in seen:
            conflicts.append(f"{change.path} (duplicate scoped change)")
            continue
        seen.add(change.path)
        if not _change_is_clean(base_entries, change):
            entry = base_entries.get(change.path)
            observed = entry[2] if entry is not None else "absent"
            conflicts.append(f"{change.path} (base blob {observed})")
    if conflicts:
        return None, sorted(conflicts)

    with tempfile.TemporaryDirectory(prefix="autoloop-index-") as tmp:
        index_path = Path(tmp) / "index"
        env = {"GIT_INDEX_FILE": str(index_path)}
        _git(repo, ["read-tree", new_base_sha], env_extra=env)
        records: list[bytes] = []
        for change in sorted(scoped_changes, key=lambda item: item.path):
            path = change.path.encode("utf-8", errors="surrogateescape")
            if change.new_oid is None:
                header = f"0 {_ZERO_OID}\t".encode("ascii")
            else:
                header = f"{change.new_mode} {change.new_oid}\t".encode("ascii")
            records.append(header + path + b"\0")
        if records:
            _git(
                repo,
                ["update-index", "-z", "--index-info"],
                input_bytes=b"".join(records),
                env_extra=env,
            )
        tree = _git(repo, ["write-tree"], env_extra=env).stdout.decode("utf-8").strip()
    return tree, []


def _shard_inputs(
    repo: Path,
    treeish: str,
    allowed_paths: list[str],
) -> dict[str, tuple[str, str]]:
    entries = _tree_entries(repo, treeish)
    return {
        path: (mode, oid)
        for path, (mode, _obj_type, oid) in entries.items()
        if matches_any_glob(path, allowed_paths)
    }


def _noop_plan(
    run_state: Mapping[str, Any],
    proof: StackProof,
    *,
    old_head_sha: str,
    reason: str,
) -> RefreshPlan:
    recorded_identity = _last_recorded_review_identity(run_state)
    return RefreshPlan(
        action="noop",
        run_id=proof.contract.run_id,
        old_base_ref=proof.live_base.target_ref or "",
        old_base_sha=proof.live_base.target_sha or "",
        new_base_ref=proof.live_base.target_ref or "",
        new_base_sha=proof.live_base.target_sha or "",
        old_head_sha=old_head_sha,
        replay_tree_sha=None,
        review_identity_unchanged=recorded_identity == proof.review_identity,
        preserved_evidence=enumerate_stack_evidence_keys(dict(run_state)),
        invalidated_evidence=(),
        reason=reason,
    )


def _stale_landing_base_message(landing_sha: str, new_base_sha: str, final_target_ref: str) -> str:
    branch = _normalize_branch_ref(final_target_ref)
    trusted_base = f"origin/{branch}" if branch else final_target_ref
    return (
        f"verified parent landing {landing_sha} is not an ancestor of requested new base {new_base_sha}; "
        f"run `git fetch` and use the current final target base ({trusted_base} or its resolved SHA) "
        "for --new-base-sha"
    )


def _terminal_plan(
    action: RefreshAction,
    run_state: Mapping[str, Any],
    proof: StackProof,
    *,
    old_head_sha: str,
    new_base_ref: str,
    new_base_sha: str,
    reason: str,
) -> RefreshPlan:
    _ = run_state
    return RefreshPlan(
        action=action,
        run_id=proof.contract.run_id,
        old_base_ref=proof.live_base.target_ref or "",
        old_base_sha=proof.live_base.target_sha or "",
        new_base_ref=new_base_ref,
        new_base_sha=new_base_sha,
        old_head_sha=old_head_sha,
        replay_tree_sha=None,
        review_identity_unchanged=False,
        preserved_evidence=(),
        invalidated_evidence=(),
        reason=reason,
    )


def plan_refresh(
    repo: Path,
    run_state: dict[str, Any],
    proof: StackProof,
    *,
    landing: ParentLanding | None,
    current_target_ref: str,
    current_target_sha: str,
    candidate_head_sha: str | None = None,
) -> RefreshPlan:
    """Pure planning over Git objects: decide retarget/replay and which evidence survives.

    Base-dependent safeguards, external check runs, final integrity, SHA-bound
    attestations and owner labels are ALWAYS invalidated by a refresh that moves
    the base or head. Code-review verdicts survive only if the review identity
    is identical. A duplicate event whose bindings already match yields ``noop``.
    """
    old_head_sha = git_rev_parse(repo, candidate_head_sha) if candidate_head_sha else _current_or_recorded_head(repo, run_state)
    old_ref_norm = _normalize_branch_ref(proof.live_base.target_ref)
    current_ref_norm = _normalize_branch_ref(current_target_ref)
    target_unchanged = old_ref_norm == current_ref_norm and proof.live_base.target_sha == current_target_sha

    if landing is not None and landing.state in ("closed_unmerged", "repinned", "missing"):
        return _terminal_plan(
            "blocked",
            run_state,
            proof,
            old_head_sha=old_head_sha,
            new_base_ref=current_target_ref,
            new_base_sha=current_target_sha,
            reason=f"declared parent is {landing.state}; explicit owner reconciliation is required",
        )
    if target_unchanged:
        return _noop_plan(
            run_state,
            proof,
            old_head_sha=old_head_sha,
            reason="live base and head binding already match the current target (duplicate event)",
        )
    if landing is None:
        return _noop_plan(
            run_state,
            proof,
            old_head_sha=old_head_sha,
            reason="no parent landing event was supplied; nothing to reconcile",
        )
    if landing.state == "open":
        return _noop_plan(
            run_state,
            proof,
            old_head_sha=old_head_sha,
            reason="declared parent is still open; no landing reconciliation is due",
        )
    if landing.state != "merged" or not landing.landed_on_target or not landing.landing_sha:
        return _terminal_plan(
            "blocked",
            run_state,
            proof,
            old_head_sha=old_head_sha,
            new_base_ref=current_target_ref,
            new_base_sha=current_target_sha,
            reason="parent landing is not verified as reachable from the final target",
        )

    parent = proof.contract.parent
    if (
        parent is not None
        and landing.merged_head_sha is not None
        and landing.merged_head_sha != parent.reviewed_head_sha
    ):
        return _terminal_plan(
            "blocked",
            run_state,
            proof,
            old_head_sha=old_head_sha,
            new_base_ref=current_target_ref,
            new_base_sha=current_target_sha,
            reason="parent merged head differs from the authenticated dependency pin",
        )

    final_target_ref = proof.contract.final_target_ref
    assert landing.landing_sha is not None
    if not git_is_ancestor(repo, landing.landing_sha, current_target_sha):
        return _terminal_plan(
            "blocked",
            run_state,
            proof,
            old_head_sha=old_head_sha,
            new_base_ref=final_target_ref,
            new_base_sha=current_target_sha,
            reason=_stale_landing_base_message(landing.landing_sha, current_target_sha, final_target_ref),
        )

    needs_retarget = old_ref_norm != _normalize_branch_ref(final_target_ref)
    replay_tree, conflicts = _replay_scoped_changes(repo, current_target_sha, proof.scoped_changes)
    if conflicts:
        return _terminal_plan(
            "conflict",
            run_state,
            proof,
            old_head_sha=old_head_sha,
            new_base_ref=final_target_ref,
            new_base_sha=current_target_sha,
            reason="scoped delta does not replay cleanly: " + ", ".join(conflicts),
        )
    assert replay_tree is not None

    old_entries = _tree_entries(repo, old_head_sha)
    replay_entries = _tree_entries(repo, replay_tree)

    def scoped_postimage_matches(entries: dict[str, tuple[str, str, str]]) -> bool:
        return all(
            _side_matches(entries.get(change.path), change.new_mode, change.new_oid)
            for change in proof.scoped_changes
        )

    net_zero_scoped_touch = any(
        change.old_mode == change.new_mode and change.old_oid == change.new_oid
        for change in proof.scoped_changes
    )
    equivalent_tree = (
        scoped_postimage_matches(old_entries)
        and scoped_postimage_matches(replay_entries)
        and not net_zero_scoped_touch
    )
    action: RefreshAction = "retarget" if needs_retarget and equivalent_tree else "replay"

    new_base_entries = _tree_entries(repo, current_target_sha)
    replay_drops_scoped_edit = any(
        _side_matches(new_base_entries.get(change.path), change.new_mode, change.new_oid)
        for change in proof.scoped_changes
    )
    recorded_identity = _last_recorded_review_identity(run_state)
    review_identity_unchanged = (
        equivalent_tree and recorded_identity == proof.review_identity and not replay_drops_scoped_edit
    )

    preserved: set[str] = set()
    invalidated: set[str] = set(ALWAYS_INVALIDATED_EVIDENCE)
    active_keys = enumerate_stack_evidence_keys(run_state)
    for key in active_keys:
        if key.startswith(("code-review:", "finding:")):
            (preserved if review_identity_unchanged else invalidated).add(key)
        elif key.startswith("shard:"):
            shard_id = key.split(":", 1)[1]
            shard = (run_state.get("shards") or {}).get(shard_id) or {}
            allowed_paths = list(shard.get("allowed_paths") or [])
            evidence_rev = shard.get("last_green_sha") if isinstance(shard.get("last_green_sha"), str) else old_head_sha
            before = _shard_inputs(repo, evidence_rev, allowed_paths)
            after = _shard_inputs(repo, replay_tree, allowed_paths)
            (preserved if before == after and not net_zero_scoped_touch and not replay_drops_scoped_edit else invalidated).add(key)

    return RefreshPlan(
        action=action,
        run_id=proof.contract.run_id,
        old_base_ref=proof.live_base.target_ref or "",
        old_base_sha=proof.live_base.target_sha or "",
        new_base_ref=final_target_ref,
        new_base_sha=current_target_sha,
        old_head_sha=old_head_sha,
        replay_tree_sha=replay_tree,
        review_identity_unchanged=review_identity_unchanged,
        preserved_evidence=tuple(sorted(preserved)),
        invalidated_evidence=tuple(sorted(invalidated)),
        reason=(
            "retarget to final target; replayed tree is identical to the reviewed head"
            if action == "retarget"
            else "parent landed; replay scoped delta on the final target"
        ),
    )


def _contract_digest(state: Mapping[str, Any]) -> str | None:
    value = state.get("contract_sha256") or state.get("contract_digest")
    return value if isinstance(value, str) and value else None


def _publication_tree_matches_replay(repo: Path, head_sha: str, replay_tree_sha: str, checkpoint_path: str) -> bool:
    head_entries = _tree_entries(repo, head_sha)
    replay_entries = _tree_entries(repo, replay_tree_sha)
    if checkpoint_path not in head_entries:
        return False
    head_entries.pop(checkpoint_path, None)
    replay_entries.pop(checkpoint_path, None)
    return head_entries == replay_entries


def _state_matches_plan(repo: Path, state: Mapping[str, Any], plan: RefreshPlan, contract_digest: str) -> bool:
    if state.get("base_sha") != plan.new_base_sha:
        return False
    if _normalize_branch_ref(str(state.get("base_branch") or "")) != _normalize_branch_ref(plan.new_base_ref):
        return False
    if _contract_digest(state) != contract_digest:
        return False
    head = _recorded_head_sha(state)
    candidate_heads = [head] if head is not None else []
    branch = _candidate_branch(repo, state)
    for rev in ((branch,) if branch else ()) + ("HEAD",):
        try:
            observed = git_rev_parse(repo, rev)
        except GuardError:
            continue
        if observed not in candidate_heads:
            candidate_heads.append(observed)
    if not candidate_heads:
        return False
    if plan.replay_tree_sha is None:
        return any(candidate == plan.old_head_sha for candidate in candidate_heads)
    checkpoint_path = f".autoloop/runs/{plan.run_id}.json"
    for candidate in candidate_heads:
        try:
            inventory = inventory_checkpoints(
                repo,
                candidate,
                run_id=plan.run_id,
                trusted_target_sha=plan.new_base_sha,
            )
            if inventory.ok and _publication_tree_matches_replay(repo, candidate, plan.replay_tree_sha, checkpoint_path):
                return True
        except (GuardError, StackProofError, StackRefreshError):
            continue
    return False


def _marker_matches(
    marker: Mapping[str, Any],
    plan: RefreshPlan,
    *,
    expected_old_base_sha: str,
    expected_head_sha: str,
    expected_contract_digest: str,
) -> bool:
    return (
        marker.get("event") == "stack_refresh"
        and marker.get("action") == plan.action
        and marker.get("old_base_sha") == expected_old_base_sha == plan.old_base_sha
        and marker.get("new_base_sha") == plan.new_base_sha
        and marker.get("old_base_ref") == plan.old_base_ref
        and marker.get("new_base_ref") == plan.new_base_ref
        and marker.get("expected_old_head_sha") == expected_head_sha == plan.old_head_sha
        and marker.get("contract_digest") == expected_contract_digest
        and marker.get("replay_tree_sha") == plan.replay_tree_sha
    )


def _recorded_head_matches_candidate(repo: Path, recorded_head: str | None, candidate_head: str, run_id: str) -> bool:
    """Accept checkpoint-only publication commits after the last green head.

    Checkpoint state is itself committed on the candidate branch, so a checkpoint
    update necessarily moves HEAD without changing the reviewed code tree.  The
    exact observed branch head remains protected by the leased update-ref; this
    check only prevents hidden non-checkpoint changes from slipping into that
    compare-and-swap input.
    """
    if recorded_head is None:
        return False
    if recorded_head == candidate_head:
        return True
    if not git_is_ancestor(repo, recorded_head, candidate_head):
        return False
    checkpoint_path = f".autoloop/runs/{run_id}.json"
    try:
        entries = git_diff_tree_entries(repo, recorded_head, candidate_head)
    except GuardError:
        return False
    return bool(entries) and all(entry.path == checkpoint_path for entry in entries)


def _candidate_branch(repo: Path, state: Mapping[str, Any]) -> str | None:
    for key in ("head_branch", "branch", "last_integrated_branch"):
        value = state.get(key)
        if isinstance(value, str) and value:
            return value
    return git_current_branch(repo)


def _checkpoint_bytes(state: Mapping[str, Any]) -> bytes:
    return (json.dumps(state, indent=2, sort_keys=True) + "\n").encode("utf-8")


def _tree_with_checkpoint(
    repo: Path,
    base_tree_sha: str,
    checkpoint_path: str,
    checkpoint_bytes: bytes,
) -> str:
    blob = _git(repo, ["hash-object", "-w", "--stdin"], input_bytes=checkpoint_bytes).stdout.decode("ascii").strip()
    with tempfile.TemporaryDirectory(prefix="autoloop-publish-index-") as tmp:
        index_path = Path(tmp) / "index"
        env = {"GIT_INDEX_FILE": str(index_path)}
        _git(repo, ["read-tree", base_tree_sha], env_extra=env)
        record = f"100644 {blob}\t".encode("ascii") + checkpoint_path.encode("utf-8") + b"\0"
        _git(
            repo,
            ["update-index", "-z", "--index-info"],
            input_bytes=record,
            env_extra=env,
        )
        return _git(repo, ["write-tree"], env_extra=env).stdout.decode("utf-8").strip()


def _commit_publication_tree(repo: Path, plan: RefreshPlan, publication_tree_sha: str) -> str:
    message = (
        f"chore(autoloop): refresh stacked base for {plan.run_id}\n\n"
        f"Replay the independently attributed scoped delta from {plan.old_base_sha}\n"
        f"onto {plan.new_base_sha}."
    )
    proc = _git(
        repo,
        [
            "commit-tree",
            publication_tree_sha,
            "-p",
            plan.new_base_sha,
            "-m",
            message,
        ],
    )
    return proc.stdout.decode("utf-8").strip()


def _require_published_inventory(repo: Path, commit_sha: str, plan: RefreshPlan) -> None:
    inventory = inventory_checkpoints(
        repo,
        commit_sha,
        run_id=plan.run_id,
        trusted_target_sha=plan.new_base_sha,
    )
    if not inventory.ok:
        detail = ", ".join(f"{delta.path}:{delta.kind}" for delta in inventory.deltas) or "active checkpoint missing"
        raise StackRefreshError(f"published refresh head failed checkpoint inventory: {detail}")


def _clear_invalidated_shard_evidence(state: dict[str, Any], plan: RefreshPlan) -> bool:
    invalidated_any = False
    for key in plan.invalidated_evidence:
        if not key.startswith("shard:"):
            continue
        shard_id = key.split(":", 1)[1]
        shard = (state.get("shards") or {}).get(shard_id)
        if shard is None:
            continue
        _reset_shard_gate(shard)
        invalidated_any = True
    for shard in (state.get("shards") or {}).values():
        # trusted_policy_pass_sha names an exact commit and is never portable.
        shard.pop("trusted_policy_pass_sha", None)
    return invalidated_any


def _invalidate_safeguarded_findings(state: dict[str, Any]) -> bool:
    invalidated_any = False
    for finding in (state.get("findings") or {}).values():
        if (finding or {}).get("status") != "safeguarded":
            continue
        # The audit copy remains in state["safeguards"]; the active finding must
        # not continue to treat that base/SHA-bound proof as current evidence.
        finding.pop("safeguard", None)
        finding["status"] = "closed_needs_safeguard"
        invalidated_any = True
    return invalidated_any


def _invalidate_review_bound_findings(state: dict[str, Any]) -> None:
    for finding in (state.get("findings") or {}).values():
        if (finding or {}).get("status") == "closed_needs_safeguard":
            finding["status"] = "fixed_pending_review"
            finding.pop("verified_at", None)


def _record_refresh_transition(
    state: dict[str, Any],
    plan: RefreshPlan,
    *,
    new_head_sha: str,
    branch: str | None,
    now: str,
    push_required: bool,
) -> None:
    state["base_branch"] = _normalize_branch_ref(plan.new_base_ref)
    state["base_sha"] = plan.new_base_sha
    state["base_branch_bound"] = True
    state["head_sha"] = new_head_sha
    if "last_integrated_sha" in state:
        state["last_integrated_sha"] = new_head_sha
    if branch is not None and "last_integrated_branch" in state:
        state["last_integrated_branch"] = branch
        state["last_integrated_detached"] = False

    shards_invalidated = _clear_invalidated_shard_evidence(state, plan)
    safeguards_invalidated = _invalidate_safeguarded_findings(state)
    review_evidence_invalidated = any(
        key.startswith("code-review:") for key in plan.invalidated_evidence
    )
    if review_evidence_invalidated:
        _invalidate_review_bound_findings(state)
    if shards_invalidated:
        state["status"] = "in_progress"
        state["status"] = derive_run_status(state)
    elif review_evidence_invalidated and state.get("status") in ("safeguard_pending", "ready_to_merge"):
        state["status"] = "gate_passed"
    elif safeguards_invalidated:
        state["status"] = "safeguard_pending"

    if plan.invalidated_evidence:
        state.setdefault("evidence_invalidations", []).append(
            {
                "at": now,
                "event": "stack_refresh",
                "keys": list(plan.invalidated_evidence),
                "new_base_sha": plan.new_base_sha,
                "new_head_sha": new_head_sha,
            }
        )
    state["final_integrity_recheck_required"] = True
    state["external_check_runs_recollect_required"] = True
    state["sha_attestations_reacquire_required"] = True
    if push_required:
        state["owner_labels_reacquire_after_push"] = True
    else:
        state["owner_labels_recheck_required"] = True

    state.setdefault("history", []).append(
        {
            "at": now,
            "event": "stack_refresh",
            "old_base_ref": plan.old_base_ref,
            "old_base_sha": plan.old_base_sha,
            "new_base_ref": plan.new_base_ref,
            "new_base_sha": plan.new_base_sha,
            "old_head_sha": plan.old_head_sha,
            "new_head_sha": new_head_sha,
            "action": plan.action,
            "replay_tree_sha": plan.replay_tree_sha,
            "preserved": list(plan.preserved_evidence),
            "invalidated": list(plan.invalidated_evidence),
        }
    )


def apply_refresh(
    repo: Path,
    run_id: str,
    plan: RefreshPlan,
    *,
    expected_old_base_sha: str,
    expected_head_sha: str,
    expected_contract_digest: str,
    push: Callable[[str, str, str], None] | None = None,
    update_branch: Callable[[str, str, str], None] | None = None,
    prepare_branch: Callable[[str, str, str], None] | None = None,
    now: str | None = None,
) -> dict[str, Any]:
    """Apply a plan under compare-and-swap on (base, head, contract digest).

    Records old/new bindings and the proof in checkpoint history, updates the
    branch via ``push(branch, new_head_sha, expected_old_head_sha)`` (a lease;
    ``None`` = local only), and is idempotent: re-applying after interruption
    resumes from observed state; a duplicate is a no-op. Respects the existing
    pending-amendment restriction. Returns the updated run state.
    """
    if plan.run_id != run_id:
        raise StackRefreshError(f"plan run_id {plan.run_id!r} does not match requested run {run_id!r}")
    if plan.old_base_sha != expected_old_base_sha or plan.old_head_sha != expected_head_sha:
        raise StackRefreshError("plan does not correspond to the expected old base/head compare-and-swap inputs")

    with acquire_mutex(_state_mutex_path(repo, run_id)):
        state = load_run(repo, run_id)
        if state.get("pending_contract_amendments"):
            raise IllegalTransitionError("cannot refresh-base while contract amendments are pending")

        marker = state.get("refresh_in_progress")
        if marker is not None:
            if not isinstance(marker, Mapping) or not _marker_matches(
                marker,
                plan,
                expected_old_base_sha=expected_old_base_sha,
                expected_head_sha=expected_head_sha,
                expected_contract_digest=expected_contract_digest,
            ):
                raise StackRefreshError("checkpoint has an unrelated refresh_in_progress marker")
            new_head_sha = str(marker["new_head_sha"])
            branch = str(marker["branch"])
            lease_old_head_sha = str(marker.get("expected_old_head_sha") or expected_head_sha)
            if update_branch is not None:
                update_branch(branch, new_head_sha, lease_old_head_sha)
                _save_run_unlocked(repo, run_id, state)
            if push is not None and marker.get("push_required"):
                push(branch, new_head_sha, lease_old_head_sha)
            state.pop("refresh_in_progress", None)
            _save_run_unlocked(repo, run_id, state)
            return state

        if _state_matches_plan(repo, state, plan, expected_contract_digest):
            return state

        digest = _contract_digest(state)
        head = _recorded_head_sha(state)
        if (
            state.get("base_sha") != expected_old_base_sha
            or not _recorded_head_matches_candidate(repo, head, expected_head_sha, run_id)
            or digest != expected_contract_digest
        ):
            raise StackRefreshError(
                "checkpoint compare-and-swap mismatch: "
                f"base {state.get('base_sha')!r} != {expected_old_base_sha!r}, "
                f"head {head!r} != {expected_head_sha!r}, "
                f"contract {digest!r} != {expected_contract_digest!r}"
            )

        if plan.action == "noop":
            return state
        if plan.action in ("blocked", "conflict"):
            raise StackRefreshError(f"cannot apply a {plan.action} refresh plan: {plan.reason}")
        if plan.replay_tree_sha is None:
            raise StackRefreshError("refresh plan is missing replay_tree_sha")

        branch = _candidate_branch(repo, state)
        if push is not None and not branch:
            raise StackRefreshError("cannot push a refresh without a recorded or checked-out candidate branch")

        transition_at = now or utc_now()
        pre_publication = deepcopy(state)
        _record_refresh_transition(
            pre_publication,
            plan,
            new_head_sha=expected_head_sha,
            branch=branch,
            now=transition_at,
            push_required=push is not None,
        )
        pre_publication["updated_at"] = transition_at
        checkpoint_path = f".autoloop/runs/{run_id}.json"
        publication_tree = _tree_with_checkpoint(
            repo,
            plan.replay_tree_sha,
            checkpoint_path,
            _checkpoint_bytes(pre_publication),
        )
        new_head_sha = _commit_publication_tree(repo, plan, publication_tree)
        _require_published_inventory(repo, new_head_sha, plan)
        push_required = push is not None and new_head_sha != expected_head_sha

        mutable = deepcopy(state)
        _record_refresh_transition(
            mutable,
            plan,
            new_head_sha=new_head_sha,
            branch=branch,
            now=transition_at,
            push_required=push_required,
        )
        if update_branch is not None:
            if not branch:
                raise StackRefreshError("cannot update a local refresh without a recorded or checked-out candidate branch")
            if prepare_branch is not None:
                prepare_branch(branch, new_head_sha, expected_head_sha)

        if update_branch is not None or push_required:
            mutable["refresh_in_progress"] = {
                "event": "stack_refresh",
                "action": plan.action,
                "old_base_ref": plan.old_base_ref,
                "old_base_sha": plan.old_base_sha,
                "new_base_ref": plan.new_base_ref,
                "new_base_sha": plan.new_base_sha,
                "expected_old_head_sha": expected_head_sha,
                "new_head_sha": new_head_sha,
                "contract_digest": expected_contract_digest,
                "replay_tree_sha": plan.replay_tree_sha,
                "branch": branch,
                "push_required": push_required,
                "checkpoint_written_at": transition_at,
            }

        # The history and in-progress marker must be durable before the leased
        # branch update. If push raises, a later invocation resumes from this
        # exact checkpoint state rather than repeating or forking the refresh.
        _save_run_unlocked(repo, run_id, mutable)
        if update_branch is not None:
            assert branch is not None
            update_branch(branch, new_head_sha, expected_head_sha)
            _save_run_unlocked(repo, run_id, mutable)
        if push_required:
            assert branch is not None
            push(branch, new_head_sha, expected_head_sha)
        if "refresh_in_progress" in mutable:
            mutable.pop("refresh_in_progress", None)
            _save_run_unlocked(repo, run_id, mutable)
        return mutable


class StackRefreshError(RuntimeError):
    pass
