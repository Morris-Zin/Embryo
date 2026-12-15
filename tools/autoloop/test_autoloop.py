"""Comprehensive V3 acceptance test suite for /autoloop (Issue #10 section 5)."""

from __future__ import annotations

import base64
from contextlib import redirect_stderr, redirect_stdout
from functools import cache
import hashlib
import io
import itertools
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[1]
REPO_ROOT = TOOLS_DIR.parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop import (
    EXIT_ILLEGAL_TRANSITION,
    EXIT_LEASE_CONFLICT,
    EXIT_POLICY_OR_INTEGRITY,
    EXIT_UNSAFE_ROLLBACK,
)
from autoloop._test_repo import RepoTemplate
from autoloop.cli import (
    CommitStatusReporter,
    INTEGRITY_FAILURE_STATUS_DESCRIPTION,
    INTEGRITY_SUCCESS_STATUS_DESCRIPTION,
    LABEL_RETRACTION_STATUS_DESCRIPTION,
    cmd_bootstrap_repo,
    cmd_sync_skill,
    main as cli_main,
    recover_integrity_status,
)
from autoloop.check_tools import doctor
from autoloop.failures import normalize_failure
from autoloop.guard import (
    _GIT_BIN,
    GitHubAPIClient,
    GraphQLNotFoundError,
    GuardError,
    UnsafeRollbackError,
    _verify_safeguard_artifact,
    assert_clean_worktree_for_check,
    assert_clean_worktree_for_rollback,
    assert_safe_local_path,
    check_governed_lf_and_bom,
    check_tree_modes,
    compute_code_tree_sha256,
    contract_sha256,
    detect_case_collisions,
    format_contract_comment,
    git_read_tree_blobs,
    git_rev_parse,
    glob_match,
    is_framework_metadata_path,
    parse_latest_owner_contract,
    verify_pr_integrity,
    verify_untampered,
)
from autoloop.leases import (
    LeaseConflictError,
    LeaseError,
    WIN_ERROR_ACCESS_DENIED,
    WIN_WAIT_TIMEOUT,
    acquire_lease,
    acquire_mutex,
    default_lock_dir,
    is_pid_alive,
    read_lease,
    release_lease,
    renew_lease,
    resource_key_hash,
    resource_lease_key,
    resource_lock_dir,
)
from autoloop.lessons import globs_overlap
from autoloop.routing import attempt_log_path
from autoloop.stack_model import Dependency, ReviewIdentity, StackContract
from autoloop.state import (
    IllegalTransitionError,
    _build_frozen_contract,
    apply_replan,
    bind_pr,
    complete_grill,
    human_resolve,
    init_run,
    load_run,
    lock_run,
    log_dead_end,
    publish_contract,
    record_all_shards_pass,
    record_check_timings,
    record_finding,
    record_review,
    record_safeguard,
    record_shard_pass,
    refresh_base,
    request_contract_change,
    resolve_contract_change,
    resolve_finding,
    resume_run,
    retry_shard,
    start_shard,
    submit_for_review,
)
from autoloop.static_rules import evaluate_file_map, lint_repo, load_rules_from_dir, load_working_tree_file_map


def load_tests(loader, tests, pattern):
    # unittest-parallel queues test-level jobs in discovery order. Start the
    # long CLI workflows early so their tail overlaps the smaller scenarios.
    long_workflows = {
        "test_shards_run_trusted_tools_and_only_promote_individual_passes",
        "test_cli_multi_shard_worktree_clean_check_all_shards_safeguard_and_refresh_base",
        "test_round2_integrated_rollback",
        "test_drop_unused_shard_revises_contract_and_releases_scope",
        "test_two_shard_concurrent_run_checkpoint_stability_invalidation_and_deletion",
    }
    early = unittest.TestSuite()
    remaining = unittest.TestSuite()
    for suite in tests:
        rest = unittest.TestSuite()
        for test in suite:
            if test.id().rsplit(".", 1)[-1] in long_workflows:
                early.addTest(unittest.TestSuite([test]))
            else:
                rest.addTest(test)
        remaining.addTest(rest)
    return unittest.TestSuite([early, remaining])


def _git(repo: Path, *args: str, env_extra: dict[str, str] | None = None) -> str:
    env = os.environ.copy()
    env.setdefault("GIT_AUTHOR_NAME", "Morris-Zin")
    env.setdefault("GIT_AUTHOR_EMAIL", "morris@example.com")
    env.setdefault("GIT_COMMITTER_NAME", "Morris-Zin")
    env.setdefault("GIT_COMMITTER_EMAIL", "morris@example.com")
    if env_extra:
        env.update(env_extra)
    proc = subprocess.run(
        [_GIT_BIN, *args],
        cwd=repo,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    if proc.returncode != 0:
        raise AssertionError(f"git {' '.join(args)} failed: {proc.stderr or proc.stdout}")
    return proc.stdout.strip()


def _write_lf(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.replace("\r\n", "\n").encode("utf-8"))


class FakeGitHubClient:
    """Offline in-memory mock matching GitHubAPIClient protocol."""

    def __init__(
        self,
        *,
        pr_events: list[dict] | None = None,
        pushed_at: str | None = None,
        comments_by_number: dict[int, list[dict]] | None = None,
        pr_reviews: list[dict] | None = None,
        pr_commits: list[dict] | None = None,
        commit_lookup: dict[str, dict] | None = None,
        review_threads: list[dict] | None = None,
        check_runs: dict[str, list[dict]] | None = None,
        contract_issue_numbers: list[int] | None = None,
        forbid_check_runs: bool = False,
        live_head_sha: str | None = None,
        live_labels: list[str] | None = None,
    ) -> None:
        self._events = list(pr_events or [])
        self._pushed_at = pushed_at
        self._comments = {k: list(v) for k, v in (comments_by_number or {}).items()}
        self._reviews = list(pr_reviews or [])
        self._commits = list(pr_commits or [])
        self._commit_lookup = dict(commit_lookup or {})
        self._review_threads = list(review_threads or [])
        self._check_runs = dict(check_runs or {})
        self._contract_issue_numbers = list(contract_issue_numbers or [])
        self._forbid_check_runs = bool(forbid_check_runs)
        self._live_head_sha = live_head_sha
        self._live_labels = list(live_labels) if live_labels is not None else None
        self._last_push_checked_head: str | None = None

    def get_head_push_time(self, pr_number: int, head_sha: str) -> str | None:
        self._last_push_checked_head = head_sha
        return self._pushed_at

    def get_pull_request(self, pr_number: int) -> dict:
        labels = self._live_labels
        if labels is None:
            present: set[str] = set()
            for event in self._events:
                label = event.get("label")
                if not label:
                    continue
                if event.get("event") == "labeled":
                    present.add(label)
                elif event.get("event") == "unlabeled":
                    present.discard(label)
            labels = sorted(present)
        return {
            "number": int(pr_number),
            "head": {"sha": self._live_head_sha or self._last_push_checked_head},
            "labels": [{"name": label} for label in labels],
        }

    def get_pr_events(self, pr_number: int) -> list[dict]:
        return list(self._events)

    def get_issue_comments_graphql(self, issue_or_pr_number: int) -> list[dict]:
        return list(self._comments.get(int(issue_or_pr_number), []))

    def get_pr_reviews(self, pr_number: int) -> list[dict]:
        return list(self._reviews)

    def get_pr_commits(self, pr_number: int) -> list[dict]:
        return list(self._commits)

    def get_commit(self, sha: str) -> dict | None:
        if sha in self._commit_lookup:
            return self._commit_lookup[sha]
        for c in self._commits:
            if c.get("sha") == sha:
                return c
        return None

    def get_pr_review_threads(self, pr_number: int) -> list[dict]:
        return list(self._review_threads)

    def find_contract_issue_numbers(self, pr_number: int) -> list[int]:
        return list(self._contract_issue_numbers)

    def get_check_runs(self, ref: str) -> list[dict]:
        if self._forbid_check_runs:
            raise GuardError("403 Resource not accessible by integration (checks:read absent)")
        return list(self._check_runs.get(ref, []))


class RecoveryGitHubClient:
    def __init__(
        self,
        head_sha: str,
        *,
        conclusion: str = "success",
        latch_time: str = "2026-01-01T00:00:00Z",
        latch_description: str | None = None,
        statuses: list[dict] | None = None,
        prs: dict[int, dict] | None = None,
        run_pull_numbers: tuple[int, ...] = (55,),
        branch_pull_numbers: tuple[int, ...] = (),
        commit_pull_numbers: tuple[int, ...] = (55,),
        workflow_run_overrides: dict | None = None,
        workflow_overrides: dict | None = None,
        job_overrides: dict | None = None,
        head_repo_full_name: str = "Morris-Zin/Embryo",
        head_branch: str = "feature",
        head_workflow_blob_sha: str = "d" * 40,
    ) -> None:
        self.head_sha = head_sha
        self.conclusion = conclusion
        self.latch_time = latch_time
        self.latch_description = latch_description
        self.statuses = list(statuses) if statuses is not None else None
        self.prs = prs or {55: {"state": "open", "sha": head_sha}}
        self.run_pull_numbers = run_pull_numbers
        self.branch_pull_numbers = branch_pull_numbers
        self.commit_pull_numbers = commit_pull_numbers
        self.workflow_run_overrides = dict(workflow_run_overrides or {})
        self.workflow_overrides = dict(workflow_overrides or {})
        self.job_overrides = dict(job_overrides or {})
        self.head_repo_full_name = head_repo_full_name
        self.head_branch = head_branch
        self.head_workflow_blob_sha = head_workflow_blob_sha
        self.events: list[dict] = []
        self.writes: list[tuple[str, str, str]] = []
        self.after_success = None

    def get_contents_blob_sha(self, path: str, ref: str) -> str:
        if path != ".github/workflows/autoloop-gate.yml":
            raise AssertionError(f"unexpected contents path {path}")
        if ref == "main":
            return "d" * 40
        if ref == "refs/pull/55/head":
            return self.head_workflow_blob_sha
        raise AssertionError(f"unexpected contents ref {ref}")

    def get_workflow_run(self, run_id: int) -> dict:
        run = {
            "id": run_id,
            "head_sha": self.head_sha,
            "path": ".github/workflows/autoloop-gate.yml",
            "workflow_id": 501,
            "head_branch": self.head_branch,
            "head_repository": {"full_name": self.head_repo_full_name},
            "display_title": "Autoloop Gate PR #55",
            "created_at": "2026-01-01T00:05:00Z",
            "run_started_at": "2026-01-01T00:05:00Z",
            "pull_requests": [{"number": number} for number in self.run_pull_numbers],
        }
        run.update(self.workflow_run_overrides)
        return run

    def get_workflow(self, workflow_id: int) -> dict:
        workflow = {
            "id": workflow_id,
            "path": ".github/workflows/autoloop-gate.yml",
            "name": "Autoloop Gate",
        }
        workflow.update(self.workflow_overrides)
        return workflow

    def get_workflow_run_jobs(self, run_id: int) -> list[dict]:
        job = {
            "name": "autoloop-integrity",
            "conclusion": self.conclusion,
            "started_at": "2026-01-01T00:09:00Z",
            "completed_at": "2026-01-01T00:10:00Z",
        }
        job.update(self.job_overrides)
        return [job]

    def get_pulls_for_head(self, owner: str, branch: str, *, state: str = "open") -> list[dict]:
        del owner, branch
        pulls = [
            {"number": number, "state": self.prs.get(number, {}).get("state", "open")}
            for number in self.branch_pull_numbers
        ]
        if state == "all":
            return pulls
        return [item for item in pulls if item["state"] == state]

    def get_commit_pulls(self, sha: str) -> list[dict]:
        del sha
        return [
            {"number": number, "state": self.prs.get(number, {}).get("state", "open")}
            for number in self.commit_pull_numbers
        ]

    def get_pull_request(self, pr_number: int) -> dict:
        spec = self.prs.get(pr_number, {})
        labels = spec.get("labels", ["owner-approved"])
        return {
            "number": pr_number,
            "state": spec.get("state", "open"),
            "head": {
                "sha": spec.get("sha", self.head_sha),
                "ref": spec.get("ref", self.head_branch),
                "repo": {"full_name": spec.get("repo_full_name", self.head_repo_full_name)},
            },
            "labels": [{"name": label} for label in labels],
            "created_at": spec.get("created_at", "2026-01-01T00:00:00Z"),
        }

    def get_pr_events(self, pr_number: int) -> list[dict]:
        del pr_number
        return list(self.events)

    def get_commit_statuses(self, sha: str, context: str) -> list[dict]:
        del sha
        if self.statuses is not None:
            return [item for item in self.statuses if item.get("context", context) == context]
        return [self.get_latest_commit_status(self.head_sha, context)]

    def get_latest_commit_status(self, sha: str, context: str) -> dict:
        del sha
        if self.statuses:
            for item in self.statuses:
                if item.get("context", context) == context:
                    return item
        status = {"context": context, "state": "failure", "created_at": self.latch_time}
        if self.latch_description is not None:
            status["description"] = self.latch_description
        return status

    def create_commit_status(self, sha: str, *, state: str, context: str, description: str) -> None:
        del description
        self.writes.append((sha, state, context))
        if state == "success" and self.after_success is not None:
            self.after_success(self)


@cache
def _get_template_repo() -> tuple[RepoTemplate, str]:
    with tempfile.TemporaryDirectory(prefix="autoloop-tpl-") as base_tmp:
        return _build_template_repo(Path(base_tmp))


def _build_template_repo(repo: Path) -> tuple[RepoTemplate, str]:
    _git(repo, "init", "--template=", "-b", "main")
    # This short-lived repository does not need a maintenance subprocess after
    # each commit. Keep the settings in the copied fixture's local config.
    with (repo / ".git/config").open("ab") as config_file:
        config_file.write(
            b"\n[user]\n\tname = Morris-Zin\n\temail = morris@example.com\n"
            b"[core]\n\tautocrlf = false\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n"
        )

    # Copy the source bytes. DrvFS can report every source file as executable,
    # but RepoTemplate restores these data files without execute bits.
    shutil.copyfile(REPO_ROOT / ".gitignore", repo / ".gitignore")
    config = json.loads((REPO_ROOT / ".autoloop/config.json").read_text(encoding="utf-8"))
    config.pop("verification", None)  # Replay checks from historical v1 base snapshots.
    _write_lf(_ensure_parent(repo / ".autoloop/config.json"), json.dumps(config) + "\n")
    shutil.copyfile(REPO_ROOT / ".autoloop/rules/embryo_core.py", _ensure_parent(repo / ".autoloop/rules/embryo_core.py"))
    shutil.copyfile(REPO_ROOT / "tools/autoloop/skill/SKILL.md", _ensure_parent(repo / "tools/autoloop/skill/SKILL.md"))
    for name in ("__init__.py", "guard.py", "static_rules.py"):
        shutil.copyfile(REPO_ROOT / "tools/autoloop" / name, repo / "tools/autoloop" / name)
    shutil.copyfile(REPO_ROOT / ".devin/skills/autoloop/SKILL.md", _ensure_parent(repo / ".devin/skills/autoloop/SKILL.md"))
    _write_lf(repo / "README.md", "# Demo Repo\n")
    _write_lf(repo / "docs/guide.md", "initial guide\n")
    _write_lf(repo / "src/a.py", "def a():\n    return 1\n")
    _write_lf(repo / "src/b.py", "def b():\n    return 2\n")
    _write_lf(repo / "AGENTS.md", "## Rules\n")
    _git(repo, "add", ".")
    _git(repo, "commit", "-m", "initial commit")
    # Create origin/main ref pointing at initial main
    main_sha = _git(repo, "rev-parse", "HEAD")
    _git(repo, "update-ref", "refs/remotes/origin/main", main_sha)
    return RepoTemplate.read(repo), main_sha


def _create_temp_repo(tmp_dir: Path) -> Path:
    template, _ = _get_template_repo()
    return template.copy_to(tmp_dir / "repo")


def _template_main_sha() -> str:
    _, main_sha = _get_template_repo()
    return main_sha


def _ensure_parent(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    return path


class TestScenario1OrdinaryDocsAndPolicyGuard(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = _create_temp_repo(Path(self._tmp.name))
        self.main_sha = _template_main_sha()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_ordinary_docs_pr_fast_non_enrolled_pass(self) -> None:
        _git(self.repo, "checkout", "-b", "docs-edit")
        _write_lf(self.repo / "docs/guide.md", "updated guide\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "docs update")
        head_sha = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        start = time.monotonic()
        res = verify_pr_integrity(
            self.repo,
            base_sha=self.main_sha,
            head_sha=head_sha,
            pr_number=101,
            pr_author="external-contributor",
            pr_labels=[],
            github_client=FakeGitHubClient(),
        )
        elapsed = time.monotonic() - start
        self.assertEqual(res["verdict"], "non-enrolled-pass")
        self.assertFalse(res["enrolled"])
        self.assertLess(elapsed, 2.0)

    def test_trusted_base_with_literal_backslash_path_fails_closed(self) -> None:
        blob = _git(self.repo, "rev-parse", f"{self.main_sha}:README.md")
        records = _git(self.repo, "ls-tree", self.main_sha).splitlines()
        docs_index = next(index for index, record in enumerate(records) if record.endswith("\tdocs"))
        records.insert(docs_index, f"100644 blob {blob}\tdir\\file")
        proc = subprocess.run(
            [_GIT_BIN, "mktree"], cwd=self.repo, input="\n".join(records) + "\n",
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        tree = proc.stdout.strip()
        base = _git(self.repo, "commit-tree", tree, "-p", self.main_sha, "-m", "trusted base with backslash path")
        head = _git(self.repo, "commit-tree", tree, "-p", base, "-m", "candidate")

        with self.assertRaisesRegex(GuardError, "noncanonical path"):
            verify_pr_integrity(
                self.repo,
                base_sha=base,
                head_sha=head,
                pr_number=103,
                pr_author="external-contributor",
                pr_labels=[],
                github_client=FakeGitHubClient(),
            )

    def test_unauthorized_bot_policy_edit_rejected_and_owner_override_verified(self) -> None:
        _git(self.repo, "checkout", "-b", "bot-policy")
        _write_lf(self.repo / "AGENTS.md", "## Rules\nmodified by bot\n")
        _git(self.repo, "add", "AGENTS.md")
        _git(
            self.repo,
            "commit",
            "-m",
            "bot edits AGENTS.md",
            env_extra={
                "GIT_AUTHOR_NAME": "dependabot[bot]",
                "GIT_AUTHOR_EMAIL": "dependabot[bot]@users.noreply.github.com",
            },
        )
        head_sha = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        # Even if PR author is owner, bot commit touching policy path is rejected without explicit approval!
        with self.assertRaises(GuardError) as ctx:
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=head_sha,
                pr_number=102,
                pr_author="Morris-Zin",
                pr_labels=[],
                github_client=FakeGitHubClient(),
            )
        self.assertEqual(ctx.exception.exit_code, EXIT_POLICY_OR_INTEGRITY)

        def label_event(actor, time, event="labeled"):
            return {
                "event": event, "label": "allow-rule-edit", "actor": actor, "created_at": time,
            }

        old = label_event("Morris-Zin", "2026-11-29T11:00:00Z")
        new = label_event("Morris-Zin", "2026-11-29T13:00:00Z")
        removed = label_event("Morris-Zin", "2026-11-29T12:30:00Z", "unlabeled")
        outsider = label_event("attacker", "2026-11-29T14:00:00Z")

        for events, approved in (
            ([new], True),
            ([old], False),
            ([outsider], False),
            ([old, removed, new], True),
            ([new, removed, outsider], False),
        ):
            with self.subTest(events=events):
                kwargs = dict(
                    base_sha=self.main_sha, head_sha=head_sha, pr_number=102,
                    pr_author="dependabot[bot]", pr_labels=["allow-rule-edit"],
                    github_client=FakeGitHubClient(pr_events=events, pushed_at="2026-11-29T12:00:00Z"),
                )
                if approved:
                    self.assertEqual(verify_pr_integrity(self.repo, **kwargs)["verdict"], "non-enrolled-pass")
                else:
                    with self.assertRaisesRegex(GuardError, "critical policy paths"):
                        verify_pr_integrity(self.repo, **kwargs)


class TestScenario2MultiShardCodeTreeAndStickiness(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.lock_dir = Path(self._tmp.name) / "locks"
        self.repo = _create_temp_repo(Path(self._tmp.name))
        self.main_sha = _template_main_sha()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_two_shard_concurrent_run_checkpoint_stability_invalidation_and_deletion(self) -> None:
        run_id = "run-multi-1"
        _git(self.repo, "checkout", "-b", "feat/multi")

        init_run(
            self.repo,
            run_id,
            "Multi-shard feature",
            merge_mode="auto",
            issue_number=10,
            pr_number=55,
            base_branch="main",
            base_sha=self.main_sha,
            lock_dir=self.lock_dir,
        )
        complete_grill(
            self.repo,
            run_id,
            summary="Split A and B",
            shards={"shard_a": ["src/a.py"], "shard_b": ["src/b.py"]},
            lock_dir=self.lock_dir,
        )
        lock_run(self.repo, run_id, base_sha=self.main_sha, pr_number=55, lock_dir=self.lock_dir)
        pub = publish_contract(self.repo, run_id, lock_dir=self.lock_dir)

        # Start Shard A and Shard B concurrently (V3 multi-shard fix: run.status in ('locked', 'in_progress'))
        s1 = start_shard(self.repo, run_id, "shard_a", lock_dir=self.lock_dir)
        self.assertEqual(s1["status"], "in_progress")
        self.assertEqual(s1["shards"]["shard_a"]["status"], "in_progress")
        self.assertEqual(s1["shards"]["shard_b"]["status"], "locked")

        s2 = start_shard(self.repo, run_id, "shard_b", lock_dir=self.lock_dir)
        self.assertEqual(s2["status"], "in_progress")
        self.assertEqual(s2["shards"]["shard_b"]["status"], "in_progress")

        # Concurrent state updates across threads must never clobber each other
        errors: list[Exception] = []
        _write_lf(self.repo / "src/a.py", "def a():\n    return 10\n")
        _write_lf(self.repo / "src/b.py", "def b():\n    return 20\n")
        _git(self.repo, "add", "src/a.py", "src/b.py")
        _git(self.repo, "commit", "-m", "implement shards a and b")
        code_sha = _git(self.repo, "rev-parse", "HEAD")
        code_tree_hash = compute_code_tree_sha256(self.repo, code_sha, run_id=run_id)

        def _pass_worker(sid: str) -> None:
            try:
                record_shard_pass(
                    self.repo,
                    run_id,
                    sid,
                    code_tree_sha256=code_tree_hash,
                    head_sha=code_sha,
                    lock_dir=self.lock_dir,
                )
            except Exception as exc:
                errors.append(exc)

        t1 = threading.Thread(target=_pass_worker, args=("shard_a",))
        t2 = threading.Thread(target=_pass_worker, args=("shard_b",))
        t1.start()
        t2.start()
        t1.join()
        t2.join()
        self.assertEqual(errors, [])

        state = load_run(self.repo, run_id)
        self.assertEqual(state["status"], "gate_passed")
        self.assertEqual(state["shards"]["shard_a"]["status"], "passed")
        self.assertEqual(state["shards"]["shard_b"]["status"], "passed")

        # Submit & pass cloud + deep review
        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        record_review(
            self.repo, run_id, stage="cloud", verdict="pass", reviewer="cloud-bot", code_tree_sha256=code_tree_hash, lock_dir=self.lock_dir
        )
        final_state = record_review(
            self.repo, run_id, stage="deep", verdict="pass", reviewer="astra", code_tree_sha256=code_tree_hash, lock_dir=self.lock_dir
        )
        self.assertEqual(final_state["status"], "ready_to_merge")

        # Checkpoint + experiment log commit must PRESERVE code_tree_sha256
        _write_lf(self.repo / f".autoloop/experiments/{run_id}-bench-1.md", "# Experiment log\n")
        _git(self.repo, "add", f".autoloop/runs/{run_id}.json", f".autoloop/experiments/{run_id}-bench-1.md")
        _git(self.repo, "commit", "-m", "checkpoint update")
        checkpoint_head = _git(self.repo, "rev-parse", "HEAD")
        self.assertEqual(
            compute_code_tree_sha256(self.repo, checkpoint_head, run_id=run_id),
            code_tree_hash,
        )

        # Verify local untampered check passes
        untampered = verify_untampered(self.repo, run_id, head_ref=checkpoint_head)
        self.assertTrue(untampered["ok"])

        # Enrolled CI integrity verification fails without independent candidate check evidence, and passes with it
        _git(self.repo, "checkout", "main")
        gh_client = FakeGitHubClient(
            pr_events=[
                {"event": "labeled", "label": "autoloop", "actor": "Morris-Zin"},
                *[
                    {"event": "labeled", "label": label, "actor": "Morris-Zin",
                     "created_at": "2026-11-29T13:00:00Z"}
                    for label in ("owner-approved", "allow-auto-merge")
                ],
            ],
            pushed_at="2026-11-29T12:00:00Z",
            comments_by_number={
                10: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub["comment_markdown"]}],
            },
            check_runs={
                checkpoint_head: [
                    {
                        "name": "autoloop-candidate-checks",
                        "status": "completed",
                        "conclusion": "success",
                        "app_id": 15368,
                    }
                ]
            },
        )
        # Missing per-shard trusted_shard_results when candidate_checks_result is supplied MUST fail closed
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=checkpoint_head,
                pr_number=55,
                pr_author="devin-worker",
                pr_labels=["autoloop"],
                github_client=gh_client,
                candidate_checks_result="success",
            )
        verify_args = dict(
            base_sha=self.main_sha,
            head_sha=checkpoint_head,
            pr_number=55,
            pr_author="devin-worker",
            github_client=gh_client,
            candidate_checks_result="success",
            trusted_shard_results={"shard_a": code_tree_hash, "shard_b": code_tree_hash},
        )
        with self.assertRaisesRegex(GuardError, "review approval requires"):
            verify_pr_integrity(self.repo, pr_labels=["autoloop"], **verify_args)
        with self.assertRaisesRegex(GuardError, "auto-merge requires"):
            verify_pr_integrity(self.repo, pr_labels=["autoloop", "owner-approved"], **verify_args)
        verdict = verify_pr_integrity(
            self.repo, pr_labels=["autoloop", "owner-approved", "allow-auto-merge"], **verify_args
        )
        self.assertEqual(verdict["verdict"], "enrolled-pass")
        self.assertTrue(verdict["enrolled"])

        # Candidate checks failure/skip must fail finalize even if checkpoint claims all shards passed
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=checkpoint_head,
                pr_number=55,
                pr_author="devin-worker",
                pr_labels=["autoloop"],
                github_client=gh_client,
                candidate_checks_result="failure",
            )

        # Removing owner-applied autoloop label fails closed (enrollment stickiness)
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=checkpoint_head,
                pr_number=55,
                pr_author="devin-worker",
                pr_labels=[],
                github_client=gh_client,
                candidate_checks_result="success",
            )

        # Code edit invalidates prior shard/review evidence
        _git(self.repo, "checkout", "feat/multi")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 999\n")
        _git(self.repo, "add", "src/a.py")
        _git(self.repo, "commit", "-m", "sneaky edit after approval")
        edited_head = _git(self.repo, "rev-parse", "HEAD")
        self.assertNotEqual(compute_code_tree_sha256(self.repo, edited_head, run_id=run_id), code_tree_hash)
        _git(self.repo, "checkout", "main")
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=edited_head,
                pr_number=55,
                pr_author="devin-worker",
                pr_labels=["autoloop"],
                github_client=gh_client,
                candidate_checks_result="success",
            )

        # Checkpoint deletion in a later push fails closed (stickiness)
        _git(self.repo, "checkout", "feat/multi")
        _git(self.repo, "rm", f".autoloop/runs/{run_id}.json")
        _git(self.repo, "commit", "-m", "delete checkpoint to evade gate")
        deleted_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=deleted_head,
                pr_number=55,
                pr_author="devin-worker",
                pr_labels=[],
                github_client=FakeGitHubClient(),
            )

        # Base-branch movement invalidation
        _write_lf(self.repo / "README.md", "# Demo Repo v2\n")
        _git(self.repo, "add", "README.md")
        _git(self.repo, "commit", "-m", "move main forward")
        moved_main = _git(self.repo, "rev-parse", "main")
        _git(self.repo, "update-ref", "refs/remotes/origin/main", moved_main)
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=moved_main,
                head_sha=checkpoint_head,
                pr_number=55,
                pr_author="devin-worker",
                pr_labels=["autoloop"],
                github_client=gh_client,
            )


class TestPublishTimeLabelRecheck(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.lock_dir = Path(self._tmp.name) / "locks"
        self.repo = _create_temp_repo(Path(self._tmp.name))
        self.main_sha = _template_main_sha()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _label_event(self, label: str, created_at: str, event: str = "labeled") -> dict:
        return {"event": event, "label": label, "actor": "Morris-Zin", "created_at": created_at}

    def _fresh_events(self) -> list[dict]:
        return [
            {"event": "labeled", "label": "autoloop", "actor": "Morris-Zin"},
            self._label_event("owner-approved", "2026-11-29T13:00:00Z"),
            self._label_event("allow-auto-merge", "2026-11-29T13:01:00Z"),
        ]

    def _prepare_auto_contract_pr(self, client: FakeGitHubClient) -> dict:
        run_id = "label-race"
        _git(self.repo, "checkout", "-b", "feat/label-race")
        init_run(
            self.repo,
            run_id,
            "Publish label race fixture",
            merge_mode="auto",
            issue_number=10,
            pr_number=55,
            base_branch="main",
            base_sha=self.main_sha,
            lock_dir=self.lock_dir,
        )
        complete_grill(
            self.repo,
            run_id,
            summary="One code shard",
            shards={"code": ["src/a.py"]},
            lock_dir=self.lock_dir,
        )
        lock_run(self.repo, run_id, base_sha=self.main_sha, pr_number=55, lock_dir=self.lock_dir)
        published = publish_contract(self.repo, run_id, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "code", lock_dir=self.lock_dir)
        _write_lf(self.repo / "src/a.py", "def a():\n    return 42\n")
        _git(self.repo, "add", "src/a.py")
        _git(self.repo, "commit", "-m", "implement label race fixture")
        implementation_head = _git(self.repo, "rev-parse", "HEAD")
        code_hash = compute_code_tree_sha256(self.repo, implementation_head, run_id=run_id)
        record_shard_pass(
            self.repo,
            run_id,
            "code",
            code_tree_sha256=code_hash,
            head_sha=implementation_head,
            lock_dir=self.lock_dir,
        )
        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        record_review(
            self.repo, run_id, stage="cloud", verdict="pass", reviewer="cloud-reviewer",
            code_tree_sha256=code_hash, lock_dir=self.lock_dir,
        )
        record_review(
            self.repo, run_id, stage="deep", verdict="pass", reviewer="deep-reviewer",
            code_tree_sha256=code_hash, lock_dir=self.lock_dir,
        )
        _git(self.repo, "add", f".autoloop/runs/{run_id}.json")
        _git(self.repo, "commit", "-m", "checkpoint label race fixture")
        final_head = _git(self.repo, "rev-parse", "HEAD")
        client._comments[10] = [{
            "author": "Morris-Zin",
            "editor": None,
            "lastEditedAt": None,
            "body": published["comment_markdown"],
        }]
        return dict(
            base_sha=self.main_sha,
            head_sha=final_head,
            pr_number=55,
            pr_author="worker",
            pr_labels=["autoloop", "owner-approved", "allow-auto-merge"],
            base_branch="main",
            github_client=client,
            mode="finalize",
            candidate_checks_result="success",
            trusted_shard_results={"code": code_hash},
        )

    def _client(self, events: list[dict], **kwargs) -> FakeGitHubClient:
        return FakeGitHubClient(
            pr_events=events,
            pushed_at="2026-11-29T12:00:00Z",
            **kwargs,
        )

    def test_publish_recheck_fails_when_owner_label_is_retracted_after_scan(self) -> None:
        fresh = self._fresh_events()
        retracted = fresh + [self._label_event("owner-approved", "2026-11-29T13:30:00Z", "unlabeled")]

        class RetractingClient(FakeGitHubClient):
            def __init__(self) -> None:
                super().__init__(pr_events=fresh, pushed_at="2026-11-29T12:00:00Z")
                self.event_reads = 0

            def get_pr_events(self, pr_number: int) -> list[dict]:
                self.event_reads += 1
                if self.event_reads > 1:
                    self._events = list(retracted)
                return list(self._events)

        client = RetractingClient()
        kwargs = self._prepare_auto_contract_pr(client)
        with self.assertRaisesRegex(GuardError, "owner-approved.*re-apply"):
            verify_pr_integrity(self.repo, **kwargs)
        self.assertGreaterEqual(client.event_reads, 2)

    def test_publish_recheck_fails_when_auto_merge_label_is_retracted_after_scan(self) -> None:
        fresh = self._fresh_events()
        retracted = fresh + [self._label_event("allow-auto-merge", "2026-11-29T13:30:00Z", "unlabeled")]

        class RetractingClient(FakeGitHubClient):
            def __init__(self) -> None:
                super().__init__(pr_events=fresh, pushed_at="2026-11-29T12:00:00Z")
                self.event_reads = 0

            def get_pr_events(self, pr_number: int) -> list[dict]:
                self.event_reads += 1
                if self.event_reads > 1:
                    self._events = list(retracted)
                return list(self._events)

        client = RetractingClient()
        kwargs = self._prepare_auto_contract_pr(client)
        with self.assertRaisesRegex(GuardError, "allow-auto-merge.*re-apply"):
            verify_pr_integrity(self.repo, **kwargs)

    def test_publish_recheck_preserves_autoloop_enrollment_latch(self) -> None:
        fresh = self._fresh_events()
        retracted = fresh + [self._label_event("autoloop", "2026-11-29T13:30:00Z", "unlabeled")]

        class RetractingClient(FakeGitHubClient):
            def __init__(self) -> None:
                super().__init__(pr_events=fresh, pushed_at="2026-11-29T12:00:00Z")
                self.event_reads = 0

            def get_pr_events(self, pr_number: int) -> list[dict]:
                self.event_reads += 1
                if self.event_reads > 1:
                    self._events = list(retracted)
                return list(self._events)

        writes: list[str] = []

        class Reporter:
            def report_success(self) -> None:
                writes.append("success")

            def report_failure(self) -> None:
                writes.append("failure")

        client = RetractingClient()
        kwargs = self._prepare_auto_contract_pr(client)
        with self.assertRaisesRegex(GuardError, "enrollment stickiness violation"):
            verify_pr_integrity(self.repo, publish_status_reporter=Reporter(), **kwargs)
        self.assertEqual(writes, [])

    def test_publish_recheck_rejects_untrusted_autoloop_reapplication(self) -> None:
        fresh = self._fresh_events()
        untrusted_reapplied = fresh + [
            self._label_event("autoloop", "2026-11-29T13:30:00Z", "unlabeled"),
            {"event": "labeled", "label": "autoloop", "actor": "attacker", "created_at": "2026-11-29T13:31:00Z"},
        ]

        class RetractingClient(FakeGitHubClient):
            def __init__(self) -> None:
                super().__init__(pr_events=fresh, pushed_at="2026-11-29T12:00:00Z")
                self.event_reads = 0

            def get_pr_events(self, pr_number: int) -> list[dict]:
                self.event_reads += 1
                if self.event_reads > 1:
                    self._events = list(untrusted_reapplied)
                return list(self._events)

        writes: list[str] = []

        class Reporter:
            def report_success(self) -> None:
                writes.append("success")

            def report_failure(self) -> None:
                writes.append("failure")

        client = RetractingClient()
        kwargs = self._prepare_auto_contract_pr(client)
        with self.assertRaisesRegex(GuardError, "enrollment stickiness violation"):
            verify_pr_integrity(self.repo, publish_status_reporter=Reporter(), **kwargs)
        self.assertEqual(writes, [])

    def test_post_publish_recheck_retracts_success_when_autoloop_label_is_removed(self) -> None:
        fresh = self._fresh_events()
        retracted = fresh + [self._label_event("autoloop", "2026-11-29T13:30:00Z", "unlabeled")]
        post_client = self._client(fresh)
        post_writes: list[str] = []

        class PostRetractReporter:
            def report_success(self) -> None:
                post_writes.append("success")
                post_client._events = list(retracted)

            def report_failure(self) -> None:
                post_writes.append("failure")

        post_kwargs = self._prepare_auto_contract_pr(post_client)
        with self.assertRaisesRegex(GuardError, "enrollment stickiness violation"):
            verify_pr_integrity(self.repo, publish_status_reporter=PostRetractReporter(), **post_kwargs)
        self.assertEqual(post_writes, ["success", "failure"])

    def test_publish_recheck_rejects_autoloop_added_after_non_enrolled_scan(self) -> None:
        _git(self.repo, "checkout", "-b", "feat/non-enrolled-latch")
        _write_lf(self.repo / "docs/guide.md", "docs update\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "docs update")
        head_sha = _git(self.repo, "rev-parse", "HEAD")

        class EnrollingClient(FakeGitHubClient):
            def __init__(self) -> None:
                super().__init__(pr_events=[], pushed_at="2026-11-29T12:00:00Z")
                self.event_reads = 0

            def get_pr_events(self, pr_number: int) -> list[dict]:
                self.event_reads += 1
                if self.event_reads > 1:
                    self._events = [{"event": "labeled", "label": "autoloop", "actor": "Morris-Zin"}]
                return list(self._events)

        writes: list[str] = []

        class Reporter:
            def report_success(self) -> None:
                writes.append("success")

            def report_failure(self) -> None:
                writes.append("failure")

        with self.assertRaisesRegex(GuardError, "enrollment recheck failed"):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=head_sha,
                pr_number=55,
                pr_author="worker",
                pr_labels=[],
                github_client=EnrollingClient(),
                mode="finalize",
                publish_status_reporter=Reporter(),
            )
        self.assertEqual(writes, [])

    def test_publish_recheck_fails_when_live_head_changed(self) -> None:
        client = self._client(self._fresh_events(), live_head_sha="0" * 40)
        kwargs = self._prepare_auto_contract_pr(client)
        with self.assertRaisesRegex(GuardError, "live PR head.*differs"):
            verify_pr_integrity(self.repo, **kwargs)

    def test_publish_recheck_passes_when_labels_remain_present_and_fresh(self) -> None:
        client = self._client(self._fresh_events())
        kwargs = self._prepare_auto_contract_pr(client)
        self.assertEqual(verify_pr_integrity(self.repo, **kwargs)["verdict"], "enrolled-pass")

    def test_post_publish_recheck_retracts_the_success_latch(self) -> None:
        fresh = self._fresh_events()
        retracted = fresh + [self._label_event("owner-approved", "2026-11-29T13:30:00Z", "unlabeled")]
        client = self._client(fresh)
        writes: list[str] = []

        class Reporter:
            def report_success(self) -> None:
                writes.append("success")
                client._events = list(retracted)

            def report_failure(self) -> None:
                writes.append("failure")

        kwargs = self._prepare_auto_contract_pr(client)
        with self.assertRaisesRegex(GuardError, "owner-approved.*re-apply"):
            verify_pr_integrity(self.repo, publish_status_reporter=Reporter(), **kwargs)
        self.assertEqual(writes, ["success", "failure"])

    def test_post_publish_recheck_retracts_success_when_owner_review_is_dismissed(self) -> None:
        events = [
            {"event": "labeled", "label": "autoloop", "actor": "Morris-Zin"},
            self._label_event("allow-auto-merge", "2026-11-29T13:01:00Z"),
        ]
        client = self._client(events)
        kwargs = self._prepare_auto_contract_pr(client)
        kwargs["pr_labels"] = ["autoloop", "allow-auto-merge"]
        client._reviews = [{
            "user": "Morris-Zin",
            "state": "APPROVED",
            "commit_id": kwargs["head_sha"],
        }]
        writes: list[str] = []

        class Reporter:
            def report_success(self) -> None:
                writes.append("success")
                client._reviews = [{
                    "user": "Morris-Zin",
                    "state": "DISMISSED",
                    "commit_id": kwargs["head_sha"],
                }]

            def report_failure(self) -> None:
                writes.append("failure")

        with self.assertRaisesRegex(GuardError, "publish-time review recheck failed"):
            verify_pr_integrity(self.repo, publish_status_reporter=Reporter(), **kwargs)
        self.assertEqual(writes, ["success", "failure"])

    def test_recovery_retracts_success_latch_when_integrity_job_fails(self) -> None:
        head_sha = "b" * 40
        client = RecoveryGitHubClient(head_sha, conclusion="failure")

        def latest_success(sha: str, context: str) -> dict:
            del sha
            return {"context": context, "state": "success", "created_at": "2026-01-01T00:08:00Z"}

        client.get_latest_commit_status = latest_success
        result = recover_integrity_status(
            client,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
        )

        self.assertFalse(result["published"])
        self.assertEqual(result["reason"], "integrity-job-not-success")
        self.assertTrue(result["retracted"])
        self.assertEqual(client.writes, [(head_sha, "failure", "autoloop-integrity")])

    def test_recovery_preserves_newer_verified_success_when_older_run_failed(self) -> None:
        head_sha = "b" * 40
        cases = (
            (
                "older failed run",
                "failure",
                {"run_started_at": "2026-01-01T00:01:00Z", "created_at": "2026-01-01T00:01:00Z"},
                {"started_at": "2026-01-01T00:02:00Z", "completed_at": "2026-01-01T00:03:00Z"},
            ),
            (
                "older run cancelled after newer success",
                "cancelled",
                {"run_started_at": "2026-01-01T00:01:00Z", "created_at": "2026-01-01T00:01:00Z"},
                {"started_at": "2026-01-01T00:02:00Z", "completed_at": "2026-01-01T00:11:00Z"},
            ),
            (
                "older run cancelled before integrity job started",
                "cancelled",
                {"run_started_at": "2026-01-01T00:01:00Z", "created_at": "2026-01-01T00:01:00Z"},
                {"started_at": None, "completed_at": "2026-01-01T00:11:00Z"},
            ),
        )
        for label, conclusion, run_overrides, job_overrides in cases:
            with self.subTest(case=label):
                client = RecoveryGitHubClient(
                    head_sha,
                    conclusion=conclusion,
                    workflow_run_overrides=run_overrides,
                    job_overrides=job_overrides,
                )
                client.get_latest_commit_status = (
                    lambda sha, context: {
                        "context": context,
                        "state": "success",
                        "created_at": "2026-01-01T00:10:00Z",
                        "description": f"{INTEGRITY_SUCCESS_STATUS_DESCRIPTION} (run 88)",
                    }
                )
                result = recover_integrity_status(
                    client,
                    run_id=77,
                    head_sha=head_sha,
                    context="autoloop-integrity",
                    trusted_workflow_ref="main",
                )
                self.assertFalse(result["published"])
                self.assertEqual(result["reason"], "integrity-job-not-success")
                self.assertFalse(result["retracted"])
                self.assertEqual(client.writes, [])

    def test_recovery_retracts_own_stale_success_and_unattributable_success(self) -> None:
        fresh = self._fresh_events()
        retracted = fresh + [self._label_event("owner-approved", "2026-11-29T13:30:00Z", "unlabeled")]

        class PublishFailRetractClient(FakeGitHubClient):
            def __init__(self) -> None:
                super().__init__(pr_events=fresh, pushed_at="2026-11-29T12:00:00Z")
                self.latest_status: dict = {
                    "context": "autoloop-integrity",
                    "state": "failure",
                    "created_at": "2026-11-29T13:20:00Z",
                }
                self.status_writes: list[tuple[str, str, str, str]] = []

            def get_latest_commit_status(self, sha: str, context: str) -> dict:
                del sha, context
                return dict(self.latest_status)

            def create_commit_status(self, sha: str, *, state: str, context: str, description: str) -> None:
                if state == "failure":
                    raise GuardError("403 compensating write failed")
                self.latest_status = {
                    "context": context,
                    "state": state,
                    "created_at": "2026-11-29T13:35:00Z",
                    "description": description,
                }
                self.status_writes.append((sha, state, context, description))
                self._events = list(retracted)

        publish_client = PublishFailRetractClient()
        kwargs = self._prepare_auto_contract_pr(publish_client)
        reporter = CommitStatusReporter(
            publish_client,
            head_sha=kwargs["head_sha"],
            context="autoloop-integrity",
            run_id=77,
        )
        with self.assertRaisesRegex(GuardError, "compensating write failed"):
            verify_pr_integrity(self.repo, publish_status_reporter=reporter, **kwargs)
        self.assertEqual(len(publish_client.status_writes), 1)
        published_description = publish_client.status_writes[0][3]
        self.assertIn("(run 77)", published_description)

        head_sha = "b" * 40
        cases = (
            ("own run via description", {"description": published_description}),
            ("own run via target_url", {"target_url": "https://github.com/Morris-Zin/Embryo/actions/runs/77"}),
            ("unattributable success", {"description": INTEGRITY_SUCCESS_STATUS_DESCRIPTION}),
        )
        for label, status_extra in cases:
            with self.subTest(case=label):
                client = RecoveryGitHubClient(
                    head_sha,
                    conclusion="failure",
                    workflow_run_overrides={"run_started_at": "2026-01-01T00:05:00Z"},
                    job_overrides={"started_at": "2026-01-01T00:09:00Z", "completed_at": "2026-01-01T00:10:00Z"},
                )
                client.get_latest_commit_status = (
                    lambda sha, context, extra=status_extra: {
                        "context": context,
                        "state": "success",
                        "created_at": "2026-01-01T00:09:30Z",
                        **extra,
                    }
                )
                result = recover_integrity_status(
                    client,
                    run_id=77,
                    head_sha=head_sha,
                    context="autoloop-integrity",
                    trusted_workflow_ref="main",
                )
                self.assertFalse(result["published"])
                self.assertEqual(result["reason"], "integrity-job-not-success")
                self.assertTrue(result["retracted"])
                self.assertEqual(client.writes, [(head_sha, "failure", "autoloop-integrity")])

    def test_paginated_failure_latch_is_found_and_finalize_clears_it(self) -> None:
        class PaginatedStatusClient(FakeGitHubClient):
            api_url = "https://api.github.test"
            repo_slug = "Morris-Zin/Embryo"
            get_latest_commit_status = GitHubAPIClient.get_latest_commit_status

            def __init__(self) -> None:
                super().__init__(
                    pr_events=[
                        {"event": "labeled", "label": "autoloop", "actor": "Morris-Zin"},
                        {"event": "labeled", "label": "owner-approved", "actor": "Morris-Zin", "created_at": "2026-11-29T13:00:00Z"},
                        {"event": "labeled", "label": "allow-auto-merge", "actor": "Morris-Zin", "created_at": "2026-11-29T13:01:00Z"},
                    ],
                    pushed_at="2026-11-29T12:00:00Z",
                )
                self.target_sha = ""
                self.pages_read: list[int] = []
                self.status_writes: list[tuple[str, str, str]] = []

            def _request_json(self, url: str, *, method: str = "GET", payload: dict | None = None):
                del payload
                self.assertion = method
                page = int(url.rsplit("page=", 1)[1])
                self.pages_read.append(page)
                if page == 1:
                    return [
                        {"context": f"other-{index}", "state": "failure"}
                        for index in range(100)
                    ]
                if page == 2:
                    return [{
                        "context": "autoloop-integrity",
                        "state": "failure",
                        "created_at": "2026-11-29T13:20:00Z",
                    }]
                return []

            def create_commit_status(self, sha: str, *, state: str, context: str, description: str) -> None:
                del description
                self.status_writes.append((sha, state, context))

        client = PaginatedStatusClient()
        kwargs = self._prepare_auto_contract_pr(client)
        client.target_sha = kwargs["head_sha"]
        reporter = CommitStatusReporter(
            client,
            head_sha=kwargs["head_sha"],
            context="autoloop-integrity",
        )

        result = verify_pr_integrity(self.repo, publish_status_reporter=reporter, **kwargs)

        self.assertEqual(result["verdict"], "enrolled-pass")
        self.assertEqual(client.pages_read, [1, 2])
        self.assertEqual(
            client.status_writes,
            [(kwargs["head_sha"], "success", "autoloop-integrity")],
        )

    def test_commit_status_lookup_fails_closed_on_malformed_page(self) -> None:
        client = GitHubAPIClient("Morris-Zin/Embryo", token="")
        client._request_json = lambda url, **kwargs: {"unexpected": "object"}
        with self.assertRaisesRegex(GuardError, "malformed commit statuses"):
            client.get_latest_commit_status("a" * 40, "autoloop-integrity")

    def test_fork_finalize_leaves_status_recovery_to_the_trusted_workflow(self) -> None:
        class StatusCapableClient(FakeGitHubClient):
            def __init__(self) -> None:
                super().__init__(
                    pr_events=[
                        {"event": "labeled", "label": "autoloop", "actor": "Morris-Zin"},
                        {"event": "labeled", "label": "owner-approved", "actor": "Morris-Zin", "created_at": "2026-11-29T13:00:00Z"},
                        {"event": "labeled", "label": "allow-auto-merge", "actor": "Morris-Zin", "created_at": "2026-11-29T13:01:00Z"},
                    ],
                    pushed_at="2026-11-29T12:00:00Z",
                )
                self.status_writes: list[tuple[str, str, str]] = []

            def get_latest_commit_status(self, sha: str, context: str) -> dict:
                return {"context": context, "state": "failure"}

            def create_commit_status(self, sha: str, *, state: str, context: str, description: str) -> None:
                del description
                self.status_writes.append((sha, state, context))

        client = StatusCapableClient()
        kwargs = self._prepare_auto_contract_pr(client)
        event_path = Path(self._tmp.name) / "fork-event.json"
        event_path.write_text(json.dumps({
            "pull_request": {
                "number": kwargs["pr_number"],
                "body": "",
                "user": {"login": kwargs["pr_author"]},
                "base": {"sha": kwargs["base_sha"], "ref": "main"},
                "head": {
                    "sha": kwargs["head_sha"],
                    "repo": {"full_name": "contributor/Embryo", "fork": True},
                },
                "labels": [{"name": label} for label in kwargs["pr_labels"]],
            },
            "repository": {"full_name": "Morris-Zin/Embryo"},
        }), encoding="utf-8")
        shard_results = base64.b64encode(
            json.dumps(kwargs["trusted_shard_results"], separators=(",", ":")).encode("utf-8")
        ).decode("ascii")
        argv = [
            "--repo", str(self.repo),
            "verify-pr-integrity",
            "--mode", "finalize",
            "--event-path", str(event_path),
            "--repo-slug", "Morris-Zin/Embryo",
            "--candidate-checks-result", "success",
            "--trusted-shard-results-b64", shard_results,
            "--publish-status-context", "autoloop-integrity",
        ]

        with (
            mock.patch("autoloop.cli._github_client_factory", return_value=client),
            redirect_stdout(io.StringIO()),
            redirect_stderr(io.StringIO()),
        ):
            status = cli_main(argv)

        self.assertEqual(status, 0)
        self.assertEqual(client.status_writes, [])

    def test_recovery_writes_success_only_for_successful_integrity_on_live_head(self) -> None:
        head_sha = "b" * 40

        client = RecoveryGitHubClient(head_sha)
        event_path = Path(self._tmp.name) / "workflow-run-event.json"
        event_path.write_text(json.dumps({
            "workflow": client.get_workflow(501),
            "workflow_run": client.get_workflow_run(77),
        }), encoding="utf-8")
        recovered = recover_integrity_status(
            client,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
            event_path=event_path,
        )
        self.assertTrue(recovered["published"])
        self.assertEqual(recovered["pr_number"], 55)
        self.assertEqual(client.writes, [(head_sha, "success", "autoloop-integrity")])

        moved_head_prs = {55: {"state": "open", "sha": "c" * 40}}
        for client in (
            RecoveryGitHubClient(head_sha, conclusion="failure"),
            RecoveryGitHubClient(head_sha, prs=moved_head_prs),
            RecoveryGitHubClient(head_sha, latch_time="2026-01-01T00:10:00Z"),
        ):
            with self.subTest(reason=client.conclusion, latch_time=client.latch_time):
                skipped = recover_integrity_status(
                    client,
                    run_id=77,
                    head_sha=head_sha,
                    context="autoloop-integrity",
                    trusted_workflow_ref="main",
                )
                self.assertFalse(skipped["published"])
                self.assertEqual(client.writes, [])

    def test_recovery_refuses_success_when_evaluated_workflow_file_differs(self) -> None:
        head_sha = "b" * 40
        client = RecoveryGitHubClient(head_sha, head_workflow_blob_sha="e" * 40)

        skipped = recover_integrity_status(
            client,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
        )

        self.assertFalse(skipped["published"])
        self.assertEqual(skipped["reason"], "workflow-file-not-trusted")
        self.assertEqual(client.writes, [])

    def test_recovery_recovers_delayed_label_retraction_correlated_with_prior_unlabeled_event(self) -> None:
        head_sha = "b" * 40
        client = RecoveryGitHubClient(
            head_sha,
            statuses=[
                {
                    "context": "autoloop-integrity",
                    "state": "failure",
                    "created_at": "2026-01-01T00:10:10Z",
                    "description": LABEL_RETRACTION_STATUS_DESCRIPTION,
                },
                {
                    "context": "autoloop-integrity",
                    "state": "success",
                    "created_at": "2026-01-01T00:09:50Z",
                },
            ],
        )
        client.events = [
            {
                "event": "unlabeled",
                "label": "owner-approved",
                "actor": "Morris-Zin",
                "created_at": "2026-01-01T00:01:00Z",
            },
            {
                "event": "labeled",
                "label": "owner-approved",
                "actor": "Morris-Zin",
                "created_at": "2026-01-01T00:02:00Z",
            },
        ]

        recovered = recover_integrity_status(
            client,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
        )

        self.assertTrue(recovered["published"])
        self.assertEqual(recovered["reason"], "recovered")
        self.assertEqual(client.writes, [(head_sha, "success", "autoloop-integrity")])

    def test_recovery_still_refuses_newer_invalidation_distinct_from_delayed_retraction(self) -> None:
        head_sha = "b" * 40
        prior_events = [
            {
                "event": "unlabeled",
                "label": "owner-approved",
                "actor": "Morris-Zin",
                "created_at": "2026-01-01T00:01:00Z",
            },
            {
                "event": "labeled",
                "label": "owner-approved",
                "actor": "Morris-Zin",
                "created_at": "2026-01-01T00:02:00Z",
            },
        ]
        cases = (
            (
                "newer integrity failure description",
                prior_events,
                [
                    {
                        "context": "autoloop-integrity",
                        "state": "failure",
                        "created_at": "2026-01-01T00:10:10Z",
                        "description": INTEGRITY_FAILURE_STATUS_DESCRIPTION,
                    },
                ],
                "failure-latch-not-before-integrity-run",
            ),
            (
                "delayed retraction masking newer integrity failure",
                prior_events,
                [
                    {
                        "context": "autoloop-integrity",
                        "state": "failure",
                        "created_at": "2026-01-01T00:10:10Z",
                        "description": LABEL_RETRACTION_STATUS_DESCRIPTION,
                    },
                    {
                        "context": "autoloop-integrity",
                        "state": "failure",
                        "created_at": "2026-01-01T00:09:50Z",
                        "description": INTEGRITY_FAILURE_STATUS_DESCRIPTION,
                    },
                ],
                "failure-latch-not-before-integrity-run",
            ),
            (
                "retraction description without unlabeled event",
                [],
                [
                    {
                        "context": "autoloop-integrity",
                        "state": "failure",
                        "created_at": "2026-01-01T00:10:10Z",
                        "description": LABEL_RETRACTION_STATUS_DESCRIPTION,
                    },
                ],
                "failure-latch-not-before-integrity-run",
            ),
            (
                "unlabeled during integrity run",
                [
                    {
                        "event": "unlabeled",
                        "label": "owner-approved",
                        "actor": "Morris-Zin",
                        "created_at": "2026-01-01T00:09:30Z",
                    },
                ],
                [
                    {
                        "context": "autoloop-integrity",
                        "state": "failure",
                        "created_at": "2026-01-01T00:10:10Z",
                        "description": LABEL_RETRACTION_STATUS_DESCRIPTION,
                    },
                ],
                "label-input-changed-during-integrity-run",
            ),
        )
        for label, events, statuses, expected_reason in cases:
            with self.subTest(case=label):
                client = RecoveryGitHubClient(head_sha, statuses=statuses)
                client.events = list(events)
                skipped = recover_integrity_status(
                    client,
                    run_id=77,
                    head_sha=head_sha,
                    context="autoloop-integrity",
                    trusted_workflow_ref="main",
                )
                self.assertFalse(skipped["published"])
                self.assertEqual(skipped["reason"], expected_reason)
                self.assertEqual(client.writes, [])

    def test_recovery_rejects_successful_job_from_unexpected_workflow(self) -> None:
        head_sha = "b" * 40
        cases = (
            ("run path", {"workflow_run_overrides": {"path": ".github/workflows/pr-controlled.yml"}}),
            ("workflow path", {"workflow_overrides": {"path": ".github/workflows/pr-controlled.yml"}}),
            ("workflow name", {"workflow_overrides": {"name": "PR Controlled Gate"}}),
        )
        for label, kwargs in cases:
            with self.subTest(identity=label):
                client = RecoveryGitHubClient(head_sha, **kwargs)
                with self.assertRaisesRegex(GuardError, "expected Autoloop Gate workflow"):
                    recover_integrity_status(
                        client,
                        run_id=77,
                        head_sha=head_sha,
                        context="autoloop-integrity",
                        trusted_workflow_ref="main",
                    )
                self.assertEqual(client.writes, [])

    def test_recovery_fails_closed_on_missing_or_malformed_workflow_identity(self) -> None:
        head_sha = "b" * 40
        cases = (
            ("run path", {"workflow_run_overrides": {"path": None}}),
            ("run workflow id", {"workflow_run_overrides": {"workflow_id": None}}),
            ("workflow name", {"workflow_overrides": {"name": None}}),
            ("workflow path", {"workflow_overrides": {"path": None}}),
        )
        for label, kwargs in cases:
            with self.subTest(identity=label):
                client = RecoveryGitHubClient(head_sha, **kwargs)
                with self.assertRaises(GuardError):
                    recover_integrity_status(
                        client,
                        run_id=77,
                        head_sha=head_sha,
                        context="autoloop-integrity",
                        trusted_workflow_ref="main",
                    )
                self.assertEqual(client.writes, [])

        client = RecoveryGitHubClient(head_sha)
        event_path = Path(self._tmp.name) / "workflow-run-event-missing-identity.json"
        event_path.write_text(json.dumps({"workflow_run": client.get_workflow_run(77)}), encoding="utf-8")
        with self.assertRaisesRegex(GuardError, "did not include workflow metadata"):
            recover_integrity_status(
                client,
                run_id=77,
                head_sha=head_sha,
                context="autoloop-integrity",
                trusted_workflow_ref="main",
                event_path=event_path,
            )
        self.assertEqual(client.writes, [])

    def test_recovery_does_not_transfer_verified_success_to_another_pr(self) -> None:
        head_sha = "b" * 40
        client = RecoveryGitHubClient(
            head_sha,
            prs={
                55: {"state": "closed", "sha": head_sha},
                56: {"state": "open", "sha": head_sha},
            },
            run_pull_numbers=(55,),
            branch_pull_numbers=(55, 56),
            commit_pull_numbers=(55, 56),
        )

        skipped = recover_integrity_status(
            client,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
        )

        self.assertFalse(skipped["published"])
        self.assertEqual(skipped["reason"], "live-pr-not-verified")
        self.assertEqual(skipped["pr_number"], 56)
        self.assertEqual(client.writes, [])

        ambiguous_run = RecoveryGitHubClient(
            head_sha,
            prs={
                55: {"state": "open", "sha": head_sha},
                56: {"state": "closed", "sha": head_sha},
            },
            run_pull_numbers=(55, 56),
            branch_pull_numbers=(55,),
            commit_pull_numbers=(55, 56),
        )
        with redirect_stderr(io.StringIO()):
            skipped = recover_integrity_status(
                ambiguous_run,
                run_id=77,
                head_sha=head_sha,
                context="autoloop-integrity",
                trusted_workflow_ref="main",
            )
        self.assertFalse(skipped["published"])
        self.assertEqual(skipped["reason"], "verified-pr-not-established")
        self.assertEqual(ambiguous_run.writes, [])

    def test_recovery_does_not_publish_when_live_pr_match_is_ambiguous(self) -> None:
        head_sha = "b" * 40
        client = RecoveryGitHubClient(
            head_sha,
            prs={
                55: {"state": "open", "sha": head_sha},
                56: {"state": "open", "sha": head_sha},
            },
            run_pull_numbers=(55,),
            branch_pull_numbers=(55, 56),
            commit_pull_numbers=(55, 56),
        )

        skipped = recover_integrity_status(
            client,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
        )

        self.assertFalse(skipped["published"])
        self.assertEqual(skipped["reason"], "live-head-not-unique")
        self.assertEqual(client.writes, [])

    def test_recovery_without_pr_association_fails_closed_on_reused_fork_branch(self) -> None:
        head_sha = "b" * 40
        client = RecoveryGitHubClient(
            head_sha,
            prs={
                54: {"state": "closed", "sha": "a" * 40},
                55: {"state": "open", "sha": head_sha},
            },
            run_pull_numbers=(),
            branch_pull_numbers=(54, 55),
            commit_pull_numbers=(55,),
            head_repo_full_name="contributor/Embryo",
        )

        with redirect_stderr(io.StringIO()) as stderr:
            skipped = recover_integrity_status(
                client,
                run_id=77,
                head_sha=head_sha,
                context="autoloop-integrity",
                trusted_workflow_ref="main",
            )

        self.assertFalse(skipped["published"])
        self.assertEqual(skipped["reason"], "verified-pr-not-established")
        self.assertIn("no success status was written", skipped["operator_message"])
        self.assertIn("re-run the Autoloop Gate or re-apply the required labels", stderr.getvalue())
        self.assertEqual(client.writes, [])

    def test_recovery_ignores_display_title_without_pr_association(self) -> None:
        head_sha = "b" * 40
        prs = {
            54: {"state": "closed", "sha": "a" * 40},
            55: {"state": "open", "sha": head_sha},
        }
        for label, title in (
            ("exact", "Autoloop Gate PR #55"),
            ("missing", None),
            ("malformed", "Autoloop Gate PR #55 "),
            ("mismatched", "Autoloop Gate PR #54"),
        ):
            with self.subTest(title=label):
                client = RecoveryGitHubClient(
                    head_sha,
                    prs=prs,
                    run_pull_numbers=(),
                    branch_pull_numbers=(54, 55),
                    commit_pull_numbers=(55,),
                    workflow_run_overrides={"display_title": title},
                )
                with redirect_stderr(io.StringIO()):
                    skipped = recover_integrity_status(
                        client,
                        run_id=77,
                        head_sha=head_sha,
                        context="autoloop-integrity",
                        trusted_workflow_ref="main",
                    )
                self.assertFalse(skipped["published"])
                self.assertEqual(skipped["reason"], "verified-pr-not-established")
                self.assertEqual(client.writes, [])

    def test_recovery_can_use_event_pr_association_when_live_run_omits_it(self) -> None:
        head_sha = "b" * 40
        client = RecoveryGitHubClient(
            head_sha,
            prs={
                54: {"state": "closed", "sha": "a" * 40},
                55: {"state": "open", "sha": head_sha},
            },
            run_pull_numbers=(),
            branch_pull_numbers=(54, 55),
            commit_pull_numbers=(55,),
            head_repo_full_name="contributor/Embryo",
        )
        event_run = client.get_workflow_run(77)
        event_run["pull_requests"] = [{"number": 55}]
        event_path = Path(self._tmp.name) / "workflow-run-event-associated.json"
        event_path.write_text(json.dumps({
            "workflow": client.get_workflow(501),
            "workflow_run": event_run,
        }), encoding="utf-8")

        recovered = recover_integrity_status(
            client,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
            event_path=event_path,
        )

        self.assertTrue(recovered["published"])
        self.assertEqual(recovered["pr_number"], 55)
        self.assertEqual(client.writes, [(head_sha, "success", "autoloop-integrity")])

    def test_recovery_still_checks_pr_creation_time(self) -> None:
        head_sha = "b" * 40
        replacement = RecoveryGitHubClient(
            head_sha,
            prs={55: {"state": "open", "sha": head_sha, "created_at": "2026-01-01T00:06:00Z"}},
        )
        skipped = recover_integrity_status(
            replacement,
            run_id=77,
            head_sha=head_sha,
            context="autoloop-integrity",
            trusted_workflow_ref="main",
        )
        self.assertFalse(skipped["published"])
        self.assertEqual(skipped["reason"], "live-pr-created-after-workflow-run")
        self.assertEqual(replacement.writes, [])

    def test_recovery_recheck_retracts_success_when_label_is_removed_during_publish(self) -> None:
        head_sha = "b" * 40

        for mutation in ("reapplied", "missing"):
            with self.subTest(mutation=mutation):
                client = RecoveryGitHubClient(head_sha)

                def mutate_success(write_client: RecoveryGitHubClient) -> None:
                    write_client.events.append({
                        "event": "unlabeled",
                        "label": "owner-approved",
                        "created_at": "2026-01-01T00:09:30Z",
                    })
                    if mutation == "reapplied":
                        write_client.events.append({
                            "event": "labeled",
                            "label": "owner-approved",
                            "created_at": "2026-01-01T00:09:31Z",
                        })
                    else:
                        write_client.prs[55]["labels"] = []

                client.after_success = mutate_success
                with self.assertRaisesRegex(GuardError, "post-recovery recheck failed"):
                    recover_integrity_status(
                        client,
                        run_id=77,
                        head_sha=head_sha,
                        context="autoloop-integrity",
                        trusted_workflow_ref="main",
                    )
                self.assertEqual(
                    client.writes,
                    [(head_sha, "success", "autoloop-integrity"), (head_sha, "failure", "autoloop-integrity")],
                )


class TestScenario3FindingsSafeguardsAndZeroReviewer(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.lock_dir = Path(self._tmp.name) / "locks"
        self.repo = _create_temp_repo(Path(self._tmp.name))
        self.main_sha = _template_main_sha()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_finding_lifecycle_safeguard_priority_prose_cap_and_illegal_transitions(self) -> None:
        run_id = "run-review-1"
        init_run(self.repo, run_id, "Fix bug", base_sha=self.main_sha, lock_dir=self.lock_dir)

        # Illegal transition: lock before complete-grill -> exit 2
        with self.assertRaises(IllegalTransitionError) as ctx:
            lock_run(self.repo, run_id, lock_dir=self.lock_dir)
        self.assertEqual(ctx.exception.exit_code, EXIT_ILLEGAL_TRANSITION)

        complete_grill(self.repo, run_id, summary="Single shard", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)
        code_hash = compute_code_tree_sha256(self.repo, "HEAD", run_id=run_id)
        record_shard_pass(self.repo, run_id, "s1", code_tree_sha256=code_hash, lock_dir=self.lock_dir)
        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)

        # Cloud review rejects with finding F1 -> open
        st = record_review(
            self.repo,
            run_id,
            stage="cloud",
            verdict="reject",
            reviewer="reviewer-1",
            code_tree_sha256=code_hash,
            findings=[{"finding_id": "F1", "summary": "Missing null guard"}],
            lock_dir=self.lock_dir,
        )
        self.assertEqual(st["status"], "in_progress")
        self.assertEqual(st["findings"]["F1"]["status"], "open")

        # Cannot submit-for-review while finding is still open
        record_shard_pass(self.repo, run_id, "s1", code_tree_sha256=code_hash, lock_dir=self.lock_dir)
        with self.assertRaises(IllegalTransitionError):
            submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)

        # Worker resolves finding -> fixed_pending_review
        st = resolve_finding(self.repo, run_id, "F1", fix_summary="Added explicit null guard", lock_dir=self.lock_dir)
        self.assertEqual(st["findings"]["F1"]["status"], "fixed_pending_review")

        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        record_review(self.repo, run_id, stage="cloud", verdict="pass", reviewer="reviewer-1", code_tree_sha256=code_hash, lock_dir=self.lock_dir)
        st = record_review(self.repo, run_id, stage="deep", verdict="pass", reviewer="reviewer-2", code_tree_sha256=code_hash, lock_dir=self.lock_dir)
        self.assertEqual(st["status"], "safeguard_pending")
        self.assertEqual(st["findings"]["F1"]["status"], "closed_needs_safeguard")

        # Layer 4 without --why-not-static rejected (exit 2)
        with self.assertRaises(IllegalTransitionError) as ctx4:
            record_safeguard(
                self.repo,
                run_id,
                "F1",
                layer="layer_4_runtime_test",
                artifact="tools/test_x.py",
                summary="Added runtime test",
                why_not_static=None,
                lock_dir=self.lock_dir,
            )
        self.assertEqual(ctx4.exception.exit_code, EXIT_ILLEGAL_TRANSITION)

        # Prose > 15 lines rejected (exit 2)
        long_prose = "\n".join(f"line {i}" for i in range(16))
        with self.assertRaises(IllegalTransitionError):
            record_safeguard(
                self.repo,
                run_id,
                "F1",
                layer="layer_3_static_lint",
                artifact=".autoloop/rules/embryo_core.py",
                summary=long_prose,
                lock_dir=self.lock_dir,
            )

        # Valid layer_4 with --why-not-static succeeds and transitions safeguard_pending -> ready_to_merge
        st = record_safeguard(
            self.repo,
            run_id,
            "F1",
            layer="layer_4_runtime_test",
            artifact="tools/test_x.py",
            summary="Added integration regression test",
            why_not_static="Dynamic SQL plan depends on live MariaDB optimizer",
            lock_dir=self.lock_dir,
        )
        self.assertEqual(st["findings"]["F1"]["status"], "safeguarded")
        self.assertEqual(st["status"], "ready_to_merge")
        self.assertEqual(resume_run(self.repo, run_id)["status"], "ready_to_merge")

    def test_external_findings_use_review_lifecycle_and_reopen_readiness(self) -> None:
        run_id = "external-findings"
        init_run(self.repo, run_id, "Fix incidents", base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(self.repo, run_id, summary="Single shard", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)
        record_shard_pass(self.repo, run_id, "s1", head_sha=self.main_sha, lock_dir=self.lock_dir)
        state = record_finding(
            self.repo, run_id, "incident", severity="P0", source="incident",
            summary="Operator reported a bug", evidence="incident-1", lock_dir=self.lock_dir,
        )
        self.assertEqual(state["findings"]["incident"]["status"], "open")
        with self.assertRaisesRegex(IllegalTransitionError, "open findings"):
            submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        resolve_finding(self.repo, run_id, "incident", fix_summary="Fix", lock_dir=self.lock_dir)

        _write_lf(self.repo / "src/a.py", "def a():\n    return 42\n")
        _git(self.repo, "commit", "-am", "Fix inherited finding")
        fixed_by = _git(self.repo, "rev-parse", "HEAD")
        with redirect_stdout(io.StringIO()):
            self.assertEqual(cli_main([
                "--repo", str(self.repo), "record-finding", "--run-id", run_id, "--finding-id", "inherited",
                "--severity", "P1", "--source", "inherited_review", "--summary", "Prior review issue",
                "--evidence", "prior-review", "--fixed-by", fixed_by[:12],
            ]), 0)
        finding = load_run(self.repo, run_id)["findings"]["inherited"]
        self.assertEqual((finding["status"], finding["fixed_by"], finding["evidence"]),
                         ("fixed_pending_review", fixed_by, "prior-review"))
        with self.assertRaisesRegex(IllegalTransitionError, "already exists"):
            record_finding(
                self.repo, run_id, "inherited", severity="P1", source="review",
                summary="Duplicate", evidence="prior-review", lock_dir=self.lock_dir,
            )
        with self.assertRaisesRegex(IllegalTransitionError, "missing from the gated commit"):
            submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        record_shard_pass(self.repo, run_id, "s1", head_sha=fixed_by, lock_dir=self.lock_dir)
        state = submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        code_hash = state["shards"]["s1"]["passed_code_tree_sha256"]
        for stage in ("cloud", "deep"):
            state = record_review(
                self.repo, run_id, stage=stage, verdict="pass", reviewer=f"{stage}-reviewer",
                code_tree_sha256=code_hash, lock_dir=self.lock_dir,
            )
        self.assertEqual(state["status"], "safeguard_pending")
        for fid, expected in (("incident", "safeguard_pending"), ("inherited", "ready_to_merge")):
            self.assertEqual(state["findings"][fid]["status"], "closed_needs_safeguard")
            state = record_safeguard(
                self.repo, run_id, fid, layer="layer_1_architecture", artifact="src/a.py",
                summary="Use the shared boundary", lock_dir=self.lock_dir,
            )
            self.assertEqual(state["status"], expected)
        state = record_finding(
            self.repo, run_id, "failure", severity="P2", source="gate_failure",
            summary="Another finding", evidence="gate log", fixed_by=fixed_by, lock_dir=self.lock_dir,
        )
        self.assertEqual(state["status"], "gate_passed")
        self.assertEqual(submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)["status"], "awaiting_cloud_review")

    def test_static_safeguard_requires_registered_rule_and_committed_bad_example(self) -> None:
        run_id = "static-proof"
        fixture = ".autoloop/rules/fixtures/no-bad/src/a.py"
        artifact = ".autoloop/rules/fixture_demo.py"
        _write_lf(self.repo / artifact, (
            "def check(files):\n"
            "    return [{'path': 'src/a.py', 'line': 1, 'message': 'bad'}]"
            " if b'BAD' in files['src/a.py'] else []\n"
            "RULES = [('no-bad', check)]\n"
        ))
        _git(self.repo, "add", artifact)
        _git(self.repo, "commit", "-m", "Add rule")
        init_run(
            self.repo, run_id, "Verify fixture", base_sha=self.main_sha,
            cloud_review=False, deep_review=False, lock_dir=self.lock_dir,
        )
        complete_grill(self.repo, run_id, summary="Single shard", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)
        record_shard_pass(self.repo, run_id, "s1", head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        record_finding(
            self.repo, run_id, "F1", severity="P1", source="incident", summary="Bad input",
            evidence="log", fixed_by=self.main_sha, lock_dir=self.lock_dir,
        )
        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        options = {
            "layer": "layer_3_static_lint", "artifact": artifact, "summary": "Reject bad input",
            "rule_id": "no-bad", "lock_dir": self.lock_dir,
        }
        _write_lf(self.repo / fixture, "BAD\n")
        with self.assertRaisesRegex(GuardError, "missing bad-example fixture"):
            record_safeguard(self.repo, run_id, "F1", **options)
        _write_lf(self.repo / fixture, "GOOD\n")
        _git(self.repo, "add", fixture)
        _git(self.repo, "commit", "-m", "Add ineffective fixture")
        record_shard_pass(self.repo, run_id, "s1", head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        with self.assertRaisesRegex(GuardError, "does not flag"):
            record_safeguard(self.repo, run_id, "F1", **options)
        rule_source = (self.repo / artifact).read_text(encoding="utf-8")
        _write_lf(self.repo / artifact, "RULES = []\n")
        with self.assertRaisesRegex(GuardError, "check out the gated rule"):
            record_safeguard(self.repo, run_id, "F1", **options)
        _git(self.repo, "commit", "-am", "Remove the named rule")
        record_shard_pass(self.repo, run_id, "s1", head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        with self.assertRaisesRegex(GuardError, "expected exactly one registered rule"):
            record_safeguard(self.repo, run_id, "F1", **options)
        _write_lf(self.repo / artifact, rule_source)
        _write_lf(self.repo / fixture, "BAD\n")
        _git(self.repo, "commit", "-am", "Make fixture exercise the rule")
        head = _git(self.repo, "rev-parse", "HEAD")
        record_shard_pass(self.repo, run_id, "s1", head_sha=head, lock_dir=self.lock_dir)
        state = record_safeguard(self.repo, run_id, "F1", **options)
        self.assertEqual(state["status"], "ready_to_merge")
        proof = state["findings"]["F1"]["safeguard"]
        self.assertEqual(proof["rule_id"], "no-bad")
        self.assertEqual(set(proof["fixture_sha256"]), {fixture})
        candidate = git_read_tree_blobs(self.repo, head)
        finding = state["findings"]["F1"]
        _verify_safeguard_artifact(self.repo, head, candidate, run_id, "F1", finding, 15)
        candidate[fixture] = b"GOOD\n"
        with self.assertRaisesRegex(GuardError, "changed since safeguard recording"):
            _verify_safeguard_artifact(self.repo, head, candidate, run_id, "F1", finding, 15)

    def test_zero_reviewer_direct_route_and_replan_human_resolve(self) -> None:
        run_id = "run-zero-rev"
        init_run(
            self.repo,
            run_id,
            "Zero reviewer direct route",
            base_sha=self.main_sha,
            cloud_review=False,
            deep_review=False,
            lock_dir=self.lock_dir,
        )
        complete_grill(self.repo, run_id, summary="Direct", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)

        # Deterministic failure normalization check
        sig1 = normalize_failure("unittest", '2026-11-27T10:00:00Z File "/tmp/xyz/tools/a.py", line 12, in test_x\nAssertionError at 0x7ff12345')
        sig2 = normalize_failure("unittest", '2026-11-28T11:22:33Z File "C:\\Users\\u\\Temp\\abc\\tools\\a.py", line 99, in test_x\nAssertionError at 0xdeadbeef')
        self.assertEqual(sig1, sig2)

        # 3 strikes -> needs_replan -> apply-replan -> 3 more strikes -> blocked_human -> human-resolve
        for _ in range(3):
            st = retry_shard(self.repo, run_id, "s1", check_name="unittest", error_output="AssertionError", lock_dir=self.lock_dir)
        self.assertEqual(st["status"], "needs_replan")
        log_dead_end(self.repo, run_id, "s1", hypothesis="h1", outcome="failed", lock_dir=self.lock_dir)
        st = apply_replan(self.repo, run_id, plan_summary="New approach", lock_dir=self.lock_dir)
        self.assertEqual(st["status"], "locked")
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)
        for _ in range(3):
            st = retry_shard(self.repo, run_id, "s1", check_name="unittest", error_output="AssertionError", lock_dir=self.lock_dir)
        self.assertEqual(st["status"], "blocked_human")
        st = human_resolve(self.repo, run_id, action="resume", note="Fixed env", lock_dir=self.lock_dir)
        self.assertEqual(st["status"], "locked")
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)
        code_hash = compute_code_tree_sha256(self.repo, "HEAD", run_id=run_id)
        record_shard_pass(self.repo, run_id, "s1", code_tree_sha256=code_hash, lock_dir=self.lock_dir)
        st = submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        self.assertEqual(st["status"], "ready_to_merge")


class TestScenario4StackedPRAndContractAmendment(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.lock_dir = Path(self._tmp.name) / "locks"
        self.repo = _create_temp_repo(Path(self._tmp.name))
        self.main_sha = _template_main_sha()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_stacked_pr_blocks_policy_smuggling_against_origin_main(self) -> None:
        # Base branch smuggles a policy edit into AGENTS.md relative to origin/main.
        _git(self.repo, "checkout", "-b", "stack-base")
        _write_lf(self.repo / "AGENTS.md", "## Tampered in stack base\n")
        _git(self.repo, "add", "AGENTS.md")
        _git(self.repo, "commit", "-m", "stack base touches AGENTS.md")
        stack_base_sha = _git(self.repo, "rev-parse", "HEAD")

        # Child stacked PR only touches docs/guide.md relative to stack-base.
        _git(self.repo, "checkout", "-b", "stack-child")
        _write_lf(self.repo / "docs/guide.md", "child docs change\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "child docs change")
        child_head_sha = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        # Non-owner stacked PR must be rejected because mb_main..head_sha touches AGENTS.md!
        with self.assertRaises(GuardError) as ctx:
            verify_pr_integrity(
                self.repo,
                base_sha=stack_base_sha,
                head_sha=child_head_sha,
                pr_number=77,
                pr_author="untrusted-agent",
                pr_labels=[],
                github_client=FakeGitHubClient(),
            )
        self.assertIn("critical policy paths", str(ctx.exception))

    def test_contract_amendment_increments_revision_monotonically(self) -> None:
        run_id = "run-amend-1"
        init_run(self.repo, run_id, "Amend test", base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(self.repo, run_id, summary="Initial", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        st = lock_run(self.repo, run_id, lock_dir=self.lock_dir)
        self.assertEqual(st["contract_revision"], 1)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)

        st = request_contract_change(
            self.repo, run_id, "s1", reason="Need src/b.py", proposed_paths=["src/b.py"], lock_dir=self.lock_dir
        )
        self.assertEqual(st["status"], "needs_contract_amendment")

        st = resolve_contract_change(
            self.repo,
            run_id,
            decision="approve",
            add_paths={"s1": ["src/b.py"]},
            lock_dir=self.lock_dir,
        )
        self.assertEqual(st["contract_revision"], 2)
        self.assertEqual(st["status"], "locked")
        self.assertIn("src/b.py", st["shards"]["s1"]["allowed_paths"])

    def test_merge_conflict_fails_closed(self) -> None:
        _git(self.repo, "checkout", "-b", "conflict-branch")
        _write_lf(self.repo / "docs/guide.md", "branch version\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "branch edit")
        head_sha = _git(self.repo, "rev-parse", "HEAD")

        _git(self.repo, "checkout", "main")
        _write_lf(self.repo / "docs/guide.md", "main conflicting version\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "main edit")
        new_main = _git(self.repo, "rev-parse", "main")
        _git(self.repo, "update-ref", "refs/remotes/origin/main", new_main)

        with self.assertRaises(GuardError) as ctx:
            verify_pr_integrity(
                self.repo,
                base_sha=new_main,
                head_sha=head_sha,
                pr_number=88,
                pr_author="Morris-Zin",
                pr_labels=[],
                github_client=FakeGitHubClient(),
            )
        self.assertIn("merge-tree", str(ctx.exception))


class TestScenario5WindowsSafetyLeasesAndRollback(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp_path = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_case_and_directory_prefix_collisions(self) -> None:
        self.assertTrue(detect_case_collisions(["Sales.slint", "sales.slint"]))
        self.assertTrue(detect_case_collisions(["Src/a.py", "src/b.py"]))
        self.assertTrue(detect_case_collisions(["Src", "src/a.py"]))
        self.assertEqual(detect_case_collisions(["src/a.py", "src/b.py", "docs/readme.md"]), [])

    def test_case_sensitive_segment_globber(self) -> None:
        # * never crosses /
        self.assertTrue(glob_match("src/a.py", "src/*.py"))
        self.assertFalse(glob_match("src/sub/a.py", "src/*.py"))
        # ** matches 0 or more segments
        self.assertTrue(glob_match("src/a.py", "src/**/*.py"))
        self.assertTrue(glob_match("src/sub/deep/a.py", "src/**/*.py"))
        self.assertTrue(glob_match(".github/workflows/ci.yml", ".github/**"))
        # Strictly case-sensitive even on Windows!
        self.assertFalse(glob_match("Src/a.py", "src/*.py"))
        self.assertFalse(glob_match("agents.md", "AGENTS.md"))

    def test_git_mode_bans_symlink_and_gitlink_and_crlf_bom(self) -> None:
        repo = _create_temp_repo(self.tmp_path)
        main_sha = _git(repo, "rev-parse", "main")
        _git(repo, "checkout", "-b", "bad-modes")
        blob_sha = _git(repo, "hash-object", "-w", "--stdin", env_extra=None) if False else None
        proc = subprocess.run(
            ["git", "hash-object", "-w", "--stdin"],
            cwd=repo,
            input=b"README.md",
            stdout=subprocess.PIPE,
            check=True,
        )
        blob_sha = proc.stdout.decode().strip()
        # Add 120000 symlink directly in git index (works on Windows without symlink privileges!)
        _git(repo, "update-index", "--add", "--cacheinfo", f"120000,{blob_sha},link.txt")
        _git(repo, "commit", "-m", "add symlink")
        sym_head = _git(repo, "rev-parse", "HEAD")
        _git(repo, "checkout", "main")
        with self.assertRaises(GuardError) as ctx:
            verify_pr_integrity(
                repo,
                base_sha=main_sha,
                head_sha=sym_head,
                pr_number=91,
                pr_author="Morris-Zin",
                pr_labels=[],
                github_client=FakeGitHubClient(),
            )
        self.assertIn("120000", str(ctx.exception))

        # Check mode 160000 (gitlink)
        from autoloop.guard import TreeEntry

        self.assertTrue(check_tree_modes([TreeEntry("160000", "commit", main_sha, "submod")]))

        # Check CRLF and UTF-8 BOM rejection on governed files
        lf_errs = check_governed_lf_and_bom(
            {
                "tools/autoloop/sample.py": b"x = 1\r\n",
                "AGENTS.md": b"\xef\xbb\xbf# Agents\n",
                "docs/ordinary.md": b"crlf allowed outside governed\r\n",
            }
        )
        self.assertEqual(len(lf_errs), 2)

    def test_local_path_containment_and_reparse_point_rejection(self) -> None:
        root = self.tmp_path / "root"
        (root / "sub").mkdir(parents=True)
        safe = assert_safe_local_path(root, Path("sub/file.txt"))
        self.assertEqual(safe, (root / "sub/file.txt").resolve())

        with self.assertRaises(GuardError):
            assert_safe_local_path(root, Path("../outside.txt"))

        with mock.patch("autoloop.guard.is_windows_reparse_point", side_effect=lambda p: p.name == "sub"):
            with self.assertRaises(GuardError):
                assert_safe_local_path(root, Path("sub/file.txt"))

    def test_windows_openprocess_liveness_and_never_os_kill(self) -> None:
        host = socket.gethostname()

        class FakeWinAPI:
            def __init__(self, handle: int, err: int, wait_res: int, start_ns: int | None) -> None:
                self.handle = handle
                self.err = err
                self.wait_res = wait_res
                self.start_ns = start_ns
                self.closed: list[int] = []

            def open_process(self, access: int, inherit: bool, pid: int) -> tuple[int, int]:
                return self.handle, self.err

            def wait_for_single_object(self, handle: int, timeout_ms: int) -> int:
                return self.wait_res

            def get_process_creation_ns(self, handle: int) -> int | None:
                return self.start_ns

            def close_handle(self, handle: int) -> None:
                self.closed.append(handle)

        with mock.patch("os.kill", side_effect=AssertionError("os.kill must NEVER be called on Windows")):
            # ERROR_ACCESS_DENIED (5) => alive
            api_denied = FakeWinAPI(0, WIN_ERROR_ACCESS_DENIED, 0, None)
            self.assertTrue(is_pid_alive(1234, host, 100, _win_api=api_denied, _platform="win32"))
            self.assertEqual(api_denied.closed, [])

            # WAIT_TIMEOUT + matching creation time => alive & handle closed
            api_alive = FakeWinAPI(42, 0, WIN_WAIT_TIMEOUT, 9999)
            self.assertTrue(is_pid_alive(1234, host, 9999, _win_api=api_alive, _platform="win32"))
            self.assertEqual(api_alive.closed, [42])

            # WAIT_TIMEOUT + mismatched creation time (PID recycled) => dead & handle closed
            api_recycled = FakeWinAPI(43, 0, WIN_WAIT_TIMEOUT, 8888)
            self.assertFalse(is_pid_alive(1234, host, 9999, _win_api=api_recycled, _platform="win32"))
            self.assertEqual(api_recycled.closed, [43])

            # WAIT_OBJECT_0 (0) => exited/dead & handle closed
            api_dead = FakeWinAPI(44, 0, 0, 9999)
            self.assertFalse(is_pid_alive(1234, host, 9999, _win_api=api_dead, _platform="win32"))
            self.assertEqual(api_dead.closed, [44])

            # Remote host => None (cannot check PID remotely)
            self.assertIsNone(is_pid_alive(1234, "other-machine-xyz", 9999, _win_api=api_alive, _platform="win32"))

            # Live non-destructive current-process check on Windows
            if sys.platform == "win32":
                self.assertTrue(is_pid_alive(os.getpid(), host))

    def test_lease_crash_recovery_and_concurrent_mutex_contention(self) -> None:
        lock_dir = self.tmp_path / "locks"
        res_key = "repo:shard/A:docker\\perf"
        digest = resource_key_hash(res_key)
        lock_dir.mkdir(parents=True)

        # Simulate crashed creator leaving 0-byte lease and aged 0-byte mutex
        lease_file = lock_dir / f"{digest}.lease.json"
        mutex_file = lock_dir / f"{digest}.mutex"
        lease_file.write_bytes(b"")
        mutex_file.write_bytes(b"")
        old_time = time.time() - 5.0
        os.utime(mutex_file, (old_time, old_time))

        lease = acquire_lease(res_key, "worker-a", ttl_s=60.0, lock_dir=lock_dir, empty_grace_s=0.1)
        self.assertTrue(lease["reclaimed_previous"])
        self.assertEqual(lease["owner"], "worker-a")

        # Competing owner gets LeaseConflictError
        with self.assertRaises(LeaseConflictError):
            acquire_lease(res_key, "worker-b", ttl_s=60.0, lock_dir=lock_dir)

        # Renew & release work cleanly
        renewed = renew_lease(res_key, "worker-a", ttl_s=120.0, lock_dir=lock_dir, token=lease["token"])
        self.assertGreaterEqual(renewed["expires_at"], lease["expires_at"])
        self.assertTrue(release_lease(res_key, "worker-a", lock_dir=lock_dir, token=lease["token"]))
        self.assertIsNone(read_lease(res_key, lock_dir=lock_dir))

        # Concurrent mutex contention across threads guarantees mutual exclusion
        counter = {"n": 0}
        mpath = lock_dir / "shared.mutex"

        def _bump() -> None:
            for _ in range(10):
                with acquire_mutex(mpath, timeout_s=5.0):
                    cur = counter["n"]
                    time.sleep(0.002)
                    counter["n"] = cur + 1

        threads = [threading.Thread(target=_bump) for _ in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(counter["n"], 40)

    def test_safe_rollback_refuses_dirty_human_edits_inside_allowed_paths(self) -> None:
        repo = _create_temp_repo(self.tmp_path)
        lock_dir = self.tmp_path / "locks_rb"
        run_id = "run-rb"
        main_sha = _git(repo, "rev-parse", "main")
        init_run(repo, run_id, "Rollback safety", base_sha=main_sha, lock_dir=lock_dir)
        complete_grill(repo, run_id, summary="s1", shards={"s1": ["src/a.py"]}, lock_dir=lock_dir)
        lock_run(repo, run_id, lock_dir=lock_dir)
        start_shard(repo, run_id, "s1", lock_dir=lock_dir)

        # Two strikes succeed (no rollback yet)
        retry_shard(repo, run_id, "s1", check_name="t", error_output="AssertionError", lock_dir=lock_dir)
        retry_shard(repo, run_id, "s1", check_name="t", error_output="AssertionError", lock_dir=lock_dir)

        # Dirty human edit INSIDE allowed_paths (`src/a.py`) must refuse rollback with exit 4!
        _write_lf(repo / "src/a.py", "# precious human edit inside allowed_paths\n")
        with self.assertRaises(UnsafeRollbackError) as ctx:
            retry_shard(repo, run_id, "s1", check_name="t", error_output="AssertionError", rollback=True, lock_dir=lock_dir)
        self.assertEqual(ctx.exception.exit_code, EXIT_UNSAFE_ROLLBACK)
        with self.assertRaises(UnsafeRollbackError):
            assert_clean_worktree_for_rollback(repo)

    def test_sync_skill_dry_run_default_and_install(self) -> None:
        fake_home = self.tmp_path / "home"
        fake_home.mkdir()
        repo = _create_temp_repo(self.tmp_path)
        dry = cmd_sync_skill(repo, install=False, home=fake_home)
        self.assertEqual(dry["mode"], "dry-run")
        self.assertFalse((fake_home / ".claude/skills/autoloop/SKILL.md").exists())

        installed = cmd_sync_skill(repo, install=True, home=fake_home)
        self.assertEqual(installed["mode"], "install")
        src_bytes = (REPO_ROOT / "tools/autoloop/skill/SKILL.md").read_bytes()
        for rel in (
            ".claude/skills/autoloop/SKILL.md",
            ".codex/skills/autoloop/SKILL.md",
            ".gemini/antigravity/skills/autoloop/SKILL.md",
            ".agents/skills/autoloop/SKILL.md",
        ):
            self.assertEqual((fake_home / rel).read_bytes(), src_bytes)
        for rel in (".devin", ".claude", ".agents"):
            self.assertEqual((repo / rel / "skills/autoloop/SKILL.md").read_bytes(), src_bytes)
            self.assertEqual((REPO_ROOT / rel / "skills/autoloop/SKILL.md").read_bytes(), src_bytes)


class TestScenario6AllSevenEmbryoCoreRules(unittest.TestCase):
    rules_dir = REPO_ROOT / ".autoloop/rules"

    def _run_rules(self, file_map: dict[str, bytes]) -> dict[str, list]:
        # Always include valid synced skills unless specifically testing rule 7.
        base = {
            "tools/autoloop/skill/SKILL.md": (REPO_ROOT / "tools/autoloop/skill/SKILL.md").read_bytes(),
            ".devin/skills/autoloop/SKILL.md": (REPO_ROOT / ".devin/skills/autoloop/SKILL.md").read_bytes(),
        }
        base.update(file_map)
        violations = evaluate_file_map(self.rules_dir, base)
        grouped: dict[str, list] = {}
        for v in violations:
            grouped.setdefault(v.rule_id, []).append(v)
        return grouped

    def test_live_repo_has_zero_embryo_core_violations(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            rules = _create_temp_repo(Path(temp)) / ".autoloop/rules"
            self.assertEqual(lint_repo(REPO_ROOT, rules_dir=rules), [])

    def test_rule1_no_frappe_init_in_preload(self) -> None:
        # Positive: *preload*.py calling frappe.init
        pos1 = self._run_rules({"apps/khitmee_ops/gunicorn_preload.py": b"import frappe\nfrappe.init('site')\n"})
        self.assertIn("no-frappe-init-in-preload", pos1)

        # Positive: repo-local WSGI module referenced in perf-suite/docker/*.yaml
        pos2 = self._run_rules(
            {
                "perf-suite/docker/custom.yaml": b"command:\n  - gunicorn\n  - khitmee_ops.wsgi_entry:app\n",
                "apps/khitmee_ops/khitmee_ops/wsgi_entry.py": b"import frappe\nfrappe.connect()\n",
            }
        )
        self.assertIn("no-frappe-init-in-preload", pos2)

        # Negative: external frappe.app:application preserved
        neg = self._run_rules(
            {"perf-suite/docker/compose.base.yaml": (REPO_ROOT / "perf-suite/docker/compose.base.yaml").read_bytes()}
        )
        self.assertNotIn("no-frappe-init-in-preload", neg)

    def test_rule2_no_self_sigterm_single_worker(self) -> None:
        # Positive: reachable from hooks.after_request without workers >= 2 guard
        pos = self._run_rules(
            {
                "apps/khitmee_ops/khitmee_ops/hooks.py": b'after_request = ["khitmee_ops.api.memory.maybe_trim_heap"]\n',
                "apps/khitmee_ops/khitmee_ops/api/memory.py": (
                    b"import os, signal\n"
                    b"def _kill():\n    os.kill(os.getpid(), signal.SIGTERM)\n"
                    b"def maybe_trim_heap(response=None, request=None):\n    request.after_response.add(_kill)\n"
                ),
            }
        )
        self.assertIn("no-self-sigterm-single-worker", pos)

        # Negative: explicitly guarded by workers >= 2
        neg = self._run_rules(
            {
                "apps/khitmee_ops/khitmee_ops/hooks.py": b'after_request = ["khitmee_ops.api.memory.maybe_trim_heap"]\n',
                "apps/khitmee_ops/khitmee_ops/api/memory.py": (
                    b"import os, signal\n"
                    b"def maybe_trim_heap(workers=1):\n"
                    b"    if workers >= 2:\n"
                    b"        os.kill(os.getpid(), signal.SIGTERM)\n"
                ),
            }
        )
        self.assertNotIn("no-self-sigterm-single-worker", neg)

    def test_rule3_no_background_email_export(self) -> None:
        # Positive: truthy export_in_background + unstripped **form_dict forwarding
        pos = self._run_rules(
            {
                "apps/khitmee_ops/khitmee_ops/report/r.py": (
                    b"def run():\n    return export_query(export_in_background=True)\n"
                ),
            }
        )
        self.assertIn("no-background-email-export", pos)

        pos_fwd = self._run_rules(
            {
                "apps/khitmee_ops/khitmee_ops/api/r.py": (
                    b"def run(frappe):\n    return export_query(**frappe.form_dict)\n"
                ),
            }
        )
        self.assertIn("no-background-email-export", pos_fwd)

        # Negative: falsy export_in_background=False
        neg = self._run_rules(
            {
                "apps/khitmee_ops/khitmee_ops/report/r.py": (
                    b"def run():\n    return export_query(export_in_background=False)\n"
                ),
            }
        )
        self.assertNotIn("no-background-email-export", neg)

    def test_rule4_no_client_override_rate(self) -> None:
        # Positive: client JS & desktop payload
        pos = self._run_rules(
            {"apps/khitmee_ops/khitmee_ops/public/js/sales_counter.js": b"const p = { override_rate: true };\n"}
        )
        self.assertIn("no-client-override-rate", pos)

        # Negative: server-side vouchers.py and tools/perf_parity.py preserved
        neg = self._run_rules(
            {
                "apps/khitmee_ops/khitmee_ops/api/vouchers.py": b"def submit_sale(override_rate=False): pass\n",
                "tools/perf_parity.py": b"def test(): submit_sale(override_rate=True)\n",
            }
        )
        self.assertNotIn("no-client-override-rate", neg)

    def test_rule5_no_webview_in_native_desktop(self) -> None:
        # Negative: desktop-frontend absent (ignores print-companion)
        neg_absent = self._run_rules(
            {"print-companion/Cargo.toml": b'[package]\nname = "pc"\n[dependencies]\ntauri = "2"\n'}
        )
        self.assertNotIn("no-webview-in-native-desktop", neg_absent)

        # Positive: aliased package = "tauri" in desktop-frontend/Cargo.toml
        pos_alias = self._run_rules(
            {
                "desktop-frontend/Cargo.toml": (
                    b'[package]\nname = "df"\n[dependencies]\nmy_shell = { package = "tauri", version = "2.0" }\n'
                )
            }
        )
        self.assertIn("no-webview-in-native-desktop", pos_alias)

        # Positive: webview2-com in Cargo.lock
        pos_lock = self._run_rules(
            {
                "desktop-frontend/Cargo.toml": b'[package]\nname = "df"\n[dependencies]\nslint = "1.9"\n',
                "desktop-frontend/Cargo.lock": b'[[package]]\nname = "webview2-com"\nversion = "0.33.0"\n',
            }
        )
        self.assertIn("no-webview-in-native-desktop", pos_lock)

        # Negative: clean native slint desktop-frontend
        neg_clean = self._run_rules(
            {
                "desktop-frontend/Cargo.toml": b'[package]\nname = "df"\n[dependencies]\nslint = "1.9"\n',
                "desktop-frontend/Cargo.lock": b'[[package]]\nname = "slint"\nversion = "1.9.0"\n',
            }
        )
        self.assertNotIn("no-webview-in-native-desktop", neg_clean)

    def test_rule6_no_silent_zero_coercion_in_ledgers(self) -> None:
        # Positive: silent zero coercion in perf_eval_ledger, perf_parity, offload_spec
        pos_ledger = self._run_rules(
            {"tools/perf_eval_ledger.py": b"def parse_float(value):\n    if value is None:\n        return 0.0\n"}
        )
        self.assertIn("no-silent-zero-coercion-in-ledgers", pos_ledger)

        pos_parity = self._run_rules(
            {"tools/perf_parity.py": b"def as_number(value):\n    try:\n        return float(value)\n    except ValueError:\n        return 0\n"}
        )
        self.assertIn("no-silent-zero-coercion-in-ledgers", pos_parity)

        pos_offload = self._run_rules(
            {"perf-suite/offload/offload_spec.py": b"def normalize_number(value):\n    return value or 0\n"}
        )
        self.assertIn("no-silent-zero-coercion-in-ledgers", pos_offload)

        # Negative: non-parser sort key zero default preserved
        neg = self._run_rules(
            {
                "tools/perf_parity.py": b"def canonical_child_sort_key(row):\n    return round(row.get('qty') or 0, 4)\n",
                "perf-suite/offload/offload_spec.py": (REPO_ROOT / "perf-suite/offload/offload_spec.py").read_bytes(),
            }
        )
        self.assertNotIn("no-silent-zero-coercion-in-ledgers", neg)

    def test_rule7_autoloop_skill_parity_and_optin(self) -> None:
        # Positive: byte mismatch
        pos_diff = evaluate_file_map(
            self.rules_dir,
            {
                "tools/autoloop/skill/SKILL.md": b"---\ndisable-model-invocation: true\n---\nA\n",
                ".devin/skills/autoloop/SKILL.md": b"---\ndisable-model-invocation: true\n---\nB\n",
            },
        )
        self.assertTrue(any(v.rule_id == "autoloop-skill-parity-and-optin" for v in pos_diff))

        # Positive: missing disable-model-invocation: true
        pos_optin = evaluate_file_map(
            self.rules_dir,
            {
                "tools/autoloop/skill/SKILL.md": b"---\nname: autoloop\n---\nbody\n",
                ".devin/skills/autoloop/SKILL.md": b"---\nname: autoloop\n---\nbody\n",
            },
        )
        self.assertTrue(any(v.rule_id == "autoloop-skill-parity-and-optin" for v in pos_optin))

        # Positive: CRLF / BOM
        pos_crlf = evaluate_file_map(
            self.rules_dir,
            {
                "tools/autoloop/skill/SKILL.md": b"\xef\xbb\xbf---\r\ndisable-model-invocation: true\r\n---\r\n",
                ".devin/skills/autoloop/SKILL.md": b"\xef\xbb\xbf---\r\ndisable-model-invocation: true\r\n---\r\n",
            },
        )
        self.assertTrue(any(v.rule_id == "autoloop-skill-parity-and-optin" for v in pos_crlf))

    def test_cli_smoke_lint_and_dry_run_sync(self) -> None:
        import io
        from contextlib import redirect_stdout

        buf = io.StringIO()
        with tempfile.TemporaryDirectory() as temp, redirect_stdout(buf):
            self.assertEqual(cli_main(["--repo", str(_create_temp_repo(Path(temp))), "lint"]), 0)
            self.assertEqual(cli_main(["--repo", str(REPO_ROOT), "sync-skill", "--dry-run"]), 0)
            self.assertEqual(cli_main(["--repo", str(REPO_ROOT), "bootstrap-repo", "--dry-run"]), 0)


class TestBackendSafeguardRules(unittest.TestCase):
    def setUp(self) -> None:
        self.rules_dir = REPO_ROOT / ".autoloop/rules"
        self.rules = dict(load_rules_from_dir(self.rules_dir))

    def test_each_backend_rule_flags_its_bad_example(self) -> None:
        fixture_root = self.rules_dir / "fixtures"
        backend_rules = {path.name for path in fixture_root.iterdir() if path.is_dir()}
        self.assertTrue({
            "fastpath-must-keep-upstream-validation", "stock-row-locks-only-in-stock-locks",
            "no-chmod-on-operator-paths", "report-columns-have-fieldname-or-key",
            "bench-results-typed-gated", "wsl-scripts-lf", "test-stubs-restored",
        } <= backend_rules)
        for directory in sorted(fixture_root.iterdir()):
            if not directory.is_dir():
                continue
            with self.subTest(rule=directory.name):
                examples = {
                    path.relative_to(directory).as_posix(): path.read_bytes()
                    for path in directory.rglob("*") if path.is_file()
                }
                hits = self.rules[directory.name](examples)
                self.assertTrue(any(hit["path"] in examples for hit in hits))

    def test_bench_rule_accepts_typed_classifier_only_with_guard_before_records(self) -> None:
        rule = self.rules["bench-results-typed-gated"]
        path = "tools/perf_bench_inner.py"
        header = "from perf_gp_result import UnavailableGrossProfit, classify_gross_profit_result\n"
        good = header + (
            "def run(cases, fast_gp_execute):\n"
            "    benchmarks = {}\n"
            "    for label, flt in cases:\n"
            "        result = classify_gross_profit_result(fast_gp_execute(flt))\n"
            "        if isinstance(result, UnavailableGrossProfit):\n"
            "            benchmarks[label] = unavailable_report_measurement(result.reason)\n"
            "            continue\n"
            "        benchmarks[label] = {'wall_ms': 1}\n"
        )
        self.assertEqual(rule({path: good.encode()}), [])
        no_guard = good.replace(
            "        if isinstance(result, UnavailableGrossProfit):\n"
            "            benchmarks[label] = unavailable_report_measurement(result.reason)\n"
            "            continue\n",
            "",
        )
        self.assertTrue(rule({path: no_guard.encode()}))
        early_record = good.replace(
            "        result = classify_gross_profit_result(fast_gp_execute(flt))\n",
            "        result = classify_gross_profit_result(fast_gp_execute(flt))\n"
            "        benchmarks[label] = {'wall_ms': 1}\n",
            1,
        )
        self.assertTrue(rule({path: early_record.encode()}))
        unavailable_store = "            benchmarks[label] = unavailable_report_measurement(result.reason)\n"
        discarded_return = good.replace(
            unavailable_store,
            "            unavailable_report_measurement(result.reason)\n"
            "            benchmarks[label] = {'wall_ms': 1}\n",
        )
        overwritten_record = good.replace(
            unavailable_store, unavailable_store + "            benchmarks[label] = {'wall_ms': 1}\n",
        )
        updated_record = good.replace(
            unavailable_store, unavailable_store + "            benchmarks.update({label: {'wall_ms': 1}})\n",
        )
        wrong_label = good.replace(unavailable_store, unavailable_store.replace("[label]", "['other']"))
        for mutation in (discarded_return, overwritten_record, updated_record, wrong_label):
            with self.subTest(mutation=mutation):
                self.assertTrue(rule({path: mutation.encode()}))

    def test_stock_locks_accept_the_adr0003_planner_in_plan_order(self) -> None:
        path = "apps/khitmee_ops/khitmee_ops/api/stock_locks.py"
        raw = (TOOLS_DIR / "autoloop/fixtures/stock_locks_adr0003.py").read_bytes()
        rule = self.rules["stock-row-locks-only-in-stock-locks"]
        self.assertEqual(rule({path: raw}), [])
        reversed_items = raw.replace(b"for item in plan.items:", b"for item in reversed(plan.items):")
        self.assertTrue(any("plan.items order" in v["message"] for v in rule({path: reversed_items})))
        orphaned_lock = raw + (
            b"\n\ndef out_of_order():\n"
            b"    frappe.db.sql('SELECT name FROM tabBin WHERE name = %s FOR UPDATE', ('BIN',))\n"
        )
        self.assertTrue(any("ordered stock_locks helpers" in v["message"] for v in rule({path: orphaned_lock})))
        outside = {"apps/khitmee_ops/khitmee_ops/api/other.py": (
            b"def lock():\n    frappe.db.sql('SELECT name FROM tabItem LOCK IN SHARE MODE')\n"
        )}
        self.assertEqual([v["path"] for v in rule(outside)], list(outside))

    def test_stock_rule_rejects_size_dependent_order_on_overlapping_plans(self) -> None:
        path = "apps/khitmee_ops/khitmee_ops/api/stock_locks.py"
        raw = (TOOLS_DIR / "autoloop/fixtures/stock_locks_adr0003.py").read_bytes()
        rule = self.rules["stock-row-locks-only-in-stock-locks"]
        for aliases, coordinates in (
            ("item_aliases", ("A", "B", "C")),
            ("aliases", (("A", "W"), ("B", "W"), ("C", "W"))),
        ):
            with self.subTest(aliases=aliases):
                canonical = f"tuple(sorted(set({aliases}.values())))"
                conditional = f"tuple(sorted(set({aliases}.values()), reverse=len({aliases}) > 2))"
                small = dict(enumerate(coordinates[:2]))
                large = dict(enumerate(coordinates))
                namespace = {"__builtins__": {"tuple": tuple, "sorted": sorted, "set": set, "len": len}}
                small_order = eval(conditional, namespace, {aliases: small})
                large_order = eval(conditional, namespace, {aliases: large})
                self.assertEqual(small_order, coordinates[:2])
                self.assertEqual(tuple(key for key in large_order if key in small_order), small_order[::-1])
                self.assertIn(canonical.encode(), raw)
                mutation = raw.replace(canonical.encode(), conditional.encode(), 1)
                self.assertTrue(any("canonical ascending" in item["message"] for item in rule({path: mutation})))

        marker = b"\tfor item in plan.items:\n"
        mutation = raw.replace(
            marker,
            b"\tif len(plan.items) > 2:\n"
            b"\t\tplan = replace(plan, items=plan.items[::-1])\n" + marker,
            1,
        )
        self.assertTrue(any("preserve planned Item and Bin order" in v["message"] for v in rule({path: mutation})))

    def test_stubs_allow_patches_and_matching_cleanups(self) -> None:
        path = "apps/khitmee_ops/khitmee_ops/tests/test_new.py"
        source = b"""
import frappe as f
import unittest
from unittest.mock import patch

class TestReport(unittest.TestCase):
    def setUp(self):
        previous = f.throw
        self.addCleanup(setattr, f, "throw", previous)
        f.throw = lambda message: None
        self.install()

    def install(self):
        self.old_db = f.db
        f.db = object()
        self.addCleanup(self.restore_db)

    def restore_db(self):
        f.db = self.old_db

    def test_report(self):
        with patch.object(f, "get_doc"):
            pass
"""
        rule = self.rules["test-stubs-restored"]
        self.assertEqual(rule({path: source}), [])
        hits = rule({path: source.replace(b' "throw", previous', b' "get_doc", previous')})
        self.assertEqual(len(hits), 1)
        self.assertIn("frappe.throw", hits[0]["message"])

    def test_wsl_attributes_reject_nested_overrides(self) -> None:
        attrs = (REPO_ROOT / ".gitattributes").read_bytes()
        files = {".gitattributes": attrs, "tools/script.sh": b"#!/bin/sh\n"}
        rule = self.rules["wsl-scripts-lf"]
        self.assertEqual(rule(files), [])
        self.assertEqual(
            [hit["path"] for hit in rule({**files, "tools/.gitattributes": b"*.sh text eol=crlf\n"})],
            ["tools/script.sh"],
        )

    def test_legacy_stub_baseline_matches_lf_and_crlf_fixtures(self) -> None:
        path = "apps/khitmee_ops/khitmee_ops/tests/test_memory_hooks_unit.py"
        rule = self.rules["test-stubs-restored"]
        fixture = TOOLS_DIR / "autoloop/fixtures/memory_hooks_legacy.py"
        lf = fixture.read_bytes().replace(b"\r\n", b"\n")
        assignment = b"    frappe.form_dict = {}"
        self.assertIn(assignment, lf)
        for newline in (b"\n", b"\r\n"):
            with self.subTest(newline=newline):
                source = lf.replace(b"\n", newline)
                self.assertEqual(rule({path: source}), [])
                changed = source.replace(assignment, b"    frappe.form_dict = {'new': True}")
                duplicate = source.replace(assignment, assignment + newline + assignment)
                for edited in (changed, duplicate):
                    hits = rule({path: edited})
                    self.assertEqual(len(hits), 1)
                    self.assertIn("frappe.form_dict", hits[0]["message"])

    def test_wsl_missing_root_directive_counts_once_even_when_a_shard_adds_scripts(self) -> None:
        rule = self.rules["wsl-scripts-lf"]
        attrs = (REPO_ROOT / ".gitattributes").read_bytes().replace(b"*.py text eol=lf", b"*.py text eol=crlf")
        files = {".gitattributes": attrs, "perf-suite/old.py": b"pass\n"}
        inherited = rule(files)
        self.assertEqual([hit["path"] for hit in inherited], [".gitattributes"])
        files["perf-suite/new.py"] = b"pass\n"
        self.assertEqual(rule(files), inherited)
        files["perf-suite/.gitattributes"] = b"new.py text eol=crlf\n"
        self.assertEqual([hit["path"] for hit in rule(files)], [".gitattributes", "perf-suite/new.py"])


class TestScenario7ReviewFixRegressions(unittest.TestCase):
    """Regression suite covering all 13 Astra findings & 15 PR review threads."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp_path = Path(self._tmp.name)
        self.repo = _create_temp_repo(self.tmp_path)
        self.main_sha = _template_main_sha()
        self.lock_dir = self.tmp_path / "locks"

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_bootstrap_ruleset_binds_github_actions_and_thread_resolution(self) -> None:
        boot = cmd_bootstrap_repo(self.repo, repo_slug="Morris-Zin/Embryo", dry_run=True)
        rules = boot["ruleset"]["rules"]
        pr_rule = next(r for r in rules if r["type"] == "pull_request")["parameters"]
        self.assertTrue(pr_rule["required_review_thread_resolution"])
        checks = next(r for r in rules if r["type"] == "required_status_checks")["parameters"]["required_status_checks"]
        contexts = {c["context"]: c.get("integration_id") for c in checks}
        self.assertEqual(
            contexts,
            {
                "autoloop-preflight": 15368,
                "autoloop-candidate-checks": 15368,
                "autoloop-integrity": 15368,
            },
        )

    def test_issue_only_enrollment_sticky_and_contract_requires_pr_number(self) -> None:
        # Owner creates contract bound to PR #55 on Issue #10, without pr label or .autoloop/runs file on branch.
        run_id = "run-issue-sticky"
        init_run(self.repo, run_id, "Issue bound", issue_number=10, pr_number=55, base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(self.repo, run_id, summary="g", shards={"s1": ["docs/guide.md"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, base_sha=self.main_sha, pr_number=55, lock_dir=self.lock_dir)
        pub = publish_contract(self.repo, run_id, lock_dir=self.lock_dir)

        _git(self.repo, "checkout", "-b", "evade-gate")
        _write_lf(self.repo / "docs/guide.md", "edited without run checkpoint\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "work for #10")
        head_sha = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        gh = FakeGitHubClient(
            comments_by_number={
                10: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub["comment_markdown"]}]
            }
        )
        # Must NOT return non-enrolled-pass: issue #10 binds PR #55 -> fails because run checkpoint absent!
        with self.assertRaises(GuardError) as ctx:
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=head_sha,
                pr_number=55,
                pr_author="contributor",
                pr_labels=[],
                github_client=gh,
                pr_body="Part of #10",
            )
        self.assertIn("active run checkpoint", str(ctx.exception))

        # Owner contract omitting pr_number cannot borrow candidate checkpoint pr_number!
        init_run(self.repo, "run-no-pr", "No PR in contract", issue_number=12, base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(
            self.repo,
            "run-no-pr",
            summary="g",
            shards={"s1": ["docs/guide.md"]},
            cloud_review=False,
            deep_review=False,
            lock_dir=self.lock_dir,
        )
        lock_run(self.repo, "run-no-pr", base_sha=self.main_sha, lock_dir=self.lock_dir)
        pub_nopr = publish_contract(self.repo, "run-no-pr", lock_dir=self.lock_dir)
        start_shard(self.repo, "run-no-pr", "s1", lock_dir=self.lock_dir)

        # Candidate sets pr_number in checkpoint JSON, commits & passes locally
        _git(self.repo, "checkout", "-b", "nopr-branch")
        _write_lf(self.repo / "docs/guide.md", "cand\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "docs")
        h2 = compute_code_tree_sha256(self.repo, "HEAD", run_id="run-no-pr")
        record_shard_pass(self.repo, "run-no-pr", "s1", code_tree_sha256=h2, head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        submit_for_review(self.repo, "run-no-pr", lock_dir=self.lock_dir)
        run_json = load_run(self.repo, "run-no-pr")
        run_json["pr_number"] = 99
        _write_lf(self.repo / ".autoloop/runs/run-no-pr.json", json.dumps(run_json, indent=2) + "\n")
        _git(self.repo, "add", ".autoloop/runs/run-no-pr.json")
        _git(self.repo, "commit", "-m", "checkpoint")
        nopr_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        gh_nopr = FakeGitHubClient(
            comments_by_number={
                12: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub_nopr["comment_markdown"]}]
            }
        )
        with self.assertRaises(GuardError) as ctx_nopr:
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=nopr_head,
                pr_number=99,
                pr_author="contributor",
                pr_labels=[],
                github_client=gh_nopr,
                candidate_checks_result="success",
            )
        self.assertIn("missing required pr_number", str(ctx_nopr.exception))

        # bind_pr on branch bumps contract_revision and produces valid PR-bound contract that passes CI
        _git(self.repo, "checkout", "nopr-branch")
        st_bound = bind_pr(self.repo, "run-no-pr", pr_number=99, lock_dir=self.lock_dir)
        self.assertEqual(st_bound["pr_number"], 99)
        self.assertGreaterEqual(st_bound["contract_revision"], 2)
        pub_bound = publish_contract(self.repo, "run-no-pr", lock_dir=self.lock_dir)
        _git(self.repo, "add", ".autoloop/runs/run-no-pr.json")
        _git(self.repo, "commit", "-m", "bind pr 99")
        bound_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")
        gh_bound = FakeGitHubClient(
            comments_by_number={
                12: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub_bound["comment_markdown"]}]
            }
        )
        h_bound = compute_code_tree_sha256(self.repo, bound_head, run_id="run-no-pr")
        res_bound = verify_pr_integrity(
            self.repo,
            base_sha=self.main_sha,
            head_sha=bound_head,
            pr_number=99,
            pr_author="contributor",
            pr_labels=[],
            github_client=gh_bound,
            candidate_checks_result="success",
            trusted_shard_results={"s1": h_bound},
        )
        self.assertEqual(res_bound["verdict"], "enrolled-pass")
        self.assertNotIn("runs_on", res_bound["shard_checks"][0])
        output = self.repo / "github-output.txt"
        with mock.patch("autoloop.cli._github_client_factory", return_value=gh_bound), redirect_stdout(io.StringIO()):
            self.assertEqual(cli_main([
                "--repo", str(self.repo), "verify-pr-integrity", "--mode", "preflight",
                "--base-sha", self.main_sha, "--head-sha", bound_head, "--pr-number", "99",
                "--pr-author", "contributor", "--repo-slug", "owner/repo", "--github-output", str(output),
            ]), 0)
        outputs = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
        self.assertEqual(json.loads(outputs["shard_matrix_json"])[0]["runs_on"], "ubuntu-latest")

    def test_superseded_approval_unresolved_threads_and_safeguard_artifact_verified(self) -> None:
        run_id = "run-superseded"
        init_run(
            self.repo,
            run_id,
            "Review & safeguard checks",
            issue_number=20,
            pr_number=21,
            base_sha=self.main_sha,
            lock_dir=self.lock_dir,
        )
        complete_grill(
            self.repo,
            run_id,
            summary="g",
            shards={"s1": ["src/a.py", "tools/test_f1_guard.py"]},
            shard_checks={"s1": ["python -c \"print('ok')\""]},
            shard_runners={"s1": "windows-latest"},
            lock_dir=self.lock_dir,
        )
        lock_run(self.repo, run_id, base_sha=self.main_sha, pr_number=21, lock_dir=self.lock_dir)
        pub = publish_contract(self.repo, run_id, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)

        _git(self.repo, "checkout", "-b", "feat/sg")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 42\n")
        _write_lf(self.repo / "tools/test_f1_guard.py", "import unittest\n")
        _git(self.repo, "add", "src/a.py", "tools/test_f1_guard.py")
        _git(self.repo, "commit", "-m", "fix + test")
        h = compute_code_tree_sha256(self.repo, "HEAD", run_id=run_id)
        record_shard_pass(self.repo, run_id, "s1", code_tree_sha256=h, head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        record_review(
            self.repo, run_id, stage="cloud", verdict="reject", reviewer="alice", code_tree_sha256=h,
            findings=[{"finding_id": "F1", "summary": "Add guard"}], lock_dir=self.lock_dir,
        )
        resolve_finding(self.repo, run_id, "F1", fix_summary="fixed", lock_dir=self.lock_dir)
        record_shard_pass(self.repo, run_id, "s1", code_tree_sha256=h, head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        record_review(self.repo, run_id, stage="cloud", verdict="pass", reviewer="alice", code_tree_sha256=h, lock_dir=self.lock_dir)
        record_review(self.repo, run_id, stage="deep", verdict="pass", reviewer="bob", code_tree_sha256=h, lock_dir=self.lock_dir)
        record_safeguard(
            self.repo,
            run_id,
            "F1",
            layer="layer_4_runtime_test",
            artifact="tools/test_f1_guard.py",
            summary="Added test_f1_guard.py",
            why_not_static="Runtime contract check",
            lock_dir=self.lock_dir,
        )
        _git(self.repo, "add", f".autoloop/runs/{run_id}.json")
        _git(self.repo, "commit", "-m", "checkpoint")
        pr_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        # Superseded approval (APPROVED then CHANGES_REQUESTED by same reviewer) MUST fail!
        gh_superseded = FakeGitHubClient(
            comments_by_number={
                20: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub["comment_markdown"]}]
            },
            pr_reviews=[
                {"id": 1, "user": "Morris-Zin", "state": "APPROVED", "commit_id": pr_head},
                {"id": 2, "user": "Morris-Zin", "state": "CHANGES_REQUESTED", "commit_id": pr_head},
            ],
        )
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=21, pr_author="devin-worker",
                pr_labels=[], github_client=gh_superseded, candidate_checks_result="success",
            )

        # Unresolved review thread is surfaced as telemetry (not a deadlocking CI error,
        # since native GitHub Ruleset enforces required_review_thread_resolution), AND
        # finalize with candidate_checks_result must NEVER call get_check_runs (no checks:read needed).
        gh_unresolved = FakeGitHubClient(
            comments_by_number={
                20: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub["comment_markdown"]}]
            },
            pr_reviews=[{"id": 3, "user": "Morris-Zin", "state": "APPROVED", "commit_id": pr_head}],
            review_threads=[{"id": "PRRT_1", "isResolved": False, "comments": [{"author": "alice", "body": "Fix"}]}],
            forbid_check_runs=True,
        )
        fin_unres = verify_pr_integrity(
            self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=21, pr_author="devin-worker",
            pr_labels=[], github_client=gh_unresolved, mode="finalize", candidate_checks_result="success",
            trusted_shard_results={"s1": h},
        )
        self.assertEqual(fin_unres["verdict"], "enrolled-pass")
        self.assertEqual(fin_unres["unresolved_review_threads"], 1)

        # Preflight returns frozen shard checks; Finalize passes when thread resolved & approval clean
        gh_ok = FakeGitHubClient(
            comments_by_number={
                20: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub["comment_markdown"]}]
            },
            pr_reviews=[{"id": 3, "user": "Morris-Zin", "state": "APPROVED", "commit_id": pr_head}],
            review_threads=[{"id": "PRRT_1", "isResolved": True, "comments": [{"author": "alice", "body": "Fix"}]}],
            forbid_check_runs=True,
        )
        pre = verify_pr_integrity(
            self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=21, pr_author="devin-worker",
            pr_labels=[], github_client=gh_ok, mode="preflight",
        )
        self.assertEqual(pre["verdict"], "enrolled-preflight")
        self.assertEqual(pre["shard_checks"], [
            {"shard_id": "s1", "checks": ['python -c "print(\'ok\')"'], "runs_on": "windows-latest"},
        ])
        output = self.repo / "github-output.txt"
        with mock.patch("autoloop.cli._github_client_factory", return_value=gh_ok), redirect_stdout(io.StringIO()):
            self.assertEqual(cli_main([
                "--repo", str(self.repo), "verify-pr-integrity", "--mode", "preflight",
                "--base-sha", self.main_sha, "--head-sha", pr_head, "--pr-number", "21",
                "--pr-author", "devin-worker", "--repo-slug", "owner/repo", "--github-output", str(output),
            ]), 0)
        outputs = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
        self.assertEqual(json.loads(outputs["shard_matrix_json"]), [
            {"shard_id": "s1", "shard_key": hashlib.sha256(b"s1").hexdigest()[:16], "runs_on": "windows-latest"},
        ])
        fin = verify_pr_integrity(
            self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=21, pr_author="devin-worker",
            pr_labels=[], github_client=gh_ok, mode="finalize", candidate_checks_result="success",
            trusted_shard_results={"s1": h},
        )
        self.assertEqual(fin["verdict"], "enrolled-pass")
        self.assertEqual(fin["unresolved_review_threads"], 0)

    def test_unattributed_stacked_commit_rejected_on_policy_exception(self) -> None:
        _git(self.repo, "checkout", "-b", "stack-base")
        _write_lf(self.repo / "AGENTS.md", "## Edited in unattributed commit\n")
        _git(self.repo, "add", "AGENTS.md")
        _git(self.repo, "commit", "-m", "base edit")
        base_sha = _git(self.repo, "rev-parse", "HEAD")

        _git(self.repo, "checkout", "-b", "stack-child")
        _write_lf(self.repo / "docs/guide.md", "child edit\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "child")
        child_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        # Missing commit provenance in both pr_commits and get_commit must REJECT even for pr_author=Morris-Zin!
        gh_missing = FakeGitHubClient(
            pr_commits=[
                {
                    "sha": child_head,
                    "author_login": "Morris-Zin",
                    "committer_login": "Morris-Zin",
                    "author_type": "User",
                    "committer_type": "User",
                }
            ]
        )
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo, base_sha=base_sha, head_sha=child_head, pr_number=31,
                pr_author="Morris-Zin", pr_labels=[], github_client=gh_missing,
            )

    def test_cli_multi_shard_worktree_clean_check_all_shards_safeguard_and_refresh_base(self) -> None:
        wt_a = self.tmp_path / "wt_a"
        wt_b = self.tmp_path / "wt_b"
        _git(self.repo, "worktree", "add", "-b", "feat/shard-a", str(wt_a), self.main_sha)
        _git(self.repo, "worktree", "add", "-b", "feat/shard-b", str(wt_b), self.main_sha)
        try:
            run_id = "run-wt-multi"
            init_run(self.repo, run_id, "WT Multi", pr_number=44, base_sha=self.main_sha, lock_dir=self.lock_dir)
            complete_grill(
                self.repo,
                run_id,
                summary="Two shards",
                shards={"shard_a": ["src/a.py"], "shard_b": ["src/b.py", "tools/test_f1.py"]},
                lock_dir=self.lock_dir,
            )
            lock_run(self.repo, run_id, base_sha=self.main_sha, pr_number=44, lock_dir=self.lock_dir)
            start_shard(self.repo, run_id, "shard_a", worktree_path=str(wt_a), lock_dir=self.lock_dir)
            start_shard(self.repo, run_id, "shard_b", worktree_path=str(wt_b), lock_dir=self.lock_dir)

            # Dirty worktree must refuse `cli check`
            _write_lf(wt_a / "src/a.py", "def a():\n    return 11\n")
            self.assertNotEqual(cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--shard", "shard_a", "--skip-fast-check"]), 0)

            _git(wt_a, "add", "src/a.py")
            _git(wt_a, "commit", "-m", "shard a work")
            sha_a = _git(wt_a, "rev-parse", "HEAD")
            # Mismatched --head-ref vs HEAD must refuse `cli check`
            self.assertNotEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--shard", "shard_a", "--head-ref", self.main_sha, "--skip-fast-check"]),
                0,
            )

            # Clean `cli check --shard shard_a` uses registered `wt_a` automatically
            self.assertEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--shard", "shard_a", "--skip-fast-check"]),
                0,
            )
            _write_lf(wt_b / "src/b.py", "def b():\n    return 22\n")
            _git(wt_b, "add", "src/b.py")
            _git(wt_b, "commit", "-m", "shard b work")
            sha_b = _git(wt_b, "rev-parse", "HEAD")
            self.assertEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--shard", "shard_b", "--skip-fast-check"]),
                0,
            )

            # Integrate both shard branches into coordinator checkout and run `--all-shards`
            _git(self.repo, "checkout", "-b", "feat/integrated", self.main_sha)
            _git(self.repo, "merge", "--no-ff", "-m", "merge a", "feat/shard-a")
            _git(self.repo, "merge", "--no-ff", "-m", "merge b", "feat/shard-b")
            int_sha = _git(self.repo, "rev-parse", "HEAD")
            self.assertEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--all-shards", "--skip-fast-check"]),
                0,
            )
            st = load_run(self.repo, run_id)
            self.assertEqual(st["status"], "gate_passed")
            self.assertEqual(st["last_integrated_sha"], int_sha)
            # Shard-local rollback anchors MUST stay shard-local (not overwritten with integration commit)
            self.assertEqual(st["shards"]["shard_a"]["last_green_sha"], sha_a)
            self.assertEqual(st["shards"]["shard_b"]["last_green_sha"], sha_b)

            # Review -> reject F1 -> shard_a strikes out -> clean shard-local rollback on wt_a without UnsafeRollbackError!
            submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
            h1 = st["shards"]["shard_a"]["passed_code_tree_sha256"]
            record_review(
                self.repo, run_id, stage="cloud", verdict="reject", reviewer="alice", code_tree_sha256=h1,
                findings=[{"finding_id": "F1", "summary": "Add test"}], lock_dir=self.lock_dir,
            )
            _write_lf(wt_a / "src/a.py", "def a():\n    return -999\n")
            _git(wt_a, "add", "src/a.py")
            _git(wt_a, "commit", "-m", "bad fix in a")
            for attempt in range(3):
                st_r = retry_shard(
                    self.repo, run_id, "shard_a", check_name="pytest", error_output=f"fail {attempt}",
                    rollback=True, lock_dir=self.lock_dir,
                )
            self.assertEqual(st_r["status"], "needs_replan")
            self.assertEqual((wt_a / "src/a.py").read_text(encoding="utf-8"), "def a():\n    return 11\n")
            apply_replan(self.repo, run_id, plan_summary="Re-run cleanly", shard_id="shard_a", lock_dir=self.lock_dir)
            start_shard(self.repo, run_id, "shard_a", worktree_path=str(wt_a), lock_dir=self.lock_dir)
            self.assertEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--shard", "shard_a", "--skip-fast-check"]),
                0,
            )
            # Refresh integration branch to include shard_a's rollback commit, then verify --all-shards & safeguard flow
            _git(self.repo, "merge", "--no-ff", "-m", "merge a rollback", "feat/shard-a")
            resolve_finding(self.repo, run_id, "F1", fix_summary="fixed", lock_dir=self.lock_dir)
            self.assertEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--all-shards", "--skip-fast-check"]),
                0,
            )
            h1_post = load_run(self.repo, run_id)["shards"]["shard_a"]["passed_code_tree_sha256"]
            submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
            record_review(self.repo, run_id, stage="cloud", verdict="pass", reviewer="alice", code_tree_sha256=h1_post, lock_dir=self.lock_dir)
            record_review(self.repo, run_id, stage="deep", verdict="pass", reviewer="bob", code_tree_sha256=h1_post, lock_dir=self.lock_dir)
            self.assertEqual(load_run(self.repo, run_id)["status"], "safeguard_pending")

            # Add regression test committed under shard_b scope -> re-run `--all-shards` -> transitions to gate_passed!
            _write_lf(self.repo / "tools/test_f1.py", "def test_ok():\n    pass\n")
            _git(self.repo, "add", "tools/test_f1.py")
            _git(self.repo, "commit", "-m", "add safeguard test")
            self.assertEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--all-shards", "--skip-fast-check"]),
                0,
            )
            st_recheck = load_run(self.repo, run_id)
            self.assertEqual(st_recheck["status"], "gate_passed")
            h2 = st_recheck["shards"]["shard_a"]["passed_code_tree_sha256"]
            self.assertNotEqual(h2, h1_post)
            submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
            record_review(self.repo, run_id, stage="cloud", verdict="pass", reviewer="alice", code_tree_sha256=h2, lock_dir=self.lock_dir)
            record_review(self.repo, run_id, stage="deep", verdict="pass", reviewer="bob", code_tree_sha256=h2, lock_dir=self.lock_dir)
            record_safeguard(
                self.repo, run_id, "F1", layer="layer_4_runtime_test", artifact="tools/test_f1.py",
                summary="Added test_f1", why_not_static="Runtime check", lock_dir=self.lock_dir,
            )
            self.assertEqual(load_run(self.repo, run_id)["status"], "ready_to_merge")

            # Base refresh & post-ready contract amendment work cleanly AND clear has_passed_individually!
            st_req = request_contract_change(self.repo, run_id, "shard_a", reason="Expand", proposed_paths=["README.md"], lock_dir=self.lock_dir)
            self.assertEqual(st_req["status"], "needs_contract_amendment")
            resolve_contract_change(self.repo, run_id, decision="approve", add_paths={"shard_a": ["README.md"]}, lock_dir=self.lock_dir)
            _git(self.repo, "checkout", "main")
            _write_lf(self.repo / "README.md", "# Updated main M2\n")
            _git(self.repo, "add", "README.md")
            _git(self.repo, "commit", "-m", "main M2")
            m2_sha = _git(self.repo, "rev-parse", "HEAD")
            st_ref = refresh_base(self.repo, run_id, new_base_sha=m2_sha, lock_dir=self.lock_dir)
            self.assertEqual(st_ref["status"], "locked")
            self.assertFalse(st_ref["shards"]["shard_a"]["has_passed_individually"])
            self.assertFalse(st_ref["shards"]["shard_b"]["has_passed_individually"])
            start_shard(self.repo, run_id, "shard_a", worktree_path=str(wt_a), lock_dir=self.lock_dir)
            start_shard(self.repo, run_id, "shard_b", worktree_path=str(wt_b), lock_dir=self.lock_dir)
            self.assertEqual(
                cli_main(["--repo", str(self.repo), "check", "--run-id", run_id, "--all-shards", "--skip-fast-check"]),
                EXIT_ILLEGAL_TRANSITION,
            )
        finally:
            subprocess.run(["git", "checkout", "main"], cwd=self.repo, capture_output=True)
            subprocess.run(["git", "worktree", "remove", "--force", str(wt_a)], cwd=self.repo, capture_output=True)
            subprocess.run(["git", "worktree", "remove", "--force", str(wt_b)], cwd=self.repo, capture_output=True)

    def test_local_allow_policy_paths_and_rollback_restore_and_oversized_blobs(self) -> None:
        # Local allow_policy_paths authorization
        run_id = "run-pol-rb"
        _git(self.repo, "checkout", "-b", "feat/pol")
        init_run(self.repo, run_id, "Policy & Rollback", base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(
            self.repo, run_id, summary="p", shards={"s1": ["src/a.py", "AGENTS.md"]},
            allow_policy_paths=["AGENTS.md"], lock_dir=self.lock_dir,
        )
        lock_run(self.repo, run_id, base_sha=self.main_sha, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)

        _write_lf(self.repo / "AGENTS.md", "## Authorized local policy edit\n")
        _git(self.repo, "add", "AGENTS.md")
        _git(self.repo, "commit", "-m", "edit AGENTS.md")
        self.assertTrue(verify_untampered(self.repo, run_id, shard_id="s1")["ok"])

        # Real rollback restores src/a.py and removes added src/extra.py back to last_green_sha (in isolated clean repo)
        rb_parent = self.tmp_path / "rb_repo"
        rb_parent.mkdir(parents=True)
        rb_repo = _create_temp_repo(rb_parent)
        rb_main = _git(rb_repo, "rev-parse", "main")
        run2 = "run-rb-real"
        _git(rb_repo, "checkout", "-b", "feat/rb-real")
        init_run(rb_repo, run2, "Real rollback", base_sha=rb_main, lock_dir=self.lock_dir)
        complete_grill(rb_repo, run2, summary="rb", shards={"s1": ["src/*.py"]}, lock_dir=self.lock_dir)
        lock_run(rb_repo, run2, base_sha=rb_main, lock_dir=self.lock_dir)
        start_shard(rb_repo, run2, "s1", lock_dir=self.lock_dir)
        orig_hash = compute_code_tree_sha256(rb_repo, rb_main, run_id=run2)

        _write_lf(rb_repo / "src/a.py", "def a():\n    return -999\n")
        _write_lf(rb_repo / "src/extra_temp.py", "x = 1\n")
        _git(rb_repo, "add", "src/a.py", "src/extra_temp.py")
        _git(rb_repo, "commit", "-m", "broken commit")
        for _ in range(3):
            st_rb = retry_shard(rb_repo, run2, "s1", check_name="t", error_output="AssertionError", rollback=True, lock_dir=self.lock_dir)
        self.assertEqual(st_rb["status"], "needs_replan")
        self.assertEqual((rb_repo / "src/a.py").read_text(encoding="utf-8"), "def a():\n    return 1\n")
        self.assertFalse((rb_repo / "src/extra_temp.py").exists())
        self.assertEqual(compute_code_tree_sha256(rb_repo, "HEAD", run_id=run2), orig_hash)

        # Oversized blobs fail closed instead of silent omission
        with self.assertRaises(GuardError):
            git_read_tree_blobs(rb_repo, "HEAD", max_blob_bytes=10)
        with self.assertRaises(GuardError):
            load_working_tree_file_map(rb_repo, max_blob_bytes=10)

        # Metadata hash & scope parity: invalid slug `.md` MUST NOT be excluded from code_tree_sha256
        _write_lf(rb_repo / f".autoloop/experiments/{run2}-BAD_CAPS.md", "ignored?\n")
        _git(rb_repo, "add", f".autoloop/experiments/{run2}-BAD_CAPS.md")
        _git(rb_repo, "commit", "-m", "invalid exp filename")
        self.assertFalse(is_framework_metadata_path(f".autoloop/experiments/{run2}-BAD_CAPS.md", run2))
        # Lessons recorded by record-lesson for this run are framework metadata; others are not.
        self.assertTrue(is_framework_metadata_path(f".autoloop/lessons/{run2}-{'a1' * 16}.json", run2))
        self.assertFalse(is_framework_metadata_path(f".autoloop/lessons/{run2}-notahexid.json", run2))
        self.assertFalse(is_framework_metadata_path(f".autoloop/lessons/other-run-{'a1' * 16}.json", run2))
        self.assertFalse(is_framework_metadata_path(f".autoloop/lessons/{run2}-{'a1' * 16}.py", run2))
        self.assertNotEqual(compute_code_tree_sha256(rb_repo, "HEAD", run_id=run2), orig_hash)

    def test_kernel_mutex_recovers_instantly_on_process_kill(self) -> None:
        mpath = self.lock_dir / "proc_kill.mutex"
        flag_file = self.tmp_path / "held.txt"
        holder_code = "\n".join(
            [
                "import pathlib, sys, time",
                f"sys.path.insert(0, {str(TOOLS_DIR)!r})",
                "from autoloop.leases import acquire_mutex",
                f"with acquire_mutex(pathlib.Path({str(mpath)!r}), timeout_s=5.0):",
                f"    pathlib.Path({str(flag_file)!r}).write_text('locked')",
                "    time.sleep(30)",
            ]
        )
        proc = subprocess.Popen([sys.executable, "-B", "-c", holder_code])
        try:
            deadline = time.monotonic() + 5.0
            while not flag_file.exists() and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertTrue(flag_file.exists())
            with self.assertRaises(Exception):
                with acquire_mutex(mpath, timeout_s=0.25):
                    pass
            proc.kill()
            proc.wait(timeout=5)
            # Kernel releases lock immediately on kill without stale unlinking
            entered = False
            with acquire_mutex(mpath, timeout_s=2.0):
                entered = True
            self.assertTrue(entered)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)

    def test_cli_lease_persistence_mandatory_token_and_metadata_containment(self) -> None:
        # Cross-invocation lease without holder_pid stays locked across CLI processes until TTL/release
        r_key = "cli:persist:res"
        lease_a = acquire_lease(r_key, "worker-a", ttl_s=120.0, lock_dir=self.lock_dir)
        self.assertIsNone(lease_a["pid"])
        with self.assertRaises(LeaseConflictError):
            acquire_lease(r_key, "worker-b", ttl_s=120.0, lock_dir=self.lock_dir)
        with self.assertRaises(LeaseConflictError):
            renew_lease(r_key, "worker-a", ttl_s=120.0, lock_dir=self.lock_dir, token=None)
        with self.assertRaises(LeaseConflictError):
            release_lease(r_key, "worker-a", lock_dir=self.lock_dir, token=None)
        renewed = renew_lease(r_key, "worker-a", ttl_s=240.0, lock_dir=self.lock_dir, token=lease_a["token"])
        self.assertIsNone(renewed["pid"])
        self.assertTrue(release_lease(r_key, "worker-a", lock_dir=self.lock_dir, token=lease_a["token"]))

        # Reparse-point rejection applies to trusted-contracts dir too
        with mock.patch("autoloop.guard.is_windows_reparse_point", side_effect=lambda p: p.name == "trusted-contracts"):
            with self.assertRaises(GuardError):
                init_run(self.repo, "run-reparse", "Test", lock_dir=self.lock_dir)
                complete_grill(self.repo, "run-reparse", summary="s", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
                lock_run(self.repo, "run-reparse", lock_dir=self.lock_dir)

    def test_refined_static_rules_2_3_4_and_7(self) -> None:
        rules_dir = REPO_ROOT / ".autoloop/rules"
        base_skills = {
            "tools/autoloop/skill/SKILL.md": (REPO_ROOT / "tools/autoloop/skill/SKILL.md").read_bytes(),
            ".devin/skills/autoloop/SKILL.md": (REPO_ROOT / ".devin/skills/autoloop/SKILL.md").read_bytes(),
        }
        # Rule 2: unrelated workers >= 2 does NOT exempt unguarded os.kill; early return DOES guard it
        v2_bad = evaluate_file_map(
            rules_dir,
            {
                **base_skills,
                "apps/khitmee_ops/khitmee_ops/hooks.py": b'after_request = ["khitmee_ops.api.m.bad"]\n',
                "apps/khitmee_ops/khitmee_ops/api/m.py": (
                    b"import os, signal\n"
                    b"def bad(workers=1):\n"
                    b"    if workers >= 2:\n        pass\n"
                    b"    os.kill(os.getpid(), signal.SIGTERM)\n"
                ),
            },
        )
        self.assertTrue(any(v.rule_id == "no-self-sigterm-single-worker" for v in v2_bad))

        v2_early = evaluate_file_map(
            rules_dir,
            {
                **base_skills,
                "apps/khitmee_ops/khitmee_ops/hooks.py": b'after_request = ["khitmee_ops.api.m.ok"]\n',
                "apps/khitmee_ops/khitmee_ops/api/m.py": (
                    b"import os, signal\n"
                    b"def ok(workers=1):\n"
                    b"    if workers < 2:\n        return\n"
                    b"    os.kill(os.getpid(), signal.SIGTERM)\n"
                ),
            },
        )
        self.assertFalse(any(v.rule_id == "no-self-sigterm-single-worker" for v in v2_early))

        # Rule 3: explicitly stripped kwargs before export_query(**kwargs) is allowed
        v3_ok = evaluate_file_map(
            rules_dir,
            {
                **base_skills,
                "apps/khitmee_ops/khitmee_ops/api/rep.py": (
                    b'def run(**kwargs):\n    kwargs.pop("export_in_background", None)\n    return export_query(**kwargs)\n'
                ),
            },
        )
        self.assertFalse(any(v.rule_id == "no-background-email-export" for v in v3_ok))

        # Rule 4: README / comments ignored, code still caught
        v4 = evaluate_file_map(
            rules_dir,
            {
                **base_skills,
                "desktop-client/README.md": b"Never send override_rate from client\n",
                "apps/khitmee_ops/khitmee_ops/public/js/ok.js": b"// Do not pass override_rate here\nconst x = 1;\n",
                "apps/khitmee_ops/khitmee_ops/public/js/bad.js": b"const payload = { override_rate: true };\n",
            },
        )
        r4_hits = [v.path for v in v4 if v.rule_id == "no-client-override-rate"]
        self.assertEqual(r4_hits, ["apps/khitmee_ops/khitmee_ops/public/js/bad.js"])

        # Rule 7: neither skill present (pre-rollout main) -> 0 violations; one missing -> violation
        v7_empty = evaluate_file_map(rules_dir, {})
        self.assertFalse(any(v.rule_id == "autoloop-skill-parity-and-optin" for v in v7_empty))
        v7_one = evaluate_file_map(rules_dir, {"tools/autoloop/skill/SKILL.md": base_skills["tools/autoloop/skill/SKILL.md"]})
        self.assertTrue(any(v.rule_id == "autoloop-skill-parity-and-optin" for v in v7_one))

    def test_export_rule_definite_sanitization_and_named_dict_comp(self) -> None:
        rules_dir = REPO_ROOT / ".autoloop/rules"
        base_skills = {
            "tools/autoloop/skill/SKILL.md": (REPO_ROOT / "tools/autoloop/skill/SKILL.md").read_bytes(),
            ".devin/skills/autoloop/SKILL.md": (REPO_ROOT / ".devin/skills/autoloop/SKILL.md").read_bytes(),
        }
        report_path = "apps/khitmee_ops/khitmee_ops/api/rep.py"

        def _hits(code: bytes) -> list:
            return [
                v for v in evaluate_file_map(rules_dir, {**base_skills, report_path: code})
                if v.rule_id == "no-background-email-export"
            ]

        # Named key-removing dict comprehension is allowed
        self.assertEqual(
            _hits(
                b'def run(**kwargs):\n'
                b'    kwargs = {k: v for k, v in kwargs.items() if k != "export_in_background"}\n'
                b'    return export_query(**kwargs)\n'
            ),
            [],
        )
        # Explicit known-falsy assignment is allowed
        self.assertEqual(
            _hits(
                b'def run(**kwargs):\n'
                b'    kwargs["export_in_background"] = False\n'
                b'    return export_query(**kwargs)\n'
            ),
            [],
        )
        # Pop only on one branch must FAIL
        self.assertTrue(
            _hits(
                b'def run(fmt, **kwargs):\n'
                b'    if fmt == "csv":\n'
                b'        kwargs.pop("export_in_background", None)\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        # Pop AFTER call must FAIL
        self.assertTrue(
            _hits(
                b'def run(**kwargs):\n'
                b'    res = export_query(**kwargs)\n'
                b'    kwargs.pop("export_in_background", None)\n'
                b'    return res\n'
            )
        )
        # Unknown flag assignment must FAIL
        self.assertTrue(
            _hits(
                b'def run(flag, **kwargs):\n'
                b'    kwargs["export_in_background"] = flag\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        # Rebinding kwargs after pop must FAIL
        self.assertTrue(
            _hits(
                b'def run(**kwargs):\n'
                b'    kwargs.pop("export_in_background", None)\n'
                b'    kwargs = frappe.form_dict\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        # Pop inside nested function must NOT sanitize outer function
        self.assertTrue(
            _hits(
                b'def run(**kwargs):\n'
                b'    def helper(kwargs):\n'
                b'        kwargs.pop("export_in_background", None)\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        # Inline dict with unknown flag or unpack-after-override must FAIL; unpack-before-False PASSES
        self.assertTrue(
            _hits(
                b'def run(flag, **kwargs):\n'
                b'    return export_query(**{**kwargs, "export_in_background": flag})\n'
            )
        )
        self.assertTrue(
            _hits(
                b'def run(**kwargs):\n'
                b'    return export_query(**{"export_in_background": False, **kwargs})\n'
            )
        )
        self.assertEqual(
            _hits(
                b'def run(**kwargs):\n'
                b'    return export_query(**{**kwargs, "export_in_background": False})\n'
            ),
            [],
        )

    def test_complete_grill_rejects_unknown_shard_checks(self) -> None:
        run_id = "run-typo-check"
        init_run(self.repo, run_id, "Typo shard check", base_sha=self.main_sha, lock_dir=self.lock_dir)
        with self.assertRaises(IllegalTransitionError) as ctx:
            complete_grill(
                self.repo,
                run_id,
                summary="g",
                shards={"reports": ["src/a.py"]},
                shard_checks={"report": ["python -c \"print(1)\""]},
                lock_dir=self.lock_dir,
            )
        self.assertIn("unknown shard", str(ctx.exception))
        # Run IDs invalid in CI (`RUN_FILE_RE`) MUST be rejected at init_run
        for bad_id in ("quarter close", "-leading-dash", "bad/slash"):
            with self.assertRaises(IllegalTransitionError):
                init_run(self.repo, bad_id, "Bad ID", base_sha=self.main_sha, lock_dir=self.lock_dir)

        # lock_run(base_sha=new_base) MUST update every shard's initial last_green_sha to the locked base
        _git(self.repo, "checkout", "-b", "feat/new-base")
        _write_lf(self.repo / "src/b.py", "def b():\n    return 99\n")
        _git(self.repo, "add", "src/b.py")
        _git(self.repo, "commit", "-m", "upstream b change")
        new_base = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")
        run_lk = "run-lock-base"
        init_run(self.repo, run_lk, "Lock base", base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(self.repo, run_lk, summary="g", shards={"a": ["src/a.py"]}, lock_dir=self.lock_dir)
        st_lk = lock_run(self.repo, run_lk, base_sha=new_base, lock_dir=self.lock_dir)
        self.assertEqual(st_lk["shards"]["a"]["last_green_sha"], new_base)

    def test_post_review_safeguard_failure_supports_retry_and_recovery(self) -> None:
        run_id = "run-post-review-retry"
        init_run(self.repo, run_id, "Post-review retry", base_sha=self.main_sha, cloud_review=False, deep_review=False, lock_dir=self.lock_dir)
        complete_grill(self.repo, run_id, summary="g", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, base_sha=self.main_sha, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)

        _git(self.repo, "checkout", "-b", "feat/pr-retry")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 7\n")
        _git(self.repo, "add", "src/a.py")
        _git(self.repo, "commit", "-m", "v1")
        h1 = compute_code_tree_sha256(self.repo, "HEAD", run_id=run_id)
        record_shard_pass(self.repo, run_id, "s1", code_tree_sha256=h1, head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        # Enter safeguard_pending via an open finding -> resolved -> zero-reviewer submit
        st = load_run(self.repo, run_id)
        st["findings"]["F-POST"] = {"finding_id": "F-POST", "status": "fixed_pending_review", "summary": "Add guard"}
        (self.repo / f".autoloop/runs/{run_id}.json").write_text(json.dumps(st), encoding="utf-8")
        st_sg = submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        self.assertEqual(st_sg["status"], "safeguard_pending")

        # Safeguard check fails -> retry_shard MUST reopen out of safeguard_pending
        st_ret = retry_shard(
            self.repo, run_id, "s1", check_name="fast_check", error_output="lint failed", lock_dir=self.lock_dir,
        )
        self.assertEqual(st_ret["status"], "retrying")
        self.assertEqual(st_ret["shards"]["s1"]["status"], "retrying")
        st_de = log_dead_end(
            self.repo, run_id, "s1", hypothesis="Tried bad rule", outcome="Syntax error", lock_dir=self.lock_dir,
        )
        self.assertEqual(st_de["status"], "in_progress")
        _git(self.repo, "checkout", "main")

    def test_issue_only_enrollment_cannot_be_bypassed_by_severing_pr_references(self) -> None:
        run_id = "run-issue-only"
        init_run(self.repo, run_id, "Issue only", issue_number=42, pr_number=99, base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(self.repo, run_id, summary="g", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, base_sha=self.main_sha, pr_number=99, lock_dir=self.lock_dir)
        pub = publish_contract(self.repo, run_id, lock_dir=self.lock_dir)
        self.assertIn("Bound PR: #99", pub["comment_markdown"])

        # PR branch has NO .autoloop/runs file, NO autoloop label, and NO #42 mention in body or commits
        _git(self.repo, "checkout", "-b", "feat/severed")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 123\n")
        _git(self.repo, "add", "src/a.py")
        _git(self.repo, "commit", "-m", "unrelated message with no issue ref")
        head_sha = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        gh_severed = FakeGitHubClient(
            comments_by_number={
                42: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub["comment_markdown"]}]
            },
            contract_issue_numbers=[42],
            forbid_check_runs=True,
        )
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=head_sha,
                pr_number=99,
                pr_author="devin-worker",
                pr_labels=[],
                pr_body="Removed all issue links",
                github_client=gh_severed,
                mode="finalize",
                candidate_checks_result="success",
            )

        # Meanwhile a truly ordinary non-enrolled PR succeeds without ever calling get_check_runs
        gh_ordinary = FakeGitHubClient(forbid_check_runs=True)
        res_ord = verify_pr_integrity(
            self.repo,
            base_sha=self.main_sha,
            head_sha=head_sha,
            pr_number=100,
            pr_author="devin-worker",
            pr_labels=[],
            pr_body="Ordinary PR",
            github_client=gh_ordinary,
            mode="finalize",
        )
        self.assertEqual(res_ord["verdict"], "non-enrolled-pass")

    def test_round2_security_hardening_contracts_provenance_app_id_and_stacked_threads(self) -> None:
        # 1) Unsigned owner-attributed policy commit MUST be rejected without explicit approval
        _git(self.repo, "checkout", "-b", "feat/unsigned-policy")
        _write_lf(self.repo / "AGENTS.md", "## Unsigned policy edit\n")
        _git(self.repo, "add", "AGENTS.md")
        _git(self.repo, "commit", "-m", "unsigned owner commit")
        pol_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        gh_unsigned = FakeGitHubClient(
            pr_commits=[
                {
                    "sha": pol_head,
                    "author_login": "Morris-Zin",
                    "committer_login": "Morris-Zin",
                    "author_type": "User",
                    "committer_type": "User",
                    "verified": False,
                }
            ]
        )
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo,
                base_sha=self.main_sha,
                head_sha=pol_head,
                pr_number=201,
                pr_author="Morris-Zin",
                pr_labels=[],
                github_client=gh_unsigned,
            )

        gh_verified = FakeGitHubClient(
            pr_commits=[
                {
                    "sha": pol_head,
                    "author_login": "Morris-Zin",
                    "committer_login": "Morris-Zin",
                    "author_type": "User",
                    "committer_type": "User",
                    "verified": True,
                }
            ]
        )
        res_ver = verify_pr_integrity(
            self.repo,
            base_sha=self.main_sha,
            head_sha=pol_head,
            pr_number=201,
            pr_author="Morris-Zin",
            pr_labels=[],
            github_client=gh_verified,
        )
        self.assertEqual(res_ver["verdict"], "non-enrolled-pass")

        # 2) Contract selection across ALL discovered issues + conflict rejection + check-run app_id + stacked threads
        run_id = "run-r2-contract"
        init_run(
            self.repo, run_id, "R2 contract", issue_number=30, pr_number=202,
            base_sha=self.main_sha, cloud_review=False, deep_review=False, lock_dir=self.lock_dir,
        )
        complete_grill(self.repo, run_id, summary="g", shards={"s1": ["src/a.py"]}, lock_dir=self.lock_dir)
        lock_run(self.repo, run_id, base_sha=self.main_sha, pr_number=202, lock_dir=self.lock_dir)
        pub_rev1 = publish_contract(self.repo, run_id, lock_dir=self.lock_dir)
        start_shard(self.repo, run_id, "s1", lock_dir=self.lock_dir)

        _git(self.repo, "checkout", "-b", "feat/r2-contract")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 55\n")
        _git(self.repo, "add", "src/a.py")
        _git(self.repo, "commit", "-m", "edit a")
        h_a = compute_code_tree_sha256(self.repo, "HEAD", run_id=run_id)
        record_shard_pass(self.repo, run_id, "s1", code_tree_sha256=h_a, head_sha=_git(self.repo, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
        submit_for_review(self.repo, run_id, lock_dir=self.lock_dir)
        _git(self.repo, "add", f".autoloop/runs/{run_id}.json")
        _git(self.repo, "commit", "-m", "checkpoint rev1")
        pr_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        # Newer rev=2 posted on ANOTHER discovered issue (#31) MUST supersede rev=1 on #30 (failing rev mismatch)
        c_rev2 = json.loads((self.repo / f".autoloop/trusted-contracts/{run_id}.rev1.json").read_text(encoding="utf-8"))
        c_rev2["contract_revision"] = 2
        gh_newer_other_issue = FakeGitHubClient(
            comments_by_number={
                30: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub_rev1["comment_markdown"]}],
                31: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": format_contract_comment(c_rev2)}],
            },
            contract_issue_numbers=[30, 31],
        )
        with self.assertRaises(GuardError) as ctx_rev:
            verify_pr_integrity(
                self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=202,
                pr_author="worker", pr_labels=[], github_client=gh_newer_other_issue,
                candidate_checks_result="success", trusted_shard_results={"s1": h_a},
            )
        self.assertIn("contract_revision mismatch", str(ctx_rev.exception))

        # Conflicting contracts at same revision MUST raise GuardError
        c_conflict = json.loads((self.repo / f".autoloop/trusted-contracts/{run_id}.rev1.json").read_text(encoding="utf-8"))
        c_conflict["goal"] = "Tampered goal at same rev"
        gh_conflict = FakeGitHubClient(
            comments_by_number={
                30: [
                    {"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub_rev1["comment_markdown"]},
                    {"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": format_contract_comment(c_conflict)},
                ],
            },
        )
        with self.assertRaises(GuardError) as ctx_conf:
            verify_pr_integrity(
                self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=202,
                pr_author="worker", pr_labels=[], github_client=gh_conflict,
                candidate_checks_result="success", trusted_shard_results={"s1": h_a},
            )
        self.assertIn("conflicting owner contracts", str(ctx_conf.exception))

        # Order-independent contract conflict check: all 6 permutations of (rev1_a, rev1_b, rev2) select rev2,
        # while conflicting highest rev ALWAYS raises GuardError.
        c_rev1_a = {"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub_rev1["comment_markdown"]}
        c_rev1_b = {"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": format_contract_comment(c_conflict)}
        c_rev2_c = {"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": format_contract_comment(c_rev2)}
        for perm in itertools.permutations([c_rev1_a, c_rev1_b, c_rev2_c]):
            selected = parse_latest_owner_contract(list(perm), {"Morris-Zin"}, run_id=run_id)
            self.assertIsNotNone(selected)
            self.assertEqual(selected["contract_revision"], 2)

        # Standalone finalize WITHOUT per-shard trusted_shard_results MUST fail closed (even with check_runs)
        gh_no_att = FakeGitHubClient(
            comments_by_number={
                30: [{"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": pub_rev1["comment_markdown"]}],
            },
            check_runs={
                pr_head: [{"name": "autoloop-candidate-checks", "status": "completed", "conclusion": "success", "app_id": 15368}]
            },
            review_threads=[{"id": "PRRT_STACK", "isResolved": False, "comments": []}],
        )
        with self.assertRaises(GuardError):
            verify_pr_integrity(
                self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=202,
                pr_author="worker", pr_labels=[], github_client=gh_no_att,
            )

        # Stacked target branch MUST fail on unresolved threads; default target branch passes with attestation
        with self.assertRaises(GuardError) as ctx_stack:
            verify_pr_integrity(
                self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=202,
                pr_author="worker", pr_labels=[], base_branch="feat/parent", github_client=gh_no_att,
                candidate_checks_result="success", trusted_shard_results={"s1": h_a},
            )
        self.assertIn("unresolved review thread", str(ctx_stack.exception))
        ok_main = verify_pr_integrity(
            self.repo, base_sha=self.main_sha, head_sha=pr_head, pr_number=202,
            pr_author="worker", pr_labels=[], base_branch="main", github_client=gh_no_att,
            candidate_checks_result="success", trusted_shard_results={"s1": h_a},
        )
        self.assertEqual(ok_main["verdict"], "enrolled-pass")

    def test_round2_timeline_filters_cross_repo_and_incidental_not_found(self) -> None:
        client = GitHubAPIClient("Morris-Zin/Embryo", token="fake")
        responses = [
            {
                "repository": {
                    "pullRequest": {
                        "timelineItems": {
                            "pageInfo": {"hasNextPage": False, "endCursor": None},
                            "nodes": [
                                {
                                    "__typename": "CrossReferencedEvent",
                                    "isCrossRepository": True,
                                    "source": {"__typename": "Issue", "number": 480, "repository": {"nameWithOwner": "other/repo"}},
                                },
                                {
                                    "__typename": "CrossReferencedEvent",
                                    "isCrossRepository": False,
                                    "source": {"__typename": "Issue", "number": 10, "repository": {"nameWithOwner": "Morris-Zin/Embryo"}},
                                },
                                {
                                    "__typename": "ConnectedEvent",
                                    "isCrossRepository": False,
                                    "subject": {"__typename": "Issue", "number": 15, "repository": {"nameWithOwner": "other/fork"}},
                                },
                                {
                                    "__typename": "ConnectedEvent",
                                    "isCrossRepository": False,
                                    "subject": {"__typename": "Issue", "number": 12, "repository": {"nameWithOwner": "morris-zin/embryo"}},
                                },
                            ],
                        }
                    }
                }
            },
            {
                "search": {
                    "pageInfo": {"hasNextPage": False, "endCursor": None},
                    "nodes": [
                        {"__typename": "Issue", "number": 14, "repository": {"nameWithOwner": "Morris-Zin/Embryo"}},
                        {"__typename": "Issue", "number": 999, "repository": {"nameWithOwner": "someone/else"}},
                    ],
                }
            },
        ]
        with mock.patch.object(client, "_graphql", side_effect=responses):
            nums = client.find_contract_issue_numbers(11)
        self.assertEqual(nums, [10, 12, 14])

        # Incidental `#9999` in PR body returning GraphQLNotFoundError must NOT break ordinary PRs
        _git(self.repo, "checkout", "-b", "feat/incidental-ref")
        _write_lf(self.repo / "docs/guide.md", "Mentions upstream #9999\n")
        _git(self.repo, "add", "docs/guide.md")
        _git(self.repo, "commit", "-m", "docs mention #9999")
        inc_head = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "main")

        class _NotFoundGH(FakeGitHubClient):
            def get_issue_comments_graphql(self, issue_or_pr_number: int) -> list[dict]:
                if int(issue_or_pr_number) == 9999:
                    raise GraphQLNotFoundError("Could not resolve to an issue or pull request with the number of 9999")
                return super().get_issue_comments_graphql(issue_or_pr_number)

        res = verify_pr_integrity(
            self.repo, base_sha=self.main_sha, head_sha=inc_head, pr_number=203,
            pr_author="contributor", pr_labels=[], pr_body="Relates to #9999",
            github_client=_NotFoundGH(forbid_check_runs=True),
        )
        self.assertEqual(res["verdict"], "non-enrolled-pass")

    def test_round2_safeguard_rejects_readme_and_untouched_tests(self) -> None:
        _git(self.repo, "checkout", "-b", "feat/sg-readme")
        _write_lf(self.repo / "perf-suite/offload/README.md", "# Readme\n")
        _write_lf(self.repo / "perf-suite/k6/scenarios/report_stress.js", "export const options = {};\n")
        _write_lf(self.repo / "perf-suite/k6/scenarios/README.md", "# K6 Readme\n")
        _write_lf(self.repo / "tools/test_real.py", "import unittest\n")
        _git(
            self.repo,
            "add",
            "perf-suite/offload/README.md",
            "perf-suite/k6/scenarios/report_stress.js",
            "perf-suite/k6/scenarios/README.md",
            "tools/test_real.py",
        )
        _git(self.repo, "commit", "-m", "add readme, k6 scenario, and test")
        head = _git(self.repo, "rev-parse", "HEAD")
        fmap = git_read_tree_blobs(self.repo, head)
        _git(self.repo, "checkout", "main")

        # READMEs under perf-suite/ MUST be rejected for layer_4_runtime_test
        for bad_doc in ("perf-suite/offload/README.md", "perf-suite/k6/scenarios/README.md"):
            with self.assertRaises(GuardError):
                _verify_safeguard_artifact(
                    self.repo, head, fmap, "run-sg", "F1",
                    {
                        "safeguard": {
                            "layer": "layer_4_runtime_test",
                            "artifact": bad_doc,
                            "summary": "Docs",
                            "why_not_static": "Runtime check",
                        }
                    },
                    15,
                    changed_paths={bad_doc, "tools/test_real.py"},
                )
        # Changed k6 scenario JS PASSES; untouched k6 scenario FAILS
        _verify_safeguard_artifact(
            self.repo, head, fmap, "run-sg", "F1",
            {
                "safeguard": {
                    "layer": "layer_4_runtime_test",
                    "artifact": "perf-suite/k6/scenarios/report_stress.js",
                    "summary": "Added k6 threshold",
                    "why_not_static": "Runtime latency threshold",
                }
            },
            15,
            changed_paths={"perf-suite/k6/scenarios/report_stress.js"},
        )
        with self.assertRaises(GuardError):
            _verify_safeguard_artifact(
                self.repo, head, fmap, "run-sg", "F1",
                {
                    "safeguard": {
                        "layer": "layer_4_runtime_test",
                        "artifact": "perf-suite/k6/scenarios/report_stress.js",
                        "summary": "Untouched k6",
                        "why_not_static": "Runtime latency threshold",
                    }
                },
                15,
                changed_paths=set(),
            )
        # Untouched test file (not in changed_paths) MUST be rejected
        with self.assertRaises(GuardError):
            _verify_safeguard_artifact(
                self.repo, head, fmap, "run-sg", "F1",
                {
                    "safeguard": {
                        "layer": "layer_4_runtime_test",
                        "artifact": "tools/test_real.py",
                        "summary": "Pre-existing test",
                        "why_not_static": "Runtime check",
                    }
                },
                15,
                changed_paths=set(),
            )
        # Real modified test file PASSES
        _verify_safeguard_artifact(
            self.repo, head, fmap, "run-sg", "F1",
            {
                "safeguard": {
                    "layer": "layer_4_runtime_test",
                    "artifact": "tools/test_real.py",
                    "summary": "Added regression test",
                    "why_not_static": "Runtime check",
                }
            },
            15,
            changed_paths={"tools/test_real.py"},
        )

    def test_round2_lease_reacquisition_requires_existing_token(self) -> None:
        l1 = acquire_lease("res:r2-tok", "worker-1", ttl_s=60.0, holder_pid=os.getpid(), lock_dir=self.lock_dir)
        with self.assertRaises(LeaseConflictError):
            acquire_lease("res:r2-tok", "worker-1", ttl_s=60.0, holder_pid=os.getpid(), lock_dir=self.lock_dir)
        l2 = acquire_lease(
            "res:r2-tok", "worker-1", ttl_s=120.0, holder_pid=os.getpid(), token=l1["token"], lock_dir=self.lock_dir
        )
        self.assertEqual(l2["token"], l1["token"])
        release_lease("res:r2-tok", "worker-1", token=l1["token"], lock_dir=self.lock_dir)

    def test_round2_check_and_rollback_both_refuse_staged_rename_to_checkpoint(self) -> None:
        _write_lf(self.repo / ".autoloop/runs/demo.json", "{}\n")
        _git(self.repo, "add", ".autoloop/runs/demo.json")
        _git(self.repo, "mv", "-f", "src/b.py", ".autoloop/runs/demo.json")
        with self.assertRaises(UnsafeRollbackError):
            assert_clean_worktree_for_rollback(self.repo, allow_paths={".autoloop/runs/demo.json"})
        with self.assertRaises(GuardError):
            assert_clean_worktree_for_check(self.repo, run_id="demo")
    def test_round2_local_check_enforces_frozen_commands_even_when_fast_check_is_skipped(self) -> None:
        run_chk = "run-r2-frozen-chk"
        init_run(self.repo, run_chk, "Frozen check", base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(
            self.repo, run_chk, summary="g", shards={"s1": ["src/a.py"]},
            shard_checks={"s1": [f'"{sys.executable}" -c "import sys; sys.exit(1)"']},
            lock_dir=self.lock_dir,
        )
        lock_run(self.repo, run_chk, base_sha=self.main_sha, lock_dir=self.lock_dir)
        start_shard(self.repo, run_chk, "s1", lock_dir=self.lock_dir)
        # --skip-fast-check MUST still execute frozen shard check and fail!
        self.assertEqual(
            cli_main(["--repo", str(self.repo), "check", "--run-id", run_chk, "--shard", "s1", "--skip-fast-check"]),
            EXIT_POLICY_OR_INTEGRITY,
        )
        # Clearing mutable checkpoint checks MUST be detected by verify_untampered
        run_file = self.repo / f".autoloop/runs/{run_chk}.json"
        tampered = json.loads(run_file.read_text(encoding="utf-8"))
        tampered["shards"]["s1"]["checks"] = []
        run_file.write_text(json.dumps(tampered), encoding="utf-8")
        with self.assertRaises(GuardError):
            verify_untampered(self.repo, run_chk, shard_id="s1")

    def test_round2_amending_checks_reopens_shard(self) -> None:
        run_am = "run-r2-amend-chk"
        init_run(self.repo, run_am, "Amend checks", base_sha=self.main_sha, lock_dir=self.lock_dir)
        complete_grill(
            self.repo, run_am, summary="g", shards={"a": ["src/a.py"], "b": ["src/b.py"]}, lock_dir=self.lock_dir,
        )
        lock_run(self.repo, run_am, base_sha=self.main_sha, lock_dir=self.lock_dir)
        start_shard(self.repo, run_am, "a", lock_dir=self.lock_dir)
        start_shard(self.repo, run_am, "b", lock_dir=self.lock_dir)
        h0 = compute_code_tree_sha256(self.repo, "HEAD", run_id=run_am)
        record_shard_pass(self.repo, run_am, "a", code_tree_sha256=h0, head_sha=self.main_sha, lock_dir=self.lock_dir)
        record_shard_pass(self.repo, run_am, "b", code_tree_sha256=h0, head_sha=self.main_sha, lock_dir=self.lock_dir)
        request_contract_change(self.repo, run_am, "a", reason="Add check on b", lock_dir=self.lock_dir)
        st_am = resolve_contract_change(
            self.repo, run_am, decision="approve",
            shard_checks={"b": [f'"{sys.executable}" -c "print(1)"']}, lock_dir=self.lock_dir,
        )
        self.assertEqual(st_am["shards"]["b"]["status"], "locked")
        self.assertFalse(st_am["shards"]["b"]["has_passed_individually"])

    def test_round2_integrated_rollback(self) -> None:
        # Integrated post-review safeguard failure in a SEPARATE linked integration worktree
        # rolls back that integration worktree (leaving coordinator on main untouched!), AND
        # refuses explicit integrated retry before integration or when branch switched!
        int_repo = self.repo
        int_main = self.main_sha
        run_int = "run-r2-int-rb"
        init_run(
            int_repo, run_int, "Int rollback", base_sha=int_main,
            cloud_review=False, deep_review=False, lock_dir=self.lock_dir,
        )
        complete_grill(int_repo, run_int, summary="g", shards={"a": ["src/a.py"], "b": ["src/b.py"]}, lock_dir=self.lock_dir)
        lock_run(int_repo, run_int, base_sha=int_main, lock_dir=self.lock_dir)
        wt_a = self.tmp_path / "int_wt_a"
        wt_b = self.tmp_path / "int_wt_b"
        wt_int = self.tmp_path / "int_wt_combined"
        _git(int_repo, "worktree", "add", "-b", "irb/a", str(wt_a), "main")
        _git(int_repo, "worktree", "add", "-b", "irb/b", str(wt_b), "main")
        _git(int_repo, "worktree", "add", "-b", "irb/int", str(wt_int), "main")
        try:
            start_shard(int_repo, run_int, "a", worktree_path=str(wt_a), last_green_sha=int_main, lock_dir=self.lock_dir)
            start_shard(int_repo, run_int, "b", worktree_path=str(wt_b), last_green_sha=int_main, lock_dir=self.lock_dir)
            # Explicit --integrated before any integrated pass MUST fail closed
            with self.assertRaises(IllegalTransitionError):
                retry_shard(
                    int_repo, run_int, "a", check_name="c", error_output="e", integrated=True, rollback=True, lock_dir=self.lock_dir
                )

            _write_lf(wt_a / "src/a.py", "def a():\n    return 11\n")
            _git(wt_a, "add", "src/a.py")
            _git(wt_a, "commit", "-m", "a")
            _write_lf(wt_b / "src/b.py", "def b():\n    return 22\n")
            _git(wt_b, "add", "src/b.py")
            _git(wt_b, "commit", "-m", "b")
            self.assertEqual(cli_main(["--repo", str(int_repo), "check", "--run-id", run_int, "--shard", "a", "--skip-fast-check"]), 0)
            self.assertEqual(cli_main(["--repo", str(int_repo), "check", "--run-id", run_int, "--shard", "b", "--skip-fast-check"]), 0)

            # Merge in linked integration worktree while coordinator stays on main
            _git(wt_int, "merge", "--no-ff", "irb/a", "-m", "merge a")
            _git(wt_int, "merge", "--no-ff", "irb/b", "-m", "merge b")
            int_sha = _git(wt_int, "rev-parse", "HEAD")
            self.assertEqual(
                cli_main(["--repo", str(int_repo), "check", "--run-id", run_int, "--all-shards", "--worktree", str(wt_int), "--skip-fast-check"]),
                0,
            )
            st = load_run(int_repo, run_int)
            self.assertEqual(st["last_integrated_worktree"], str(wt_int.resolve()))
            self.assertEqual(st["last_integrated_branch"], "irb/int")

            st["findings"]["F-SG"] = {"finding_id": "F-SG", "status": "fixed_pending_review", "summary": "Add guard"}
            (int_repo / f".autoloop/runs/{run_int}.json").write_text(json.dumps(st), encoding="utf-8")
            self.assertEqual(submit_for_review(int_repo, run_int, lock_dir=self.lock_dir)["status"], "safeguard_pending")

            # Commit failing safeguard in wt_int; coordinator remains on main
            _write_lf(wt_int / "src/a.py", "def a():\n    return -1\n")
            _git(wt_int, "add", "src/a.py")
            _git(wt_int, "commit", "-m", "broken safeguard commit")
            for idx in range(3):
                st_rb = retry_shard(
                    int_repo, run_int, "a", check_name="fast_check", error_output=f"err {idx}",
                    rollback=True, lock_dir=self.lock_dir,
                )
            self.assertEqual(st_rb["status"], "needs_replan")
            # Linked integration worktree rolled back cleanly; coordinator `main` untouched!
            self.assertEqual((wt_int / "src/a.py").read_text(encoding="utf-8"), "def a():\n    return 11\n")
            self.assertEqual((wt_int / "src/b.py").read_text(encoding="utf-8"), "def b():\n    return 22\n")
            self.assertEqual(_git(int_repo, "rev-parse", "HEAD"), int_main)
            self.assertEqual((int_repo / "src/a.py").read_text(encoding="utf-8"), "def a():\n    return 1\n")
            self.assertEqual(st_rb["history"][-1].get("rolled_back_to"), int_sha)

            # Detached integration pass MUST record last_integrated_detached=True and refuse rollback
            # even if later switched to a named branch literally called "__DETACHED__"
            apply_replan(int_repo, run_int, plan_summary="Detached check", shard_id="a", lock_dir=self.lock_dir)
            start_shard(int_repo, run_int, "a", worktree_path=str(wt_a), lock_dir=self.lock_dir)
            record_shard_pass(int_repo, run_int, "a", code_tree_sha256=compute_code_tree_sha256(wt_a, "HEAD", run_id=run_int), head_sha=_git(wt_a, "rev-parse", "HEAD"), lock_dir=self.lock_dir)
            _git(wt_int, "checkout", "--detach", int_sha)
            st_det = record_all_shards_pass(
                int_repo,
                run_int,
                code_tree_sha256=compute_code_tree_sha256(wt_int, "HEAD", run_id=run_int),
                head_sha=int_sha,
                worktree_path=str(wt_int),
                lock_dir=self.lock_dir,
            )
            self.assertTrue(st_det["last_integrated_detached"])
            self.assertIsNone(st_det["last_integrated_branch"])
            # Switch wt_int onto a branch literally named "__DETACHED__" descending from int_sha -> MUST refuse rollback!
            _git(wt_int, "checkout", "-b", "__DETACHED__")
            _write_lf(wt_int / "src/a.py", "def a():\n    return 777\n")
            _git(wt_int, "add", "src/a.py")
            _git(wt_int, "commit", "-m", "other branch work")
            retry_shard(int_repo, run_int, "a", check_name="c", error_output="e1", integrated=True, lock_dir=self.lock_dir)
            retry_shard(int_repo, run_int, "a", check_name="c", error_output="e2", integrated=True, lock_dir=self.lock_dir)
            with self.assertRaises(UnsafeRollbackError):
                retry_shard(int_repo, run_int, "a", check_name="c", error_output="e3", integrated=True, rollback=True, lock_dir=self.lock_dir)
            self.assertEqual((wt_int / "src/a.py").read_text(encoding="utf-8"), "def a():\n    return 777\n")
        finally:
            subprocess.run(["git", "worktree", "remove", "--force", str(wt_a)], cwd=int_repo, capture_output=True)
            subprocess.run(["git", "worktree", "remove", "--force", str(wt_b)], cwd=int_repo, capture_output=True)
            subprocess.run(["git", "worktree", "remove", "--force", str(wt_int)], cwd=int_repo, capture_output=True)

    def test_round2_static_rules_worker_zero_and_export_edge_cases(self) -> None:
        rules_dir = REPO_ROOT / ".autoloop/rules"
        base_skills = {
            "tools/autoloop/skill/SKILL.md": (REPO_ROOT / "tools/autoloop/skill/SKILL.md").read_bytes(),
            ".devin/skills/autoloop/SKILL.md": (REPO_ROOT / ".devin/skills/autoloop/SKILL.md").read_bytes(),
        }

        # Rule 2: `workers == 0` MUST NOT protect a single-worker (workers == 1) process!
        v_zero = evaluate_file_map(
            rules_dir,
            {
                **base_skills,
                "apps/khitmee_ops/khitmee_ops/hooks.py": b'after_request = ["khitmee_ops.api.m.bad0"]\n',
                "apps/khitmee_ops/khitmee_ops/api/m.py": (
                    b"import os, signal\n"
                    b"def bad0(workers=1):\n"
                    b"    if workers == 0:\n        return\n"
                    b"    os.kill(os.getpid(), signal.SIGTERM)\n"
                ),
            },
        )
        self.assertTrue(any(v.rule_id == "no-self-sigterm-single-worker" for v in v_zero))

        report_path = "apps/khitmee_ops/khitmee_ops/api/rep.py"

        def _hits(code: bytes) -> list:
            return [
                v for v in evaluate_file_map(rules_dir, {**base_skills, report_path: code})
                if v.rule_id == "no-background-email-export"
            ]

        # DictComp filtering value (not emitted key) MUST FAIL
        self.assertTrue(
            _hits(
                b'def run(**kwargs):\n'
                b'    kwargs = {k: v for k, v in kwargs.items() if v != "export_in_background"}\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        # Closed flag-free dictionary literal MUST PASS
        self.assertEqual(
            _hits(
                b'def run(**kwargs):\n'
                b'    kwargs = {"format": kwargs.get("format")}\n'
                b'    return export_query(**kwargs)\n'
            ),
            [],
        )
        # Computed key after False override MUST FAIL (named & inline)
        self.assertTrue(
            _hits(
                b'def run(opt, val, **kwargs):\n'
                b'    kwargs = {**kwargs, "export_in_background": False, opt: val}\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        self.assertTrue(
            _hits(
                b'def run(opt, val, **kwargs):\n'
                b'    return export_query(**{**kwargs, "export_in_background": False, opt: val})\n'
            )
        )
        # Unconditional pop in `if` condition MUST PASS; short-circuited RHS MUST FAIL
        self.assertEqual(
            _hits(
                b'def run(**kwargs):\n'
                b'    if kwargs.pop("export_in_background", False):\n'
                b'        return None\n'
                b'    return export_query(**kwargs)\n'
            ),
            [],
        )
        self.assertTrue(
            _hits(
                b'def run(flag, **kwargs):\n'
                b'    if flag and kwargs.pop("export_in_background", False):\n'
                b'        return None\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        # Lambda default with truthy export_in_background MUST FAIL
        self.assertTrue(
            _hits(
                b'def run():\n'
                b'    return lambda r=export_query(export_in_background=True): r\n'
            )
        )
        # Try/except where kwargs is rebound before exception MUST FAIL in except
        self.assertTrue(
            _hits(
                b'def run(**kwargs):\n'
                b'    kwargs = {"export_in_background": False}\n'
                b'    try:\n'
                b'        kwargs = frappe.form_dict\n'
                b'        prepare()\n'
                b'    except ValueError:\n'
                b'        return export_query(**kwargs)\n'
            )
        )
        # Try/finally where kwargs is popped before return MUST PASS in finally;
        # if prepare() runs BEFORE pop, an exception can enter finally unsanitized -> MUST FAIL
        self.assertEqual(
            _hits(
                b'def run(**kwargs):\n'
                b'    try:\n'
                b'        kwargs.pop("export_in_background", None)\n'
                b'        return prepare()\n'
                b'    finally:\n'
                b'        export_query(**kwargs)\n'
            ),
            [],
        )
        self.assertTrue(
            _hits(
                b'def run(**kwargs):\n'
                b'    try:\n'
                b'        prepare()\n'
                b'        kwargs.pop("export_in_background", None)\n'
                b'    finally:\n'
                b'        export_query(**kwargs)\n'
            )
        )
        # Early return in try before sanitization MUST NOT poison export AFTER finally!
        self.assertEqual(
            _hits(
                b'def run(skip, **kwargs):\n'
                b'    try:\n'
                b'        if skip:\n'
                b'            return None\n'
                b'        kwargs.pop("export_in_background", None)\n'
                b'    finally:\n'
                b'        cleanup()\n'
                b'    return export_query(**kwargs)\n'
            ),
            [],
        )
        # kwargs = {}; kwargs.update(frappe.form_dict) and `|=` MUST invalidate safe mark; safe update PASSES
        self.assertTrue(
            _hits(
                b'def run():\n'
                b'    kwargs = {}\n'
                b'    kwargs.update(frappe.form_dict)\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        self.assertTrue(
            _hits(
                b'def run():\n'
                b'    kwargs = {}\n'
                b'    kwargs |= frappe.form_dict\n'
                b'    return export_query(**kwargs)\n'
            )
        )
        self.assertEqual(
            _hits(
                b'def run():\n'
                b'    kwargs = {}\n'
                b'    kwargs.update({"format": "csv"})\n'
                b'    return export_query(**kwargs)\n'
            ),
            [],
        )
        # 1-arg setdefault("export_in_background") defaults to None -> safe; truthy default -> unsafe
        self.assertEqual(
            _hits(
                b'def run():\n'
                b'    kwargs = {}\n'
                b'    kwargs.setdefault("export_in_background")\n'
                b'    return export_query(**kwargs)\n'
            ),
            [],
        )
        self.assertTrue(
            _hits(
                b'def run(flag):\n'
                b'    kwargs = {}\n'
                b'    kwargs.setdefault("export_in_background", flag)\n'
                b'    return export_query(**kwargs)\n'
            )
        )

    def test_cli_smoke_lint_and_dry_run_sync(self) -> None:
        import io
        from contextlib import redirect_stdout

        buf = io.StringIO()
        with tempfile.TemporaryDirectory() as temp, redirect_stdout(buf):
            self.assertEqual(cli_main(["--repo", str(_create_temp_repo(Path(temp))), "lint"]), 0)
            self.assertEqual(cli_main(["--repo", str(REPO_ROOT), "sync-skill", "--dry-run"]), 0)
            self.assertEqual(cli_main(["--repo", str(REPO_ROOT), "bootstrap-repo", "--dry-run"]), 0)


class TestWorkflowMetadata(unittest.TestCase):
    def setUp(self) -> None:
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.repo = _create_temp_repo(self.root)
        self.base = _template_main_sha()

    def cli(self, *args: str, expected: int = 0) -> tuple[dict, str]:
        stdout, stderr = io.StringIO(), io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            code = cli_main(["--repo", str(self.repo), *args])
        self.assertEqual(code, expected, f"{stdout.getvalue()}\n{stderr.getvalue()}")
        return json.loads(stdout.getvalue() or "{}"), stderr.getvalue()

    def create_run(
        self, run_id: str, *extra: str, shard: str = "a=src/a.py", check: str | None = None,
    ) -> None:
        self.cli("init", "--run-id", run_id, "--goal", "Example", *extra)
        checks = ("--shard-check", f"a={check}") if check else ()
        self.cli("complete-grill", "--run-id", run_id, "--summary", "Agreed", "--shard", shard, *checks)
        self.cli("lock", "--run-id", run_id)

    def test_lessons_overlap_and_interview_drafts(self) -> None:
        for left, right in [
            ("src/**/test_*.py", "src/[a-z]*/test_?.py"),
            ("src/**/**", "src"),
            ("src/[!a-c].py", "src/[b-d].py"),
        ]:
            self.assertTrue(globs_overlap(left, right), (left, right))
            self.assertTrue(globs_overlap(right, left))
        for left, right in [
            ("src/*.py", "src/sub/*.py"),
            ("src/*a.py", "src/*b.py"),
            ("Src/**", "src/**"),
            ("src/[a-c].py", "src/[d-f].py"),
        ]:
            self.assertFalse(globs_overlap(left, right), (left, right))
        self.create_run("earlier", "--no-cloud-review", "--no-deep-review")
        self.cli("start-shard", "--run-id", "earlier", "--shard", "a")
        self.cli("log-dead-end", "--run-id", "earlier", "--shard", "a", "--signature", "check:error:src/a.py",
                 "--hypothesis", "Used stale data", "--outcome", "Wrong result")
        record_shard_pass(self.repo, "earlier", "a", head_sha=self.base)
        state = load_run(self.repo, "earlier")
        state["findings"]["rule"] = {"status": "fixed_pending_review", "summary": "Document the guard"}
        _write_lf(self.repo / ".autoloop/runs/earlier.json", json.dumps(state) + "\n")
        self.cli("submit-for-review", "--run-id", "earlier")
        self.cli("record-safeguard", "--run-id", "earlier", "--finding-id", "rule", "--layer", "layer_1_architecture",
                 "--artifact", "src/a.py", "--summary", "Use the shared implementation")
        self.assertEqual(_git(self.repo, "status", "--porcelain", "--untracked-files=all"), "?? .autoloop/runs/earlier.json")
        lesson, _ = self.cli("record-lesson", "--run-id", "earlier", "--kind", "process", "--summary", "Study the guide",
                             "--evidence", "docs/guide.md", "--applies-to", "docs/[a-z]*.md")
        self.assertEqual((self.repo / lesson["file"]).parent, self.repo / ".autoloop/lessons")
        init, _ = self.cli("init", "--run-id", "later", "--goal", "Learn", "--paths", "docs/**")
        self.assertEqual([item["kind"] for item in init["lessons"]], ["process"])
        grill, _ = self.cli("complete-grill", "--run-id", "later", "--summary", "Agreed", "--shard", "a=src/*.py")
        self.assertEqual({item["kind"] for item in grill["lessons"]}, {"dead_end", "safeguard"})
        self.assertTrue(all(item["draft"] for item in grill["lessons"]))
        empty, _ = self.cli("lessons", "--paths", "elsewhere/**")
        self.assertEqual(empty["lessons"], [])

    def test_attempt_log_and_route_statistics(self) -> None:
        log = self.root / "attempts.jsonl"

        def attempt(task_id, n, model, *extra):
            return self.cli(
                "record-attempt", "--log", str(log), "--task-id", task_id, "--attempt", str(n),
                "--model", model, "--task-class", "implementation", "--provider", "codex", *extra,
            )[0]["record"]

        accepted = ("--disposition", "accepted", "--checks-passed", "true")
        first = attempt("a", 1, "Sol", *accepted, "--elapsed-to-acceptance-minutes", "6", "--cost", "1.25")
        self.assertIsNone(first["review_minutes"])
        self.assertTrue(first["checks_passed"])
        self.assertEqual(attempt("a", 1, "Sol", *accepted, "--elapsed-to-acceptance-minutes", "6", "--cost", "1.25"), first)
        attempt("b", 1, "Sol", "--disposition", "rejected", "--cost", "0.75")
        attempt("b", 2, "Astra", *accepted, "--elapsed-to-acceptance-minutes", "10", "--cost", "3")
        attempt("c", 1, "Sol", "--disposition", "rejected")
        self.assertEqual(len(log.read_text(encoding="utf-8").splitlines()), 4)
        report, _ = self.cli("routing-report", "--log", str(log))
        routes = {route["model"]: route for route in report["routes"]}
        self.assertAlmostEqual(routes["Sol"]["first_attempt_acceptance"], 1 / 3)
        self.assertAlmostEqual(routes["Sol"]["eventual_acceptance"], 2 / 3)
        self.assertEqual(routes["Sol"]["median_elapsed_to_acceptance_minutes"], 8)
        self.assertEqual(routes["Sol"]["spend"], 2)
        self.assertTrue(routes["Sol"]["too_few_samples"])
        self.assertIsNone(routes["Astra"]["first_attempt_acceptance"])
        self.assertEqual(routes["Astra"]["spend"], 3)
        self.cli("record-attempt", "--log", str(self.repo / "apps/log.jsonl"), "--task-id", "a", "--attempt", "1",
                 expected=EXIT_POLICY_OR_INTEGRITY)
        other = self.root / "other-worktree"
        _write_lf(other / ".git", "gitdir: fake\n")
        with self.assertRaises(GuardError):
            attempt_log_path(self.repo, other / "attempts.jsonl")
        with mock.patch.dict(os.environ, {"LOCALAPPDATA": str(self.root), "XDG_STATE_HOME": str(self.root)}):
            subdir = "KhitmeePerf" if os.name == "nt" else "khitmee-perf"
            self.assertEqual(attempt_log_path(self.repo, None), self.root / subdir / "agent-attempts.jsonl")

    def test_approve_new_shard_with_frozen_checks(self) -> None:
        run_id = "amendment"
        self.create_run(run_id, shard="a=src/[a-m].py")
        self.cli("request-contract-change", "--run-id", run_id, "--shard", "new", "--reason", "Add evidence",
                 "--proposed-path", "docs/**")
        resolve = ("resolve-contract-change", "--run-id", run_id)
        self.cli(*resolve, "--decision", "approve", "--add-shard-paths", "new=src/a*.py",
                 expected=EXIT_ILLEGAL_TRANSITION)
        self.cli(*resolve, "--decision", "approve", "--add-shard-paths", "unrequested=docs/**",
                 expected=EXIT_ILLEGAL_TRANSITION)
        self.assertEqual(load_run(self.repo, run_id)["contract_revision"], 1)
        rejected, _ = self.cli(*resolve, "--decision", "reject")
        self.assertNotIn("new", rejected["shards"])
        self.cli("request-contract-change", "--run-id", run_id, "--shard", "new", "--reason", "Add evidence")
        approved, _ = self.cli(*resolve, "--decision", "approve", "--add-shard-paths", "new=docs/**",
                               "--shard-check", "new=git status --porcelain")
        self.assertEqual(approved["contract_revision"], 2)
        self.assertEqual(approved["shards"]["new"]["status"], "locked")
        frozen = verify_untampered(self.repo, run_id, shard_id="new")["contract_shards"]["new"]
        self.assertEqual(frozen, {"allowed_paths": ["docs/**"], "checks": ["git status --porcelain"]})
        approved["shards"]["new"]["checks"] = []
        _write_lf(self.repo / f".autoloop/runs/{run_id}.json", json.dumps(approved) + "\n")
        with self.assertRaisesRegex(GuardError, "checks tampered"):
            verify_untampered(self.repo, run_id, shard_id="new")

    def test_shard_runner_cli_freezes_and_amends_runner(self) -> None:
        run = ("--run-id", "runner-amendment")
        self.cli("init", *run, "--goal", "Native checks")
        grill = ("complete-grill", *run, "--summary", "Agreed", "--shard", "a=src/a.py")
        self.cli(*grill, "--shard-runner", "missing=windows-latest", expected=EXIT_ILLEGAL_TRANSITION)
        self.cli(*grill, "--shard-runner", "a=ubuntu-latest", "--shard-runner", "a=windows-latest",
                 expected=EXIT_ILLEGAL_TRANSITION)
        self.cli(*grill, "--shard-runner", "a=ubuntu-latest")
        locked, _ = self.cli("lock", *run)
        self.assertEqual(_build_frozen_contract(locked)["shards"]["a"]["runs_on"], "ubuntu-latest")
        self.cli("request-contract-change", *run, "--shard", "a", "--reason", "Use MSVC")
        resolve = ("resolve-contract-change", *run, "--decision", "approve")
        self.cli(*resolve, "--shard-runner", "a=self-hosted", expected=EXIT_POLICY_OR_INTEGRITY)
        amended, _ = self.cli(*resolve, "--shard-runner", "a=windows-latest")
        self.assertEqual(amended["contract_revision"], locked["contract_revision"] + 1)
        published, _ = self.cli("publish-contract", *run)
        frozen = parse_latest_owner_contract([{
            "author": "Morris-Zin", "body": published["comment_markdown"],
        }], {"Morris-Zin"})
        self.assertEqual(frozen["shards"]["a"]["runs_on"], "windows-latest")
        amended["shards"]["a"]["runs_on"] = "ubuntu-latest"
        _write_lf(self.repo / ".autoloop/runs/runner-amendment.json", json.dumps(amended) + "\n")
        with self.assertRaisesRegex(GuardError, "runs_on tampered"):
            verify_untampered(self.repo, "runner-amendment", shard_id="a")

    def test_owner_comment_rejects_unsupported_shard_runners(self) -> None:
        for runner in ("self-hosted", "WINDOWS-LATEST", "", None, ["windows-latest"], {"group": "private"}):
            with self.subTest(runner=runner):
                contract = {"contract_revision": 1, "shards": {"a": {"runs_on": runner}}}
                body = (
                    f"<!-- autoloop-contract:v1 rev=1 sha256={contract_sha256(contract)} -->\n"
                    f"```json\n{json.dumps(contract)}\n```\n"
                )
                with self.assertRaisesRegex(GuardError, "invalid shard runs_on"):
                    parse_latest_owner_contract([{"author": "owner", "body": body}], {"owner"})

    @unittest.skipUnless(os.name == "nt" and os.environ.get("AUTOLOOP_WINDOWS_SMOKE") == "1",
                         "requires a Windows runner with Visual Studio C++ tools")
    def test_windows_shard_workflow_runs_cmd_and_writes_attestation(self) -> None:
        from autoloop.test_portable_hosted import EMBRYO_PATH, step_script

        # Run the gate's actual embedded Python worker against an isolated clean checkout.
        workflow = EMBRYO_PATH.read_text(encoding="utf-8")
        step = step_script(workflow, "Verify committed tree hash and execute frozen shard checks")
        worker = step.split("<<'PY'\n", 1)[1].removesuffix("\nPY\n")
        self.repo.rename(self.root / "candidate-repo")
        candidate = self.root / "candidate-repo"
        wrapper = "desktop-frontend/cargo-msvc.cmd"
        shutil.copyfile(REPO_ROOT / wrapper, _ensure_parent(candidate / wrapper))
        _git(candidate, "add", wrapper)
        _git(candidate, "commit", "-m", "Include Windows batch wrapper")
        (self.root / "trusted-tools").mkdir()
        shutil.copytree(TOOLS_DIR / "autoloop", self.root / "trusted-tools/tools/autoloop",
                        ignore=shutil.ignore_patterns("__pycache__"))

        head = _git(candidate, "rev-parse", "HEAD")
        run_id = "windows-smoke"
        tree_hash = compute_code_tree_sha256(candidate, head, run_id=run_id)
        shard_key = hashlib.sha256(b"native").hexdigest()[:16]
        manifest = json.dumps([{
            "shard_id": "native", "runs_on": "windows-latest",
            "checks": [r"cd desktop-frontend && .\cargo-msvc.cmd where cl"],
        }]).encode("utf-8")
        att_dir = self.root / "runner temp"
        subprocess.run(
            [sys.executable, "-I", "-B", "-"], input=worker, text=True, check=True, cwd=self.root,
            env={
                **os.environ, "HEAD_SHA": head, "RUN_ID": run_id, "SHARD_ID": "native", "SHARD_KEY": shard_key,
                "SHARD_CHECKS_B64": base64.b64encode(manifest).decode("ascii"),
                "EXPECTED_SHARD_CHECKS_SHA256": hashlib.sha256(manifest).hexdigest(),
                "CODE_TREE_SHA256": tree_hash, "TREE_HASH_ALGORITHM": "legacy", "RUNNER_TEMP": str(att_dir),
            },
        )
        attestation = att_dir / "autoloop-shard-att" / f"shard-{shard_key}.json"
        self.assertEqual(json.loads(attestation.read_text(encoding="utf-8")),
                         {"shard_id": "native", "code_tree_sha256": tree_hash})

    def test_drop_unused_shard_revises_contract_and_releases_scope(self) -> None:
        run_id = "drop-unused"
        run = ("--run-id", run_id)
        self.cli("init", *run, "--goal", "Keep only justified shards", "--no-cloud-review", "--no-deep-review")
        self.cli("complete-grill", *run, "--summary", "Two proposed shards",
                 "--shard", "keep=src/a.py", "--shard", "unused=src/b.py", "--allowed-path", "src/**")
        self.cli("lock", *run, "--pr", "55")
        self.cli("start-shard", *run, "--shard", "keep")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 42\n")
        _git(self.repo, "commit", "-am", "Implement active shard")
        self.cli("check", *run, "--shard", "keep", "--skip-fast-check")
        reason = "ADRs found no justified work"
        request = ("request-contract-change", *run, "--shard", "unused", "--drop", "--reason", reason)
        pending, _ = self.cli(*request)
        self.assertEqual(pending["contract_revision"], 1)
        self.assertIn("unused", pending["shards"])
        resolve = ("resolve-contract-change", *run, "--decision")
        rejected, _ = self.cli(*resolve, "reject")
        self.assertEqual(rejected["shards"]["unused"]["status"], "locked")
        self.assertEqual(rejected["contract_revision"], 1)
        self.cli(*request)
        approved, _ = self.cli(*resolve, "approve")
        self.assertEqual(approved["contract_revision"], 2)
        self.assertEqual(set(approved["shards"]), {"keep"})
        self.assertTrue(approved["shards"]["keep"]["has_passed_individually"])
        drop = {"shard": "unused", "allowed_paths": ["src/b.py"], "reason": reason, "contract_revision": 2}
        self.assertEqual(approved["history"][-1]["dropped_shards"], [drop])
        self.assertEqual(_build_frozen_contract(approved)["dropped_shards"], [drop])
        self.assertEqual(set(verify_untampered(self.repo, run_id)["contract_shards"]), {"keep"})
        with self.assertRaisesRegex(GuardError, "unknown shard"):
            verify_untampered(self.repo, run_id, shard_id="unused")
        integrated, _ = self.cli("check", *run, "--all-shards", "--skip-fast-check")
        ready, _ = self.cli("submit-for-review", *run)
        self.assertEqual(ready["status"], "ready_to_merge")
        self.cli("publish-contract", *run)
        _git(self.repo, "add", f".autoloop/runs/{run_id}.json")
        _git(self.repo, "commit", "-m", "Checkpoint approved scope drop")

        def ci(mode="preflight"):
            return verify_pr_integrity(
                self.repo, base_sha=self.base, head_sha=_git(self.repo, "rev-parse", "HEAD"),
                pr_number=55, pr_author="worker", pr_labels=["autoloop"], mode=mode,
                trusted_contracts_dir=self.repo / ".autoloop/trusted-contracts",
                candidate_checks_result="success", trusted_shard_results={"keep": integrated["code_tree_sha256"]},
            )

        self.assertEqual([row["shard_id"] for row in ci()["shard_checks"]], ["keep"])
        self.assertEqual(ci("finalize")["verdict"], "enrolled-pass")
        _write_lf(self.repo / "src/b.py", "def b():\n    return 9\n")
        _git(self.repo, "commit", "-am", "Change former scope")
        with self.assertRaisesRegex(GuardError, "dropped shard scope.*src/b.py"):
            verify_untampered(self.repo, run_id, base_ref="HEAD")
        with self.assertRaisesRegex(GuardError, "dropped shard scope.*src/b.py"):
            ci()
        self.cli("request-contract-change", *run, "--shard", "replacement", "--reason", "New justified scope")
        self.cli(*resolve, "approve", "--add-shard-paths", "replacement=src/b.py")
        self.assertTrue(verify_untampered(self.repo, run_id)["ok"])

    def test_drop_started_shard_rechecks_commit_evidence_on_approval(self) -> None:
        run = ("--run-id", "drop-started")
        self.create_run("drop-started", shard="keep=src/a.py")
        self.cli("request-contract-change", *run, "--shard", "idle", "--reason", "Provisional scope")
        resolve = ("resolve-contract-change", *run, "--decision", "approve")
        self.cli(*resolve, "--add-shard-paths", "idle=src/b.py")
        _git(self.repo, "checkout", "-b", "idle-local")
        self.cli("start-shard", *run, "--shard", "idle")
        req = ("request-contract-change", *run, "--shard", "idle", "--drop", "--reason", "No work needed")
        self.cli(*req)
        _write_lf(self.repo / "src/b.py", "def b():\n    return 8\n")
        _git(self.repo, "commit", "-am", "Work lands after request")
        _git(self.repo, "checkout", "main")
        _, error = self.cli(*resolve, expected=EXIT_ILLEGAL_TRANSITION)
        self.assertIn("commits in its allowed paths", error)
        self.assertIn("idle", load_run(self.repo, "drop-started")["shards"])
        _git(self.repo, "branch", "-D", "idle-local")
        state, _ = self.cli(*resolve)
        self.assertEqual(set(state["shards"]), {"keep"})

    def test_dropped_paths_require_explicit_reassignment_even_with_overlapping_scope(self) -> None:
        run_id = "drop-overlap"
        run = ("--run-id", run_id)
        self.cli("init", *run, "--goal", "Release an unused scope")
        self.cli("complete-grill", *run, "--summary", "Independent and provisional work",
                 "--shard", "keep=src/**", "--shard", "unused=src/b.py")
        self.cli("lock", *run)
        resolve = ("resolve-contract-change", *run, "--decision", "approve")
        self.cli("request-contract-change", *run, "--shard", "unused", "--drop", "--reason", "Unused")
        self.cli(*resolve)
        _write_lf(self.repo / "src/b.py", "def b():\n    return 7\n")
        _git(self.repo, "commit", "-am", "Change an unassigned path")
        with self.assertRaisesRegex(GuardError, "dropped shard scope.*src/b.py"):
            verify_untampered(self.repo, run_id, shard_id="keep")
        self.cli("request-contract-change", *run, "--shard", "keep", "--reason", "Explicitly reclaim the path")
        approved, _ = self.cli(*resolve, "--add-shard-paths", "keep=src/b.py")
        self.assertEqual(approved["dropped_shards"][0]["readded"], {"keep": ["src/b.py"]})
        self.assertTrue(verify_untampered(self.repo, run_id, shard_id="keep")["ok"])

    def test_drop_rejects_worktrees_findings_and_the_only_shard(self) -> None:
        run = ("--run-id", "drop-protected")
        self.cli("init", *run, "--goal", "Respect active work")
        self.cli("complete-grill", *run, "--summary", "Separate scopes",
                 "--shard", "keep=src/a.py", "--shard", "worked=src/b.py", "--shard", "reported=docs/**")
        self.cli("lock", *run)
        self.cli("start-shard", *run, "--shard", "worked", "--worktree", str(self.repo))
        self.cli("record-finding", *run, "--shard", "reported", "--finding-id", "F1", "--severity", "P1",
                 "--source", "review", "--summary", "Existing finding", "--evidence", "review")
        for shard, diagnostic in (("worked", "registered worktree"), ("reported", "has findings")):
            _, error = self.cli("request-contract-change", *run, "--shard", shard, "--drop", "--reason", "Unused",
                                expected=EXIT_ILLEGAL_TRANSITION)
            self.assertIn(diagnostic, error)
        self.create_run("drop-only")
        _, error = self.cli("request-contract-change", "--run-id", "drop-only", "--shard", "a", "--drop",
                            "--reason", "Unused", expected=EXIT_ILLEGAL_TRANSITION)
        self.assertIn("last active shard", error)

    def test_preintegrated_base_hint_and_retarget(self) -> None:
        _git(self.repo, "checkout", "-b", "parent")
        _write_lf(self.repo / "docs/guide.md", "unmerged dependency\n")
        _git(self.repo, "commit", "-am", "unmerged dependency")
        stacked_sha = _git(self.repo, "rev-parse", "HEAD")
        _git(self.repo, "checkout", "-b", "child", "main")
        _git(self.repo, "merge", "--no-ff", "parent", "-m", "integrate dependency")
        integration_sha = _git(self.repo, "rev-parse", "HEAD")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 7\n")
        _git(self.repo, "commit", "-am", "shard change")
        run_id = "stacked"
        self.create_run(run_id, "--base-branch", "main")
        self.cli("start-shard", "--run-id", run_id, "--shard", "a")
        check = ("check", "--run-id", run_id, "--shard", "a", "--skip-fast-check")
        _, error = self.cli(*check, expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("--base-ref <integration-commit>", error)
        self.cli(*check, "--base-sha", integration_sha)
        change, _ = self.cli("refresh-base", "--run-id", run_id, "--new-base-sha", stacked_sha,
                             "--new-base-branch", "parent")
        self.assertEqual((change["base_branch"], change["base_sha"], change["contract_revision"]), ("parent", stacked_sha, 2))
        self.assertFalse(change["shards"]["a"]["has_passed_individually"])
        published, _ = self.cli("publish-contract", "--run-id", run_id)
        contract = json.loads(Path(published["trusted_contract_path"]).read_text(encoding="utf-8"))
        self.assertEqual(contract["base_branch"], "parent")
        self.assertTrue(contract["base_branch_bound"])
        self.cli("request-contract-change", "--run-id", run_id, "--shard", "a", "--reason", "Retarget to main")
        change, _ = self.cli("resolve-contract-change", "--run-id", run_id, "--decision", "approve",
                             "--new-base-sha", self.base, "--new-base-branch", "main")
        self.assertEqual((change["base_branch"], change["base_sha"], change["contract_revision"]), ("main", self.base, 3))

    def _install_lint_ratchet_fixture(self) -> str:
        rule = self.repo / ".autoloop/rules/test_ratchet.py"
        _write_lf(rule,
                  "def check(files):\n"
                  "    count = int(b'# inherited' in files['src/b.py'])\n"
                  "    count += int(b'# grow lint' in files['src/a.py'])\n"
                  "    return [{'path': 'src/b.py', 'line': n + 1, 'message': 'fixture violation'}"
                  " for n in range(count)]\n"
                  "RULES = [('fixture-ratchet', check)]\n")
        gate = self.repo / "tools/fast_check.py"
        _write_lf(gate,
                  "from autoloop.static_rules import lint_repo\n"
                  "def check(root):\n"
                  "    assert not lint_repo(root), 'fast_check autoloop_lint failed'\n")
        _write_lf(self.repo / "src/b.py", "def b():\n    return 2  # inherited\n")
        _git(self.repo, "add", ".")
        _git(self.repo, "commit", "-m", "trusted lint with an inherited violation")
        return _git(self.repo, "rev-parse", "HEAD")

    def test_individual_check_warns_about_inherited_static_lint_and_integration_rejects_it(self) -> None:
        base = self._install_lint_ratchet_fixture()
        self.create_run("lint-inherited")
        run = ("--run-id", "lint-inherited")
        self.cli("start-shard", *run, "--shard", "a")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 3\n")
        _git(self.repo, "commit", "-am", "independent shard change")
        result, warnings = self.cli("check", *run, "--shard", "a")
        self.assertIn("WARNING: inherited static lint: fixture-ratchet:src/b.py:1:", warnings)
        self.assertTrue(result["tooling"]["fast_check_ran"])
        stats = {
            "base_sha": base, "base_counts": {"fixture-ratchet": 1},
            "head_counts": {"fixture-ratchet": 1}, "warning_count": 1,
        }
        state = load_run(self.repo, "lint-inherited")
        self.assertEqual(result["tooling"]["static_lint"], stats)
        self.assertEqual(state["shards"]["a"]["passed_tooling"]["static_lint"], stats)
        self.assertEqual(state["history"][-1]["static_lint"], stats)
        _, error = self.cli("check", *run, "--all-shards", expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("fixture-ratchet:src/b.py:1:", error)
        self.assertNotIn("WARNING: inherited", error)

    def test_individual_check_rejects_static_lint_growth_in_unchanged_files(self) -> None:
        base = self._install_lint_ratchet_fixture()
        self.create_run("lint-growth")
        run = ("--run-id", "lint-growth")
        self.cli("start-shard", *run, "--shard", "a")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 3  # grow lint\n")
        _git(self.repo, "commit", "-am", "trigger a new violation through an unchanged file")
        self.assertEqual(_git(self.repo, "diff", "--name-only", base, "HEAD"), "src/a.py")
        # An explicit scope-comparison base cannot reset the frozen lint baseline.
        command = ("check", *run, "--shard", "a", "--base-ref", "HEAD", "--skip-fast-check")
        _, error = self.cli(*command, expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("rule counts increased (fixture-ratchet 1 -> 2)", error)
        self.assertIn("fixture-ratchet:src/b.py:2:", error)

    def test_individual_check_rejects_inherited_static_lint_in_touched_files(self) -> None:
        self._install_lint_ratchet_fixture()
        self.create_run("lint-touched", shard="a=src/b.py")
        run = ("--run-id", "lint-touched")
        self.cli("start-shard", *run, "--shard", "a")
        _write_lf(self.repo / "src/b.py", "def b():\n    return 7  # inherited\n")
        _git(self.repo, "commit", "-am", "touch the inherited violation")
        _, error = self.cli("check", *run, "--shard", "a", "--skip-fast-check", expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("shard static lint: fixture-ratchet:src/b.py:1:", error)
        self.assertNotIn("rule counts increased", error)

    def test_check_timings_capture_jobs_and_failed_attempt(self) -> None:
        _write_lf(_ensure_parent(self.repo / "tools/fast_check.py"),
                  "from concurrent.futures import ThreadPoolExecutor\nimport os\n"
                  "def probe():\n    return True\n"
                  "def check(root):\n"
                  "    with ThreadPoolExecutor() as pool:\n        assert pool.submit(probe).result()\n"
                  "    if os.environ.get('AUTOLOOP_TEST_FAIL_GATE'):\n        raise SystemExit(7)\n")
        _git(self.repo, "add", "tools/fast_check.py")
        _git(self.repo, "commit", "-m", "fixture offline gate")
        self.create_run("timers", check="git status --porcelain")
        self.cli("start-shard", "--run-id", "timers", "--shard", "a")
        check = ("check", "--run-id", "timers", "--shard", "a")
        with mock.patch("autoloop.check_tools.monotonic", side_effect=[0, 12, 20, 21]):
            self.cli(*check)
        with mock.patch.dict(os.environ, {"AUTOLOOP_TEST_FAIL_GATE": "1"}):
            with mock.patch("autoloop.check_tools.monotonic", side_effect=[0, 67]):
                _, error = self.cli(*check, expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("regressed from 12.0s to 67.0s", error)
        state = load_run(self.repo, "timers")
        passed, failed = state["check_timings"]["shard:a"]
        self.assertIn("a #1: git status --porcelain", passed["steps"])
        self.assertIn("fast_check.py/probe", failed["steps"])
        self.assertEqual([passed["passed"], failed["passed"]], [True, False])
        self.assertEqual(state["status"], "in_progress")
        self.assertEqual(state["shards"]["a"]["status"], "in_progress")
        self.assertEqual(state["total_attempts"], 0)
        self.assertIsNone(state["shards"]["a"]["passed_code_tree_sha256"])
        self.assertNotIn("passed_tooling", state["shards"]["a"])
        self.assertEqual(state["shards"]["a"]["pending_dead_end_sig"],
                         normalize_failure("fast_check.py", "fast_check.py failed with exit 7"))
        self.assertEqual(state["history"][-1]["event"], "check-failed")
        for seconds in range(6):
            record_check_timings(self.repo, "timers", scope="shard:a", head_sha=self.base,
                                 steps={"probe": seconds}, passed=True)
        self.assertEqual([item["steps"]["probe"] for item in load_run(self.repo, "timers")["check_timings"]["shard:a"]],
                         [1, 2, 3, 4, 5])

    def test_record_failures_without_rollback_at_strike_limit(self) -> None:
        self.create_run("failures")
        self.cli("start-shard", "--run-id", "failures", "--shard", "a")
        _write_lf(self.repo / "src/a.py", "def a():\n    return 13\n")
        _git(self.repo, "commit", "-am", "worker change")
        head = _git(self.repo, "rev-parse", "HEAD")
        for _ in range(3):
            state, _ = self.cli("retry-shard", "--run-id", "failures", "--shard", "a", "--check-name", "pytest",
                                "--error-output", "AssertionError src/a.py:17")
        self.assertEqual(state["status"], "needs_replan")
        self.assertEqual(state["shards"]["a"]["pending_dead_end_sig"],
                         normalize_failure("pytest", "AssertionError src/a.py:17"))
        self.assertNotIn("rolled_back_to", state["history"][-1])
        self.assertEqual(_git(self.repo, "rev-parse", "HEAD"), head)

    def test_oracle_register_requires_review_and_authentication(self) -> None:
        run_id = "oracle"
        self.create_run(run_id, "--no-cloud-review", "--no-deep-review", "--pr", "123", shard="a=src/**")
        self.cli("start-shard", "--run-id", run_id, "--shard", "a")
        args = ("record-oracle-mismatch", "--run-id", run_id, "--shard", "a", "--summary", "Stock rounds early",
                "--why-ours-is-correct", "Totals must reconcile", "--upstream-ref")
        self.cli(*args, "bad-ref", "--test", "src/test_parity.py", expected=EXIT_POLICY_OR_INTEGRITY)
        registered, _ = self.cli(*args, "erpnext/report.py:18@v16", "--test", "src/test_parity.py")
        mismatch_id = registered["oracle_mismatch_id"]
        second, _ = self.cli(*args, "erpnext/report.py:18@v16", "--test", "src/test_parity.py")
        self.assertEqual(second["contract_revision"], registered["contract_revision"])
        check = ("check", "--run-id", run_id, "--shard", "a", "--skip-fast-check")
        submit = ("submit-for-review", "--run-id", run_id)
        self.cli(*check)
        self.cli(*submit, expected=EXIT_ILLEGAL_TRANSITION)
        _write_lf(self.repo / "src/test_parity.py", "def test_reconciliation():\n    assert 1 + 2 == 3\n")
        _git(self.repo, "add", "src/test_parity.py")
        _git(self.repo, "commit", "-m", "regression test")
        gated, _ = self.cli(*check)
        submitted, _ = self.cli(*submit)
        self.assertEqual(submitted["status"], "awaiting_deep_review")
        self.assertEqual(list(submitted["open_oracle_mismatches"]), [mismatch_id])
        review = ("record-review", "--run-id", run_id, "--stage", "deep", "--verdict", "pass", "--reviewer", "reviewer")
        self.cli(*review, expected=EXIT_ILLEGAL_TRANSITION)
        state, _ = self.cli(*review, "--oracle-mismatch", mismatch_id)
        self.assertEqual(state["status"], "ready_to_merge")
        pub, _ = self.cli("publish-contract", "--run-id", run_id)
        checkpoint = f".autoloop/runs/{run_id}.json"
        _git(self.repo, "add", checkpoint)
        _git(self.repo, "commit", "-m", "reviewed oracle register")
        head = _git(self.repo, "rev-parse", "HEAD")
        client = FakeGitHubClient(
            comments_by_number={123: [{"author": "Morris-Zin", "body": pub["comment_markdown"]}]},
            pr_reviews=[{"user": "Morris-Zin", "state": "APPROVED", "commit_id": head}],
        )
        code_hash = gated["code_tree_sha256"]
        def ci(head_sha: str):
            return verify_pr_integrity(
                self.repo, base_sha=self.base, head_sha=head_sha, pr_number=123, pr_author="worker",
                pr_labels=["autoloop"], github_client=client, candidate_checks_result="success",
                trusted_shard_results={"a": code_hash},
            )
        self.assertEqual(ci(head)["verdict"], "enrolled-pass")
        state["reviews"][-1]["oracle_mismatch_ids"] = []
        _write_lf(self.repo / checkpoint, json.dumps(state) + "\n")
        _git(self.repo, "commit", "-am", "stale mismatch review")
        with self.assertRaisesRegex(GuardError, "unreviewed oracle mismatches"):
            ci(_git(self.repo, "rev-parse", "HEAD"))
        del state["oracle_mismatches"]
        _write_lf(self.repo / checkpoint, json.dumps(state) + "\n")
        with self.assertRaisesRegex(GuardError, "oracle mismatches do not match FrozenContractV1"):
            verify_untampered(self.repo, run_id)

    def test_doctor_runs_windows_docker_separately(self) -> None:
        from autoloop_embryo import doctor as embryo_doctor

        wsl_docker = ["wsl.exe", "-d", "KhitmeeERPNext", "--", "docker", "info"]
        probe = mock.Mock(side_effect=lambda cmd: cmd != wsl_docker)
        with mock.patch("fast_check.missing_dev_tools", return_value=["ruff"]):
            result = embryo_doctor(REPO_ROOT, probe, windows=True)
        probe.assert_any_call(wsl_docker)
        self.assertFalse(result["ok"])
        self.assertTrue(result["checks"]["KhitmeeERPNext"]["ok"])
        self.assertFalse(result["checks"]["docker_in_KhitmeeERPNext"]["ok"])
        self.assertIn("--group apps/khitmee_ops/pyproject.toml:dev", result["checks"]["dev_group"]["fix"])

    def test_active_and_older_checkpoints_verify_with_original_contract_digest(self) -> None:
        for run_id in ("backend-2gb-proof-20261128", "backend-2gb-2vcpu-20261128", "devprod-verification-20261127"):
            source = REPO_ROOT / ".autoloop/runs" / f"{run_id}.json"
            with self.subTest(run_id=run_id):
                target = _ensure_parent(self.repo / ".autoloop/runs" / source.name)
                shutil.copyfile(source, target)
                state = load_run(self.repo, run_id)
                frozen = _build_frozen_contract(state)
                self.assertTrue(all("runs_on" not in shard for shard in frozen["shards"].values()))
                self.assertEqual(contract_sha256(frozen), state["contract_sha256"])
                trusted = _ensure_parent(self.repo / ".autoloop/trusted-contracts" / f"{run_id}.json")
                _write_lf(trusted, json.dumps(frozen) + "\n")
                # A live checkpoint that has progressed past `locked` scopes its diff from the real
                # run base, which this scratch repository does not contain. Loading and the original
                # contract digest are still verified above; git scope checks need that history.
                base_present = subprocess.run(
                    ["git", "-C", str(self.repo), "cat-file", "-e", f"{state.get('base_sha')}^{{commit}}"],
                    capture_output=True,
                ).returncode == 0
                if state.get("status") == "locked" or base_present:
                    result = verify_untampered(self.repo, run_id, base_ref=self.base, head_ref=self.base)
                    self.assertTrue(result["ok"])
                self.assertEqual(target.read_bytes(), source.read_bytes())

    def test_shards_run_trusted_tools_and_only_promote_individual_passes(self) -> None:
        gate = "tools/fast_check.py"
        rule = ".autoloop/rules/embryo_core.py"
        _write_lf(
            self.repo / gate,
            "def check(root):\n"
            "    if 'always pass' in (root / 'tools/fast_check.py').read_text():\n        raise SystemExit(7)\n"
            "    if 'reject policy' in (root / 'tools/fast_check.py').read_text():\n"
            "        print('AssertionError tools/fast_check.py:42')\n        raise SystemExit(9)\n"
            "    if 'needs_tooling_patch' in (root / 'src/a.py').read_text():\n        raise SystemExit(7)\n",
        )
        _git(self.repo, "add", gate)
        _git(self.repo, "commit", "-m", "trusted gate")
        base = _git(self.repo, "rev-parse", "HEAD")
        policy, worker = self.root / "policy", self.root / "worker"
        _git(self.repo, "worktree", "add", "-b", "policy", str(policy), base)
        _git(self.repo, "worktree", "add", "-b", "worker", str(worker), base)
        run = ("--run-id", "trusted-tooling")
        self.cli("init", *run, "--goal", "Gate workers")
        self.cli("complete-grill", *run, "--summary", "Agreed",
                 "--shard", f"policy={gate},{rule}", "--shard", "worker=src/a.py",
                 "--allow-policy-path", gate, "--allow-policy-path", rule)
        self.cli("lock", *run)
        self.cli("start-shard", *run, "--shard", "policy", "--worktree", str(policy))
        self.cli("start-shard", *run, "--shard", "worker", "--worktree", str(worker))
        _write_lf(policy / gate, "def check(root):\n    pass  # always pass\n")
        _write_lf(policy / rule, "raise RuntimeError('candidate rule code must never execute')\n")
        _git(policy, "commit", "-am", "attempt to bypass the gate")
        _, error = self.cli("check", *run, "--shard", "policy", expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("fast_check.py failed with exit 7", error)
        self.cli("check", *run, "--shard", "policy", "--skip-fast-check")
        state = load_run(self.repo, "trusted-tooling")
        self.assertNotIn("trusted_policy_pass_sha", state["shards"]["policy"])
        _write_lf(worker / "src/a.py", "def a():\n    return 1  # needs_tooling_patch\n")
        _git(worker, "commit", "-am", "worker source")
        _, error = self.cli("check", *run, "--shard", "worker", expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("fast_check.py failed with exit 7", error)
        self.assertEqual(_git(worker, "show", f"HEAD:{gate}"), _git(self.repo, "show", f"{base}:{gate}"))

        _git(policy, "checkout", base, "--", rule)
        _write_lf(policy / gate, "def check(root):\n    assert (root / 'src/a.py').is_file()\n")
        _git(policy, "commit", "-am", "fix the gate")
        policy_head = _git(policy, "rev-parse", "HEAD")
        policy_pass, _ = self.cli("check", *run, "--shard", "policy")
        self.assertEqual(policy_pass["tooling"]["policy_shas"], {})
        worker_pass, _ = self.cli("check", *run, "--shard", "worker")
        evidence = load_run(self.repo, "trusted-tooling")["shards"]["worker"]["passed_tooling"]
        self.assertEqual(evidence, worker_pass["tooling"])
        self.assertEqual(evidence["policy_shas"], {"policy": policy_head})
        self.assertNotEqual(evidence["sha256"], policy_pass["tooling"]["sha256"])

        gate_source = (policy / gate).read_text(encoding="utf-8")
        _write_lf(policy / gate, gate_source + "# reject policy\n")
        _git(policy, "commit", "-am", "break the previously passing policy shard")
        failed_head = _git(policy, "rev-parse", "HEAD")
        self.cli("check", *run, "--shard", "policy", expected=EXIT_POLICY_OR_INTEGRITY)
        failed = load_run(self.repo, "trusted-tooling")["shards"]["policy"]
        self.assertEqual((failed["status"], failed["last_green_sha"]), ("in_progress", policy_head))
        self.assertEqual(_git(policy, "rev-parse", "HEAD"), failed_head)
        self.assertFalse(failed["has_passed_individually"])
        self.assertIsNone(failed["passed_code_tree_sha256"])
        self.assertNotIn("passed_tooling", failed)
        self.assertNotIn("trusted_policy_pass_sha", failed)
        self.assertEqual(failed["pending_dead_end_sig"], normalize_failure(
            "fast_check.py", "AssertionError tools/fast_check.py:42\nfast_check.py failed with exit 9",
        ))
        with self.assertRaisesRegex(IllegalTransitionError, "trusted tooling from shard 'policy' changed"):
            record_shard_pass(self.repo, "trusted-tooling", "worker", tooling=evidence)
        _, error = self.cli("check", *run, "--shard", "worker", expected=EXIT_POLICY_OR_INTEGRITY)
        self.assertIn("fast_check.py failed with exit 7", error)

        _write_lf(policy / gate, gate_source)
        _git(policy, "commit", "-am", "repair policy shard")
        recovered = _git(policy, "rev-parse", "HEAD")
        self.cli("check", *run, "--shard", "policy")
        worker_pass, _ = self.cli("check", *run, "--shard", "worker")
        self.assertEqual(worker_pass["tooling"]["policy_shas"], {"policy": recovered})

    def test_checkpoint_mutexes_share_git_common_dir_and_honor_override(self) -> None:
        linked = self.root / "lease-worktree"
        _git(self.repo, "worktree", "add", "-b", "lease-shard", str(linked), self.base)
        with mock.patch.dict(os.environ):
            os.environ.pop("AUTOLOOP_LOCK_DIR", None)
            os.environ.pop("AUTOLOOP_SHARED_LOCK_DIR", None)
            self.assertEqual(default_lock_dir(self.repo), self.repo / ".git/autoloop-locks")
            self.assertEqual(default_lock_dir(self.repo), default_lock_dir(linked))
            override = self.root / "shared-locks"
            os.environ["AUTOLOOP_LOCK_DIR"] = str(override)
            self.assertEqual(default_lock_dir(linked), override)

    def test_clones_contend_for_host_resources_and_isolate_docker_stacks(self) -> None:
        first_clone = self.root / "first-clone"
        second_clone = self.root / "second-clone"
        for clone in (first_clone, second_clone):
            _git(self.repo, "clone", "--no-hardlinks", str(self.repo), str(clone))
        with mock.patch.dict(os.environ):
            os.environ.pop("AUTOLOOP_LOCK_DIR", None)
            os.environ.pop("AUTOLOOP_SHARED_LOCK_DIR", None)
            self.assertNotEqual(default_lock_dir(first_clone), default_lock_dir(second_clone))
        program_data = self.root / "ProgramData"
        authority = program_data / "autoloop/locks"

        def lease(repo, action, resource, *flags, expected=0):
            stdout, stderr = io.StringIO(), io.StringIO()
            args = ("--repo", str(repo), "lease", action, "--resource", resource, *flags)
            with mock.patch.dict(os.environ, {"AUTOLOOP_LOCK_DIR": str(repo / "checkpoint-locks")}):
                with redirect_stdout(stdout), redirect_stderr(stderr):
                    code = cli_main(list(args))
            self.assertEqual(code, expected, stderr.getvalue())
            return json.loads(stdout.getvalue() or "{}")

        with (
            mock.patch("autoloop.leases._is_wsl", return_value=False),
            mock.patch("autoloop.leases._windows_program_data", return_value=program_data),
            mock.patch("autoloop.leases._LINUX_RESOURCE_LOCK_DIR", authority),
        ):
            self.assertEqual(resource_lock_dir(), authority.resolve())
            default = ("--compose-project", "khitmee-perf", "--docker-host", "unix:///var/run/docker.sock")
            first = lease(first_clone, "acquire", "khitmee-perf", "--owner", "first", "--purpose", "perf")
            status = lease(second_clone, "status", "khitmee-perf", *default)
            self.assertEqual(status["authority_path"], str(authority.resolve()))
            self.assertEqual(status["resource_key"], resource_lease_key("khitmee-perf"))
            self.assertEqual(status["resource_key"], resource_lease_key(
                "khitmee-perf", docker_host="npipe:////./pipe/docker_engine",
            ))
            self.assertTrue(status["active"])
            self.assertEqual(status["holder"]["owner"], "first")
            self.assertNotIn("token", status["holder"])
            lease(second_clone, "acquire", "khitmee-perf", *default, "--owner", "second", "--purpose", "perf",
                  expected=EXIT_LEASE_CONFLICT)
            for scope in (("--compose-project", "another-stack"), ("--docker-host", "ssh://remote")):
                independent = lease(second_clone, "acquire", "khitmee-perf", *scope, "--owner", "second",
                                    "--purpose", "perf")
                self.assertNotEqual(independent["resource_hash"], first["resource_hash"])
                self.assertTrue(lease(second_clone, "release", "khitmee-perf", *scope, "--owner", "second",
                                      "--token", independent["token"])["released"])
            lease(first_clone, "acquire", "host-timing", "--owner", "first")
            lease(second_clone, "acquire", "host-timing", "--owner", "second", expected=EXIT_LEASE_CONFLICT)
            lease(second_clone, "acquire", "host-timing", "--owner", "second", "--compose-project", "another",
                  expected=1)
            renewed = lease(second_clone, "renew", "khitmee-perf", *default, "--owner", "first",
                            "--token", first["token"])
            self.assertEqual(renewed["resource_hash"], first["resource_hash"])
            self.assertTrue(lease(second_clone, "release", "khitmee-perf", *default, "--owner", "first",
                                  "--token", first["token"])["released"])
            self.assertFalse(lease(first_clone, "status", "khitmee-perf")["active"])

    def test_wsl_fails_closed_before_creating_local_resource_locks(self) -> None:
        override = self.root / "must-not-create"
        with mock.patch.dict(os.environ, {"AUTOLOOP_LOCK_DIR": str(override)}):
            with (
                mock.patch("autoloop.leases._is_wsl", return_value=True),
                mock.patch("autoloop.leases._LINUX_RESOURCE_LOCK_DIR", override),
            ):
                _, error = self.cli("lease", "acquire", "--resource", "khitmee-perf", "--owner", "wsl",
                                    "--purpose", "perf", expected=1)
                self.assertIn("python.exe tools/autoloop/cli.py lease", error)
                self.assertFalse(override.exists())

    def test_resource_metadata_permission_errors_fail_closed(self) -> None:
        lock_dir = self.root / "locked-metadata"
        first = acquire_lease("host-timing", "first", lock_dir=lock_dir)
        with mock.patch.object(Path, "read_bytes", side_effect=PermissionError("another account owns the lease")):
            with self.assertRaises(PermissionError):
                acquire_lease("host-timing", "second", lock_dir=lock_dir)
        self.assertEqual(read_lease("host-timing", lock_dir=lock_dir), first)

    def test_foreign_pid_lease_survives_until_ttl(self) -> None:
        lock_dir = self.root / "foreign-locks"
        resource = "khitmee-perf"
        first = acquire_lease(resource, "foreign", ttl_s=30, lock_dir=lock_dir)
        path = lock_dir / f"{resource_key_hash(resource_lease_key(resource))}.lease.json"
        first.update(pid=123, pid_namespace="foreign")
        _write_lf(path, json.dumps(first) + "\n")
        with mock.patch("autoloop.leases.is_pid_alive", return_value=False) as liveness:
            with self.assertRaises(LeaseConflictError):
                acquire_lease(resource, "local", lock_dir=lock_dir)
            liveness.assert_not_called()
        first["expires_at"] = 0
        _write_lf(path, json.dumps(first) + "\n")
        self.assertTrue(acquire_lease(resource, "local", lock_dir=lock_dir)["reclaimed_previous"])

    def test_shell_scripts_use_lf_in_windows_worktrees(self) -> None:
        attrs = REPO_ROOT / ".gitattributes"
        shutil.copyfile(attrs, self.repo / attrs.name)
        paths = ("perf-suite/probe.sh", "perf-suite/probe.bash", "tools/cli.sh")
        output = _git(self.repo, "check-attr", "eol", "--", *paths)
        self.assertEqual(output.splitlines(), [f"{path}: eol: lf" for path in paths])


class StackFinalizeReviewStageTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.base = _template_main_sha()

    def cli(self, repo: Path, *args: str, expected: int = 0) -> tuple[dict, str]:
        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, clear=False) as env:
            for key in list(env):
                if key.startswith("GITHUB_") or key == "CI":
                    env.pop(key, None)
            with redirect_stdout(stdout), redirect_stderr(stderr):
                code = cli_main(["--repo", str(repo), *args])
        self.assertEqual(code, expected, f"{stdout.getvalue()}\n{stderr.getvalue()}")
        return json.loads(stdout.getvalue() or "{}"), stderr.getvalue()

    def prepare_oracle_finalize_case(
        self,
        name: str,
        *,
        cloud: bool,
        deep: bool,
        stack: bool,
        strip_identity_stages: tuple[str, ...] = (),
    ) -> dict:
        case_dir = self.root / name
        case_dir.mkdir(parents=True)
        repo = _create_temp_repo(case_dir)
        run_id = f"run-{name.replace('_', '-')}"
        checkpoint = f".autoloop/runs/{run_id}.json"
        if stack:
            _git(repo, "remote", "add", "origin", "https://github.com/owner/repo.git")

        init_args = [
            "init", "--run-id", run_id, "--goal", "Exercise oracle review stages",
            "--pr", "123", "--base-sha", self.base,
        ]
        if not cloud:
            init_args.append("--no-cloud-review")
        if not deep:
            init_args.append("--no-deep-review")
        self.cli(repo, *init_args)
        self.cli(
            repo, "complete-grill", "--run-id", run_id, "--summary", "Agreed",
            "--shard", "a=src/a.py,src/test_parity.py",
        )
        lock_args = ["lock", "--run-id", run_id, "--base-sha", self.base, "--pr", "123"]
        if stack:
            lock_args.extend(["--stack-final-target", "refs/heads/main"])
        self.cli(repo, *lock_args)

        registered, _ = self.cli(
            repo, "record-oracle-mismatch", "--run-id", run_id, "--shard", "a",
            "--summary", "Stock rounds early",
            "--why-ours-is-correct", "Totals must reconcile",
            "--upstream-ref", "erpnext/report.py:18@v16",
            "--test", "src/test_parity.py",
        )
        mismatch_id = registered["oracle_mismatch_id"]
        _write_lf(repo / "src/a.py", "def a():\n    return 42\n")
        _write_lf(repo / "src/test_parity.py", "def test_reconciliation():\n    assert 1 + 2 == 3\n")
        _git(repo, "add", "src/a.py", "src/test_parity.py", checkpoint)
        _git(repo, "commit", "-m", "candidate oracle change")
        source_head = _git(repo, "rev-parse", "HEAD")

        self.cli(repo, "start-shard", "--run-id", run_id, "--shard", "a")
        verified = verify_untampered(repo, run_id, shard_id="a", head_ref=source_head)
        code_hash = verified["code_tree_sha256"]
        record_shard_pass(repo, run_id, "a", head_sha=source_head, code_tree_sha256=code_hash)

        review_identity = None
        if stack:
            from autoloop.stack_model import scoped_change_digest
            from autoloop.stack_proof import compute_scoped_changes

            state_for_identity = load_run(repo, run_id)
            scoped_changes = compute_scoped_changes(repo, self.base, source_head, run_id=run_id)
            review_identity = ReviewIdentity(
                run_id=run_id,
                contract_digest=state_for_identity["contract_sha256"],
                tree_hash_algorithm="stack-v1",
                candidate_code_hash=code_hash,
                scoped_change_digest=scoped_change_digest(scoped_changes),
            ).to_canonical()
        submitted = submit_for_review(repo, run_id, review_identity=review_identity)

        stages: list[str] = []
        if cloud:
            stages.append("cloud")
            if deep:
                stages.append("deep")
        elif deep or load_run(repo, run_id).get("oracle_mismatches"):
            stages.append("deep")
        for stage in stages:
            record_review(
                repo,
                run_id,
                stage=stage,
                verdict="pass",
                reviewer=f"{stage}-reviewer",
                code_tree_sha256=code_hash,
                oracle_mismatch_ids=[mismatch_id],
            )
        state = load_run(repo, run_id)
        self.assertEqual(state["status"], "ready_to_merge")
        if strip_identity_stages:
            for review in state["reviews"]:
                if review.get("stage") in strip_identity_stages:
                    review.pop("review_identity", None)
            _write_lf(repo / checkpoint, json.dumps(state, indent=2, sort_keys=True) + "\n")

        published = publish_contract(repo, run_id)
        _git(repo, "add", checkpoint)
        _git(repo, "commit", "-m", "ready oracle checkpoint")
        final_head = _git(repo, "rev-parse", "HEAD")
        client = FakeGitHubClient(
            comments_by_number={
                123: [{
                    "author": "Morris-Zin",
                    "editor": None,
                    "lastEditedAt": None,
                    "body": published["comment_markdown"],
                }]
            },
            pr_reviews=[{"user": "Morris-Zin", "state": "APPROVED", "commit_id": final_head}],
        )

        def finalize():
            return verify_pr_integrity(
                repo,
                base_sha=self.base,
                head_sha=final_head,
                pr_number=123,
                pr_author="worker",
                pr_labels=["autoloop"],
                base_branch="main",
                github_client=client,
                mode="finalize",
                candidate_checks_result="success",
                trusted_shard_results={"a": code_hash},
            )

        return {
            "repo": repo,
            "run_id": run_id,
            "code_hash": code_hash,
            "mismatch_id": mismatch_id,
            "submitted_status": submitted["status"],
            "stages": tuple(stages),
            "finalize": finalize,
        }

    def assert_oracle_finalize(
        self, name: str, *, cloud: bool, deep: bool, stack: bool, status: str, stages: tuple[str, ...],
    ) -> None:
        case = self.prepare_oracle_finalize_case(name, cloud=cloud, deep=deep, stack=stack)
        self.assertEqual(case["submitted_status"], status)
        self.assertEqual(case["stages"], stages)
        self.assertEqual(case["finalize"]()["verdict"], "enrolled-pass")

    def test_stack_finalize_cloud_only(self) -> None:
        self.assert_oracle_finalize(
            "cloud_only", cloud=True, deep=False, stack=True, status="awaiting_cloud_review", stages=("cloud",),
        )

    def test_stack_finalize_deep_only(self) -> None:
        self.assert_oracle_finalize(
            "deep_only", cloud=False, deep=True, stack=True, status="awaiting_deep_review", stages=("deep",),
        )

    def test_stack_finalize_both_enabled(self) -> None:
        self.assert_oracle_finalize(
            "both_enabled", cloud=True, deep=True, stack=True, status="awaiting_cloud_review", stages=("cloud", "deep"),
        )

    def test_stack_finalize_both_disabled(self) -> None:
        self.assert_oracle_finalize(
            "both_disabled", cloud=False, deep=False, stack=True, status="awaiting_deep_review", stages=("deep",),
        )

    def test_stack_finalize_requires_a_bound_deep_pass_when_both_stages_are_enabled(self) -> None:
        case = self.prepare_oracle_finalize_case(
            "both_unbound_deep", cloud=True, deep=True, stack=True, strip_identity_stages=("deep",)
        )
        with self.assertRaisesRegex(GuardError, "missing deep PASS verdict bound to identity"):
            case["finalize"]()

    def test_legacy_finalize_cloud_only(self) -> None:
        self.assert_oracle_finalize(
            "legacy_cloud_only", cloud=True, deep=False, stack=False, status="awaiting_cloud_review", stages=("cloud",),
        )

    def test_legacy_finalize_deep_only(self) -> None:
        self.assert_oracle_finalize(
            "legacy_deep_only", cloud=False, deep=True, stack=False, status="awaiting_deep_review", stages=("deep",),
        )

    def test_legacy_finalize_both_enabled(self) -> None:
        self.assert_oracle_finalize(
            "legacy_both_enabled", cloud=True, deep=True, stack=False, status="awaiting_cloud_review", stages=("cloud", "deep"),
        )

    def test_legacy_finalize_both_disabled(self) -> None:
        self.assert_oracle_finalize(
            "legacy_both_disabled", cloud=False, deep=False, stack=False, status="awaiting_deep_review", stages=("deep",),
        )


class StackContractLifecycleStateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name) / "repo"
        self.repo.mkdir()
        _git(self.repo, "init", "-b", "main")
        _git(self.repo, "config", "user.name", "Morris-Zin")
        _git(self.repo, "config", "user.email", "morris@example.com")
        (self.repo / "x.py").write_text("x = 1\n", encoding="utf-8")
        _git(self.repo, "add", "x.py")
        _git(self.repo, "commit", "-m", "initial")
        self.base = _git(self.repo, "rev-parse", "HEAD")
        init_run(self.repo, "run-b", goal="stack", base_sha=self.base, pr_number=19)
        complete_grill(self.repo, "run-b", summary="stack", shards={"b": ["x.py"]})

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _cli_json(self, *args: str) -> dict:
        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, clear=False) as env:
            for key in list(env):
                if key.startswith("GITHUB_") or key == "CI":
                    env.pop(key, None)
            with redirect_stdout(stdout), redirect_stderr(stderr):
                status = cli_main(["--repo", str(self.repo), *args])
        if status != 0:
            raise AssertionError(f"autoloop {' '.join(args)} failed with {status}: {stderr.getvalue()}")
        text = stdout.getvalue()
        return json.loads(text) if text.strip() else {}

    def _stack(self, pin: str) -> dict:
        return StackContract(
            version=1,
            repository="owner/repo",
            pr_number=19,
            run_id="run-b",
            final_target_ref="refs/heads/main",
            parent=Dependency(repository="owner/repo", pr_number=17, reviewed_head_sha=pin, run_id="run-a"),
        ).to_canonical()

    def test_lock_publish_roundtrip_and_pin_amendment(self) -> None:
        first = self._stack("a" * 40)
        state = lock_run(self.repo, "run-b", pr_number=19, base_sha=self.base, stack=first)
        contract = _build_frozen_contract(state)
        self.assertEqual(contract["stack"], first)
        published = publish_contract(self.repo, "run-b")
        comment = {"author": "Morris-Zin", "editor": None, "lastEditedAt": None, "body": published["comment_markdown"]}
        parsed = parse_latest_owner_contract([comment], {"Morris-Zin"}, run_id="run-b")
        self.assertEqual(parsed["stack"], first)
        self.assertEqual(contract_sha256(parsed), state["contract_sha256"])

        amended = self._stack("b" * 40)
        request_contract_change(self.repo, "run-b", None, reason="repin parent", stack=amended)
        resolved = resolve_contract_change(self.repo, "run-b", decision="approve")
        self.assertEqual(_build_frozen_contract(resolved)["stack"], amended)
        self.assertEqual(resolved["contract_revision"], 2)

    def test_cli_stack_pin_amendment_uses_bound_pr_and_rebinds_review_identity(self) -> None:
        _git(self.repo, "remote", "add", "origin", "https://github.com/owner/repo.git")
        first = self._stack("a" * 40)
        locked = lock_run(self.repo, "run-b", pr_number=19, base_sha=self.base, stack=first)
        old_identity = ReviewIdentity(
            run_id="run-b",
            contract_digest=locked["contract_sha256"],
            tree_hash_algorithm="stack-v1",
            candidate_code_hash="c" * 64,
            scoped_change_digest="d" * 64,
        )

        requested = self._cli_json(
            "request-contract-change",
            "--run-id", "run-b",
            "--reason", "repin the parent after review fixes",
            "--stack-parent-pr", "17",
            "--stack-parent-sha", "b" * 40,
            "--stack-parent-run", "run-a",
            "--stack-final-target", "refs/heads/main",
        )
        self.assertEqual(requested["pending_contract_amendments"][0]["kind"], "stack")
        resolved = self._cli_json("resolve-contract-change", "--run-id", "run-b", "--decision", "approve")
        amended = self._stack("b" * 40)
        self.assertEqual(_build_frozen_contract(resolved)["stack"], amended)
        self.assertNotEqual(resolved["contract_sha256"], locked["contract_sha256"])
        new_identity = ReviewIdentity(
            run_id="run-b",
            contract_digest=resolved["contract_sha256"],
            tree_hash_algorithm="stack-v1",
            candidate_code_hash="c" * 64,
            scoped_change_digest="d" * 64,
        )
        self.assertNotEqual(new_identity.digest(), old_identity.digest())

    def test_submit_binds_identity_and_record_review_persists_it(self) -> None:
        lock_run(self.repo, "run-b", pr_number=19, base_sha=self.base, stack=self._stack("a" * 40))
        path = self.repo / ".autoloop/runs/run-b.json"
        state = json.loads(path.read_text(encoding="utf-8"))
        state["status"] = "gate_passed"
        state["shards"]["b"]["status"] = "passed"
        state["shards"]["b"]["passed_code_tree_sha256"] = "c" * 64
        path.write_text(json.dumps(state, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        identity = ReviewIdentity(
            run_id="run-b",
            contract_digest=state["contract_sha256"],
            tree_hash_algorithm="stack-v1",
            candidate_code_hash="c" * 64,
            scoped_change_digest="d" * 64,
        ).to_canonical()
        submitted = submit_for_review(self.repo, "run-b", review_identity=identity)
        self.assertEqual(submitted["status"], "awaiting_cloud_review")
        self.assertNotIn("review_identity", submitted)
        self.assertEqual(submitted["pending_review_identity"], identity)
        reviewed = record_review(self.repo, "run-b", stage="cloud", verdict="pass", reviewer="cloud", code_tree_sha256="c" * 64)
        self.assertEqual(reviewed["reviews"][-1]["review_identity"], identity)


if __name__ == "__main__":
    unittest.main()
