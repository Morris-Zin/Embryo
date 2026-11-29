"""ADR 0010 incident acceptance tests built on real temporary Git repositories."""

from __future__ import annotations

import sys
import tempfile
import unittest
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
    build_incident_17_19,
    build_incident_21,
)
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
