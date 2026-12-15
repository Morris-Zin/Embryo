"""ADR 0010 incident acceptance tests built on real temporary Git repositories."""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import nullcontext, redirect_stderr, redirect_stdout
from unittest.mock import patch
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

from autoloop import stack_proof
from autoloop.doctor import _collect_parent_landing
from autoloop.guard import (
    GuardError,
    contract_sha256,
    format_contract_comment,
    verify_pr_integrity,
)
from autoloop.integration_tests.stack_fixtures import (
    A_RUN,
    B_RUN,
    Incident1719Fixture,
    Incident21Fixture,
    build_incident_17_19,
    build_incident_21,
)
from autoloop.cli import main as cli_main
from autoloop.leases import atomic_write_json
from autoloop.stack_model import Dependency, StackContract
from autoloop.stack_proof import ParentLanding
from autoloop.stack_refresh import apply_refresh, plan_refresh
from autoloop.state import load_run
from autoloop.test_autoloop import FakeGitHubClient, _git

OWNER = "Morris-Zin"
REPOSITORY = "Morris-Zin/phase2-fixture"


def _contract_client(fixture: Incident1719Fixture, pr_number: int = 19) -> FakeGitHubClient:
    return FakeGitHubClient(
        comments_by_number={
            pr_number: [
                {
                    "author": OWNER,
                    "body": format_contract_comment(fixture.contracts[B_RUN]),
                    "lastEditedAt": None,
                }
            ]
        }
    )


def _verify_preflight(fixture: Incident1719Fixture, head_sha: str) -> None:
    verify_pr_integrity(
        fixture.repo,
        base_sha=fixture.pr_base_sha,
        head_sha=head_sha,
        pr_number=19,
        pr_author=OWNER,
        pr_labels=["autoloop"],
        base_branch=fixture.pr_base_ref,
        github_client=_contract_client(fixture),
        mode="preflight",
    )




class RecordedStackGitHubClient(FakeGitHubClient):
    """Recorded-shape GitHub responses for the stacked lifecycle fixture."""

    api_url = "https://api.github.com"
    repo_slug = REPOSITORY

    def __init__(self, fixture: Incident21Fixture, contract_comment: str) -> None:
        super().__init__(
            comments_by_number={
                22: [{"author": OWNER, "body": contract_comment, "lastEditedAt": None}],
            }
        )
        self.pr22_head_sha = fixture.b_head_sha
        self.pr22_base_ref = fixture.a_branch
        self.pr22_base_sha = fixture.a_head_sha
        self.parent_open = True
        self.fixture = fixture
        self.labels = ["autoloop"]
        self.events: list[dict] = []
        self.pushed_at = "2026-01-01T00:00:00"
        self.reviews: list[dict] = []
        self.requests: list[str] = []

    def _request_json(self, url, *, method="GET", payload=None):
        del payload
        text = str(url)
        self.requests.append(f"{method} {text}")
        path = text.split(f"/repos/{self.repo_slug}/", 1)[-1].split("?", 1)[0]
        if path == "pulls/22":
            return {
                "number": 22,
                "state": "open",
                "merged": False,
                "head": {"sha": self.pr22_head_sha},
                "base": {"ref": self.pr22_base_ref, "sha": self.pr22_base_sha},
                "labels": [{"name": label} for label in self.labels],
            }
        if path == "pulls/22/files":
            return []
        if path == "pulls/21":
            if self.parent_open:
                return {
                    "number": 21,
                    "state": "open",
                    "merged": False,
                    "head": {"sha": self.fixture.a_head_sha},
                    "base": {"ref": "main"},
                }
            return {
                "number": 21,
                "state": "closed",
                "merged": True,
                "merged_at": "2026-01-01T00:00:30Z",
                "merge_commit_sha": self.fixture.landing_sha,
                "head": {"sha": self.fixture.a_head_sha},
                "base": {"ref": "main"},
            }
        if path.startswith("rules/branches/"):
            return []
        raise GuardError(f"unexpected GitHub API request: {method} {url}")

    def get_pr_events(self, pr_number: int) -> list[dict]:
        return list(self.events)

    def get_head_push_time(self, pr_number: int, head_sha: str) -> str | None:
        self._last_push_checked_head = head_sha
        return self.pushed_at

    def get_pull_request(self, pr_number: int) -> dict:
        if int(pr_number) == 22:
            return {
                "number": 22,
                "head": {"sha": self.pr22_head_sha},
                "labels": [{"name": label} for label in self.labels],
            }
        return super().get_pull_request(pr_number)

    def get_pr_reviews(self, pr_number: int) -> list[dict]:
        return list(self.reviews)

    def retarget_pr22(self, head_sha: str, base_sha: str) -> None:
        self.pr22_head_sha = head_sha
        self.pr22_base_ref = "main"
        self.pr22_base_sha = base_sha

    def apply_fresh_owner_label(self) -> None:
        self.labels = sorted(set(self.labels) | {"owner-approved"})
        self.events.append(
            {
                "event": "labeled",
                "label": "owner-approved",
                "actor": OWNER,
                "created_at": "2026-01-01T00:01:00",
            }
        )

    def replace_contract_comment(self, body: str) -> None:
        self._comments[22] = [{"author": OWNER, "body": body, "lastEditedAt": None}]


class Incident1719GitHubClient(FakeGitHubClient):
    """Recorded-shape PR #19/parent #17 responses for refresh regression tests."""

    api_url = "https://api.github.com"
    repo_slug = REPOSITORY

    def __init__(self, fixture: Incident1719Fixture, contract_comment: str) -> None:
        super().__init__(
            comments_by_number={
                19: [{"author": OWNER, "body": contract_comment, "lastEditedAt": None}],
            }
        )
        self.fixture = fixture
        self.pr19_head_sha = fixture.b_head_sha
        self.pr19_base_ref = fixture.pr_base_ref
        self.pr19_base_sha = fixture.pr_base_sha
        self.parent_open = True
        self.parent_landing_sha: str | None = None
        self.labels = ["autoloop"]
        self.events: list[dict] = []

    def _request_json(self, url, *, method="GET", payload=None):
        del payload
        text = str(url)
        path = text.split(f"/repos/{self.repo_slug}/", 1)[-1].split("?", 1)[0]
        if path == "pulls/19":
            return {
                "number": 19,
                "state": "open",
                "merged": False,
                "head": {"sha": self.pr19_head_sha},
                "base": {"ref": self.pr19_base_ref, "sha": self.pr19_base_sha},
                "labels": [{"name": label} for label in self.labels],
            }
        if path == "pulls/19/files":
            return []
        if path == "pulls/17":
            if self.parent_open:
                return {
                    "number": 17,
                    "state": "open",
                    "merged": False,
                    "head": {"sha": self.fixture.a_head_sha},
                    "base": {"ref": "main"},
                }
            return {
                "number": 17,
                "state": "closed",
                "merged": True,
                "merged_at": "2026-01-01T00:00:30Z",
                "merge_commit_sha": self.parent_landing_sha,
                "head": {"sha": self.fixture.a_head_sha},
                "base": {"ref": "main"},
            }
        if path.startswith("rules/branches/"):
            return []
        raise GuardError(f"unexpected GitHub API request: {method} {url}")

    def get_pr_events(self, pr_number: int) -> list[dict]:
        return list(self.events)

    def get_head_push_time(self, pr_number: int, head_sha: str) -> str | None:
        self._last_push_checked_head = head_sha
        return "2026-01-01T00:00:00"

    def get_pull_request(self, pr_number: int) -> dict:
        if int(pr_number) == 19:
            return {
                "number": 19,
                "head": {"sha": self.pr19_head_sha},
                "labels": [{"name": label} for label in self.labels],
            }
        return super().get_pull_request(pr_number)


def _run_cli_status(repo: Path, *args: str, client: FakeGitHubClient | None = None) -> tuple[int, str, str]:
    stdout, stderr = io.StringIO(), io.StringIO()
    patching = patch("autoloop.cli._github_client_factory", return_value=client) if client is not None else nullcontext()
    with patch.dict(os.environ, clear=False) as env:
        for key in list(env):
            if key.startswith("GITHUB_") or key == "CI":
                env.pop(key, None)
        with patching, redirect_stdout(stdout), redirect_stderr(stderr):
            status = cli_main(["--repo", str(repo), *args])
    return status, stdout.getvalue(), stderr.getvalue()


def _run_cli(repo: Path, *args: str, client: FakeGitHubClient | None = None) -> dict:
    status, stdout, stderr = _run_cli_status(repo, *args, client=client)
    if status != 0:
        raise AssertionError(f"autoloop {' '.join(args)} failed with {status}: {stderr}")
    return json.loads(stdout) if stdout.strip() else {}


def _commit_checkpoint(repo: Path, path: str, message: str) -> str:
    _git(repo, "add", path)
    _git(repo, "commit", "-m", message)
    return _git(repo, "rev-parse", "HEAD")


def _execute_trusted_shard_attestations(repo: Path, preflight: dict) -> dict[str, str]:
    """Exercise the workflow shard-verifier path against the fresh candidate head."""
    cli_path = TOOLS_DIR / "autoloop" / "cli.py"
    attestations: dict[str, str] = {}
    expected_hash = preflight["code_tree_sha256"]
    for shard_item in preflight["shard_checks"]:
        shard_id = shard_item["shard_id"]
        command = [
            sys.executable,
            "-B",
            str(cli_path),
            "--repo",
            str(repo),
            "code-hash",
            "--algorithm",
            preflight["tree_hash_algorithm"],
            "--run-id",
            preflight["run_id"],
            "--rev",
            preflight["head_sha"],
        ]
        if preflight["tree_hash_algorithm"] == "stack-v1":
            command.extend(["--trusted-target-sha", preflight["base_sha"]])
            if preflight.get("pinned_parent_sha"):
                command.extend(["--pinned-parent-sha", preflight["pinned_parent_sha"]])
            if preflight.get("scope_anchor_sha"):
                command.extend(["--scope-anchor-sha", preflight["scope_anchor_sha"]])
        result = subprocess.run(command, capture_output=True, text=True, check=False)
        if result.returncode != 0:
            raise AssertionError(f"trusted shard verifier hash failed: {result.stderr or result.stdout}")
        computed = json.loads(result.stdout)["sha256"]
        if computed != expected_hash:
            raise AssertionError(f"trusted shard verifier hash {computed} != preflight {expected_hash}")
        for check_command in shard_item.get("checks") or []:
            check = subprocess.run(check_command, shell=True, cwd=repo, capture_output=True, text=True, check=False)
            if check.returncode != 0:
                raise AssertionError(f"frozen shard check failed: {check.stderr or check.stdout}")
        attestations[shard_id] = computed
    return attestations


def _probe_stack_contract() -> StackContract:
    return StackContract(
        version=1,
        repository=REPOSITORY,
        pr_number=22,
        run_id=B_RUN,
        final_target_ref="refs/heads/main",
        parent=Dependency(
            repository=REPOSITORY,
            pr_number=21,
            reviewed_head_sha="0" * 40,
            run_id=A_RUN,
        ),
    )


def _bind_declared_stack_contract(fixture: Incident21Fixture) -> tuple[RecordedStackGitHubClient, dict]:
    _run_cli(
        fixture.repo,
        "request-contract-change",
        "--run-id", B_RUN,
        "--reason", "declare the authenticated stacked parent",
        "--stack-parent-pr", "21",
        "--stack-parent-sha", fixture.a_head_sha,
        "--stack-parent-run", A_RUN,
        "--stack-final-target", "refs/heads/main",
    )
    _run_cli(fixture.repo, "resolve-contract-change", "--run-id", B_RUN, "--decision", "approve")
    published = _run_cli(fixture.repo, "publish-contract", "--run-id", B_RUN)
    run_state = load_run(fixture.repo, B_RUN)
    run_state["head_sha"] = fixture.b_head_sha
    if len(run_state.get("shards") or {}) == 1:
        next(iter(run_state["shards"].values()))["last_green_sha"] = fixture.b_head_sha
    atomic_write_json(fixture.repo / fixture.b_checkpoint_path, run_state)
    client = RecordedStackGitHubClient(fixture, published["comment_markdown"])
    client.pr22_head_sha = _commit_checkpoint(
        fixture.repo, fixture.b_checkpoint_path, "publish B stack contract checkpoint"
    )
    return client, published


def _bind_declared_incident_17_19_stack_contract(
    fixture: Incident1719Fixture,
) -> tuple[Incident1719GitHubClient, dict, str]:
    _run_cli(
        fixture.repo,
        "request-contract-change",
        "--run-id", B_RUN,
        "--reason", "declare the authenticated stacked parent for the incident shape",
        "--stack-parent-pr", "17",
        "--stack-parent-sha", fixture.a_head_sha,
        "--stack-parent-run", A_RUN,
        "--stack-final-target", "refs/heads/main",
    )
    _run_cli(fixture.repo, "resolve-contract-change", "--run-id", B_RUN, "--decision", "approve")
    published = _run_cli(fixture.repo, "publish-contract", "--run-id", B_RUN)
    run_state = load_run(fixture.repo, B_RUN)
    run_state["base_sha"] = fixture.pr_base_sha
    run_state["base_branch"] = "main"
    run_state["head_sha"] = fixture.b_head_sha
    if len(run_state.get("shards") or {}) == 1:
        next(iter(run_state["shards"].values()))["last_green_sha"] = fixture.b_head_sha
    atomic_write_json(fixture.repo / fixture.b_checkpoint_path, run_state)
    bound_head = _commit_checkpoint(
        fixture.repo, fixture.b_checkpoint_path, "publish incident B stack contract checkpoint"
    )
    client = Incident1719GitHubClient(fixture, published["comment_markdown"])
    client.pr19_head_sha = bound_head
    return client, published, bound_head


def _stack_impl_ready() -> bool:
    """True once shard 2/3 bodies replace the frozen NotImplementedError stubs."""

    try:
        stack_proof.build_stack_proof(
            Path("."),
            contract=_probe_stack_contract(),
            contract_digest="0" * 64,
            base_ref="refs/heads/main",
            base_sha="0" * 40,
            head_sha="0" * 40,
            parent=None,
        )
    except NotImplementedError:
        return False
    except (AttributeError, KeyError, OSError, RuntimeError, TypeError, ValueError):
        return True
    return True


class LegacyIncidentTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="autoloop-stack-incident-")))

    def test_fixture_17_19_real_git_topology(self):
        fixture = build_incident_17_19(self.root / "fixture")
        parents = _git(fixture.repo, "rev-list", "--parents", "-n", "1", fixture.integration_commit_sha).split()
        self.assertEqual(len(parents), 3)
        self.assertIn(fixture.a_head_sha, parents[1:])
        self.assertIn(fixture.b_independent_commit_shas[-1], parents[1:])
        for path in (fixture.a_checkpoint_path, fixture.b_checkpoint_path):
            _git(fixture.repo, "cat-file", "-e", f"{fixture.b_head_sha}:{path}")
        self.assertEqual(fixture.pr_base_sha, _git(fixture.repo, "rev-parse", "main"))

    def test_legacy_cardinality_failure_is_independent_on_incident_17_19(self):
        fixture = build_incident_17_19(self.root / "cardinality")
        with self.assertRaises(GuardError) as raised:
            _verify_preflight(fixture, fixture.b_head_sha)
        message = str(raised.exception)
        self.assertIn("exactly one active run checkpoint", message)
        self.assertIn(fixture.a_checkpoint_path, message)
        self.assertIn(fixture.b_checkpoint_path, message)

    def test_legacy_base_movement_failure_is_independent_on_incident_17_19(self):
        fixture = build_incident_17_19(self.root / "base-movement")
        with self.assertRaises(GuardError) as raised:
            _verify_preflight(fixture, fixture.single_checkpoint_head_sha)
        message = str(raised.exception)
        self.assertIn("base_sha moved or retargeted", message)
        self.assertIn(fixture.integration_commit_sha, message)
        self.assertIn(fixture.pr_base_sha, message)
        self.assertNotIn("exactly one active run checkpoint", message)

    def test_fixture_21_real_git_topology_for_all_landing_strategies(self):
        for strategy in ("merge", "squash", "rebase"):
            with self.subTest(strategy=strategy):
                fixture = build_incident_21(self.root / strategy, strategy=strategy)
                self.assertEqual(fixture.b_base_sha, fixture.a_head_sha)
                self.assertNotEqual(fixture.advanced_main_sha, fixture.initial_main_sha)
                self.assertEqual(fixture.final_main_sha, fixture.landing_sha)
                for path in (fixture.a_checkpoint_path, fixture.b_checkpoint_path):
                    _git(fixture.repo, "cat-file", "-e", f"{fixture.b_head_sha}:{path}")
                parents = _git(fixture.repo, "rev-list", "--parents", "-n", "1", fixture.landing_sha).split()
                if strategy == "merge":
                    self.assertEqual(len(parents), 3)
                    self.assertIn(fixture.a_head_sha, parents[1:])
                else:
                    self.assertEqual(len(parents), 2)
                    self.assertEqual(parents[1], fixture.advanced_main_sha)


@unittest.skipUnless(_stack_impl_ready(), "shard 2/3 not integrated")
class StackAcceptanceTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="autoloop-stack-acceptance-")))

    def test_declared_stack_passes_after_refresh_with_both_checkpoints_intact(self):
        for strategy in ("merge", "squash", "rebase"):
            with self.subTest(strategy=strategy):
                fixture = build_incident_21(self.root / strategy, strategy=strategy)
                contract = StackContract(
                    version=1,
                    repository=REPOSITORY,
                    pr_number=22,
                    run_id=B_RUN,
                    final_target_ref="refs/heads/main",
                    parent=Dependency(
                        repository=REPOSITORY,
                        pr_number=21,
                        reviewed_head_sha=fixture.a_head_sha,
                        run_id=A_RUN,
                    ),
                )
                contract_digest = contract_sha256(fixture.contracts[B_RUN])
                landing = ParentLanding(
                    state="merged",
                    live_head_sha=fixture.a_head_sha,
                    merged_head_sha=fixture.a_head_sha,
                    landing_sha=fixture.landing_sha,
                    base_ref="refs/heads/main",
                    landed_on_target=True,
                )
                proof = stack_proof.build_stack_proof(
                    fixture.repo,
                    contract=contract,
                    contract_digest=contract_digest,
                    base_ref=f"refs/heads/{fixture.a_branch}",
                    base_sha=fixture.b_base_sha,
                    head_sha=fixture.b_head_sha,
                    parent=landing,
                )
                checkpoint_findings = stack_proof.predicate_checkpoint(proof.inventory)
                self.assertEqual([finding.status.value for finding in checkpoint_findings], ["pass", "pass"])

                run_state = load_run(fixture.repo, B_RUN)
                run_state["head_sha"] = fixture.b_head_sha
                run_state["review_identity"] = proof.review_identity.to_canonical()
                atomic_write_json(fixture.repo / fixture.b_checkpoint_path, run_state)
                plan = plan_refresh(
                    fixture.repo,
                    run_state,
                    proof,
                    landing=landing,
                    current_target_ref="refs/heads/main",
                    current_target_sha=fixture.final_main_sha,
                )
                self.assertIn(plan.action, ("retarget", "replay"))
                updated = apply_refresh(
                    fixture.repo,
                    B_RUN,
                    plan,
                    expected_old_base_sha=fixture.b_base_sha,
                    expected_head_sha=fixture.b_head_sha,
                    expected_contract_digest=contract_digest,
                )
                self.assertEqual(updated.get("base_sha"), fixture.final_main_sha)
                refreshed_head = str(updated.get("head_sha") or _git(fixture.repo, "rev-parse", "HEAD"))

                published_inventory = stack_proof.inventory_checkpoints(
                    fixture.repo,
                    refreshed_head,
                    run_id=B_RUN,
                    trusted_target_sha=fixture.final_main_sha,
                )
                self.assertTrue(published_inventory.ok)
                for path in (fixture.a_checkpoint_path, fixture.b_checkpoint_path):
                    _git(fixture.repo, "cat-file", "-e", f"{refreshed_head}:{path}")


    def test_check_incident_17_19_open_parent_matches_trusted_preflight_evidence(self):
        fixture = build_incident_17_19(self.root / "check-open-parent-17-19")
        client, _published, _bound_head = _bind_declared_incident_17_19_stack_contract(fixture)

        _run_cli(fixture.repo, "start-shard", "--run-id", B_RUN, "--shard", "b")
        checked = _run_cli(
            fixture.repo, "check", "--run-id", B_RUN, "--shard", "b", "--skip-fast-check"
        )
        self.assertEqual(checked["status"], "gate_passed")
        self.assertEqual(checked["tooling"]["tree_hash_algorithm"], "stack-v1")
        inventory_evidence = checked["tooling"]["checkpoint_inventory"]
        self.assertEqual(inventory_evidence["active_path"], fixture.b_checkpoint_path)
        self.assertIn(fixture.a_checkpoint_path, inventory_evidence["inherited"])

        evidence_head = _commit_checkpoint(
            fixture.repo, fixture.b_checkpoint_path, "record passing shard evidence"
        )
        client.pr19_head_sha = evidence_head
        preflight = verify_pr_integrity(
            fixture.repo,
            base_sha=fixture.pr_base_sha,
            head_sha=evidence_head,
            pr_number=19,
            pr_author=OWNER,
            pr_labels=["autoloop"],
            base_branch="main",
            github_client=client,
            mode="preflight",
        )
        self.assertEqual(preflight["tree_hash_algorithm"], "stack-v1")
        self.assertEqual(preflight["scope_anchor_sha"], fixture.a_head_sha)
        self.assertEqual(checked["code_tree_sha256"], preflight["code_tree_sha256"])
        self.assertEqual(
            load_run(fixture.repo, B_RUN)["shards"]["b"]["passed_code_tree_sha256"],
            preflight["code_tree_sha256"],
        )

    def test_check_incident_17_19_open_parent_rejects_out_of_scope_b_edit(self):
        fixture = build_incident_17_19(self.root / "check-open-parent-out-of-scope")
        _client, _published, _bound_head = _bind_declared_incident_17_19_stack_contract(fixture)
        (fixture.repo / "src" / "evil_b.py").write_text(
            "def evil_b():\n    return 'outside scope'\n", encoding="utf-8", newline="\n"
        )
        _git(fixture.repo, "add", "src/evil_b.py")
        _git(fixture.repo, "commit", "-m", "B edits outside its shard scope")

        _run_cli(fixture.repo, "start-shard", "--run-id", B_RUN, "--shard", "b")
        status, _stdout, stderr = _run_cli_status(
            fixture.repo, "check", "--run-id", B_RUN, "--shard", "b", "--skip-fast-check"
        )
        self.assertNotEqual(status, 0)
        self.assertIn("outside allowed_paths", stderr)
        self.assertIn("src/evil_b.py", stderr)
        self.assertNotIn("src/a.py", stderr)
        self.assertNotIn(fixture.a_checkpoint_path, stderr)

    def test_check_incident_17_19_open_parent_rejects_tampered_parent_checkpoint(self):
        fixture = build_incident_17_19(self.root / "check-open-parent-tampered-checkpoint")
        _client, _published, _bound_head = _bind_declared_incident_17_19_stack_contract(fixture)
        (fixture.repo / fixture.a_checkpoint_path).write_text(
            '{"run_id":"A","tampered":true}\n', encoding="utf-8", newline="\n"
        )
        _git(fixture.repo, "add", fixture.a_checkpoint_path)
        _git(fixture.repo, "commit", "-m", "tamper inherited parent checkpoint")

        _run_cli(fixture.repo, "start-shard", "--run-id", B_RUN, "--shard", "b")
        status, _stdout, stderr = _run_cli_status(
            fixture.repo, "check", "--run-id", B_RUN, "--shard", "b", "--skip-fast-check"
        )
        self.assertNotEqual(status, 0)
        self.assertIn("checkpoint.inventory", stderr)
        self.assertIn(fixture.a_checkpoint_path, stderr)

    def test_check_incident_17_19_legacy_contract_keeps_main_scope_failure(self):
        fixture = build_incident_17_19(self.root / "check-open-parent-legacy")
        run_state = load_run(fixture.repo, B_RUN)
        run_state["base_sha"] = fixture.pr_base_sha
        run_state["base_branch"] = "main"
        atomic_write_json(fixture.repo / fixture.b_checkpoint_path, run_state)
        _commit_checkpoint(fixture.repo, fixture.b_checkpoint_path, "bind legacy checkpoint to main")

        _run_cli(fixture.repo, "start-shard", "--run-id", B_RUN, "--shard", "b")
        status, _stdout, stderr = _run_cli_status(
            fixture.repo, "check", "--run-id", B_RUN, "--shard", "b", "--skip-fast-check"
        )
        self.assertNotEqual(status, 0)
        self.assertIn(
            "changes outside allowed_paths: .autoloop/runs/A.json, src/a.py",
            stderr,
        )

    def test_refresh_incident_17_19_preserves_preintegration_scoped_delta(self):
        fixture = build_incident_17_19(self.root / "refresh-17-19")
        _run_cli(
            fixture.repo,
            "request-contract-change",
            "--run-id", B_RUN,
            "--reason", "declare the authenticated stacked parent for the incident shape",
            "--stack-parent-pr", "17",
            "--stack-parent-sha", fixture.a_head_sha,
            "--stack-parent-run", A_RUN,
            "--stack-final-target", "refs/heads/main",
        )
        _run_cli(fixture.repo, "resolve-contract-change", "--run-id", B_RUN, "--decision", "approve")
        published = _run_cli(fixture.repo, "publish-contract", "--run-id", B_RUN)
        run_state = load_run(fixture.repo, B_RUN)
        run_state["head_sha"] = fixture.b_head_sha
        if len(run_state.get("shards") or {}) == 1:
            next(iter(run_state["shards"].values()))["last_green_sha"] = fixture.b_head_sha
        atomic_write_json(fixture.repo / fixture.b_checkpoint_path, run_state)
        bound_head = _commit_checkpoint(
            fixture.repo, fixture.b_checkpoint_path, "publish incident B stack contract checkpoint"
        )

        client = Incident1719GitHubClient(fixture, published["comment_markdown"])
        client.pr19_head_sha = bound_head

        _git(fixture.repo, "switch", "main")
        _git(fixture.repo, "merge", "--ff-only", fixture.a_branch)
        final_main = _git(fixture.repo, "rev-parse", "HEAD")
        self.assertEqual(final_main, fixture.a_head_sha)
        _git(fixture.repo, "update-ref", "refs/remotes/origin/main", final_main)
        _git(fixture.repo, "switch", fixture.b_branch)
        client.parent_open = False
        client.parent_landing_sha = final_main

        updated = _run_cli(
            fixture.repo,
            "refresh-base",
            "--run-id", B_RUN,
            "--stack",
            "--new-base-sha", final_main,
            "--new-base-branch", "main",
            client=client,
        )
        refreshed_head = updated["head_sha"]
        self.assertEqual(updated["base_sha"], final_main)
        for path in ("src/b_one.py", "src/b_two.py"):
            _git(fixture.repo, "cat-file", "-e", f"{refreshed_head}:{path}")
        self.assertEqual(
            _git(fixture.repo, "show", f"{refreshed_head}:src/b_one.py"),
            "def b_one():\n    return 1",
        )
        self.assertEqual(
            _git(fixture.repo, "show", f"{refreshed_head}:src/b_two.py"),
            "def b_two():\n    return 2",
        )
        inventory = stack_proof.inventory_checkpoints(
            fixture.repo,
            refreshed_head,
            run_id=B_RUN,
            trusted_target_sha=final_main,
        )
        self.assertTrue(inventory.ok)

    def test_local_refresh_rejects_other_dirty_checkpoint_before_state_write(self):
        fixture = build_incident_21(self.root / "refresh-dirty-checkpoint", strategy="squash")
        client, _published = _bind_declared_stack_contract(fixture)
        client.parent_open = False
        repo = fixture.repo
        own_checkpoint = repo / fixture.b_checkpoint_path
        other_checkpoint = repo / fixture.a_checkpoint_path
        before_bytes = own_checkpoint.read_bytes()
        before_branch = _git(repo, "rev-parse", fixture.b_branch)
        other_original = other_checkpoint.read_text(encoding="utf-8")
        other_checkpoint.write_text(other_original + "\n# uncommitted sibling checkpoint edit\n", encoding="utf-8")

        status, _stdout, stderr = _run_cli_status(
            repo,
            "refresh-base",
            "--run-id", B_RUN,
            "--stack",
            "--new-base-sha", fixture.final_main_sha,
            "--new-base-branch", "main",
            client=client,
        )

        self.assertNotEqual(status, 0)
        self.assertIn("dirty worktree", stderr)
        self.assertIn(fixture.a_checkpoint_path, stderr)
        self.assertEqual(own_checkpoint.read_bytes(), before_bytes)
        self.assertEqual(_git(repo, "rev-parse", fixture.b_branch), before_branch)
        self.assertTrue(other_checkpoint.read_text(encoding="utf-8").endswith("# uncommitted sibling checkpoint edit\n"))

    def test_local_refresh_restores_updated_checkpoint_after_reset(self):
        fixture = build_incident_21(self.root / "refresh-checkpoint-reset", strategy="squash")
        client, _published = _bind_declared_stack_contract(fixture)
        client.parent_open = False
        repo = fixture.repo

        updated = _run_cli(
            repo,
            "refresh-base",
            "--run-id", B_RUN,
            "--stack",
            "--new-base-sha", fixture.final_main_sha,
            "--new-base-branch", "main",
            client=client,
        )

        branch_head = _git(repo, "rev-parse", fixture.b_branch)
        self.assertEqual(updated["head_sha"], branch_head)
        on_disk = load_run(repo, B_RUN)
        self.assertEqual(on_disk["head_sha"], branch_head)
        self.assertEqual(on_disk["base_sha"], fixture.final_main_sha)
        self.assertNotIn("refresh_in_progress", on_disk)

    def test_refresh_rejects_stale_local_main_missing_verified_landing(self):
        fixture = build_incident_21(self.root / "refresh-stale-local-main", strategy="squash")
        client, _published = _bind_declared_stack_contract(fixture)
        client.parent_open = False
        repo = fixture.repo

        _git(repo, "update-ref", "refs/heads/main", fixture.advanced_main_sha)
        self.assertEqual(_git(repo, "rev-parse", "refs/remotes/origin/main"), fixture.final_main_sha)
        self.assertEqual(_git(repo, "rev-parse", "main"), fixture.advanced_main_sha)
        before_branch = _git(repo, "rev-parse", fixture.b_branch)
        before_head = _git(repo, "rev-parse", "HEAD")
        before_checkpoint = (repo / fixture.b_checkpoint_path).read_bytes()

        status, _stdout, stderr = _run_cli_status(
            repo,
            "refresh-base",
            "--run-id", B_RUN,
            "--stack",
            "--new-base-sha", "main",
            "--new-base-branch", "main",
            client=client,
        )

        self.assertNotEqual(status, 0)
        self.assertIn("git fetch", stderr)
        self.assertIn("origin/main", stderr)
        self.assertEqual(_git(repo, "rev-parse", fixture.b_branch), before_branch)
        self.assertEqual(_git(repo, "rev-parse", "HEAD"), before_head)
        self.assertEqual((repo / fixture.b_checkpoint_path).read_bytes(), before_checkpoint)

    def test_stacked_lifecycle_finalizes_end_to_end(self):
        for strategy in ("merge", "squash", "rebase"):
            with self.subTest(strategy=strategy):
                fixture = build_incident_21(
                    self.root / f"lifecycle-{strategy}",
                    strategy=strategy,
                    b_reviews_enabled=True,
                )
                repo = fixture.repo

                client, published = _bind_declared_stack_contract(fixture)
                run_state = load_run(repo, B_RUN)
                run_state["base_sha"] = fixture.initial_main_sha
                run_state["base_branch"] = "main"
                atomic_write_json(repo / fixture.b_checkpoint_path, run_state)
                client.pr22_base_ref = "main"
                client.pr22_base_sha = fixture.initial_main_sha
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "bind B to main before the parent lands"
                )

                _run_cli(repo, "start-shard", "--run-id", B_RUN, "--shard", "b")
                checked = _run_cli(
                    repo,
                    "check",
                    "--run-id", B_RUN,
                    "--shard", "b",
                    "--skip-fast-check",
                )
                self.assertEqual(checked["status"], "gate_passed")
                self.assertEqual(checked["tooling"]["tree_hash_algorithm"], "stack-v1")
                inventory_evidence = checked["tooling"]["checkpoint_inventory"]
                self.assertEqual(inventory_evidence["active_path"], fixture.b_checkpoint_path)
                self.assertIn(fixture.a_checkpoint_path, inventory_evidence["inherited"])
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "record passing shard evidence"
                )

                submitted = _run_cli(repo, "submit-for-review", "--run-id", B_RUN, client=client)
                self.assertEqual(submitted["status"], "awaiting_cloud_review")
                self.assertEqual(client.pr22_base_ref, "main")
                self.assertTrue(client.parent_open)
                code_hash = load_run(repo, B_RUN)["shards"]["b"]["passed_code_tree_sha256"]
                _run_cli(
                    repo, "record-review", "--run-id", B_RUN, "--stage", "cloud",
                    "--verdict", "reject", "--reviewer", "cloud-bot",
                    "--findings-json", '[{"finding_id":"F1","summary":"missing regression proof"}]',
                )
                self.assertEqual(load_run(repo, B_RUN)["status"], "in_progress")
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "record cloud review finding"
                )
                _run_cli(
                    repo, "resolve-finding", "--run-id", B_RUN, "--finding-id", "F1",
                    "--fix-summary", "add the missing regression proof",
                )
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "resolve cloud review finding"
                )
                rechecked = _run_cli(
                    repo, "check", "--run-id", B_RUN, "--shard", "b", "--skip-fast-check"
                )
                self.assertEqual(rechecked["code_tree_sha256"], code_hash)
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "record shard evidence after finding fix"
                )
                resubmitted = _run_cli(repo, "submit-for-review", "--run-id", B_RUN, client=client)
                self.assertEqual(resubmitted["status"], "awaiting_cloud_review")
                _run_cli(
                    repo, "record-review", "--run-id", B_RUN, "--stage", "cloud",
                    "--verdict", "pass", "--reviewer", "cloud-bot",
                )
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "record passing cloud review"
                )
                _run_cli(
                    repo, "record-review", "--run-id", B_RUN, "--stage", "deep",
                    "--verdict", "pass", "--reviewer", "deep-bot",
                )
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "record passing deep review"
                )
                self.assertEqual(load_run(repo, B_RUN)["status"], "safeguard_pending")
                _run_cli(
                    repo, "record-safeguard", "--run-id", B_RUN, "--finding-id", "F1",
                    "--layer", "layer_4_runtime_test", "--artifact", "src/test_b21.py",
                    "--summary", "runtime regression covers the reviewed finding",
                    "--why-not-static", "the regression depends on runtime control flow",
                )
                client.pr22_head_sha = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "record initial safeguard"
                )
                self.assertEqual(load_run(repo, B_RUN)["status"], "ready_to_merge")
                pre_refresh_head = client.pr22_head_sha

                client.parent_open = False
                _git(repo, "switch", "main")
                (repo / "docs" / f"post-landing-{strategy}.md").write_text(
                    f"unrelated post-landing main advance for {strategy}\n", encoding="utf-8", newline="\n"
                )
                _git(repo, "add", f"docs/post-landing-{strategy}.md")
                _git(repo, "commit", "-m", "unrelated main advance after parent landing")
                final_main = _git(repo, "rev-parse", "main")
                self.assertNotEqual(final_main, fixture.final_main_sha)
                _git(repo, "update-ref", "refs/remotes/origin/main", final_main)
                _git(repo, "switch", fixture.b_branch)

                updated = _run_cli(
                    repo,
                    "refresh-base",
                    "--run-id", B_RUN,
                    "--stack",
                    "--new-base-sha", final_main,
                    "--new-base-branch", "main",
                    client=client,
                )
                refreshed_head = updated["head_sha"]
                self.assertNotEqual(refreshed_head, pre_refresh_head)
                self.assertEqual(_git(repo, "rev-parse", fixture.b_branch), refreshed_head)
                self.assertEqual(_git(repo, "rev-parse", "HEAD"), refreshed_head)
                client.retarget_pr22(refreshed_head, final_main)

                for path in (fixture.a_checkpoint_path, fixture.b_checkpoint_path):
                    _git(repo, "cat-file", "-e", f"{refreshed_head}:{path}")
                self.assertEqual(
                    _git(repo, "rev-parse", f"{refreshed_head}:{fixture.a_checkpoint_path}"),
                    _git(repo, "rev-parse", f"{final_main}:{fixture.a_checkpoint_path}"),
                )
                refreshed_state = load_run(repo, B_RUN)
                self.assertEqual(refreshed_state["base_sha"], final_main)
                self.assertEqual(refreshed_state["base_branch"], "main")
                self.assertEqual(refreshed_state["status"], "safeguard_pending")
                self.assertEqual(refreshed_state["findings"]["F1"]["status"], "closed_needs_safeguard")
                self.assertTrue(refreshed_state["final_integrity_recheck_required"])
                self.assertTrue(refreshed_state["external_check_runs_recollect_required"])
                self.assertTrue(refreshed_state["sha_attestations_reacquire_required"])
                self.assertTrue(refreshed_state["owner_labels_recheck_required"])
                refresh_entry = refreshed_state["history"][-1]
                self.assertEqual(refresh_entry["event"], "stack_refresh")
                self.assertIn("code-review:cloud", refresh_entry["preserved"])
                self.assertIn("code-review:deep", refresh_entry["preserved"])
                self.assertFalse(any(key.startswith("code-review:") for key in refresh_entry["invalidated"]))
                for key in (
                    "attestations:sha-specific",
                    "check-runs:external",
                    "integrity:final",
                    "labels:owner",
                    "safeguards:base-dependent",
                ):
                    self.assertIn(key, refresh_entry["invalidated"])

                if _git(repo, "status", "--porcelain", "--", fixture.b_checkpoint_path):
                    refreshed_head = _commit_checkpoint(
                        repo, fixture.b_checkpoint_path, "publish refreshed checkpoint binding"
                    )
                    client.retarget_pr22(refreshed_head, final_main)
                rechecked_after_refresh = _run_cli(
                    repo, "check", "--run-id", B_RUN, "--shard", "b", "--skip-fast-check"
                )
                self.assertEqual(rechecked_after_refresh["code_tree_sha256"], code_hash)
                if _git(repo, "status", "--porcelain", "--", fixture.b_checkpoint_path):
                    refreshed_head = _commit_checkpoint(
                        repo, fixture.b_checkpoint_path, "record refreshed shard evidence"
                    )
                    client.retarget_pr22(refreshed_head, final_main)

                def verify(mode: str, head_sha: str = refreshed_head, **kwargs):
                    return verify_pr_integrity(
                        repo,
                        base_sha=final_main,
                        head_sha=head_sha,
                        pr_number=22,
                        pr_author=OWNER,
                        pr_labels=list(client.labels),
                        base_branch="main",
                        github_client=client,
                        mode=mode,
                        **kwargs,
                    )

                preflight = verify("preflight")
                self.assertEqual(preflight["verdict"], "enrolled-preflight")
                self.assertEqual(preflight["tree_hash_algorithm"], "stack-v1")
                self.assertEqual(preflight["scope_anchor_sha"], final_main)
                self.assertEqual(preflight["code_tree_sha256"], code_hash)

                with self.assertRaisesRegex(GuardError, "trusted_shard_results"):
                    verify("finalize")
                fresh_attestation = _execute_trusted_shard_attestations(repo, preflight)
                self.assertEqual(fresh_attestation, {"b": preflight["code_tree_sha256"]})
                with self.assertRaisesRegex(GuardError, "run status must be 'ready_to_merge'"):
                    verify(
                        "finalize",
                        trusted_shard_results=fresh_attestation,
                        candidate_checks_result="success",
                    )
                _run_cli(
                    repo, "record-safeguard", "--run-id", B_RUN, "--finding-id", "F1",
                    "--layer", "layer_4_runtime_test", "--artifact", "src/test_b21.py",
                    "--summary", "fresh runtime regression covers the refreshed finding",
                    "--why-not-static", "the regression depends on runtime control flow",
                )
                final_candidate_head = _commit_checkpoint(
                    repo, fixture.b_checkpoint_path, "record fresh safeguard after refresh"
                )
                client.retarget_pr22(final_candidate_head, final_main)
                refreshed_preflight = verify("preflight", head_sha=final_candidate_head)
                self.assertEqual(refreshed_preflight["code_tree_sha256"], preflight["code_tree_sha256"])
                fresh_attestation = _execute_trusted_shard_attestations(repo, refreshed_preflight)
                self.assertEqual(fresh_attestation, {"b": refreshed_preflight["code_tree_sha256"]})
                self.assertEqual(load_run(repo, B_RUN)["status"], "ready_to_merge")
                with self.assertRaisesRegex(GuardError, "autoloop-candidate-checks"):
                    verify(
                        "finalize",
                        head_sha=final_candidate_head,
                        trusted_shard_results=fresh_attestation,
                        candidate_checks_result="failure",
                    )
                with self.assertRaisesRegex(GuardError, "owner-approved"):
                    verify(
                        "finalize",
                        head_sha=final_candidate_head,
                        trusted_shard_results=fresh_attestation,
                        candidate_checks_result="success",
                    )
                client.apply_fresh_owner_label()
                finalized = verify(
                    "finalize",
                    head_sha=final_candidate_head,
                    trusted_shard_results=fresh_attestation,
                    candidate_checks_result="success",
                )
                self.assertEqual(finalized["verdict"], "enrolled-pass")
                self.assertEqual(finalized["code_tree_sha256"], preflight["code_tree_sha256"])

                (repo / "src" / f"evil-{strategy}.py").write_text(
                    "def evil():\n    return 'outside scope'\n", encoding="utf-8", newline="\n"
                )
                _git(repo, "add", f"src/evil-{strategy}.py")
                _git(repo, "commit", "-m", "out-of-scope edit after refresh")
                out_of_scope_head = _git(repo, "rev-parse", "HEAD")
                with self.assertRaisesRegex(GuardError, "outside FrozenContractV1 allowed_paths"):
                    verify("preflight", head_sha=out_of_scope_head)

                _git(repo, "reset", "--hard", refreshed_head)
                (repo / fixture.a_checkpoint_path).write_text(
                    '{"run_id":"A","tampered":true}\n', encoding="utf-8", newline="\n"
                )
                _git(repo, "add", fixture.a_checkpoint_path)
                _git(repo, "commit", "-m", "tamper inherited parent checkpoint")
                tampered_head = _git(repo, "rev-parse", "HEAD")
                with self.assertRaisesRegex(GuardError, r"checkpoint\.inventory"):
                    verify("preflight", head_sha=tampered_head)

                _git(repo, "reset", "--hard", pre_refresh_head)
                legacy_contract = json.loads(Path(published["trusted_contract_path"]).read_text(encoding="utf-8"))
                legacy_contract.pop("stack", None)
                legacy_digest = contract_sha256(legacy_contract)
                atomic_write_json(Path(published["trusted_contract_path"]), legacy_contract)
                legacy_state = load_run(repo, B_RUN)
                legacy_state["contract_sha256"] = legacy_digest
                atomic_write_json(repo / fixture.b_checkpoint_path, legacy_state)
                _git(repo, "add", fixture.b_checkpoint_path)
                _git(repo, "commit", "-m", "legacy contract without stack binding")
                legacy_head = _git(repo, "rev-parse", "HEAD")
                client.replace_contract_comment(format_contract_comment(legacy_contract))
                with self.assertRaisesRegex(GuardError, r"exactly one active run checkpoint|base_sha moved or retargeted"):
                    verify("preflight", head_sha=legacy_head)

    def test_verify_pr_integrity_collects_declared_parent_landing_from_client(self):
        fixture = build_incident_21(self.root / "verify-parent-wiring", strategy="merge")
        contract_model = StackContract(
            version=1,
            repository=REPOSITORY,
            pr_number=22,
            run_id=B_RUN,
            final_target_ref="refs/heads/main",
            parent=Dependency(
                repository=REPOSITORY,
                pr_number=21,
                reviewed_head_sha=fixture.a_head_sha,
                run_id=A_RUN,
            ),
        )
        contract = dict(fixture.contracts[B_RUN])
        contract["stack"] = contract_model.to_canonical()
        contract_digest = contract_sha256(contract)

        run_state = load_run(fixture.repo, B_RUN)
        run_state["contract_sha256"] = contract_digest
        run_state["head_sha"] = fixture.b_head_sha
        atomic_write_json(fixture.repo / fixture.b_checkpoint_path, run_state)
        _git(fixture.repo, "add", fixture.b_checkpoint_path)
        _git(fixture.repo, "commit", "-m", "bind B to its stack contract")
        bound_head = _git(fixture.repo, "rev-parse", "HEAD")

        parent_payload = {
            "number": 21,
            "state": "open",
            "merged": False,
            "head": {"sha": fixture.a_head_sha},
            "base": {"ref": "main"},
        }

        class ParentAwareClient(FakeGitHubClient):
            api_url = "https://api.github.com"
            repo_slug = REPOSITORY

            def _request_json(self, url, *, method="GET", payload=None):
                if method == "GET" and str(url).endswith("/pulls/21"):
                    return parent_payload
                raise GuardError(f"unexpected GitHub API request: {method} {url}")

        client = ParentAwareClient(
            comments_by_number={
                22: [
                    {
                        "author": OWNER,
                        "body": format_contract_comment(contract),
                        "lastEditedAt": None,
                    }
                ]
            }
        )
        collector_calls = []

        def collect_parent(contract_model, target_sha):
            collector_calls.append((contract_model, target_sha))
            return _collect_parent_landing(client, fixture.repo, contract_model, target_sha=target_sha)

        result = verify_pr_integrity(
            fixture.repo,
            base_sha=fixture.b_base_sha,
            head_sha=bound_head,
            pr_number=22,
            pr_author=OWNER,
            pr_labels=["autoloop"],
            base_branch=fixture.a_branch,
            github_client=client,
            mode="preflight",
            parent_landing_collector=collect_parent,
        )
        self.assertEqual(result["verdict"], "enrolled-preflight")
        self.assertEqual(result["run_id"], B_RUN)
        self.assertEqual(len(collector_calls), 1)
        self.assertEqual(collector_calls[0][1], fixture.b_base_sha)


if __name__ == "__main__":
    unittest.main()
