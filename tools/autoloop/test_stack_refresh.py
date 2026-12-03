"""Tests for ADR 0010 stack-aware refresh planning and application."""

from __future__ import annotations

from functools import cache, cached_property
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop._test_repo import RepoTemplate
from autoloop.guard import _GIT_BIN
from autoloop.stack_model import (
    STACK_CONTRACT_VERSION,
    Binding,
    Dependency,
    ReviewIdentity,
    ScopedChange,
    StackContract,
    scoped_change_digest,
)
from autoloop.stack_proof import CheckpointInventory, ParentLanding, StackProof, build_stack_proof
from autoloop.stack_refresh import (
    ALWAYS_INVALIDATED_EVIDENCE,
    StackRefreshError,
    apply_refresh,
    plan_refresh,
)
from autoloop.state import (
    IllegalTransitionError,
    complete_grill,
    init_run,
    lock_run,
    refresh_base,
)

RUN_ID = "run-b"
PARENT_RUN_ID = "run-parent"
CONTRACT_DIGEST = hashlib.sha256(b"test-stack-contract").hexdigest()


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.replace("\r\n", "\n").encode("utf-8"))


def _git(repo: Path, *args: str, check: bool = True) -> str:
    proc = subprocess.run(
        [_GIT_BIN, *args],
        cwd=repo,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        check=False,
        text=True,
    )
    if check and proc.returncode:
        raise AssertionError(f"git {' '.join(args)} failed: {proc.stderr or proc.stdout}")
    return proc.stdout.strip()


def _ls_tree_entry(repo: Path, rev: str, path: str) -> tuple[str, str] | None:
    out = _git(repo, "ls-tree", rev, "--", path)
    if not out:
        return None
    meta, _name = out.split("\t", 1)
    mode, _obj_type, oid = meta.split()
    return mode, oid


@cache
def _main_fixture() -> tuple[RepoTemplate, str]:
    with tempfile.TemporaryDirectory(prefix="stack-refresh-main-") as temp:
        repo = Path(temp)
        _git(repo, "init", "--template=", "-b", "main")
        with (repo / ".git/config").open("ab") as config:
            config.write(b"\n[maintenance]\n\tauto = false\n")
        _write(repo / "b.txt", "base b\n")
        _write(repo / "shared.txt", "base shared\n")
        _write(repo / "unrelated.txt", "base unrelated\n")
        _write(repo / "shard_extra.txt", "base shard extra\n")
        _write(repo / "delete.txt", "delete me\n")
        _git(repo, "add", ".")
        _git(repo, "commit", "-m", "initial main")
        return RepoTemplate.read(repo), _git(repo, "rev-parse", "HEAD")


@cache
def _stack_fixture() -> tuple[RepoTemplate, str, str, ScopedChange]:
    with tempfile.TemporaryDirectory(prefix="stack-refresh-branches-") as temp:
        main_template, _ = _main_fixture()
        repo = main_template.copy_to(Path(temp))
        _git(repo, "checkout", "-b", "feat/parent", "main")
        _write(repo / "parent.txt", "parent change\n")
        _git(repo, "add", "parent.txt")
        _git(repo, "commit", "-m", "parent change")
        _git(repo, "checkout", "-b", "feat/child")
        _write(repo / "b.txt", "child b\n")
        _git(repo, "commit", "-m", "child b change", "--", "b.txt")
        parent_head, child_head = _git(repo, "rev-parse", "feat/parent", "feat/child").splitlines()
        old_mode, old_oid = _ls_tree_entry(repo, parent_head, "b.txt")
        new_mode, new_oid = _ls_tree_entry(repo, child_head, "b.txt")
        change = ScopedChange("b.txt", old_mode, new_mode, old_oid, new_oid)
        return RepoTemplate.read(repo), parent_head, child_head, change


class StackRefreshTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="stack-refresh-test-")
        self.addCleanup(self.tmp.cleanup)
        env = {
            "GIT_AUTHOR_NAME": "Stack Test",
            "GIT_AUTHOR_EMAIL": "stack@example.com",
            "GIT_COMMITTER_NAME": "Stack Test",
            "GIT_COMMITTER_EMAIL": "stack@example.com",
        }
        self.env_patcher = mock.patch.dict(os.environ, env)
        self.env_patcher.start()
        self.addCleanup(self.env_patcher.stop)

        _, self.main0 = _main_fixture()

    @cached_property
    def repo(self) -> Path:
        template, _ = _main_fixture()
        return template.copy_to(Path(self.tmp.name) / "repo")

    def git(self, *args: str, check: bool = True) -> str:
        return _git(self.repo, *args, check=check)

    def ls_tree_entry(self, rev: str, path: str) -> tuple[str, str] | None:
        return _ls_tree_entry(self.repo, rev, path)

    def change_between(self, path: str, old_rev: str, new_rev: str) -> ScopedChange:
        old = self.ls_tree_entry(old_rev, path)
        new = self.ls_tree_entry(new_rev, path)
        if old is None and new is None:
            raise AssertionError(f"{path} exists in neither fixture revision")
        return ScopedChange(
            path=path,
            old_mode=old[0] if old else None,
            new_mode=new[0] if new else None,
            old_oid=old[1] if old else None,
            new_oid=new[1] if new else None,
        )

    def tree_sha(self, rev: str) -> str:
        return self.git("rev-parse", f"{rev}^{{tree}}")

    def make_stack(self) -> dict[str, object]:
        template, parent_head, child_head, change = _stack_fixture()
        self.repo = template.copy_to(Path(self.tmp.name) / "repo")
        return {
            "parent_head": parent_head,
            "scope_anchor": parent_head,
            "child_head": child_head,
            "changes": (change,),
        }

    def advance_main(self, path: str = "unrelated.txt", content: str = "main advance\n") -> str:
        self.git("checkout", "main")
        _write(self.repo / path, content)
        self.git("add", path)
        self.git("commit", "-m", f"advance {path}")
        return self.git("rev-parse", "HEAD")

    def land_parent(self, strategy: str) -> tuple[str, str]:
        if strategy == "rebase":
            self.advance_main()
            self.git("checkout", "feat/parent")
            self.git("rebase", "main")
            landing_sha = self.git("rev-parse", "HEAD")
            self.git("checkout", "main")
            self.git("merge", "--ff-only", landing_sha)
        elif strategy == "squash":
            self.git("checkout", "main")
            self.git("merge", "--squash", "feat/parent")
            self.git("commit", "-m", "squash parent")
            landing_sha = self.git("rev-parse", "HEAD")
        elif strategy == "merge":
            self.git("checkout", "main")
            self.git("merge", "--no-ff", "feat/parent", "-m", "merge parent")
            landing_sha = self.git("rev-parse", "HEAD")
        else:
            raise AssertionError(f"unknown strategy {strategy}")
        return landing_sha, self.git("rev-parse", "HEAD")

    def make_landing(self, parent_head: str, landing_sha: str, state: str = "merged") -> ParentLanding:
        return ParentLanding(
            state=state,  # type: ignore[arg-type]
            live_head_sha=parent_head if state == "open" else None,
            merged_head_sha=parent_head if state == "merged" else None,
            landing_sha=landing_sha if state == "merged" else None,
            base_ref="refs/heads/main" if state == "merged" else None,
            landed_on_target=state == "merged",
        )

    def make_identity(self, changes: tuple[ScopedChange, ...], *, scoped_digest: str | None = None) -> ReviewIdentity:
        return ReviewIdentity(
            run_id=RUN_ID,
            contract_digest=CONTRACT_DIGEST,
            tree_hash_algorithm="stack-v1",
            candidate_code_hash=hashlib.sha256(b"candidate-code").hexdigest(),
            scoped_change_digest=scoped_digest or scoped_change_digest(changes),
        )

    def make_proof(
        self,
        fixture: dict[str, object],
        *,
        live_base_ref: str,
        live_base_sha: str,
        landing: ParentLanding,
        identity: ReviewIdentity | None = None,
    ) -> StackProof:
        parent_head = str(fixture["parent_head"])
        changes = fixture["changes"]
        assert isinstance(changes, tuple)
        contract = StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=21,
            run_id=RUN_ID,
            final_target_ref="refs/heads/main",
            parent=Dependency(
                repository="owner/repo",
                pr_number=20,
                reviewed_head_sha=parent_head,
                run_id=PARENT_RUN_ID,
            ),
        )
        review_identity = identity or self.make_identity(changes)
        return StackProof(
            contract=contract,
            live_base=Binding.live_base(live_base_ref, live_base_sha),
            scope_anchor=Binding.scope_anchor(str(fixture["scope_anchor"])),
            scoped_changes=changes,
            inventory=CheckpointInventory(
                expected_path=f".autoloop/runs/{RUN_ID}.json",
                active_path=f".autoloop/runs/{RUN_ID}.json",
                inherited=(),
                deltas=(),
            ),
            code_tree_sha256=review_identity.candidate_code_hash,
            review_identity=review_identity,
            parent=landing,
        )

    def make_state(
        self,
        *,
        head_sha: str,
        base_sha: str,
        base_branch: str,
        identity: ReviewIdentity,
        shard_paths: list[str] | None = None,
    ) -> dict[str, object]:
        now = "2026-11-29T00:00:00Z"
        return {
            "schema_version": 1,
            "run_id": RUN_ID,
            "goal": "stacked child",
            "status": "ready_to_merge",
            "issue_number": 21,
            "pr_number": 21,
            "base_branch": base_branch,
            "base_sha": base_sha,
            "head_sha": head_sha,
            "branch": "feat/child",
            "last_integrated_sha": head_sha,
            "last_integrated_worktree": str(self.repo),
            "last_integrated_branch": "feat/child",
            "last_integrated_detached": False,
            "merge_mode": "human",
            "contract_revision": 1,
            "contract_sha256": CONTRACT_DIGEST,
            "allowed_paths": ["b.txt"],
            "allow_policy_paths": [],
            "reviewers": {"cloud": True, "deep": True},
            "models": {},
            "limits": {},
            "grill_summary": "fixture",
            "replan_count": 0,
            "total_attempts": 1,
            "shards": {
                "b": {
                    "status": "passed",
                    "allowed_paths": list(shard_paths or ["b.txt"]),
                    "checks": [],
                    "goal": "",
                    "attempts": 1,
                    "worker_strikes": 0,
                    "last_green_sha": head_sha,
                    "passed_code_tree_sha256": identity.candidate_code_hash,
                    "has_passed_individually": True,
                    "worktree_path": str(self.repo),
                    "pending_dead_end_sig": None,
                    "trusted_policy_pass_sha": head_sha,
                }
            },
            "dead_ends": [],
            "pending_contract_amendments": [],
            "findings": {
                "F1": {
                    "finding_id": "F1",
                    "status": "closed_needs_safeguard",
                    "severity": "P1",
                    "source": "review",
                    "summary": "resolved fixture finding",
                }
            },
            "reviews": [
                {
                    "at": now,
                    "stage": "cloud",
                    "verdict": "pass",
                    "reviewer": "cloud",
                    "code_tree_sha256": identity.candidate_code_hash,
                    "review_identity": identity.to_canonical(),
                },
                {
                    "at": now,
                    "stage": "deep",
                    "verdict": "pass",
                    "reviewer": "deep",
                    "code_tree_sha256": identity.candidate_code_hash,
                    "review_identity": identity.to_canonical(),
                },
            ],
            "safeguards": [],
            "history": [],
            "created_at": now,
            "updated_at": now,
        }

    def write_run_state(self, state: dict[str, object]) -> Path:
        path = self.repo / ".autoloop/runs" / f"{RUN_ID}.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        return path

    def merged_fixture(self, strategy: str = "merge") -> dict[str, object]:
        fixture = self.make_stack()
        landing_sha, target_sha = self.land_parent(strategy)
        parent_head = str(fixture["parent_head"])
        landing = self.make_landing(parent_head, landing_sha)
        fixture.update(landing=landing, landing_sha=landing_sha, target_sha=target_sha)
        return fixture

    def plan_for(
        self,
        fixture: dict[str, object],
        state: dict[str, object],
        *,
        live_base_ref: str = "refs/heads/main",
        live_base_sha: str | None = None,
        identity: ReviewIdentity | None = None,
    ):
        proof = self.make_proof(
            fixture,
            live_base_ref=live_base_ref,
            live_base_sha=live_base_sha or self.main0,
            landing=fixture["landing"],
            identity=identity,
        )
        return plan_refresh(
            self.repo,
            state,
            proof,
            landing=fixture["landing"],
            current_target_ref="refs/heads/main",
            current_target_sha=str(fixture["target_sha"]),
        )

    def test_noop_on_duplicate_event(self) -> None:
        fixture = self.merged_fixture("merge")
        child_head = str(fixture["child_head"])
        target_sha = str(fixture["target_sha"])
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=target_sha,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=target_sha,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = plan_refresh(
            self.repo,
            state,
            proof,
            landing=fixture["landing"],
            current_target_ref="refs/heads/main",
            current_target_sha=target_sha,
        )
        self.assertEqual(plan.action, "noop")
        self.assertIsNone(plan.replay_tree_sha)
        self.assertEqual(plan.invalidated_evidence, ())
        self.assertIn("code-review:deep", plan.preserved_evidence)

    def test_blocked_for_closed_unmerged_repinned_and_missing_parent(self) -> None:
        fixture = self.merged_fixture("merge")
        child_head = str(fixture["child_head"])
        for parent_state in ("closed_unmerged", "repinned", "missing"):
            with self.subTest(parent_state=parent_state):
                landing = self.make_landing(str(fixture["parent_head"]), str(fixture["landing_sha"]), state=parent_state)
                proof = self.make_proof(
                    fixture,
                    live_base_ref="refs/heads/main",
                    live_base_sha=self.main0,
                    landing=landing,
                )
                state = self.make_state(
                    head_sha=child_head,
                    base_sha=self.main0,
                    base_branch="main",
                    identity=proof.review_identity,
                )
                plan = plan_refresh(
                    self.repo,
                    state,
                    proof,
                    landing=landing,
                    current_target_ref="refs/heads/main",
                    current_target_sha=str(fixture["target_sha"]),
                )
                self.assertEqual(plan.action, "blocked")
                self.assertIn(parent_state, plan.reason)

    def test_retarget_when_pr_base_is_parent_branch(self) -> None:
        fixture = self.merged_fixture("merge")
        child_head = str(fixture["child_head"])
        parent_head = str(fixture["parent_head"])
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/feat/parent",
            live_base_sha=parent_head,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=parent_head,
            base_branch="feat/parent",
            identity=proof.review_identity,
        )
        plan = plan_refresh(
            self.repo,
            state,
            proof,
            landing=fixture["landing"],
            current_target_ref="refs/heads/main",
            current_target_sha=str(fixture["target_sha"]),
        )
        self.assertEqual(plan.action, "retarget")
        self.assertEqual(plan.new_base_ref, "refs/heads/main")
        self.assertEqual(plan.new_base_sha, fixture["target_sha"])
        self.assertEqual(plan.replay_tree_sha, self.tree_sha(child_head))
        self.assertTrue(plan.review_identity_unchanged)
        self.assertIn("code-review:cloud", plan.preserved_evidence)
        self.assertIn("code-review:deep", plan.preserved_evidence)
        self.assertIn("finding:F1", plan.preserved_evidence)
        self.assertIn("shard:b", plan.preserved_evidence)

    def test_checkpoint_only_difference_does_not_invalidate_review_identity(self) -> None:
        fixture = self.make_stack()
        checkpoint = self.repo / ".autoloop" / "runs" / f"{RUN_ID}.json"
        _write(checkpoint, '{"run_id":"run-b","status":"ready_to_merge"}\n')
        self.git("add", ".autoloop/runs/run-b.json")
        self.git("commit", "-m", "commit child checkpoint")
        child_head = self.git("rev-parse", "HEAD")
        fixture["child_head"] = child_head
        landing_sha, target_sha = self.land_parent("merge")
        fixture.update(
            landing=self.make_landing(str(fixture["parent_head"]), landing_sha),
            landing_sha=landing_sha,
            target_sha=target_sha,
        )
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/feat/parent",
            live_base_sha=str(fixture["parent_head"]),
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=str(fixture["parent_head"]),
            base_branch="feat/parent",
            identity=proof.review_identity,
        )
        plan = plan_refresh(
            self.repo,
            state,
            proof,
            landing=fixture["landing"],
            current_target_ref="refs/heads/main",
            current_target_sha=str(fixture["target_sha"]),
        )
        self.assertEqual(plan.action, "retarget")
        self.assertIsNotNone(plan.replay_tree_sha)
        assert plan.replay_tree_sha is not None
        self.assertNotEqual(plan.replay_tree_sha, self.tree_sha(child_head))
        self.assertIsNone(self.ls_tree_entry(plan.replay_tree_sha, ".autoloop/runs/run-b.json"))
        self.assertTrue(plan.review_identity_unchanged)
        self.assertIn("code-review:cloud", plan.preserved_evidence)
        self.assertIn("finding:F1", plan.preserved_evidence)

    def test_replay_clean_after_merge_landing(self) -> None:
        fixture = self.merged_fixture("merge")
        child_head = str(fixture["child_head"])
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "replay")
        self.assertEqual(plan.replay_tree_sha, self.tree_sha(child_head))
        self.assertTrue(plan.review_identity_unchanged)
        self.assertIn("shard:b", plan.preserved_evidence)

    def test_replay_applies_added_modified_and_deleted_paths(self) -> None:
        fixture = self.make_stack()
        self.git("rm", "delete.txt")
        _write(self.repo / "added.txt", "added by child\n")
        self.git("add", "added.txt")
        self.git("commit", "-m", "add and delete child files")
        child_head = self.git("rev-parse", "HEAD")
        parent_head = str(fixture["parent_head"])
        fixture["child_head"] = child_head
        fixture["changes"] = (
            self.change_between("b.txt", parent_head, child_head),
            self.change_between("delete.txt", parent_head, child_head),
            self.change_between("added.txt", parent_head, child_head),
        )
        landing_sha, target_sha = self.land_parent("merge")
        fixture.update(
            landing=self.make_landing(parent_head, landing_sha),
            landing_sha=landing_sha,
            target_sha=target_sha,
        )
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "replay")
        assert plan.replay_tree_sha is not None
        self.assertEqual(self.git("show", f"{plan.replay_tree_sha}:added.txt"), "added by child")
        self.assertEqual(self.git("show", f"{plan.replay_tree_sha}:b.txt"), "child b")
        self.assertIsNone(self.ls_tree_entry(plan.replay_tree_sha, "delete.txt"))

    def test_replay_clean_after_squash_landing(self) -> None:
        fixture = self.merged_fixture("squash")
        child_head = str(fixture["child_head"])
        self.assertNotEqual(fixture["landing_sha"], fixture["parent_head"])
        self.assertNotEqual(
            subprocess.run(
                [_GIT_BIN, "merge-base", "--is-ancestor", str(fixture["parent_head"]), str(fixture["target_sha"])],
                cwd=self.repo,
                check=False,
            ).returncode,
            0,
        )
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "replay")
        self.assertEqual(plan.replay_tree_sha, self.tree_sha(child_head))

    def test_replay_clean_after_rebase_landing_without_parent_ancestry(self) -> None:
        fixture = self.merged_fixture("rebase")
        child_head = str(fixture["child_head"])
        self.assertNotEqual(fixture["landing_sha"], fixture["parent_head"])
        self.assertNotEqual(
            subprocess.run(
                [_GIT_BIN, "merge-base", "--is-ancestor", str(fixture["parent_head"]), str(fixture["target_sha"])],
                cwd=self.repo,
                check=False,
            ).returncode,
            0,
        )
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "replay")
        self.assertIsNotNone(plan.replay_tree_sha)
        assert plan.replay_tree_sha is not None
        self.assertNotEqual(plan.replay_tree_sha, self.tree_sha(child_head))
        self.assertEqual(self.git("show", f"{plan.replay_tree_sha}:b.txt"), "child b")
        self.assertEqual(self.git("show", f"{plan.replay_tree_sha}:parent.txt"), "parent change")
        self.assertEqual(self.git("show", f"{plan.replay_tree_sha}:unrelated.txt"), "main advance")
        self.assertTrue(plan.review_identity_unchanged)
        self.assertIn("shard:b", plan.preserved_evidence)
        self.assertIn("code-review:deep", plan.preserved_evidence)
        self.assertNotIn("code-review:deep", plan.invalidated_evidence)

    def test_conflict_when_main_edited_same_lines_b_edited(self) -> None:
        fixture = self.make_stack()
        self.advance_main("b.txt", "main edited same file\n")
        landing_sha, target_sha = self.land_parent("merge")
        fixture.update(
            landing=self.make_landing(str(fixture["parent_head"]), landing_sha),
            landing_sha=landing_sha,
            target_sha=target_sha,
        )
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=str(fixture["child_head"]),
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "conflict")
        self.assertIsNone(plan.replay_tree_sha)
        self.assertIn("b.txt", plan.reason)

    def test_child_already_targeting_main_keeps_pin_scope_anchor_for_replay(self) -> None:
        self.git("checkout", "-b", "feat/parent", "main")
        _write(self.repo / "shared.txt", "parent shared\n")
        self.git("add", "shared.txt")
        self.git("commit", "-m", "parent edits shared file")
        parent_head = self.git("rev-parse", "HEAD")

        self.git("checkout", "-b", "feat/child")
        _write(self.repo / "shared.txt", "child shared\n")
        self.git("add", "shared.txt")
        self.git("commit", "-m", "child edits the same shared file")
        child_head = self.git("rev-parse", "HEAD")

        landing_sha, target_sha = self.land_parent("squash")
        landing = self.make_landing(parent_head, landing_sha)
        contract = StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=21,
            run_id=RUN_ID,
            final_target_ref="refs/heads/main",
            parent=Dependency(
                repository="owner/repo",
                pr_number=20,
                reviewed_head_sha=parent_head,
                run_id=PARENT_RUN_ID,
            ),
        )
        proof = build_stack_proof(
            self.repo,
            contract=contract,
            contract_digest=CONTRACT_DIGEST,
            base_ref="refs/heads/main",
            base_sha=self.main0,
            head_sha=child_head,
            parent=landing,
        )

        self.assertEqual(proof.scope_anchor.scope_anchor_sha, parent_head)
        self.assertEqual(proof.scoped_changes, (self.change_between("shared.txt", parent_head, child_head),))
        state = self.make_state(
            head_sha=child_head,
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
            shard_paths=["shared.txt"],
        )
        plan = plan_refresh(
            self.repo,
            state,
            proof,
            landing=landing,
            current_target_ref="refs/heads/main",
            current_target_sha=target_sha,
        )
        self.assertEqual(plan.action, "replay")
        self.assertNotIn("shared.txt", plan.reason)

    def test_replayed_target_duplicate_edit_invalidates_tree_bound_evidence(self) -> None:
        self.git("checkout", "-b", "feat/parent", "main")
        _write(self.repo / "parent.txt", "parent change\n")
        self.git("add", "parent.txt")
        self.git("commit", "-m", "parent change")
        parent_head = self.git("rev-parse", "HEAD")

        self.git("checkout", "-b", "feat/child")
        _write(self.repo / "b.txt", "child b\n")
        _write(self.repo / "shard_extra.txt", "child shard extra\n")
        self.git("add", "b.txt", "shard_extra.txt")
        self.git("commit", "-m", "child edits two shard inputs")
        child_head = self.git("rev-parse", "HEAD")
        changes = (
            self.change_between("b.txt", parent_head, child_head),
            self.change_between("shard_extra.txt", parent_head, child_head),
        )

        self.git("checkout", "main")
        _write(self.repo / "b.txt", "child b\n")
        self.git("add", "b.txt")
        self.git("commit", "-m", "target independently lands one child edit")
        landing_sha, target_sha = self.land_parent("merge")
        landing = self.make_landing(parent_head, landing_sha)
        fixture = {
            "parent_head": parent_head,
            "scope_anchor": parent_head,
            "child_head": child_head,
            "changes": changes,
            "landing": landing,
            "target_sha": target_sha,
        }
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=landing,
        )
        state = self.make_state(
            head_sha=child_head,
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
            shard_paths=["b.txt", "shard_extra.txt"],
        )

        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "replay")
        self.assertFalse(plan.review_identity_unchanged)
        self.assertIn("code-review:cloud", plan.invalidated_evidence)
        self.assertIn("code-review:deep", plan.invalidated_evidence)
        self.assertIn("shard:b", plan.invalidated_evidence)
        self.assertNotIn("shard:b", plan.preserved_evidence)

    def test_review_verdict_invalidated_when_recorded_identity_differs(self) -> None:
        fixture = self.merged_fixture("merge")
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        recorded = self.make_identity(
            fixture["changes"],
            scoped_digest="0" * 64,
        )
        state = self.make_state(
            head_sha=str(fixture["child_head"]),
            base_sha=self.main0,
            base_branch="main",
            identity=recorded,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertFalse(plan.review_identity_unchanged)
        self.assertIn("code-review:cloud", plan.invalidated_evidence)
        self.assertIn("code-review:deep", plan.invalidated_evidence)
        self.assertIn("finding:F1", plan.invalidated_evidence)
        self.assertIn("shard:b", plan.preserved_evidence)

    def test_safeguards_check_runs_final_integrity_attestations_and_labels_always_invalidated(self) -> None:
        fixture = self.merged_fixture("merge")
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=str(fixture["child_head"]),
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        for key in ALWAYS_INVALIDATED_EVIDENCE:
            self.assertIn(key, plan.invalidated_evidence)
        self.assertIn("attestations:sha-specific", plan.invalidated_evidence)
        self.assertIn("check-runs:external", plan.invalidated_evidence)
        self.assertIn("integrity:final", plan.invalidated_evidence)
        self.assertIn("labels:owner", plan.invalidated_evidence)
        self.assertIn("safeguards:base-dependent", plan.invalidated_evidence)

    def test_shard_evidence_invalidated_when_shard_inputs_change(self) -> None:
        fixture = self.make_stack()
        self.advance_main("shard_extra.txt", "main changed shard input\n")
        landing_sha, target_sha = self.land_parent("merge")
        fixture.update(
            landing=self.make_landing(str(fixture["parent_head"]), landing_sha),
            landing_sha=landing_sha,
            target_sha=target_sha,
        )
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=str(fixture["child_head"]),
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
            shard_paths=["b.txt", "shard_extra.txt"],
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "replay")
        self.assertIn("shard:b", plan.invalidated_evidence)
        self.assertNotIn("shard:b", plan.preserved_evidence)

    def moving_replay_fixture(self) -> tuple[dict[str, object], object, dict[str, object]]:
        fixture = self.make_stack()
        self.advance_main()
        landing_sha, target_sha = self.land_parent("merge")
        fixture.update(
            landing=self.make_landing(str(fixture["parent_head"]), landing_sha),
            landing_sha=landing_sha,
            target_sha=target_sha,
        )
        proof = self.make_proof(
            fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=fixture["landing"],
        )
        state = self.make_state(
            head_sha=str(fixture["child_head"]),
            base_sha=self.main0,
            base_branch="main",
            identity=proof.review_identity,
        )
        plan = self.plan_for(fixture, state, identity=proof.review_identity)
        self.assertEqual(plan.action, "replay")
        self.assertNotEqual(plan.replay_tree_sha, self.tree_sha(str(fixture["child_head"])))
        return fixture, plan, state

    def test_apply_compare_and_swap_mismatch_raises(self) -> None:
        _fixture, plan, state = self.moving_replay_fixture()
        self.write_run_state(state)
        with self.assertRaises(StackRefreshError):
            apply_refresh(
                self.repo,
                RUN_ID,
                plan,
                expected_old_base_sha="0" * 40,
                expected_head_sha=plan.old_head_sha,
                expected_contract_digest=CONTRACT_DIGEST,
            )

    def test_interrupted_push_leaves_marker_second_apply_resumes_and_duplicate_is_noop(self) -> None:
        _fixture, plan, state = self.moving_replay_fixture()
        state["findings"]["F1"]["status"] = "safeguarded"
        state["findings"]["F1"]["safeguard"] = {
            "layer": "layer_4_runtime_test",
            "artifact": "tests/test_f1.py",
            "summary": "base-bound safeguard fixture",
        }
        state["safeguards"] = [{"finding_id": "F1", **state["findings"]["F1"]["safeguard"]}]
        state_path = self.write_run_state(state)
        calls: list[tuple[str, str, str]] = []

        def failing_push(branch: str, new_head: str, expected_old_head: str) -> None:
            calls.append((branch, new_head, expected_old_head))
            on_disk = json.loads(state_path.read_text(encoding="utf-8"))
            self.assertIn("refresh_in_progress", on_disk)
            raise RuntimeError("simulated push failure")

        with self.assertRaisesRegex(RuntimeError, "simulated push failure"):
            apply_refresh(
                self.repo,
                RUN_ID,
                plan,
                expected_old_base_sha=self.main0,
                expected_head_sha=plan.old_head_sha,
                expected_contract_digest=CONTRACT_DIGEST,
                push=failing_push,
                now="2026-11-29T01:00:00Z",
            )
        interrupted = json.loads(state_path.read_text(encoding="utf-8"))
        self.assertIn("refresh_in_progress", interrupted)
        marker = interrupted["refresh_in_progress"]
        self.assertEqual(marker["expected_old_head_sha"], plan.old_head_sha)
        self.assertEqual(marker["replay_tree_sha"], plan.replay_tree_sha)
        self.assertEqual(len(interrupted["history"]), 1)
        entry = interrupted["history"][0]
        self.assertEqual(entry["event"], "stack_refresh")
        self.assertEqual(entry["old_base_ref"], plan.old_base_ref)
        self.assertEqual(entry["old_base_sha"], plan.old_base_sha)
        self.assertEqual(entry["new_base_ref"], plan.new_base_ref)
        self.assertEqual(entry["new_base_sha"], plan.new_base_sha)
        self.assertEqual(entry["old_head_sha"], plan.old_head_sha)
        self.assertEqual(entry["new_head_sha"], marker["new_head_sha"])
        self.assertEqual(entry["action"], plan.action)
        self.assertEqual(entry["replay_tree_sha"], plan.replay_tree_sha)
        self.assertEqual(entry["preserved"], list(plan.preserved_evidence))
        self.assertEqual(entry["invalidated"], list(plan.invalidated_evidence))
        self.assertEqual(entry["at"], "2026-11-29T01:00:00Z")

        def successful_push(branch: str, new_head: str, expected_old_head: str) -> None:
            calls.append((branch, new_head, expected_old_head))

        resumed = apply_refresh(
            self.repo,
            RUN_ID,
            plan,
            expected_old_base_sha=self.main0,
            expected_head_sha=plan.old_head_sha,
            expected_contract_digest=CONTRACT_DIGEST,
            push=successful_push,
        )
        self.assertNotIn("refresh_in_progress", resumed)
        self.assertEqual(len(resumed["history"]), 1)
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[0], calls[1])
        new_head = calls[-1][1]
        self.assertEqual(resumed["head_sha"], new_head)
        self.assertNotEqual(self.tree_sha(new_head), plan.replay_tree_sha)
        self.git("cat-file", "-e", f"{new_head}:.autoloop/runs/{RUN_ID}.json")
        self.assertEqual(self.git("rev-parse", f"{new_head}^1"), plan.new_base_sha)
        revparse_error = subprocess.run(
            ["git", "rev-parse", "--verify", f"{new_head}^2"], cwd=self.repo, capture_output=True, check=False
        )
        self.assertNotEqual(revparse_error.returncode, 0)
        self.assertTrue(resumed["owner_labels_reacquire_after_push"])
        self.assertTrue(resumed["final_integrity_recheck_required"])
        self.assertTrue(resumed["external_check_runs_recollect_required"])
        self.assertTrue(resumed["sha_attestations_reacquire_required"])
        self.assertEqual(resumed["findings"]["F1"]["status"], "closed_needs_safeguard")
        self.assertNotIn("safeguard", resumed["findings"]["F1"])
        self.assertEqual(resumed["status"], "safeguard_pending")
        self.assertEqual(len(resumed["safeguards"]), 1)

        duplicate = apply_refresh(
            self.repo,
            RUN_ID,
            plan,
            expected_old_base_sha=self.main0,
            expected_head_sha=plan.old_head_sha,
            expected_contract_digest=CONTRACT_DIGEST,
            push=successful_push,
        )
        self.assertEqual(len(calls), 2)
        self.assertEqual(len(duplicate["history"]), 1)
        self.assertNotIn("refresh_in_progress", duplicate)

    def test_pending_contract_amendment_refuses_apply(self) -> None:
        _fixture, plan, state = self.moving_replay_fixture()
        state["pending_contract_amendments"] = [
            {"id": "amend-1", "shard": "b", "reason": "pending", "proposed_paths": []}
        ]
        self.write_run_state(state)
        with self.assertRaises(IllegalTransitionError):
            apply_refresh(
                self.repo,
                RUN_ID,
                plan,
                expected_old_base_sha=self.main0,
                expected_head_sha=plan.old_head_sha,
                expected_contract_digest=CONTRACT_DIGEST,
            )

    def test_legacy_refresh_base_behavior_unchanged(self) -> None:
        run_id = "legacy-refresh"
        init_run(self.repo, run_id, "legacy fixture", base_sha=self.main0)
        complete_grill(
            self.repo,
            run_id,
            summary="legacy fixture",
            shards={"a": ["b.txt"]},
        )
        lock_run(self.repo, run_id, base_sha=self.main0)
        checkpoint = self.repo / ".autoloop/runs" / f"{run_id}.json"
        state = json.loads(checkpoint.read_text(encoding="utf-8"))
        shard = state["shards"]["a"]
        shard.update(
            status="passed",
            passed_code_tree_sha256="a" * 64,
            has_passed_individually=True,
            trusted_policy_pass_sha=self.main0,
        )
        state["status"] = "ready_to_merge"
        checkpoint.write_text(json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8")

        new_base = self.advance_main()
        refreshed = refresh_base(self.repo, run_id, new_base_sha=new_base)
        self.assertEqual(refreshed["base_sha"], new_base)
        self.assertEqual(refreshed["status"], "locked")
        shard = refreshed["shards"]["a"]
        self.assertEqual(shard["status"], "locked")
        self.assertIsNone(shard["passed_code_tree_sha256"])
        self.assertFalse(shard["has_passed_individually"])
        self.assertNotIn("trusted_policy_pass_sha", shard)
        self.assertEqual(shard["last_green_sha"], new_base)
        self.assertEqual(refreshed["history"][-1]["event"], "refresh-base")
        self.assertEqual(refreshed["history"][-1]["base_sha"], new_base)


    def test_plan_uses_observed_candidate_head_not_stale_checkpoint_reference(self) -> None:
        _fixture, plan, _state = self.moving_replay_fixture()
        observed = self.git("rev-parse", "HEAD")
        self.assertNotEqual(observed, plan.old_head_sha)
        proof = self.make_proof(
            _fixture,
            live_base_ref="refs/heads/main",
            live_base_sha=self.main0,
            landing=_fixture["landing"],
        )
        replanned = plan_refresh(
            self.repo,
            _state,
            proof,
            landing=_fixture["landing"],
            current_target_ref="refs/heads/main",
            current_target_sha=self.git("rev-parse", "main"),
            candidate_head_sha=observed,
        )
        self.assertEqual(replanned.old_head_sha, observed)

if __name__ == "__main__":
    unittest.main()
