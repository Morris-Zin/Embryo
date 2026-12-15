"""ADR 0010 shard 2 tests: real temporary Git repositories and pure predicates."""

from __future__ import annotations

from functools import cache
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import NamedTuple

TOOLS_DIR = Path(__file__).resolve().parents[1]
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop._test_repo import RepoTemplate
from autoloop.guard import (
    _GIT_BIN,
    GuardError,
    compute_code_tree_sha256,
    contract_sha256,
    format_contract_comment,
    verify_pr_integrity,
)
from autoloop.leases import atomic_write_json
from autoloop.state import (
    complete_grill,
    init_run,
    load_run,
    lock_run,
    record_review,
    submit_for_review,
)
from autoloop.stack_model import (
    STACK_CONTRACT_VERSION,
    Dependency,
    FindingStage,
    FindingStatus,
    ReviewIdentity,
    ScopedChange,
    StackContract,
)
from autoloop.stack_proof import (
    CHECK_BASE_BINDING,
    CHECK_CHECKPOINT_CARDINALITY,
    CHECK_CHECKPOINT_INVENTORY,
    CHECK_DEPENDENCY_LANDED,
    CHECK_DEPENDENCY_PIN,
    CHECK_REVIEW_IDENTITY,
    CHECK_SCOPE,
    ParentLanding,
    StackProofError,
    build_stack_proof,
    compute_scoped_changes,
    compute_stack_code_tree_sha256,
    expected_checkpoint_path,
    inventory_checkpoints,
    predicate_base,
    predicate_checkpoint,
    predicate_review_identity,
    predicate_scope,
    scope_anchor_for_base,
)

SHA_ONE = "1" * 40
SHA_TWO = "2" * 40
SHA_THREE = "3" * 40
DIGEST_ONE = "1" * 64
DIGEST_TWO = "2" * 64


def _git(repo: Path, *args: str, input_text: str | None = None) -> str:
    env = os.environ.copy()
    env.setdefault("GIT_AUTHOR_NAME", "Morris-Zin")
    env.setdefault("GIT_AUTHOR_EMAIL", "morris@example.com")
    env.setdefault("GIT_COMMITTER_NAME", "Morris-Zin")
    env.setdefault("GIT_COMMITTER_EMAIL", "morris@example.com")
    popen_kwargs = {"input": input_text} if input_text is not None else {"stdin": subprocess.DEVNULL}
    proc = subprocess.run(
        [_GIT_BIN, *args],
        cwd=repo,
        capture_output=True,
        check=False,
        text=True,
        env=env,
        **popen_kwargs,
    )
    if proc.returncode != 0:
        raise AssertionError(f"git {' '.join(args)} failed: {proc.stderr or proc.stdout}")
    return proc.stdout.strip()


def _write_lf(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.replace("\r\n", "\n").encode("utf-8"))


def _json_text(obj: dict) -> str:
    return json.dumps(obj, indent=2, sort_keys=True) + "\n"


def _commit_all(repo: Path, message: str) -> str:
    _git(repo, "add", ".")
    _git(repo, "commit", "-m", message)
    return _git(repo, "rev-parse", "HEAD")


class FakeGitHubClient:
    def __init__(
        self,
        comments_by_number: dict[int, list[dict]] | None = None,
        *,
        pr_reviews: list[dict] | None = None,
    ) -> None:
        self._comments = {key: list(value) for key, value in (comments_by_number or {}).items()}
        self._reviews = list(pr_reviews or [])
        self._last_push_checked_head: str | None = None

    def get_pr_events(self, pr_number: int) -> list[dict]:
        return [{"event": "labeled", "label": "autoloop", "actor": "Morris-Zin"}]

    def get_head_push_time(self, pr_number: int, head_sha: str) -> str | None:
        self._last_push_checked_head = head_sha
        return "2026-01-01T00:00:00Z"

    def get_pull_request(self, pr_number: int) -> dict:
        return {
            "number": int(pr_number),
            "head": {"sha": self._last_push_checked_head},
            "labels": [{"name": "autoloop"}],
        }

    def get_issue_comments_graphql(self, number: int) -> list[dict]:
        return list(self._comments.get(int(number), []))

    def get_pr_reviews(self, pr_number: int) -> list[dict]:
        return list(self._reviews)

    def get_pr_commits(self, pr_number: int) -> list[dict]:
        return []

    def find_contract_issue_numbers(self, pr_number: int) -> list[int]:
        return []


class StackShape(NamedTuple):
    repo: RepoTemplate
    main_sha: str
    a_anchor: str
    b_before_merge: str
    a_tip: str
    merge_head: str
    head_b: str


@cache
def _stack_shape() -> StackShape:
    with tempfile.TemporaryDirectory(prefix="autoloop-shape-template-") as temp:
        return _build_stack_shape(Path(temp))


def _build_stack_shape(root: Path) -> StackShape:
    repo = root / "repo"
    repo.mkdir()
    _git(repo, "init", "--template=", "-b", "branch-b")
    _git(repo, "config", "core.autocrlf", "false")
    _git(repo, "config", "gc.auto", "0")

    # Construct the fixture's history without checking out every intermediate tree.
    # Mark 5 is the clean merge of A's later work into B.
    stream = bytearray()

    def line(command: str) -> None:
        stream.extend(command.encode("ascii") + b"\n")

    def data(content: bytes) -> None:
        line(f"data {len(content)}")
        stream.extend(content + b"\n")

    def commit(branch: str, mark: int, message: str, files: dict[str, bytes], *,
               parent: int | None = None, merge: int | None = None) -> None:
        line(f"commit refs/heads/{branch}")
        line(f"mark :{mark}")
        line("committer Morris-Zin <morris@example.com> 1700000000 +0000")
        data(message.encode("ascii"))
        if parent is not None:
            line(f"from :{parent}")
        if merge is not None:
            line(f"merge :{merge}")
        for path, content in files.items():
            line(f"M 100644 inline {path}")
            data(content)
        line("")

    later_edit = {
        "a_later.py": b"def a_later():\n    return 'later'\n",
        "shared.py": b"shared base\nparent edit\n",
    }
    commit("main", 1, "initial main", {
        ".autoloop/config.json": (REPO_ROOT / ".autoloop/config.json").read_bytes(),
        "shared.py": b"shared base\n",
        "README.md": b"# fixture\n",
    })
    commit("branch-a", 2, "A initial code and checkpoint", {
        "a.py": b"def a():\n    return 'a'\n",
        ".autoloop/runs/run-a.json": _json_text({"run_id": "run-a", "issue_number": 17}).encode(),
    }, parent=1)
    commit("branch-b", 3, "B independent code and checkpoint", {
        "b.py": b"def b():\n    return 'b'\n",
        ".autoloop/runs/run-b.json": _json_text({"run_id": "run-b", "issue_number": 10}).encode(),
    }, parent=2)
    commit("branch-a", 4, "A later commit", later_edit, parent=2)
    commit("branch-b", 5, "integrate A into B", later_edit, parent=3, merge=4)
    commit("branch-b", 6, "B edits a file A also edited", {
        "shared.py": b"shared base\nparent edit\nb edit\n",
    }, parent=5)
    line("reset refs/remotes/origin/main")
    line("from :1")
    line("")
    marks_path = root / "marks"
    subprocess.run(
        [_GIT_BIN, "fast-import", "--quiet", f"--export-marks={marks_path}"], cwd=repo,
        input=stream, capture_output=True, check=True,
    )
    _git(repo, "reset", "--hard", "branch-b")
    marks = dict(row.split() for row in marks_path.read_text(encoding="ascii").splitlines())
    return StackShape(RepoTemplate.read(repo), *(marks[f":{number}"] for number in range(1, 7)))


class StackGitShapeTests(unittest.TestCase):
    """The #19 shape: B carries A's checkpoint and merges A's later commit."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self._tmp.name) / "repo"
        shape = _stack_shape()
        shape.repo.copy_to(self.repo)
        self.main_sha = shape.main_sha
        self.a_anchor = shape.a_anchor
        self.b_before_merge = shape.b_before_merge
        self.a_tip = shape.a_tip
        self.merge_head = shape.merge_head
        self.head_b = shape.head_b

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _inventory(self, head: str | None = None):
        return inventory_checkpoints(
            self.repo,
            head or self.head_b,
            run_id="run-b",
            trusted_target_sha=self.main_sha,
            pinned_parent_sha=self.a_tip,
            pinned_parent_run_id="run-a",
        )

    def _commit_worktree(self, message: str) -> str:
        _git(self.repo, "add", ".")
        _git(self.repo, "commit", "-m", message)
        return _git(self.repo, "rev-parse", "HEAD")

    def test_expected_checkpoint_path_matches_state_layout(self) -> None:
        self.assertEqual(expected_checkpoint_path("run-b"), ".autoloop/runs/run-b.json")
        with self.assertRaises(StackProofError):
            expected_checkpoint_path("../run-b")

    def test_clean_inventory_accepts_inherited_parent_checkpoint(self) -> None:
        inventory = self._inventory()
        self.assertTrue(inventory.ok)
        self.assertEqual(inventory.active_path, ".autoloop/runs/run-b.json")
        self.assertIn(".autoloop/runs/run-a.json", inventory.inherited)
        self.assertEqual(inventory.deltas, ())

    def test_tampered_parent_checkpoint_is_delta_naming_trusted_source(self) -> None:
        _write_lf(self.repo / ".autoloop/runs/run-a.json", '{"run_id":"run-a","tampered":true}\n')
        head = self._commit_worktree("tamper inherited checkpoint")
        inventory = self._inventory(head)
        self.assertFalse(inventory.ok)
        self.assertEqual(len(inventory.deltas), 1)
        delta = inventory.deltas[0]
        self.assertEqual(delta.path, ".autoloop/runs/run-a.json")
        self.assertEqual(delta.kind, "modified")
        self.assertEqual(delta.trusted_source, "parent")
        self.assertIsNotNone(delta.expected_oid)

    def test_deleted_parent_checkpoint_is_delta(self) -> None:
        _git(self.repo, "rm", ".autoloop/runs/run-a.json")
        _git(self.repo, "commit", "-m", "delete inherited checkpoint")
        head = _git(self.repo, "rev-parse", "HEAD")
        inventory = self._inventory(head)
        kinds = {delta.kind for delta in inventory.deltas}
        self.assertIn("deleted", kinds)
        delta = next(delta for delta in inventory.deltas if delta.kind == "deleted")
        self.assertEqual(delta.path, ".autoloop/runs/run-a.json")
        self.assertEqual(delta.trusted_source, "parent")

    def test_fabricated_extra_run_file_is_delta(self) -> None:
        _write_lf(self.repo / ".autoloop/runs/run-x.json", '{"run_id":"run-x"}\n')
        head = self._commit_worktree("fabricate checkpoint")
        inventory = self._inventory(head)
        delta = next(delta for delta in inventory.deltas if delta.path == ".autoloop/runs/run-x.json")
        self.assertEqual(delta.kind, "added")
        self.assertIsNone(delta.trusted_source)

    def test_parent_introduced_unauthenticated_checkpoint_is_delta(self) -> None:
        # Codex P1: a declared parent must not smuggle a checkpoint for a run the
        # owner-authenticated stack contract never named.
        _git(self.repo, "checkout", "branch-a")
        _write_lf(self.repo / ".autoloop/runs/fabricated.json", '{"run_id":"fabricated"}\n')
        parent_tip = self._commit_worktree("parent fabricates an unauthenticated checkpoint")
        _git(self.repo, "checkout", "branch-b")
        _git(self.repo, "merge", "--no-ff", "branch-a", "-m", "integrate fabricated parent")
        head = _git(self.repo, "rev-parse", "HEAD")
        inventory = inventory_checkpoints(
            self.repo,
            head,
            run_id="run-b",
            trusted_target_sha=self.main_sha,
            pinned_parent_sha=parent_tip,
            pinned_parent_run_id="run-a",
        )
        self.assertFalse(inventory.ok)
        delta = next(delta for delta in inventory.deltas if delta.path == ".autoloop/runs/fabricated.json")
        self.assertEqual(delta.kind, "added")
        self.assertIn(".autoloop/runs/run-a.json", inventory.inherited)

    def test_parent_only_checkpoint_untrusted_without_declared_parent_run(self) -> None:
        # Fail closed: without an authenticated parent run id no parent-only checkpoint is trusted.
        inventory = inventory_checkpoints(
            self.repo,
            self.head_b,
            run_id="run-b",
            trusted_target_sha=self.main_sha,
            pinned_parent_sha=self.a_tip,
        )
        self.assertFalse(inventory.ok)
        self.assertIn(".autoloop/runs/run-a.json", {delta.path for delta in inventory.deltas})

    def test_symlink_under_runs_is_unsafe_type(self) -> None:
        blob = _git(self.repo, "hash-object", "-w", "--stdin", input_text="run-a.json\n")
        _git(self.repo, "update-index", "--add", "--cacheinfo", f"120000,{blob},.autoloop/runs/link.json")
        _git(self.repo, "commit", "-m", "add symlink checkpoint entry")
        head = _git(self.repo, "rev-parse", "HEAD")
        inventory = self._inventory(head)
        delta = next(delta for delta in inventory.deltas if delta.path == ".autoloop/runs/link.json")
        self.assertEqual(delta.kind, "unsafe_type")

    def test_case_insensitive_collision_is_delta(self) -> None:
        blob = _git(self.repo, "hash-object", "-w", "--stdin", input_text="{}\n")
        _git(self.repo, "update-index", "--add", "--cacheinfo", f"100644,{blob},.autoloop/runs/RUN-A.JSON")
        _git(self.repo, "commit", "-m", "add colliding checkpoint entry")
        head = _git(self.repo, "rev-parse", "HEAD")
        inventory = self._inventory(head)
        self.assertIn("collision", {delta.kind for delta in inventory.deltas})

    def test_target_checkpoint_identity_wins_over_stale_parent_identity(self) -> None:
        _git(self.repo, "checkout", "main")
        _write_lf(
            self.repo / ".autoloop/runs/run-a.json",
            _json_text({"run_id": "run-a", "issue_number": 17, "target_version": 2}),
        )
        target_sha = self._commit_worktree("target advances inherited checkpoint")
        _git(self.repo, "checkout", "branch-b")

        inventory = inventory_checkpoints(
            self.repo,
            self.head_b,
            run_id="run-b",
            trusted_target_sha=target_sha,
            pinned_parent_sha=self.a_tip,
        )
        self.assertFalse(inventory.ok)
        delta = next(delta for delta in inventory.deltas if delta.path == ".autoloop/runs/run-a.json")
        self.assertEqual(delta.kind, "modified")
        self.assertEqual(delta.trusted_source, "target")

    def test_parent_checkpoint_deleted_on_target_must_be_absent_at_head(self) -> None:
        _git(self.repo, "checkout", "-b", "checkpoint-base", self.main_sha)
        _write_lf(self.repo / ".autoloop/runs/run-c.json", _json_text({"run_id": "run-c"}))
        base_with_checkpoint = self._commit_worktree("base has another run checkpoint")

        _git(self.repo, "checkout", "-b", "parent-keeps-checkpoint", base_with_checkpoint)
        _write_lf(self.repo / "parent-c.py", "parent keeps checkpoint\n")
        parent_sha = self._commit_worktree("parent keeps existing checkpoint")

        _git(self.repo, "checkout", "-b", "target-deletes-checkpoint", base_with_checkpoint)
        _git(self.repo, "rm", ".autoloop/runs/run-c.json")
        target_sha = self._commit_worktree("target deletes existing checkpoint")

        _git(self.repo, "checkout", "-b", "candidate-restores-deleted-checkpoint", parent_sha)
        _write_lf(self.repo / ".autoloop/runs/run-b.json", _json_text({"run_id": "run-b"}))
        restored_head = self._commit_worktree("candidate carries parent checkpoint copy")
        inventory = inventory_checkpoints(
            self.repo,
            restored_head,
            run_id="run-b",
            trusted_target_sha=target_sha,
            pinned_parent_sha=parent_sha,
        )
        self.assertFalse(inventory.ok)
        delta = next(delta for delta in inventory.deltas if delta.path == ".autoloop/runs/run-c.json")
        self.assertEqual(delta.kind, "added")
        self.assertEqual(delta.trusted_source, "target")

        _git(self.repo, "rm", ".autoloop/runs/run-c.json")
        absent_head = self._commit_worktree("candidate honors target checkpoint deletion")
        inventory = inventory_checkpoints(
            self.repo,
            absent_head,
            run_id="run-b",
            trusted_target_sha=target_sha,
            pinned_parent_sha=parent_sha,
        )
        self.assertTrue(inventory.ok)

    def _mktree(self, records: list[str]) -> str:
        ordered = sorted(records, key=lambda record: record.split("\t", 1)[1])
        payload = ("\n".join(ordered) + "\n").encode("utf-8")
        proc = subprocess.run(
            [_GIT_BIN, "mktree"],
            cwd=self.repo,
            input=payload,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            raise AssertionError(f"git mktree failed: {proc.stderr.decode('utf-8', errors='replace')}")
        return proc.stdout.decode("ascii").strip()

    def _commit_tree(self, tree: str, parent: str, message: str) -> str:
        return _git(self.repo, "commit-tree", tree, "-p", parent, "-m", message)

    def test_backslash_checkpoint_alias_is_noncanonical_collision(self) -> None:
        blob = _git(self.repo, "hash-object", "-w", "--stdin", input_text="{}\n")
        alias_path = ".autoloop/runs\\extra.json"
        root_records = _git(self.repo, "ls-tree", self.head_b).splitlines()
        autoloop_record = next(record for record in root_records if record.endswith("\t.autoloop"))
        autoloop_meta = autoloop_record.split("\t", 1)[0]
        autoloop_mode, autoloop_type, autoloop_sha = autoloop_meta.split(" ")
        autoloop_records = _git(self.repo, "ls-tree", autoloop_sha).splitlines()
        autoloop_records.append(f"100644 blob {blob}\truns\\extra.json")
        new_autoloop_tree = self._mktree(autoloop_records)
        root_records = [
            f"{autoloop_mode} {autoloop_type} {new_autoloop_tree}\t.autoloop" if record == autoloop_record else record
            for record in root_records
        ]
        new_root_tree = self._mktree(root_records)
        head = self._commit_tree(new_root_tree, self.head_b, "add backslash checkpoint alias")

        inventory = self._inventory(head)
        self.assertFalse(inventory.ok)
        collisions = [delta for delta in inventory.deltas if delta.kind == "collision"]
        self.assertTrue(any(alias_path in delta.path for delta in collisions))
        with self.assertRaises(StackProofError):
            compute_stack_code_tree_sha256(self.repo, head, run_id="run-b", inventory=inventory, scoped_changes=())

    def test_backslash_path_outside_runs_is_rejected(self) -> None:
        blob = _git(self.repo, "hash-object", "-w", "--stdin", input_text="backslash\n")
        alias_path = "dir\\file"
        root_records = _git(self.repo, "ls-tree", self.head_b).splitlines()
        root_records.append(f"100644 blob {blob}\t{alias_path}")
        new_root_tree = self._mktree(root_records)
        head = self._commit_tree(new_root_tree, self.head_b, "add backslash path outside runs")

        inventory = self._inventory(head)
        self.assertFalse(inventory.ok)
        collisions = [delta for delta in inventory.deltas if delta.kind == "collision"]
        self.assertTrue(any(alias_path in delta.path for delta in collisions))
        with self.assertRaises(StackProofError):
            compute_stack_code_tree_sha256(self.repo, head, run_id="run-b", inventory=inventory, scoped_changes=())

    def test_scoped_changes_exclude_parent_only_and_include_same_path_b_edit(self) -> None:
        scoped = compute_scoped_changes(
            self.repo,
            self.a_anchor,
            self.head_b,
            run_id="run-b",
            parent_head_sha=self.a_tip,
        )
        paths = {change.path for change in scoped}
        self.assertIn("b.py", paths)
        self.assertIn("shared.py", paths)
        self.assertNotIn("a_later.py", paths)
        self.assertNotIn(".autoloop/runs/run-b.json", paths)
        self.assertNotIn(".autoloop/runs/run-a.json", paths)

    def test_parent_only_same_path_content_is_not_scoped_without_b_edit(self) -> None:
        scoped = compute_scoped_changes(
            self.repo,
            self.a_anchor,
            self.merge_head,
            run_id="run-b",
            parent_head_sha=self.a_tip,
        )
        paths = {change.path for change in scoped}
        self.assertIn("b.py", paths)
        self.assertNotIn("shared.py", paths)
        self.assertNotIn("a_later.py", paths)

    def test_b_restore_to_integrated_parent_value_remains_scoped(self) -> None:
        _write_lf(self.repo / "shared.py", "shared base\nparent edit\n")
        head = self._commit_worktree("B restores shared file to the integrated parent value")
        scoped = compute_scoped_changes(
            self.repo,
            self.a_tip,
            head,
            run_id="run-b",
            parent_head_sha=self.a_tip,
        )
        paths = {change.path for change in scoped}
        self.assertIn("shared.py", paths)
        self.assertNotIn("a_later.py", paths)

    def test_forged_integration_merge_requires_replay(self) -> None:
        _git(self.repo, "checkout", "-b", "forged-integration", self.b_before_merge)
        _git(self.repo, "merge", "--no-ff", "--no-commit", "branch-a")
        _write_lf(self.repo / "a_later.py", "forged parent content\n")
        _git(self.repo, "add", "a_later.py")
        _git(self.repo, "commit", "-m", "forged integration merge")
        forged_head = _git(self.repo, "rev-parse", "HEAD")
        with self.assertRaisesRegex(StackProofError, "ambiguous attribution: replay required"):
            compute_scoped_changes(
                self.repo,
                self.a_anchor,
                forged_head,
                run_id="run-b",
                parent_head_sha=self.a_tip,
            )

    def test_stack_hash_is_stable_and_distinct_from_legacy_hash(self) -> None:
        inventory = self._inventory()
        scoped = compute_scoped_changes(
            self.repo,
            self.a_anchor,
            self.head_b,
            run_id="run-b",
            parent_head_sha=self.a_tip,
        )
        stack_hash = compute_stack_code_tree_sha256(
            self.repo, self.head_b, run_id="run-b", inventory=inventory, scoped_changes=scoped
        )
        repeated = compute_stack_code_tree_sha256(
            self.repo, self.head_b, run_id="run-b", inventory=inventory, scoped_changes=scoped
        )
        legacy_hash = compute_code_tree_sha256(self.repo, self.head_b, run_id="run-b")
        self.assertEqual(stack_hash, repeated)
        self.assertNotEqual(stack_hash, legacy_hash)
        self.assertRegex(stack_hash, r"^[0-9a-f]{64}$")

    def test_stack_hash_refuses_dirty_inventory(self) -> None:
        _write_lf(self.repo / ".autoloop/runs/run-x.json", '{"run_id":"run-x"}\n')
        head = self._commit_worktree("fabricate checkpoint")
        inventory = self._inventory(head)
        with self.assertRaises(StackProofError):
            compute_stack_code_tree_sha256(self.repo, head, run_id="run-b", inventory=inventory, scoped_changes=())

    def _stack_contract(self) -> StackContract:
        return StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=19,
            run_id="run-b",
            final_target_ref="refs/heads/main",
            parent=Dependency(
                repository="owner/repo",
                pr_number=17,
                reviewed_head_sha=self.a_tip,
                run_id="run-a",
            ),
        )

    def test_build_stack_proof_binds_live_base_anchor_inventory_and_identity(self) -> None:
        contract = self._stack_contract()
        landing = ParentLanding(
            state="merged",
            live_head_sha=self.a_tip,
            merged_head_sha=self.a_tip,
            landing_sha=self.a_tip,
            base_ref="refs/heads/main",
            landed_on_target=True,
        )
        proof = build_stack_proof(
            self.repo,
            contract=contract,
            contract_digest=DIGEST_ONE,
            base_ref="refs/heads/main",
            base_sha=self.main_sha,
            head_sha=self.head_b,
            parent=landing,
        )
        self.assertEqual(proof.live_base.target_ref, "refs/heads/main")
        self.assertEqual(proof.live_base.target_sha, self.main_sha)
        self.assertEqual(proof.scope_anchor.scope_anchor_sha, self.a_tip)
        self.assertEqual(proof.inventory.active_path, ".autoloop/runs/run-b.json")
        self.assertEqual(proof.code_tree_sha256, proof.review_identity.candidate_code_hash)
        self.assertEqual(proof.review_identity.run_id, "run-b")
        self.assertEqual(proof.review_identity.contract_digest, DIGEST_ONE)
        self.assertIn("shared.py", {change.path for change in proof.scoped_changes})

    def test_parentless_scope_anchor_uses_merge_base_when_target_advances(self) -> None:
        feature_head = self.b_before_merge
        _git(self.repo, "checkout", "main")
        _write_lf(self.repo / "docs/release.md", "target-only release note\n")
        target_tip = self._commit_worktree("advance target after feature split")
        contract = StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=19,
            run_id="run-b",
            final_target_ref="refs/heads/main",
            parent=None,
        )

        anchor = scope_anchor_for_base(
            contract,
            base_ref="refs/heads/main",
            base_sha=target_tip,
            head_sha=feature_head,
            repo=self.repo,
        )
        self.assertEqual(anchor, self.main_sha)

    def test_build_stack_proof_returns_sentinel_hash_for_dirty_inventory(self) -> None:
        _write_lf(self.repo / ".autoloop/runs/run-x.json", '{"run_id":"run-x"}\n')
        dirty_head = self._commit_worktree("fabricate checkpoint")
        contract = self._stack_contract()
        proof = build_stack_proof(
            self.repo,
            contract=contract,
            contract_digest=DIGEST_ONE,
            base_ref="refs/heads/main",
            base_sha=self.main_sha,
            head_sha=dirty_head,
            parent=None,
        )
        self.assertFalse(proof.inventory.ok)
        self.assertEqual(proof.code_tree_sha256, "0" * 64)
        findings = predicate_checkpoint(proof.inventory)
        self.assertTrue(any(".autoloop/runs/run-x.json" in finding.repair for finding in findings))


class PredicateTests(unittest.TestCase):
    def test_checkpoint_predicate_ids_stages_and_concrete_repair(self) -> None:
        # Build a minimal inventory value directly; predicate is pure.
        from autoloop.stack_proof import CheckpointDelta, CheckpointInventory

        inv = CheckpointInventory(
            expected_path=".autoloop/runs/run-b.json",
            active_path=None,
            inherited=(),
            deltas=(
                CheckpointDelta(
                    path=".autoloop/runs/run-a.json",
                    kind="modified",
                    observed_oid=SHA_TWO,
                    expected_oid=SHA_ONE,
                    trusted_source="parent",
                ),
            ),
        )
        findings = predicate_checkpoint(inv)
        self.assertEqual([finding.check_id for finding in findings], [CHECK_CHECKPOINT_CARDINALITY, CHECK_CHECKPOINT_INVENTORY])
        self.assertTrue(all(finding.stage == FindingStage.PRE_REVIEW for finding in findings))
        self.assertEqual(findings[0].status, FindingStatus.BLOCK)
        self.assertEqual(findings[1].status, FindingStatus.BLOCK)
        self.assertIn(".autoloop/runs/run-a.json", findings[1].repair)
        self.assertIn(SHA_ONE, findings[1].repair)
        self.assertIn("parent", findings[1].repair)

    def _contract(self) -> StackContract:
        return StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=19,
            run_id="run-b",
            final_target_ref="refs/heads/main",
            parent=Dependency(
                repository="owner/repo",
                pr_number=17,
                reviewed_head_sha=SHA_ONE,
                run_id="run-a",
            ),
        )

    def test_predicate_base_legacy_branch_reproduces_exact_sha_rule(self) -> None:
        passing = predicate_base(
            None,
            pr_base_ref="main",
            pr_base_sha=SHA_ONE,
            run_base_sha=SHA_ONE,
            parent=None,
        )
        self.assertEqual(len(passing), 1)
        self.assertEqual(passing[0].check_id, CHECK_BASE_BINDING)
        self.assertEqual(passing[0].status, FindingStatus.PASS)

        failing = predicate_base(
            None,
            pr_base_ref="main",
            pr_base_sha=SHA_ONE,
            run_base_sha=SHA_TWO,
            parent=None,
        )
        self.assertEqual(failing[0].status, FindingStatus.BLOCK)

    def test_predicate_base_open_parent_is_reviewable_but_merge_pending(self) -> None:
        contract = self._contract()
        parent = ParentLanding(
            state="open",
            live_head_sha=SHA_ONE,
            merged_head_sha=None,
            landing_sha=None,
            base_ref=None,
            landed_on_target=False,
        )
        findings = predicate_base(
            contract,
            pr_base_ref="main",
            pr_base_sha=SHA_TWO,
            run_base_sha=SHA_TWO,
            parent=parent,
        )
        by_id = {finding.check_id: finding for finding in findings}
        self.assertEqual(by_id[CHECK_BASE_BINDING].status, FindingStatus.PASS)
        self.assertEqual(by_id[CHECK_DEPENDENCY_PIN].status, FindingStatus.PASS)
        self.assertEqual(by_id[CHECK_DEPENDENCY_LANDED].status, FindingStatus.PENDING)
        self.assertFalse(by_id[CHECK_DEPENDENCY_LANDED].is_blocking_at(FindingStage.REVIEW))
        self.assertTrue(by_id[CHECK_DEPENDENCY_LANDED].is_blocking_at(FindingStage.MERGE))
        self.assertIn("PR #17", by_id[CHECK_DEPENDENCY_LANDED].repair)
        self.assertIn("autoloop refresh-base run-b --stack", by_id[CHECK_DEPENDENCY_LANDED].repair)

    def test_predicate_base_landing_states(self) -> None:
        contract = self._contract()
        for label, landing_sha in (("merged", SHA_TWO), ("squash", SHA_THREE), ("rebase", "4" * 40)):
            with self.subTest(label=label):
                parent = ParentLanding(
                    state="merged",
                    live_head_sha=SHA_ONE,
                    merged_head_sha=SHA_ONE,
                    landing_sha=landing_sha,
                    base_ref="refs/heads/main",
                    landed_on_target=True,
                )
                findings = predicate_base(
                    contract,
                    pr_base_ref="main",
                    pr_base_sha=SHA_TWO,
                    run_base_sha=SHA_TWO,
                    parent=parent,
                )
                self.assertEqual(
                    {finding.check_id: finding.status for finding in findings}[CHECK_DEPENDENCY_LANDED],
                    FindingStatus.PASS,
                )

        for state in ("closed_unmerged", "repinned", "missing"):
            with self.subTest(state=state):
                parent = ParentLanding(
                    state=state,
                    live_head_sha=SHA_ONE if state != "repinned" else SHA_TWO,
                    merged_head_sha=None,
                    landing_sha=None,
                    base_ref=None,
                    landed_on_target=False,
                )
                findings = predicate_base(
                    contract,
                    pr_base_ref="main",
                    pr_base_sha=SHA_TWO,
                    run_base_sha=SHA_TWO,
                    parent=parent,
                )
                statuses = {finding.check_id: finding.status for finding in findings}
                self.assertEqual(statuses[CHECK_DEPENDENCY_LANDED], FindingStatus.BLOCK)

    def test_predicate_scope_reports_concrete_out_of_scope_path(self) -> None:
        change = ScopedChange(
            path="evil.py",
            old_mode=None,
            new_mode="100644",
            old_oid=None,
            new_oid=SHA_ONE,
        )
        findings = predicate_scope(
            (change,),
            {"shards": {"s1": {"allowed_paths": ["b.py", "shared.py"]}}},
            run_id="run-b",
        )
        self.assertEqual(findings[0].check_id, CHECK_SCOPE)
        self.assertEqual(findings[0].status, FindingStatus.BLOCK)
        self.assertIn("evil.py", findings[0].repair)
        self.assertIn("run-b", findings[0].repair)

    def test_predicate_review_identity_carry_forward_rule(self) -> None:
        current = ReviewIdentity(
            run_id="run-b",
            contract_digest=DIGEST_ONE,
            tree_hash_algorithm="stack-v1",
            candidate_code_hash=DIGEST_TWO,
            scoped_change_digest=DIGEST_ONE,
        )
        same = ReviewIdentity.from_canonical(current.to_canonical())
        self.assertEqual(predicate_review_identity(current, same)[0].status, FindingStatus.PASS)
        missing = predicate_review_identity(current, None)[0]
        self.assertEqual(missing.status, FindingStatus.PENDING)
        self.assertEqual(missing.stage, FindingStage.MERGE)
        self.assertFalse(missing.is_blocking_at(FindingStage.REVIEW))
        self.assertTrue(missing.is_blocking_at(FindingStage.MERGE))
        stale = ReviewIdentity(
            run_id="run-b",
            contract_digest=DIGEST_ONE,
            tree_hash_algorithm="stack-v1",
            candidate_code_hash=DIGEST_ONE,
            scoped_change_digest=DIGEST_ONE,
        )
        finding = predicate_review_identity(current, stale)[0]
        self.assertEqual(finding.check_id, CHECK_REVIEW_IDENTITY)
        self.assertEqual(finding.status, FindingStatus.PENDING)
        self.assertFalse(finding.is_blocking_at(FindingStage.REVIEW))
        self.assertTrue(finding.is_blocking_at(FindingStage.MERGE))
        self.assertIn("fresh review", finding.repair)
        self.assertIn(current.digest(), finding.repair)


class GuardIntegrationTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self._tmp.name) / "repo"
        self.repo.mkdir()
        _git(self.repo, "init", "-b", "main")
        _git(self.repo, "config", "user.name", "Morris-Zin")
        _git(self.repo, "config", "user.email", "morris@example.com")
        _git(self.repo, "config", "core.autocrlf", "false")
        (self.repo / ".autoloop").mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO_ROOT / ".autoloop/config.json", self.repo / ".autoloop/config.json")
        _write_lf(self.repo / "shared.py", "shared base\n")
        self.main_sha = _commit_all(self.repo, "initial main")
        _git(self.repo, "update-ref", "refs/remotes/origin/main", self.main_sha)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _verify(self, head_sha: str, **kwargs) -> dict:
        values = {
            "base_sha": self.main_sha,
            "head_sha": head_sha,
            "pr_number": 19,
            "pr_author": "worker",
            "pr_labels": ["autoloop"],
        }
        values.update(kwargs)
        return verify_pr_integrity(self.repo, **values)

    def _code_hash_cli(self, algorithm: str, run_id: str, rev: str, *, target_sha: str | None = None, parent_sha: str | None = None, scope_anchor_sha: str | None = None, parent_run_id: str | None = None) -> dict:
        cmd = [
            sys.executable,
            str(REPO_ROOT / "tools/autoloop/cli.py"),
            "--repo",
            str(self.repo),
            "code-hash",
            "--algorithm",
            algorithm,
            "--run-id",
            run_id,
            "--rev",
            rev,
        ]
        if target_sha is not None:
            cmd.extend(["--trusted-target-sha", target_sha])
        if parent_sha is not None:
            cmd.extend(["--pinned-parent-sha", parent_sha])
        if parent_run_id is not None:
            cmd.extend(["--pinned-parent-run-id", parent_run_id])
        if scope_anchor_sha is not None:
            cmd.extend(["--scope-anchor-sha", scope_anchor_sha])
        proc = subprocess.run(cmd, capture_output=True, check=False, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr or proc.stdout)
        return json.loads(proc.stdout)

    def test_legacy_contract_still_fails_on_two_checkpoint_number_19_shape(self) -> None:
        _git(self.repo, "checkout", "-b", "legacy-stack")
        _write_lf(self.repo / ".autoloop/runs/run-a.json", '{"run_id":"run-a"}\n')
        _write_lf(self.repo / ".autoloop/runs/run-b.json", '{"run_id":"run-b"}\n')
        head = _commit_all(self.repo, "two checkpoints")
        with self.assertRaisesRegex(GuardError, "exactly one active run checkpoint"):
            self._verify(head)

    def test_legacy_contract_still_fails_on_base_mismatch(self) -> None:
        contracts = Path(self._tmp.name) / "trusted-contracts"
        contracts.mkdir()
        shards = {"s1": {"allowed_paths": ["b.py"], "checks": []}}
        contract = {
            "contract_revision": 1,
            "run_id": "run-l",
            "pr_number": 19,
            "base_branch": "main",
            "shards": shards,
        }
        _write_lf(contracts / "run-l.rev1.json", _json_text(contract))
        _git(self.repo, "checkout", "-b", "legacy-base")
        _write_lf(self.repo / "b.py", "def b():\n    return 1\n")
        run_data = {
            "run_id": "run-l",
            "issue_number": 10,
            "pr_number": 19,
            "contract_revision": 1,
            "contract_sha256": contract_sha256(contract),
            "base_sha": "0" * 40,
            "base_branch": "main",
            "shards": shards,
        }
        _write_lf(self.repo / ".autoloop/runs/run-l.json", _json_text(run_data))
        head = _commit_all(self.repo, "legacy run")
        with self.assertRaisesRegex(GuardError, "base_sha moved or retargeted"):
            self._verify(head, trusted_contracts_dir=contracts)

    def test_stack_contract_preflight_accepts_inherited_checkpoint_and_open_parent(self) -> None:
        _git(self.repo, "checkout", "-b", "branch-a")
        _write_lf(self.repo / "a.py", "def a():\n    return 'a'\n")
        _write_lf(self.repo / ".autoloop/runs/run-a.json", '{"run_id":"run-a"}\n')
        a_tip = _commit_all(self.repo, "A checkpoint")

        _git(self.repo, "checkout", "-b", "branch-b")
        _write_lf(self.repo / "b.py", "def b():\n    return 'b'\n")
        stack = StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=19,
            run_id="run-b",
            final_target_ref="refs/heads/main",
            parent=Dependency(
                repository="owner/repo",
                pr_number=17,
                reviewed_head_sha=a_tip,
                run_id="run-a",
            ),
        )
        shards = {"s1": {"allowed_paths": ["b.py"], "checks": []}}
        contract = {
            "contract_revision": 1,
            "run_id": "run-b",
            "pr_number": 19,
            "base_branch": "main",
            "shards": shards,
            "stack": stack.to_canonical(),
        }
        run_data = {
            "run_id": "run-b",
            "issue_number": 10,
            "pr_number": 19,
            "contract_revision": 1,
            "contract_sha256": contract_sha256(contract),
            "base_sha": self.main_sha,
            "base_branch": "main",
            "shards": shards,
            "oracle_mismatches": {},
            "dropped_shards": [],
        }
        _write_lf(self.repo / ".autoloop/runs/run-b.json", _json_text(run_data))
        head = _commit_all(self.repo, "B checkpoint and code")
        comment = {
            "author": "Morris-Zin",
            "editor": None,
            "lastEditedAt": None,
            "body": format_contract_comment(contract),
        }
        client = FakeGitHubClient({10: [comment]})
        parent = ParentLanding(
            state="open",
            live_head_sha=a_tip,
            merged_head_sha=None,
            landing_sha=None,
            base_ref=None,
            landed_on_target=False,
        )
        result = self._verify(
            head,
            github_client=client,
            mode="preflight",
            base_branch="main",
            parent_landing=parent,
        )
        self.assertEqual(result["verdict"], "enrolled-preflight")
        self.assertEqual(result["run_id"], "run-b")
        self.assertEqual(result["tree_hash_algorithm"], "stack-v1")
        self.assertEqual(result["pinned_parent_sha"], a_tip)
        self.assertNotEqual(result["code_tree_sha256"], compute_code_tree_sha256(self.repo, head, run_id="run-b"))

        legacy = self._code_hash_cli("legacy", "run-b", head)
        self.assertEqual(legacy["sha256"], compute_code_tree_sha256(self.repo, head, run_id="run-b"))
        self.assertEqual(legacy["algorithm"], "legacy")
        stacked = self._code_hash_cli(
            "stack-v1",
            "run-b",
            head,
            target_sha=self.main_sha,
            parent_sha=a_tip,
            scope_anchor_sha=result["scope_anchor_sha"],
            parent_run_id=result["pinned_parent_run_id"],
        )
        self.assertEqual(result["pinned_parent_run_id"], "run-a")
        self.assertEqual(stacked["sha256"], result["code_tree_sha256"])
        self.assertEqual(stacked["algorithm"], "stack-v1")

    def test_stack_preflight_rejects_literal_origin_base_branch_spoof(self) -> None:
        contracts = Path(self._tmp.name) / "trusted-contracts-spoof"
        contracts.mkdir()
        _git(self.repo, "checkout", "-b", "literal-spoof-base")
        _write_lf(self.repo / "shared.py", "shared base\nwrong-branch-only\n")
        wrong_base = _commit_all(self.repo, "distinct branch literally named origin/main")
        _git(self.repo, "update-ref", "refs/heads/origin/main", wrong_base)

        _git(self.repo, "checkout", "-b", "spoofed-candidate", wrong_base)
        stack = StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=19,
            run_id="run-s",
            final_target_ref="refs/heads/main",
            parent=None,
        )
        shards = {"s1": {"allowed_paths": ["b.py"], "checks": []}}
        contract = {
            "contract_revision": 1,
            "run_id": "run-s",
            "pr_number": 19,
            "base_branch": "main",
            "shards": shards,
            "stack": stack.to_canonical(),
        }
        _write_lf(contracts / "run-s.rev1.json", _json_text(contract))
        run_data = {
            "run_id": "run-s",
            "issue_number": 10,
            "pr_number": 19,
            "contract_revision": 1,
            "contract_sha256": contract_sha256(contract),
            "base_sha": wrong_base,
            "base_branch": "main",
            "shards": shards,
            "oracle_mismatches": {},
            "dropped_shards": [],
        }
        _write_lf(self.repo / "b.py", "def b():\n    return 'b'\n")
        _write_lf(self.repo / ".autoloop/runs/run-s.json", _json_text(run_data))
        head = _commit_all(self.repo, "candidate on the literal origin/main branch")

        with self.assertRaisesRegex(GuardError, r"base\.binding"):
            self._verify(
                head,
                base_sha=wrong_base,
                base_branch="origin/main",
                main_ref="refs/remotes/origin/main",
                trusted_contracts_dir=contracts,
                mode="preflight",
            )

    def test_legacy_empty_or_null_base_branch_is_rejected_like_origin_main(self) -> None:
        for index, value in enumerate(("", None)):
            with self.subTest(base_branch=value):
                contracts = Path(self._tmp.name) / f"trusted-contracts-legacy-{index}"
                contracts.mkdir()
                shards = {"s1": {"allowed_paths": ["b.py"], "checks": []}}
                contract = {
                    "contract_revision": 1,
                    "run_id": "run-l",
                    "pr_number": 19,
                    "base_branch": "main",
                    "shards": shards,
                }
                _write_lf(contracts / "run-l.rev1.json", _json_text(contract))
                _git(self.repo, "checkout", "main")
                _git(self.repo, "checkout", "-b", f"legacy-base-branch-{index}")
                _write_lf(self.repo / "b.py", "def b():\n    return 1\n")
                run_data = {
                    "run_id": "run-l",
                    "issue_number": 10,
                    "pr_number": 19,
                    "contract_revision": 1,
                    "contract_sha256": contract_sha256(contract),
                    "base_sha": self.main_sha,
                    "base_branch": value,
                    "shards": shards,
                }
                _write_lf(self.repo / ".autoloop/runs/run-l.json", _json_text(run_data))
                head = _commit_all(self.repo, "legacy run with invalid base branch")
                with self.assertRaises(GuardError) as raised:
                    self._verify(head, trusted_contracts_dir=contracts, mode="preflight")
                self.assertEqual(
                    str(raised.exception),
                    "base_branch moved or retargeted: publish the updated FrozenContractV1",
                )

    def test_finalize_requires_fresh_review_when_scoped_old_oid_changes(self) -> None:
        run_id = "run-del"
        checkpoint_path = f".autoloop/runs/{run_id}.json"
        _write_lf(self.repo / "f.py", "version one\n")
        main_v1 = _commit_all(self.repo, "add reviewed deletion victim")
        _git(self.repo, "update-ref", "refs/remotes/origin/main", main_v1)

        _git(self.repo, "checkout", "-b", "delete-f")
        stack = StackContract(
            version=STACK_CONTRACT_VERSION,
            repository="owner/repo",
            pr_number=19,
            run_id=run_id,
            final_target_ref="refs/heads/main",
            parent=None,
        )
        init_run(
            self.repo,
            run_id,
            "delete f",
            issue_number=10,
            pr_number=19,
            base_sha=main_v1,
            cloud_review=True,
            deep_review=True,
        )
        complete_grill(self.repo, run_id, summary="delete f", shards={"s1": ["f.py"]})
        lock_run(self.repo, run_id, stack=stack.to_canonical())
        _git(self.repo, "rm", "f.py")
        _git(self.repo, "add", checkpoint_path)
        _git(self.repo, "commit", "-m", "delete f and record checkpoint")
        reviewed_head = _git(self.repo, "rev-parse", "HEAD")

        contract = json.loads((self.repo / ".autoloop/trusted-contracts" / f"{run_id}.json").read_text(encoding="utf-8"))
        contract_digest = contract_sha256(contract)
        old_proof = build_stack_proof(
            self.repo,
            contract=stack,
            contract_digest=contract_digest,
            base_ref="refs/heads/main",
            base_sha=main_v1,
            head_sha=reviewed_head,
            parent=None,
        )

        state = load_run(self.repo, run_id)
        shard = state["shards"]["s1"]
        shard["status"] = "passed"
        shard["has_passed_individually"] = True
        shard["last_green_sha"] = reviewed_head
        shard["passed_code_tree_sha256"] = old_proof.code_tree_sha256
        state["status"] = "gate_passed"
        state["head_sha"] = reviewed_head
        atomic_write_json(self.repo / checkpoint_path, state)
        submit_for_review(self.repo, run_id, review_identity=old_proof.review_identity.to_canonical())
        record_review(
            self.repo,
            run_id,
            stage="cloud",
            verdict="pass",
            reviewer="cloud-bot",
            code_tree_sha256=old_proof.code_tree_sha256,
        )
        record_review(
            self.repo,
            run_id,
            stage="deep",
            verdict="pass",
            reviewer="deep-bot",
            code_tree_sha256=old_proof.code_tree_sha256,
        )
        self.assertEqual(load_run(self.repo, run_id)["status"], "ready_to_merge")
        checkpoint_bytes = (self.repo / checkpoint_path).read_bytes()
        _git(self.repo, "add", checkpoint_path)
        _git(self.repo, "commit", "-m", "record reviews bound to the original deletion identity")

        _git(self.repo, "checkout", "main")
        _write_lf(self.repo / "f.py", "version two\n")
        _git(self.repo, "add", "f.py")
        _git(self.repo, "commit", "-m", "main updates f to version two")
        main_v2 = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "update-ref", "refs/remotes/origin/main", main_v2)

        _git(self.repo, "checkout", "-b", "delete-f-replayed", main_v2)
        _git(self.repo, "rm", "f.py")
        (self.repo / checkpoint_path).parent.mkdir(parents=True, exist_ok=True)
        (self.repo / checkpoint_path).write_bytes(checkpoint_bytes)
        replayed_state = json.loads(checkpoint_bytes.decode("utf-8"))
        replayed_state["base_sha"] = main_v2
        atomic_write_json(self.repo / checkpoint_path, replayed_state)
        _git(self.repo, "add", checkpoint_path)
        _git(self.repo, "commit", "-m", "replay deletion onto updated main")
        final_head = _git(self.repo, "rev-parse", "HEAD")

        final_proof = build_stack_proof(
            self.repo,
            contract=stack,
            contract_digest=contract_digest,
            base_ref="refs/heads/main",
            base_sha=main_v2,
            head_sha=final_head,
            parent=None,
        )
        self.assertEqual(final_proof.code_tree_sha256, old_proof.code_tree_sha256)
        self.assertNotEqual(final_proof.review_identity.digest(), old_proof.review_identity.digest())

        owner_comment = {
            "author": "Morris-Zin",
            "editor": None,
            "lastEditedAt": None,
            "body": format_contract_comment(contract),
        }
        client = FakeGitHubClient(
            {10: [owner_comment]},
            pr_reviews=[{"user": "Morris-Zin", "state": "APPROVED", "commit_id": final_head}],
        )

        def finalize(head_sha: str) -> dict:
            return self._verify(
                head_sha,
                base_sha=main_v2,
                base_branch="main",
                github_client=client,
                mode="finalize",
                candidate_checks_result="success",
                trusted_shard_results={"s1": final_proof.code_tree_sha256},
            )

        with self.assertRaisesRegex(GuardError, r"review\.identity.*fresh review"):
            finalize(final_head)

        recovery_state = load_run(self.repo, run_id)
        recovery_state["status"] = "gate_passed"
        atomic_write_json(self.repo / checkpoint_path, recovery_state)
        submit_for_review(self.repo, run_id, review_identity=final_proof.review_identity.to_canonical())
        record_review(
            self.repo,
            run_id,
            stage="cloud",
            verdict="pass",
            reviewer="cloud-bot",
            code_tree_sha256=final_proof.code_tree_sha256,
        )
        record_review(
            self.repo,
            run_id,
            stage="deep",
            verdict="pass",
            reviewer="deep-bot",
            code_tree_sha256=final_proof.code_tree_sha256,
        )
        _git(self.repo, "add", checkpoint_path)
        _git(self.repo, "commit", "-m", "record fresh review identity")
        fresh_head = _git(self.repo, "rev-parse", "HEAD")
        client._reviews = [{"user": "Morris-Zin", "state": "APPROVED", "commit_id": fresh_head}]
        finalized = finalize(fresh_head)
        self.assertEqual(finalized["verdict"], "enrolled-pass")

    def test_shard_workflow_recomputes_with_preflight_algorithm_and_trusted_cli(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/autoloop-gate.yml").read_text(encoding="utf-8")
        self.assertIn("tree_hash_algorithm: ${{ steps.gate.outputs.tree_hash_algorithm }}", workflow)
        self.assertIn("TREE_HASH_ALGORITHM: ${{ needs.autoloop-preflight.outputs.tree_hash_algorithm }}", workflow)
        self.assertIn("PINNED_PARENT_SHA: ${{ needs.autoloop-preflight.outputs.pinned_parent_sha }}", workflow)
        self.assertIn("scope_anchor_sha: ${{ steps.gate.outputs.scope_anchor_sha }}", workflow)
        self.assertIn("SCOPE_ANCHOR_SHA: ${{ needs.autoloop-preflight.outputs.scope_anchor_sha }}", workflow)
        self.assertIn("path: trusted-tools", workflow)
        self.assertIn("trusted-tools/tools/autoloop/cli.py", workflow)
        self.assertIn('"code-hash",', workflow)
        self.assertIn('"--pinned-parent-sha", pinned_parent_sha', workflow)
        self.assertIn('"--scope-anchor-sha", scope_anchor_sha', workflow)
        self.assertIn("legacy_rollout_fallback = not algorithm", workflow)
        self.assertIn('algorithm = "legacy"', workflow)
        self.assertIn('if legacy_rollout_fallback:', workflow)
        self.assertIn('candidate = Path("candidate-repo").resolve()', workflow)
        self.assertIn("compute_code_tree_sha256(candidate, head_sha, run_id=run_id)", workflow)
        self.assertIn('print(f"ERROR: unsupported tree hash algorithm {algorithm!r}"', workflow)
        self.assertNotIn("def is_meta(p: str) -> bool:", workflow)


if __name__ == "__main__":
    unittest.main()
