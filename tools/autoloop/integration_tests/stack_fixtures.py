"""Real temporary-Git fixtures for the stacked-PR incidents in ADR 0010.

These helpers intentionally build commits with the real Git CLI and real
``state.py`` checkpoints. They do not use synthetic tree objects: the legacy
guard failures under test depend on the exact commit topology as well as the
checkpoint blobs.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

from autoloop.state import complete_grill, init_run, lock_run
from autoloop.test_autoloop import (
    _create_temp_repo,
    _git,
    _template_main_sha,
    _write_lf,
)

A_RUN = "A"
B_RUN = "B"
A_CHECKPOINT = f".autoloop/runs/{A_RUN}.json"
B_CHECKPOINT = f".autoloop/runs/{B_RUN}.json"
REPO_SLUG = "Morris-Zin/phase2-fixture"


@dataclass(frozen=True)
class Incident1719Fixture:
    """PR #17/#19 topology: B merged A and then added its own checkpoint."""

    repo: Path
    pr_base_ref: str
    pr_base_sha: str
    a_branch: str
    a_head_sha: str
    a_run_id: str
    a_checkpoint_path: str
    b_branch: str
    b_head_sha: str
    b_run_id: str
    b_checkpoint_path: str
    b_independent_commit_shas: tuple[str, ...]
    integration_commit_sha: str
    single_checkpoint_branch: str
    single_checkpoint_head_sha: str
    contracts: dict[str, dict]


@dataclass(frozen=True)
class Incident21Fixture:
    """PR #21 topology: B targeted A's branch before A landed on main."""

    repo: Path
    strategy: str
    initial_main_sha: str
    advanced_main_sha: str
    final_main_sha: str
    landing_sha: str
    a_branch: str
    a_head_sha: str
    a_run_id: str
    a_checkpoint_path: str
    b_branch: str
    b_base_sha: str
    b_head_sha: str
    b_run_id: str
    b_checkpoint_path: str
    contracts: dict[str, dict]


def _add_origin(repo: Path) -> None:
    _git(repo, "remote", "add", "origin", f"https://github.com/{REPO_SLUG}.git")


def _trusted_contract(repo: Path, run_id: str) -> dict:
    return json.loads((repo / ".autoloop/trusted-contracts" / f"{run_id}.json").read_text(encoding="utf-8"))


def _locked_run(
    repo: Path,
    run_id: str,
    *,
    pr_number: int,
    base_sha: str,
    shards: dict[str, list[str]],
    reviews_enabled: bool = False,
    shard_checks: dict[str, list[str]] | None = None,
) -> dict:
    init_run(
        repo,
        run_id,
        f"fixture run {run_id}",
        pr_number=pr_number,
        base_sha=base_sha,
        cloud_review=reviews_enabled,
        deep_review=reviews_enabled,
    )
    complete_grill(repo, run_id, summary=f"fixture {run_id}", shards=shards, shard_checks=shard_checks)
    lock_run(repo, run_id)
    return _trusted_contract(repo, run_id)


def _commit_parent_a(repo: Path, *, main_sha: str, branch: str, pr_number: int) -> tuple[str, dict]:
    _git(repo, "switch", "-c", branch, main_sha)
    contract = _locked_run(repo, A_RUN, pr_number=pr_number, base_sha=main_sha, shards={"a": ["src/a.py"]})
    _write_lf(repo / "src/a.py", "def a():\n    return 17\n")
    _git(repo, "add", "src/a.py", A_CHECKPOINT)
    _git(repo, "commit", "-m", "A changes src/a.py and records its checkpoint")
    return _git(repo, "rev-parse", "HEAD"), contract


def build_incident_17_19(parent: Path) -> Incident1719Fixture:
    """Build the #17/#19 incident in a real temporary repository.

    The exact incident head is ``b_head_sha``: it contains both checkpoints.
    ``single_checkpoint_head_sha`` is a derived branch that removes only the
    inherited A checkpoint so tests can expose the base-binding failure without
    the earlier cardinality failure masking it.
    """

    parent = Path(parent)
    parent.mkdir(parents=True, exist_ok=True)
    repo = _create_temp_repo(parent)
    _add_origin(repo)
    main_sha = _template_main_sha()
    a_branch = "pr-17-a"
    b_branch = "pr-19-b"

    a_head, a_contract = _commit_parent_a(repo, main_sha=main_sha, branch=a_branch, pr_number=17)

    _git(repo, "switch", "-c", b_branch, main_sha)
    independent: list[str] = []
    _write_lf(repo / "src/b_one.py", "def b_one():\n    return 1\n")
    _git(repo, "add", "src/b_one.py")
    _git(repo, "commit", "-m", "B independent commit one")
    independent.append(_git(repo, "rev-parse", "HEAD"))
    _write_lf(repo / "src/b_two.py", "def b_two():\n    return 2\n")
    _git(repo, "add", "src/b_two.py")
    _git(repo, "commit", "-m", "B independent commit two")
    independent.append(_git(repo, "rev-parse", "HEAD"))

    _git(repo, "merge", "--no-ff", "--no-edit", a_branch)
    integration_sha = _git(repo, "rev-parse", "HEAD")

    b_contract = _locked_run(
        repo,
        B_RUN,
        pr_number=19,
        base_sha=integration_sha,
        shards={"b": ["src/b_one.py", "src/b_two.py"]},
    )
    _git(repo, "add", B_CHECKPOINT)
    _git(repo, "commit", "-m", "B records its checkpoint")
    b_head = _git(repo, "rev-parse", "HEAD")

    single_branch = "pr-19-b-single-checkpoint"
    _git(repo, "switch", "-c", single_branch)
    _git(repo, "rm", A_CHECKPOINT)
    _git(repo, "commit", "-m", "remove inherited A checkpoint for isolated legacy diagnosis")
    single_head = _git(repo, "rev-parse", "HEAD")
    _git(repo, "switch", b_branch)

    return Incident1719Fixture(
        repo=repo,
        pr_base_ref="main",
        pr_base_sha=main_sha,
        a_branch=a_branch,
        a_head_sha=a_head,
        a_run_id=A_RUN,
        a_checkpoint_path=A_CHECKPOINT,
        b_branch=b_branch,
        b_head_sha=b_head,
        b_run_id=B_RUN,
        b_checkpoint_path=B_CHECKPOINT,
        b_independent_commit_shas=tuple(independent),
        integration_commit_sha=integration_sha,
        single_checkpoint_branch=single_branch,
        single_checkpoint_head_sha=single_head,
        contracts={A_RUN: a_contract, B_RUN: b_contract},
    )


def _land_a_on_main(repo: Path, *, a_branch: str, strategy: Literal["merge", "squash", "rebase"], suffix: str) -> tuple[str, str, str]:
    """Advance main, land A by the requested strategy, and return (advanced, landing, final)."""

    _git(repo, "switch", "main")
    _write_lf(repo / "docs" / f"main-advance-{suffix}.md", f"unrelated main advance for {suffix}\n")
    _git(repo, "add", f"docs/main-advance-{suffix}.md")
    _git(repo, "commit", "-m", f"unrelated main advance before {suffix} landing")
    advanced_main = _git(repo, "rev-parse", "HEAD")

    if strategy == "merge":
        _git(repo, "merge", "--no-ff", "--no-edit", a_branch)
    elif strategy == "squash":
        _git(repo, "merge", "--squash", a_branch)
        _git(repo, "commit", "-m", "squash landing of A")
    elif strategy == "rebase":
        _git(repo, "switch", a_branch)
        _git(repo, "rebase", "main")
        _git(repo, "switch", "main")
        _git(repo, "merge", "--ff-only", a_branch)
    else:
        raise ValueError(f"unknown landing strategy {strategy!r}")

    landing = _git(repo, "rev-parse", "HEAD")
    final_main = _git(repo, "rev-parse", "main")
    _git(repo, "update-ref", "refs/remotes/origin/main", final_main)
    return advanced_main, landing, final_main


def build_incident_21(
    parent: Path,
    *,
    strategy: Literal["merge", "squash", "rebase"],
    b_reviews_enabled: bool = False,
) -> Incident21Fixture:
    """Build the #21 topology for one parent-landing strategy."""

    if strategy not in ("merge", "squash", "rebase"):
        raise ValueError(f"unknown landing strategy {strategy!r}")
    parent = Path(parent)
    parent.mkdir(parents=True, exist_ok=True)
    repo = _create_temp_repo(parent)
    _add_origin(repo)
    main_sha = _template_main_sha()
    a_branch = f"pr-21-a-{strategy}"
    b_branch = f"pr-21-b-{strategy}"

    a_head, a_contract = _commit_parent_a(repo, main_sha=main_sha, branch=a_branch, pr_number=21)

    _git(repo, "switch", "-c", b_branch, a_head)
    _write_lf(repo / "src/b21.py", f"def b21_{strategy}():\n    return 21\n")
    b_allowed = ["src/b21.py"]
    added_paths = ["src/b21.py"]
    if b_reviews_enabled:
        _write_lf(repo / "src/test_b21.py", "def test_b21():\n    assert True\n")
        b_allowed.append("src/test_b21.py")
        added_paths.append("src/test_b21.py")
    _git(repo, "add", *added_paths)
    _git(repo, "commit", "-m", "B child change")
    b_contract = _locked_run(
        repo,
        B_RUN,
        pr_number=22,
        base_sha=a_head,
        shards={"b": b_allowed},
        reviews_enabled=b_reviews_enabled,
        shard_checks={"b": ["python -c \"print('frozen shard b')\""]},
    )
    _git(repo, "add", B_CHECKPOINT)
    _git(repo, "commit", "-m", "B records its checkpoint while targeting A")
    b_head = _git(repo, "rev-parse", "HEAD")

    advanced_main, landing, final_main = _land_a_on_main(repo, a_branch=a_branch, strategy=strategy, suffix=strategy)
    _git(repo, "switch", b_branch)

    return Incident21Fixture(
        repo=repo,
        strategy=strategy,
        initial_main_sha=main_sha,
        advanced_main_sha=advanced_main,
        final_main_sha=final_main,
        landing_sha=landing,
        a_branch=a_branch,
        a_head_sha=a_head,
        a_run_id=A_RUN,
        a_checkpoint_path=A_CHECKPOINT,
        b_branch=b_branch,
        b_base_sha=a_head,
        b_head_sha=b_head,
        b_run_id=B_RUN,
        b_checkpoint_path=B_CHECKPOINT,
        contracts={A_RUN: a_contract, B_RUN: b_contract},
    )
