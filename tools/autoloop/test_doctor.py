"""Offline tests for ADR 0010 doctor preflight and CLI wiring."""

from __future__ import annotations

import io
import json
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import autoloop.cli as cli_mod
import autoloop.doctor as doctor_mod
from autoloop import stack_proof, stack_refresh
from autoloop.stack_proof import predicate_review_identity as real_predicate_review_identity
from autoloop.guard import GuardError, format_contract_comment
from autoloop.stack_model import (
    Dependency,
    Finding,
    FindingStage,
    FindingStatus,
    LabelEvent,
    ReviewIdentity,
    Snapshot,
    StackContract,
)

SHA_A = "a" * 40
SHA_B = "b" * 40
SHA_C = "c" * 40
SHA_D = "d" * 40
PUSHED = "2026-11-29T12:00:00Z"
BEFORE_PUSH = "2026-11-29T11:59:00Z"
AFTER_PUSH = "2026-11-29T12:01:00Z"
NOW = "2026-11-29T12:30:00Z"


def make_stack_contract(**overrides):
    values = {
        "version": 1,
        "repository": "owner/repo",
        "pr_number": 19,
        "run_id": "run-b",
        "final_target_ref": "refs/heads/main",
        "parent": None,
    }
    values.update(overrides)
    return StackContract(**values)


def make_snapshot(**overrides):
    values = {
        "pr_number": 19,
        "base_ref": "main",
        "base_sha": SHA_A,
        "head_sha": SHA_B,
        "labels": (),
        "label_events": (),
        "head_pushed_at": PUSHED,
        "unresolved_thread_urls": (),
        "required_contexts": (),
        "check_runs": (),
        "contract": None,
        "collected_at": NOW,
    }
    values.update(overrides)
    return Snapshot(**values)


def make_finding(check_id="x.test", *, stage=FindingStage.REVIEW, status=FindingStatus.PASS, observed=None):
    return Finding(
        check_id=check_id,
        stage=stage,
        status=status,
        observed={} if observed is None else observed,
        expected={},
        repair="",
    )


def make_config():
    return {
        "trusted_owners": ["owner"],
        "critical_policy_globs": [".github/**", "tools/autoloop/**"],
        "default_branch": "main",
    }


def eval_state(*, changed_files=(), workflows=None, contract=None, base_sha=SHA_A, run_id="run-b"):
    return {
        "run_id": run_id,
        "issue_number": 7,
        "pr_number": 19,
        "base_sha": base_sha,
        "merge_mode": "human",
        "contract": contract or {},
        "doctor_evidence": {
            "changed_files": tuple(changed_files),
            "workflow_sources": {} if workflows is None else workflows,
            "evidence_errors": (),
            "contract_issue_number": 7,
        },
    }


def owner_comment(contract: dict, *, author="owner"):
    return {
        "body": format_contract_comment(contract),
        "author": author,
        "editor": None,
        "lastEditedAt": None,
    }


def owner_contract_payload(stack=None):
    return {
        "run_id": "run-b",
        "issue_number": 7,
        "pr_number": 19,
        "contract_revision": 1,
        "base_branch": "main",
        "merge_mode": "human",
        "stack": stack if stack is not None else make_stack_contract().to_canonical(),
    }


def make_review_identity(**overrides):
    values = {
        "run_id": "run-b",
        "contract_digest": "a" * 64,
        "tree_hash_algorithm": "stack-v1",
        "candidate_code_hash": "b" * 64,
        "scoped_change_digest": "c" * 64,
    }
    values.update(overrides)
    return ReviewIdentity(**values)


def pr_payload(head=SHA_B, base=SHA_A, labels=()):
    return {
        "number": 19,
        "base": {"ref": "main", "sha": base},
        "head": {"ref": "feature", "sha": head, "repo": {"full_name": "owner/repo"}},
        "labels": [{"name": label} for label in labels],
    }


class FakeClient:
    """Recorded-response GitHub fake; no network access."""

    def __init__(self, *, prs=None, rules=None, rules_error=None, events=None, pushed_at=PUSHED,
                 check_runs=None, comments=None, thread_pages=None, files=None, issue_numbers=None, rest=None):
        self.owner = "owner"
        self.repo_name = "repo"
        self.repo_slug = "owner/repo"
        self.api_url = "https://api.github.test"
        self.prs = list(prs if prs is not None else [pr_payload()])
        self.rules = rules if rules is not None else []
        self.rules_error = rules_error
        self.events = list(events or [])
        self.pushed_at = pushed_at
        self.check_runs = dict(check_runs or {})
        self.comments = dict(comments or {})
        self.thread_pages = list(thread_pages or [])
        self.files = dict(files or {})
        self.issue_numbers = list(issue_numbers or [])
        self.requests = []
        self.graphql_calls = []
        self.rest = dict(rest or {})

    def _request_json(self, url, *, method="GET", payload=None):
        del method, payload
        self.requests.append(url)
        prefix = f"{self.api_url}/repos/{self.repo_slug}/"
        assert url.startswith(prefix), url
        path = url[len(prefix):]
        if path == "pulls/19":
            if len(self.prs) > 1:
                return self.prs.pop(0)
            return self.prs[0]
        if path.startswith("rules/branches/"):
            if self.rules_error is not None:
                raise self.rules_error
            return self.rules
        if path.startswith("pulls/19/files"):
            page = int(path.rsplit("page=", 1)[-1])
            return list(self.files.get(page, []))
        if path in self.rest:
            response = self.rest[path]
            if isinstance(response, GuardError):
                raise response
            return deepcopy(response)
        raise AssertionError(f"unexpected REST request {url}")

    def _graphql(self, query, variables):
        self.graphql_calls.append(dict(variables))
        index = 0 if variables.get("after") is None else int(str(variables["after"]).removeprefix("cursor-"))
        if not self.thread_pages:
            return {"repository": {"pullRequest": {"reviewThreads": {"pageInfo": {"hasNextPage": False}, "nodes": []}}}}
        return self.thread_pages[min(index, len(self.thread_pages) - 1)]

    def get_pr_events(self, pr_number):
        assert pr_number == 19
        return list(self.events)

    def get_head_push_time(self, pr_number, head_sha):
        assert pr_number == 19
        return self.pushed_at if head_sha == SHA_B else None

    def get_check_runs(self, ref):
        return list(self.check_runs.get(ref, []))

    def get_issue_comments_graphql(self, number):
        return list(self.comments.get(int(number), []))

    def find_contract_issue_numbers(self, pr_number):
        assert pr_number == 19
        return list(self.issue_numbers)


def thread_page(nodes, *, has_next=False, cursor=0):
    return {
        "repository": {
            "pullRequest": {
                "reviewThreads": {
                    "pageInfo": {"hasNextPage": has_next, "endCursor": f"cursor-{cursor}"},
                    "nodes": nodes,
                }
            }
        }
    }


def thread_node(number, *, resolved=False):
    return {
        "id": f"thread-{number}",
        "isResolved": resolved,
        "comments": {"nodes": [{"url": f"https://github.test/pull/19#discussion_r{number}"}]},
    }


class DoctorTestCase(unittest.TestCase):
    def setUp(self):
        self.base_patch = mock.patch.object(stack_proof, "predicate_base", return_value=[])
        self.checkpoint_patch = mock.patch.object(stack_proof, "predicate_checkpoint", return_value=[])
        self.scope_patch = mock.patch.object(stack_proof, "predicate_scope", return_value=[])
        self.identity_patch = mock.patch.object(stack_proof, "predicate_review_identity", return_value=[])
        self.base_mock = self.base_patch.start()
        self.checkpoint_mock = self.checkpoint_patch.start()
        self.scope_mock = self.scope_patch.start()
        self.identity_mock = self.identity_patch.start()
        self.addCleanup(self.base_patch.stop)
        self.addCleanup(self.checkpoint_patch.stop)
        self.addCleanup(self.scope_patch.stop)
        self.addCleanup(self.identity_patch.stop)


class CollectorTests(DoctorTestCase):
    def collect(self, client, *, workflows=None, changed=("src/x.py",)):
        with (
            mock.patch.object(doctor_mod, "_collect_trusted_workflows", return_value=(workflows or {}, None)),
            mock.patch.object(doctor_mod, "_collect_changed_files", return_value=(tuple(changed), None)),
        ):
            return doctor_mod.collect_snapshot(client, Path.cwd(), 19, config=make_config())

    def test_review_threads_paginate_beyond_one_hundred(self):
        first = [thread_node(i) for i in range(100)]
        second = [thread_node(i) for i in range(100, 103)] + [thread_node(104, resolved=True)]
        client = FakeClient(thread_pages=[
            thread_page(first, has_next=True, cursor=1),
            thread_page(second, has_next=False, cursor=2),
        ])
        snapshot = self.collect(client)
        self.assertEqual(len(snapshot.unresolved_thread_urls), 103)
        self.assertIn("https://github.test/pull/19#discussion_r102", snapshot.unresolved_thread_urls)
        self.assertNotIn("https://github.test/pull/19#discussion_r104", snapshot.unresolved_thread_urls)
        self.assertEqual(len(client.graphql_calls), 2)
        self.assertIsNone(client.graphql_calls[0]["after"])
        self.assertEqual(client.graphql_calls[1]["after"], "cursor-1")

    def test_collects_contract_labels_rules_checks_and_embedded_evidence(self):
        contract = owner_contract_payload()
        client = FakeClient(
            prs=[pr_payload(labels=("owner-approved",))],
            rules=[{"type": "required_status_checks", "parameters": {"required_status_checks": [{"context": "autoloop-preflight"}]}}],
            events=[{"event": "labeled", "label": "owner-approved", "actor": "owner", "created_at": AFTER_PUSH}],
            check_runs={SHA_B: [{"name": "autoloop-preflight", "status": "completed", "conclusion": "success"}]},
            comments={19: [owner_comment(contract)], 7: [owner_comment(contract)]},
            issue_numbers=[7],
        )
        snapshot = self.collect(client, workflows={".github/workflows/gate.yml": "name: Gate\n"})
        self.assertEqual(snapshot.required_contexts, ("autoloop-preflight",))
        self.assertEqual(snapshot.check_runs, (("autoloop-preflight", "success"),))
        self.assertEqual(snapshot.contract, make_stack_contract())
        self.assertEqual(snapshot.label_events, (LabelEvent("owner-approved", "owner", AFTER_PUSH, "added"),))
        evidence = snapshot.doctor_evidence
        self.assertEqual(evidence["contract_issue_number"], 19)
        self.assertEqual(evidence["changed_files"], ("src/x.py",))
        self.assertIn(".github/workflows/gate.yml", evidence["workflow_sources"])

    def test_unreadable_rules_raise_access_error_naming_permission(self):
        client = FakeClient(rules_error=GuardError("GitHub API GET rules failed (403): forbidden"))
        with self.assertRaises(doctor_mod.DoctorAccessError) as ctx:
            self.collect(client)
        self.assertIn("administration:read", str(ctx.exception))
        self.assertIn("rulesets/branch protection", str(ctx.exception))

    def test_pr_moved_during_collection_retries_once_then_errors(self):
        client = FakeClient(prs=[pr_payload(head=SHA_A), pr_payload(head=SHA_B), pr_payload(head=SHA_B), pr_payload(head=SHA_C)])
        with self.assertRaises(doctor_mod.DoctorMovedError) as ctx:
            self.collect(client)
        self.assertIn("PR moved during collection", str(ctx.exception))

    def test_pr_moved_once_is_recollected_successfully(self):
        client = FakeClient(prs=[pr_payload(head=SHA_A), pr_payload(head=SHA_B), pr_payload(head=SHA_B)])
        snapshot = self.collect(client)
        self.assertEqual(snapshot.head_sha, SHA_B)


class RuleEditProducerTests(unittest.TestCase):
    workflow = "actions/workflows/verify-rule-edit.yml"
    run_detail = "actions/runs/70"
    jobs = "actions/runs/70/attempts/2/jobs?per_page=100&page=1"
    check = "check-runs/80"

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)

        def git(*args):
            return subprocess.run(
                ["git", "-C", str(self.repo), *args], check=True, text=True, capture_output=True,
            ).stdout.strip()

        git("init", "-b", "main")
        workflow = Path(doctor_mod.RULE_EDIT_WORKFLOW)
        gate = Path("tools/verify/rule_edit.py")
        for path in (workflow, gate):
            (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / path).write_bytes((TOOLS_DIR.parent / path).read_bytes())
        git("add", ".")
        git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-m", "trusted base")
        base = git("rev-parse", "HEAD")
        git("update-ref", "refs/remotes/origin/main", base)
        git("checkout", "-b", "feature")
        (self.repo / "src.py").write_text("pass\n")
        git("add", ".")
        git("-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-m", "candidate")
        self.head = git("rev-parse", "HEAD")
        self.runs = (
            f"actions/workflows/60/runs?event=pull_request_target&head_sha={self.head}&per_page=100&page=1"
        )
        self.pr = pr_payload(head=self.head, base=base)
        self.pr["id"] = 19_000
        self.pr["created_at"] = AFTER_PUSH
        self.pr["base"]["repo"] = {"id": 50}
        self.pr["head"]["repo"]["id"] = 50
        self.rules = [{"type": "required_status_checks", "parameters": {"required_status_checks": [
            {"context": "verify-rule-edit", "integration_id": 15368},
        ]}}]
        job = {
            "id": 80, "name": "verify-rule-edit", "head_sha": self.head, "run_id": 70, "run_attempt": 2,
            "check_run_url": f"https://api.github.test/repos/owner/repo/{self.check}",
            "status": "completed", "conclusion": "success", "steps": [
                {"name": "Check PR judge-side changes", "status": "completed", "conclusion": "success"},
            ],
        }
        run = {
            "id": 70, "head_sha": self.head, "workflow_id": 60, "path": doctor_mod.RULE_EDIT_WORKFLOW,
            "event": "pull_request_target", "run_number": 14, "run_attempt": 2, "check_suite_id": 90,
            "repository": {"id": 50}, "head_repository": {"id": 50}, "run_started_at": AFTER_PUSH,
            "status": "completed", "conclusion": "success", "pull_requests": [deepcopy(self.pr)],
        }
        self.rest = {
            self.workflow: {"id": 60, "path": doctor_mod.RULE_EDIT_WORKFLOW, "state": "active"},
            self.runs: {"total_count": 1, "workflow_runs": [run]},
            self.run_detail: deepcopy(run),
            self.jobs: {"total_count": 1, "jobs": [job]},
            self.check: {
                "id": 80, "name": "verify-rule-edit", "head_sha": self.head, "status": "completed",
                "conclusion": "success", "app": {"id": 15368}, "check_suite": {"id": 90},
                "pull_requests": [deepcopy(self.pr)],
            },
        }

    def finding(self, *, events=(), pr=None, rules=None, rest=None):
        client = FakeClient(
            prs=[self.pr if pr is None else pr], rules=self.rules if rules is None else rules,
            events=events, rest=self.rest if rest is None else rest,
            check_runs={self.head: [{"name": "verify-rule-edit", "conclusion": "success"}]},
        )
        with mock.patch.object(client, "get_head_push_time", return_value=PUSHED):
            snapshot = doctor_mod.collect_snapshot(client, self.repo, 19, config=make_config())
        findings = doctor_mod.evaluate(
            snapshot, config=make_config(), proof=None, run_state=None, stage=FindingStage.MERGE,
        )
        return next(f for f in findings if f.check_id == doctor_mod.CHECKS_PRODUCIBLE)

    def test_current_trusted_target_and_exact_completed_check_pass(self):
        finding = self.finding()
        self.assertEqual(finding.status, FindingStatus.PASS)
        self.assertEqual(finding.observed["rule_edit_guard"], {
            "producer": doctor_mod.RULE_EDIT_WORKFLOW, "run_id": 70, "run_attempt": 2,
            "suite_id": 90, "workflow_id": 60, "check_id": 80, "app_id": 15368,
            "base_sha": self.pr["base"]["sha"], "head_sha": self.head, "conclusion": "success",
        })

    def test_same_name_cannot_replace_trusted_producer(self):
        pr = deepcopy(self.pr)
        pr["base"]["ref"] = "stack"
        self.assertEqual(self.finding(pr=pr).status, FindingStatus.BLOCK)
        rules = deepcopy(self.rules)
        rules[0]["parameters"]["required_status_checks"][0]["integration_id"] = 42
        self.assertEqual(self.finding(rules=rules).status, FindingStatus.BLOCK)
        fake_workflow = "on: pull_request\njobs:\n  verify-rule-edit:\n    runs-on: ubuntu-latest\n"
        state = eval_state(workflows={".github/workflows/imposter.yml": fake_workflow})
        state["doctor_evidence"]["rule_edit_guard"] = {
            "producer": doctor_mod.RULE_EDIT_WORKFLOW, "conclusion": "success",
        }
        snapshot = make_snapshot(
            required_contexts=("verify-rule-edit",), check_runs=(("verify-rule-edit", "success"),),
        )
        findings = doctor_mod.evaluate(
            snapshot, config=make_config(), proof=None, run_state=state, stage=FindingStage.MERGE,
        )
        finding = next(f for f in findings if f.check_id == doctor_mod.CHECKS_PRODUCIBLE)
        self.assertEqual(finding.status, FindingStatus.BLOCK)

    def test_lost_or_mismatched_provenance_remains_pending_at_merge(self):
        for label in (
            "wrong event", "stale base", "wrong PR", "wrong check suite", "wrong app",
            "skipped check step", "wrong attempt", "partial run page", "ambiguous attempt",
            "ambiguous PR", "moving attempt", "access denied",
        ):
            with self.subTest(label=label):
                rest = deepcopy(self.rest)
                run = rest[self.runs]["workflow_runs"][0]
                job = rest[self.jobs]["jobs"][0]
                check = rest[self.check]
                if label == "wrong event":
                    run["event"] = "pull_request"
                elif label == "stale base":
                    run["pull_requests"][0]["base"]["sha"] = SHA_D
                elif label == "wrong PR":
                    run["pull_requests"][0]["number"] = 20
                elif label == "wrong check suite":
                    check["check_suite"]["id"] = 91
                elif label == "wrong app":
                    check["app"]["id"] = 42
                elif label == "skipped check step":
                    job["steps"][0]["conclusion"] = "skipped"
                elif label == "wrong attempt":
                    job["run_attempt"] = 1
                elif label == "partial run page":
                    rest[self.runs]["total_count"] = 2
                elif label == "ambiguous attempt":
                    rest[self.runs] = {"total_count": 2, "workflow_runs": [run, deepcopy(run)]}
                elif label == "ambiguous PR":
                    run["pull_requests"].append({**self.pr, "number": 20})
                elif label == "moving attempt":
                    rest[self.run_detail]["run_attempt"] += 1
                else:
                    rest[self.workflow] = GuardError("API 403")
                finding = self.finding(rest=rest)
                self.assertEqual(finding.status, FindingStatus.PENDING)
                self.assertFalse(finding.is_blocking_at(FindingStage.PRE_REVIEW))
                self.assertTrue(finding.is_blocking_at(FindingStage.MERGE))

    def test_superseding_run_and_revoked_approval_block_earlier_success(self):
        for status, conclusion, expected in (
            ("in_progress", None, FindingStatus.PENDING),
            ("completed", "neutral", FindingStatus.BLOCK),
            ("completed", "skipped", FindingStatus.BLOCK),
            ("completed", "failure", FindingStatus.BLOCK),
        ):
            with self.subTest(status=status, conclusion=conclusion):
                rest = deepcopy(self.rest)
                previous = rest[self.runs]["workflow_runs"][0]
                newer = {**previous, "id": 71, "run_number": 15, "status": status, "conclusion": conclusion}
                rest[self.runs] = {"total_count": 2, "workflow_runs": [previous, newer]}
                finding = self.finding(rest=rest)
                self.assertEqual(finding.status, expected)
                self.assertEqual(finding.observed["rule_edit_guard"]["run_id"], 71)
        removal = {"event": "unlabeled", "label": "allow-rule-edit", "actor": "owner", "created_at": AFTER_PUSH}
        finding = self.finding(events=[removal])
        self.assertEqual(finding.status, FindingStatus.PENDING)
        self.assertIn("predates", finding.repair)

    def test_newer_run_for_the_same_pr_with_stale_base_blocks_earlier_success(self):
        rest = deepcopy(self.rest)
        previous = rest[self.runs]["workflow_runs"][0]
        newer = deepcopy(previous)
        newer.update(id=71, run_number=15, status="in_progress", conclusion=None)
        newer["pull_requests"][0]["base"]["sha"] = SHA_D
        rest[self.runs] = {"total_count": 2, "workflow_runs": [previous, newer]}
        finding = self.finding(rest=rest)
        self.assertEqual(finding.status, FindingStatus.PENDING)
        self.assertEqual(finding.observed["rule_edit_guard"]["run_id"], 71)
        self.assertIn("current PR, base, and head", finding.repair)

    def test_new_run_dispatched_while_joining_the_old_job_blocks_success(self):
        rest = deepcopy(self.rest)
        previous = rest[self.runs]["workflow_runs"][0]
        newer = {**previous, "id": 71, "run_number": 15, "status": "in_progress", "conclusion": None}
        actual_request = FakeClient._request_json
        run_lists = 0

        def request(client, url, **kwargs):
            nonlocal run_lists
            if url.endswith(self.runs):
                run_lists += 1
                if run_lists > 1:
                    return {"total_count": 2, "workflow_runs": [previous, newer]}
            return actual_request(client, url, **kwargs)

        with mock.patch.object(FakeClient, "_request_json", request):
            finding = self.finding(rest=rest)
        self.assertEqual(finding.status, FindingStatus.PENDING)
        self.assertIn("changed during collection", finding.repair)


class ParentLandingTests(unittest.TestCase):
    def test_merged_parent_landing_collects_pin_landing_and_reachability(self):
        dependency = Dependency(
            repository="owner/repo",
            pr_number=7,
            reviewed_head_sha=SHA_D,
            run_id="run-a",
        )
        contract = make_stack_contract(parent=dependency)
        parent_pr = pr_payload(head=SHA_D)
        parent_pr.update({"number": 7, "state": "closed", "merged": True, "merge_commit_sha": SHA_C})

        class ParentClient(FakeClient):
            def _request_json(self, url, *, method="GET", payload=None):
                if url.endswith("/pulls/7"):
                    return parent_pr
                return super()._request_json(url, method=method, payload=payload)

        with mock.patch.object(doctor_mod, "_is_ancestor_or_false", return_value=True):
            landing = doctor_mod._collect_parent_landing(
                ParentClient(), Path.cwd(), contract, target_sha=SHA_A
            )
        self.assertIsNotNone(landing)
        self.assertEqual(landing.state, "merged")
        self.assertEqual(landing.live_head_sha, SHA_D)
        self.assertEqual(landing.merged_head_sha, SHA_D)
        self.assertEqual(landing.landing_sha, SHA_C)
        self.assertEqual(landing.base_ref, "refs/heads/main")
        self.assertTrue(landing.landed_on_target)

    def test_merged_parent_reachability_uses_trusted_target_tip_not_event_base_sha(self):
        with tempfile.TemporaryDirectory(prefix="doctor-target-tip-") as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()

            def git(*args: str) -> str:
                proc = subprocess.run(["git", *args], cwd=repo, capture_output=True, text=True, check=False)
                if proc.returncode != 0:
                    raise AssertionError(f"git {' '.join(args)} failed: {proc.stderr or proc.stdout}")
                return proc.stdout.strip()

            git("init", "-b", "main")
            git("config", "user.name", "Doctor Test")
            git("config", "user.email", "doctor@example.com")
            (repo / "file.txt").write_text("trusted target\n", encoding="utf-8")
            git("add", "file.txt")
            git("commit", "-m", "trusted main tip")
            trusted_tip = git("rev-parse", "HEAD")
            git("update-ref", "refs/remotes/origin/main", trusted_tip)

            dependency = Dependency(
                repository="owner/repo",
                pr_number=7,
                reviewed_head_sha=SHA_D,
                run_id="run-a",
            )
            contract = make_stack_contract(parent=dependency)
            parent_pr = pr_payload(head=SHA_D)
            parent_pr.update({"number": 7, "state": "closed", "merged": True, "merge_commit_sha": SHA_C})

            class ParentClient(FakeClient):
                def _request_json(self, url, *, method="GET", payload=None):
                    if url.endswith("/pulls/7"):
                        return parent_pr
                    return super()._request_json(url, method=method, payload=payload)

            descendants = []

            def observe_ancestor(repo_arg, landing_sha, descendant_sha):
                descendants.append(descendant_sha)
                return descendant_sha == trusted_tip

            with mock.patch.object(doctor_mod, "_is_ancestor_or_false", side_effect=observe_ancestor):
                landing = doctor_mod._collect_parent_landing(
                    ParentClient(), repo, contract, target_sha=SHA_A
                )
            self.assertTrue(landing.landed_on_target)
            self.assertEqual(descendants, [trusted_tip])

    def test_open_repinned_parent_is_repinned(self):
        dependency = Dependency(repository="owner/repo", pr_number=7, reviewed_head_sha=SHA_D)
        contract = make_stack_contract(parent=dependency)
        parent_pr = pr_payload(head=SHA_B)
        parent_pr.update({"number": 7, "state": "open", "merged": False})

        class ParentClient(FakeClient):
            def _request_json(self, url, *, method="GET", payload=None):
                if url.endswith("/pulls/7"):
                    return parent_pr
                return super()._request_json(url, method=method, payload=payload)

        landing = doctor_mod._collect_parent_landing(ParentClient(), Path.cwd(), contract, target_sha=SHA_A)
        self.assertEqual(landing.state, "repinned")
        self.assertEqual(landing.live_head_sha, SHA_B)


class EvaluationTests(DoctorTestCase):
    def evaluate(self, snapshot, *, proof=None, run_state=None, stage=FindingStage.REVIEW):
        return doctor_mod.evaluate(
            snapshot,
            config=make_config(),
            proof=proof,
            run_state=eval_state() if run_state is None else run_state,
            stage=stage,
        )

    def finding(self, findings, check_id):
        return next(item for item in findings if item.check_id == check_id)


    def test_ordinary_pr_without_enrolled_run_has_no_base_drift(self):
        findings = doctor_mod.evaluate(make_snapshot(), config=make_config(), proof=None, run_state=None, stage=FindingStage.REVIEW)
        finding = self.finding(findings, stack_proof.CHECK_BASE_BINDING)
        self.assertEqual(finding.status, FindingStatus.PASS)
        self.assertEqual(finding.observed, "not enrolled")

    def test_stale_and_fresh_owner_labels_relative_to_push(self):
        stale_event = LabelEvent("owner-approved", "owner", BEFORE_PUSH, "added")
        snapshot = make_snapshot(labels=("owner-approved",), label_events=(stale_event,))
        finding = self.finding(self.evaluate(snapshot), doctor_mod.CHECK_AUTH_OWNER_LABELS)
        self.assertEqual(finding.status, FindingStatus.PENDING)
        self.assertEqual(finding.observed["stale"], ["owner-approved"])
        self.assertIn("owner applies owner-approved after push", finding.repair)
        self.assertFalse(finding.is_blocking_at(FindingStage.REVIEW))
        self.assertTrue(finding.is_blocking_at(FindingStage.MERGE))

        fresh_event = LabelEvent("owner-approved", "owner", AFTER_PUSH, "added")
        snapshot = make_snapshot(labels=("owner-approved",), label_events=(fresh_event,))
        finding = self.finding(self.evaluate(snapshot), doctor_mod.CHECK_AUTH_OWNER_LABELS)
        self.assertEqual(finding.status, FindingStatus.PASS)
        self.assertEqual(finding.observed["fresh"], ["owner-approved"])

    def test_policy_path_diff_requires_allow_rule_edit(self):
        state = eval_state(changed_files=(".github/workflows/ci.yml", "src/x.py"))
        finding = self.finding(self.evaluate(make_snapshot(), run_state=state), doctor_mod.CHECK_AUTH_OWNER_LABELS)
        self.assertEqual(finding.observed["required"], ["allow-rule-edit", "owner-approved"])
        self.assertEqual(finding.observed["policy_paths"], [".github/workflows/ci.yml"])
        self.assertEqual(finding.status, FindingStatus.PENDING)

    def test_required_context_without_producing_workflow_blocks(self):
        workflow = """name: Gate
on:
  pull_request:
    paths:
      - src/**
jobs:
  autoloop-preflight:
    name: autoloop-preflight
    runs-on: ubuntu-latest
    steps:
      - run: echo ok
"""
        state = eval_state(changed_files=("docs/guide.md",), workflows={".github/workflows/gate.yml": workflow})
        snapshot = make_snapshot(required_contexts=("autoloop-preflight",))
        finding = self.finding(self.evaluate(snapshot, run_state=state), doctor_mod.CHECKS_PRODUCIBLE)
        self.assertEqual(finding.status, FindingStatus.BLOCK)
        self.assertEqual(finding.observed["unproducible"], ["autoloop-preflight"])
        self.assertIn("autoloop-preflight", finding.repair)
        self.assertIn(".github/workflows/gate.yml", finding.repair)

    def test_matching_workflow_producer_and_incomplete_ci_pending_due_merge(self):
        workflow = """name: Gate
on:
  pull_request:
    branches: [main]
    paths:
      - src/**
jobs:
  autoloop-preflight:
    name: autoloop-preflight
    runs-on: ubuntu-latest
"""
        state = eval_state(changed_files=("src/x.py",), workflows={".github/workflows/gate.yml": workflow})
        snapshot = make_snapshot(required_contexts=("autoloop-preflight",), check_runs=(("autoloop-preflight", None),))
        finding = self.finding(self.evaluate(snapshot, run_state=state), doctor_mod.CHECKS_PRODUCIBLE)
        self.assertEqual(finding.status, FindingStatus.PENDING)
        self.assertEqual(finding.stage, FindingStage.MERGE)
        self.assertFalse(finding.is_blocking_at(FindingStage.REVIEW))
        self.assertTrue(finding.is_blocking_at(FindingStage.MERGE))

    def test_contract_absent_blocks_stack_run_but_not_legacy_run(self):
        legacy = self.finding(self.evaluate(make_snapshot()), doctor_mod.CHECK_CONTRACT_PRESENT)
        self.assertEqual(legacy.status, FindingStatus.PASS)

        contract = owner_contract_payload()
        state = eval_state(contract=contract)
        state["stack"] = contract["stack"]
        state["contract_sha256"] = "f" * 64
        finding = self.finding(self.evaluate(make_snapshot(), run_state=state), doctor_mod.CHECK_CONTRACT_PRESENT)
        self.assertEqual(finding.status, FindingStatus.BLOCK)
        self.assertIn("contract issue #7", finding.repair)
        self.assertIn("autoloop publish-contract", finding.repair)

    def test_stale_contract_blocks_with_digest_and_publish_repair(self):
        live = make_snapshot(contract=make_stack_contract())
        state = eval_state(contract=owner_contract_payload())
        state["contract_sha256"] = "0" * 64
        state["doctor_evidence"]["contract_digest"] = "1" * 64
        finding = self.finding(self.evaluate(live, run_state=state), doctor_mod.CHECK_CONTRACT_PRESENT)
        self.assertEqual(finding.status, FindingStatus.BLOCK)
        self.assertIn("0" * 64, finding.repair)
        self.assertNotIn("1" * 64, finding.repair)
        self.assertIn("autoloop publish-contract", finding.repair)

    def test_legacy_run_invokes_only_base_proof_predicate(self):
        self.evaluate(make_snapshot())
        self.base_mock.assert_called_once_with(
            None,
            pr_base_ref="main",
            pr_base_sha=SHA_A,
            run_base_sha=SHA_A,
            parent=None,
        )
        self.checkpoint_mock.assert_not_called()
        self.scope_mock.assert_not_called()
        self.identity_mock.assert_not_called()

    def test_stack_proof_invokes_all_shared_predicates(self):
        contract = make_stack_contract()
        proof = mock.Mock()
        proof.contract = contract
        proof.parent = None
        proof.scoped_changes = ()
        proof.inventory = object()
        proof.review_identity = object()
        snapshot = make_snapshot(contract=contract)
        self.evaluate(snapshot, proof=proof)
        self.checkpoint_mock.assert_called_once_with(proof.inventory)
        self.scope_mock.assert_called_once()
        self.identity_mock.assert_called_once_with(proof.review_identity, None)
        self.assertEqual(self.base_mock.call_args.kwargs["parent"], proof.parent)

    def test_submitted_identity_without_passing_review_is_not_reviewed(self):
        identity = make_review_identity()
        state = eval_state()
        state["reviewers"] = {"cloud": True, "deep": True}
        state["review_identity"] = identity.to_canonical()
        state["pending_review_identity"] = identity.to_canonical()
        state["reviews"] = []

        self.assertIsNone(doctor_mod._reviewed_identity(state))
        finding = real_predicate_review_identity(identity, None)[0]
        self.assertEqual(finding.status, FindingStatus.PENDING)
        self.assertFalse(finding.is_blocking_at(FindingStage.REVIEW))
        self.assertTrue(finding.is_blocking_at(FindingStage.MERGE))

    def test_reviewed_identity_requires_passing_verdicts_for_enabled_stages(self):
        identity = make_review_identity()
        review = {
            "verdict": "pass",
            "review_identity": identity.to_canonical(),
        }
        state = eval_state()
        state["reviewers"] = {"cloud": True, "deep": True}
        state["reviews"] = [{**review, "stage": "cloud"}]
        self.assertIsNone(doctor_mod._reviewed_identity(state))

        state["reviews"].append({**review, "stage": "deep"})
        self.assertEqual(doctor_mod._reviewed_identity(state), identity)

        state["reviewers"] = {"cloud": False, "deep": True}
        self.assertEqual(doctor_mod._reviewed_identity(state), identity)
        state["reviews"] = [{**review, "stage": "cloud"}]
        self.assertIsNone(doctor_mod._reviewed_identity(state))

    def test_threads_and_pending_obligations_transition_by_stage(self):
        url = "https://github.test/pull/19#discussion_r1"
        snapshot = make_snapshot(unresolved_thread_urls=(url,))
        findings = self.evaluate(snapshot, stage=FindingStage.REVIEW)
        threads = self.finding(findings, doctor_mod.CHECK_THREADS_RESOLVED)
        self.assertEqual(threads.status, FindingStatus.PENDING)
        self.assertIn(url, threads.repair)
        self.assertEqual(doctor_mod.exit_code(findings, FindingStage.REVIEW), 0)
        self.assertEqual(doctor_mod.exit_code(findings, FindingStage.MERGE), 2)

    def test_structural_block_and_error_exit_codes(self):
        block = [make_finding(status=FindingStatus.BLOCK)]
        error = [make_finding(status=FindingStatus.ERROR)]
        self.assertEqual(doctor_mod.exit_code(block, FindingStage.PRE_REVIEW), 2)
        self.assertEqual(doctor_mod.exit_code(error, FindingStage.PRE_REVIEW), 3)

    def test_json_output_has_stable_keys_and_order(self):
        findings = [
            make_finding("z.last", status=FindingStatus.PASS, observed={"b": 2, "a": 1}),
            make_finding("a.first", status=FindingStatus.PENDING, observed=("tuple",)),
        ]
        text1 = doctor_mod.render(findings, json_out=True)
        text2 = doctor_mod.render(list(reversed(findings)), json_out=True)
        self.assertEqual(text1, text2)
        payload = json.loads(text1)
        self.assertEqual(list(payload), ["stage", "exit_code", "findings"])
        self.assertEqual(payload["stage"], "pre_review")
        rows = payload["findings"]
        self.assertEqual([row["check_id"] for row in rows], ["a.first", "z.last"])
        for row in rows:
            self.assertEqual(list(row), ["check_id", "stage", "status", "observed", "expected", "repair"])
        human = doctor_mod.render(findings, json_out=False)
        self.assertIn("check_id", human)
        self.assertIn("a.first", human)


class WorkflowParserTests(unittest.TestCase):
    def test_quoted_on_key_is_recognized(self):
        workflow = """name: CI
"on":
  pull_request:
    paths:
      - 'src/**'
jobs:
  unit:
    runs-on: ubuntu-latest
"""
        self.assertEqual(
            doctor_mod.workflow_job_contexts(workflow, base_ref="main", changed_files=("src/x.py",)),
            ("unit",),
        )

    def test_paths_and_branch_filters(self):
        workflow = """name: CI
on:
  pull_request:
    branches:
      - main
    paths:
      - src/**
jobs:
  unit:
    name: unit-tests
    runs-on: ubuntu-latest
"""
        contexts = doctor_mod.workflow_job_contexts(workflow, base_ref="main", changed_files=("src/x.py",))
        self.assertEqual(contexts, ("unit-tests",))
        self.assertEqual(doctor_mod.workflow_job_contexts(workflow, base_ref="stack", changed_files=("src/x.py",)), ())
        self.assertEqual(doctor_mod.workflow_job_contexts(workflow, base_ref="main", changed_files=("docs/x.md",)), ())


class CliWiringTests(DoctorTestCase):
    def test_plain_doctor_uses_selected_repository(self):
        with tempfile.TemporaryDirectory() as td, mock.patch.object(cli_mod, "doctor", return_value={"ok": True}) as env_doctor:
            out = io.StringIO()
            with redirect_stdout(out):
                code = cli_mod.main(["--repo", td, "doctor"])
            self.assertEqual(code, 0)
            env_doctor.assert_called_once_with(Path(td).resolve())
            self.assertTrue(json.loads(out.getvalue())["ok"])

    def test_doctor_access_error_exits_three_and_names_permission(self):
        with tempfile.TemporaryDirectory() as td:
            autoloop_dir = Path(td) / ".autoloop"
            autoloop_dir.mkdir()
            (autoloop_dir / "config.json").write_text(json.dumps(make_config()), encoding="utf-8")
            err = io.StringIO()
            with (
                mock.patch.object(cli_mod, "_infer_github_repo_slug", return_value="owner/repo"),
                mock.patch.object(
                    cli_mod,
                    "collect_snapshot",
                    side_effect=doctor_mod.DoctorAccessError(
                        "missing permission repository administration:read (rulesets/branch protection)",
                        permission=doctor_mod.RULES_READ_PERMISSION,
                    ),
                ),
                redirect_stderr(err),
            ):
                code = cli_mod.main(["--repo", td, "doctor", "--pr", "19"])
            self.assertEqual(code, 3)
            self.assertIn("administration:read", err.getvalue())

    def test_refresh_base_without_stack_uses_legacy_path(self):
        with tempfile.TemporaryDirectory() as td:
            with (
                mock.patch.object(cli_mod, "refresh_base", return_value={"ok": True}) as legacy,
                mock.patch.object(cli_mod, "_refresh_base_stack") as stacked,
                redirect_stdout(io.StringIO()),
            ):
                code = cli_mod.main(["--repo", td, "refresh-base", "--run-id", "run-b", "--new-base-sha", SHA_C])
            self.assertEqual(code, 0)
            legacy.assert_called_once()
            self.assertNotIn("stack", legacy.call_args.kwargs)
            stacked.assert_not_called()

    def test_refresh_base_stack_dispatches_proof_plan_apply(self):
        run = {"run_id": "run-b", "base_branch": "main", "base_sha": SHA_A, "contract_sha256": "d" * 64}
        contract = {"run_id": "run-b", "base_branch": "main"}
        stack_contract = object()
        proof = object()
        plan = object()
        applied = {"ok": True, "stack": True}
        with tempfile.TemporaryDirectory() as td:
            with (
                mock.patch.object(cli_mod, "_local_stack_contract", return_value=(run, contract, stack_contract)),
                mock.patch.object(cli_mod, "git_rev_parse", side_effect=lambda _repo, rev: {"HEAD": SHA_B, SHA_C: SHA_C}[rev]),
                mock.patch.object(stack_proof, "build_stack_proof", return_value=proof) as build,
                mock.patch.object(stack_refresh, "plan_refresh", return_value=plan) as plan_mock,
                mock.patch.object(stack_refresh, "apply_refresh", return_value=applied) as apply_mock,
                redirect_stdout(io.StringIO()),
            ):
                code = cli_mod.main([
                    "--repo", td, "refresh-base", "--run-id", "run-b", "--new-base-sha", SHA_C, "--stack",
                ])
            self.assertEqual(code, 0)
            build.assert_called_once()
            plan_mock.assert_called_once()
            apply_mock.assert_called_once()
            self.assertEqual(apply_mock.call_args.kwargs["expected_old_base_sha"], SHA_A)
            self.assertEqual(apply_mock.call_args.kwargs["expected_head_sha"], SHA_B)

    def test_submit_for_review_refuses_on_stack_blocking_doctor_finding(self):
        run = {"run_id": "run-b", "pr_number": 19, "base_sha": SHA_A, "contract_sha256": "d" * 64}
        contract = owner_contract_payload()
        stack_contract = make_stack_contract()
        blocking = make_finding(
            doctor_mod.CHECK_CONTRACT_PRESENT,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.BLOCK,
        )
        with tempfile.TemporaryDirectory() as td:
            autoloop_dir = Path(td) / ".autoloop"
            autoloop_dir.mkdir()
            (autoloop_dir / "config.json").write_text(json.dumps(make_config()), encoding="utf-8")
            with (
                mock.patch.object(cli_mod, "_local_stack_contract", return_value=(run, contract, stack_contract)),
                mock.patch.object(cli_mod, "_infer_github_repo_slug", return_value="owner/repo"),
                mock.patch.object(cli_mod, "collect_snapshot", return_value=make_snapshot(contract=stack_contract)),
                mock.patch.object(cli_mod, "_build_doctor_proof", return_value=None),
                mock.patch.object(cli_mod, "evaluate_doctor", return_value=[blocking]),
                mock.patch.object(cli_mod, "submit_for_review") as submit,
                redirect_stdout(io.StringIO()),
                redirect_stderr(io.StringIO()),
            ):
                code = cli_mod.main(["--repo", td, "submit-for-review", "--run-id", "run-b"])
            self.assertNotEqual(code, 0)
            submit.assert_not_called()

    def test_submit_for_review_binds_stack_review_identity(self):
        run = {"run_id": "run-b", "pr_number": 19, "base_sha": SHA_A, "contract_sha256": "d" * 64}
        contract = owner_contract_payload()
        stack_contract = make_stack_contract()
        proof = mock.Mock()
        proof.review_identity.to_canonical.return_value = {"bound": "identity"}
        with tempfile.TemporaryDirectory() as td:
            autoloop_dir = Path(td) / ".autoloop"
            autoloop_dir.mkdir()
            (autoloop_dir / "config.json").write_text(json.dumps(make_config()), encoding="utf-8")
            with (
                mock.patch.object(cli_mod, "_local_stack_contract", return_value=(run, contract, stack_contract)),
                mock.patch.object(cli_mod, "_infer_github_repo_slug", return_value="owner/repo"),
                mock.patch.object(cli_mod, "collect_snapshot", return_value=make_snapshot(contract=stack_contract)),
                mock.patch.object(cli_mod, "_build_doctor_proof", return_value=proof),
                mock.patch.object(cli_mod, "evaluate_doctor", return_value=[]),
                mock.patch.object(cli_mod, "submit_for_review", return_value={"status": "awaiting_cloud_review"}) as submit,
                redirect_stdout(io.StringIO()),
            ):
                code = cli_mod.main(["--repo", td, "submit-for-review", "--run-id", "run-b"])
            self.assertEqual(code, 0)
            self.assertEqual(submit.call_args.kwargs["review_identity"], {"bound": "identity"})

    def test_submit_for_review_legacy_skips_doctor(self):
        with tempfile.TemporaryDirectory() as td:
            with (
                mock.patch.object(cli_mod, "_local_stack_contract", return_value=None),
                mock.patch.object(cli_mod, "submit_for_review", return_value={"status": "awaiting_cloud_review"}) as submit,
                mock.patch.object(cli_mod, "collect_snapshot") as collect,
                redirect_stdout(io.StringIO()),
            ):
                code = cli_mod.main(["--repo", td, "submit-for-review", "--run-id", "legacy-run"])
            self.assertEqual(code, 0)
            submit.assert_called_once()
            collect.assert_not_called()


if __name__ == "__main__":
    unittest.main()
