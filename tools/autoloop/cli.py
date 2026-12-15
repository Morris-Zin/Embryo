#!/usr/bin/env python3
"""CLI entrypoint for the V3 opt-in autonomous workflow loop (/autoloop)."""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import sysconfig
import time
from dataclasses import asdict
from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import TYPE_CHECKING, Any

# Allow running directly as `python tools/autoloop/cli.py ...` without PYTHONPATH tweaks.
if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from autoloop import EXIT_ERROR, EXIT_OK
from autoloop.check_tools import (
    doctor,
    run_shard_check_command,
    time_check_commands,
    verify_with_trusted_tooling,
    warn_slow_checks,
)
from autoloop.desktop_checks import (
    desktop_scope,
    require_desktop_check,
    require_desktop_fast_check,
    require_perf_lease_purpose,
)
from autoloop.doctor import (
    DoctorError,
    _collect_parent_landing,
    collect_snapshot,
)
from autoloop.doctor import (
    evaluate as evaluate_doctor,
)
from autoloop.doctor import (
    exit_code as doctor_exit_code,
)
from autoloop.doctor import (
    render as render_doctor,
)
from autoloop.guard import (
    CheckCommandError,
    DEFAULT_SHARD_RUNNER,
    GitHubAPIClient,
    GuardError,
    SHARD_RUNNERS,
    ShadowOnlyError,
    _GIT_BIN,
    advise_test_integrity,
    assert_clean_worktree_for_check,
    assert_safe_local_path,
    compute_code_tree_sha256,
    contract_sha256,
    git_current_branch,
    git_is_ancestor,
    git_ls_tree,
    git_merge_tree,
    git_read_blob,
    git_rev_parse,
    load_config,
    load_verified_local_contract,
    read_verification_key,
    refuse_enforcement,
    refuse_local_enforcement,
    require_phase2b,
    require_tested_merge_tree,
    run_shadow,
    verify_pr_integrity,
    verify_untampered,
)
from autoloop.leases import (
    LeaseError,
    acquire_lease,
    lease_status,
    release_lease,
    release_lease_with_receipt,
    renew_lease,
    resource_lease_key,
    resource_lock_dir,
)
from autoloop.consolidate import apply as apply_consolidation
from autoloop.consolidate import consolidation_due
from autoloop.consolidate import plan as consolidation_plan
from autoloop.guards import GUARD_TYPES, attach_guard, find_lesson, plan_guard, verify_lessons
from autoloop.lessons import DEFAULT_BRIEF_LIMIT, LESSON_KINDS, format_brief, matching_lessons, record_lesson
from autoloop.routing import (
    NUMBER_FIELDS,
    OPTIONAL_FIELDS,
    REQUIRED_FIELDS,
    record_attempt,
    routing_report,
)
from autoloop.stack_model import Dependency, FindingStage, StackContract, decode_stack_contract
from autoloop.state import (
    FINDING_SEVERITIES,
    FINDING_SOURCES,
    IllegalTransitionError,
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
    record_check_failure,
    record_check_timings,
    record_finding,
    record_legacy_rejection,
    record_oracle_mismatch,
    record_review,
    SAFEGUARD_LAYERS,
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
    utc_now,
)
from autoloop.static_rules import lint_repo
from autoloop.trusted_tooling import materialize_tooling

if TYPE_CHECKING:
    from autoloop.receipts import Broker


_github_client_factory = GitHubAPIClient


def _default_repo() -> Path:
    if not __package__:
        return Path(__file__).resolve().parents[2]
    current = Path.cwd()
    try:
        proc = subprocess.run(
            [_GIT_BIN, "rev-parse", "--show-toplevel"], cwd=current, capture_output=True, text=True, check=False,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            return Path(proc.stdout.strip())
    except OSError:
        pass
    return current


def _emit(payload: Any) -> None:
    print(json.dumps(payload, indent=2, sort_keys=True))


def _verification_options(args: argparse.Namespace) -> dict[str, Any]:
    return {"mode": args.verification_mode, "evidence_path": args.verification_evidence}


def _add_verification_options(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--verification-mode", choices=("shadow", "enforce"), default=None,
                        help="Enforcement is deferred to issue #22")
    parser.add_argument("--verification-evidence", type=Path, help="Signed coordinator evidence JSON")


INTEGRITY_SUCCESS_STATUS_DESCRIPTION = "Autoloop integrity verified on the live PR head"
INTEGRITY_FAILURE_STATUS_DESCRIPTION = "Autoloop integrity no longer matches the live PR head or labels"
LABEL_RETRACTION_STATUS_DESCRIPTION = "Autoloop approval label input changed; rerun the gate before merging"
_STATUS_RUN_ID_RE = re.compile(r"\(run ([1-9][0-9]*)\)")
_TARGET_URL_RUN_ID_RE = re.compile(r"/actions/runs/([1-9][0-9]*)(?:[/?#]|$)")


def _parse_positive_run_id(value: int | str | None) -> int | None:
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, int):
        return value if value > 0 else None
    text = str(value).strip()
    if text.isdigit() and int(text) > 0:
        return int(text)
    return None


def _format_success_status_description(run_id: int | str | None = None) -> str:
    parsed = _parse_positive_run_id(run_id)
    if parsed is not None:
        return f"{INTEGRITY_SUCCESS_STATUS_DESCRIPTION} (run {parsed})"
    return INTEGRITY_SUCCESS_STATUS_DESCRIPTION


def _extract_status_run_id(status: dict[str, Any]) -> int | None:
    description = status.get("description")
    if isinstance(description, str):
        match = _STATUS_RUN_ID_RE.search(description)
        if match:
            return int(match.group(1))
    target_url = status.get("target_url")
    if isinstance(target_url, str):
        match = _TARGET_URL_RUN_ID_RE.search(target_url)
        if match:
            return int(match.group(1))
    return None


class CommitStatusReporter:
    def __init__(self, client: Any, *, head_sha: str, context: str, run_id: int | str | None = None) -> None:
        self.client = client
        self.head_sha = str(head_sha)
        self.context = str(context)
        self.run_id = _parse_positive_run_id(run_id)

    def report_success(self) -> None:
        latest = self.client.get_latest_commit_status(self.head_sha, self.context)
        if not isinstance(latest, dict) or latest.get("state") == "success":
            return
        self.client.create_commit_status(
            self.head_sha,
            state="success",
            context=self.context,
            description=_format_success_status_description(self.run_id),
        )

    def report_failure(self) -> None:
        self.client.create_commit_status(
            self.head_sha,
            state="failure",
            context=self.context,
            description=INTEGRITY_FAILURE_STATUS_DESCRIPTION,
        )


def _parse_github_timestamp(value: Any, field: str) -> datetime:
    if not isinstance(value, str):
        raise GuardError(f"workflow recovery metadata missing {field}")
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError as exc:
        raise GuardError(f"workflow recovery metadata has malformed {field}") from exc
    if parsed.tzinfo is None:
        raise GuardError(f"workflow recovery metadata has malformed {field}")
    return parsed.astimezone(timezone.utc)


AUTOLOOP_GATE_WORKFLOW_PATH = ".github/workflows/autoloop-gate.yml"
AUTOLOOP_GATE_WORKFLOW_NAME = "Autoloop Gate"


def recover_integrity_status(
    github_client: Any,
    *,
    run_id: int,
    head_sha: str,
    context: str,
    trusted_workflow_ref: str,
    event_path: Path | None = None,
) -> dict[str, Any]:
    """Restore a verified integrity latch through a trusted workflow-run token."""
    if not re.fullmatch(r"[0-9a-f]{40}", head_sha):
        raise GuardError("recover-status-latch requires a full lowercase head SHA")

    def skipped(reason: str, pr_number: int | None = None) -> dict[str, Any]:
        result = {
            "published": False,
            "reason": reason,
            "run_id": int(run_id),
            "head_sha": head_sha,
            "context": context,
        }
        if pr_number is not None:
            result["pr_number"] = pr_number
        return result

    def positive_int(value: Any, field: str) -> int:
        if isinstance(value, bool):
            raise GuardError(f"workflow recovery metadata has malformed {field}")
        if isinstance(value, int):
            number = value
        elif isinstance(value, str) and value.isdigit():
            number = int(value)
        else:
            raise GuardError(f"workflow recovery metadata has malformed {field}")
        if number <= 0:
            raise GuardError(f"workflow recovery metadata has malformed {field}")
        return number

    def pull_request_numbers(run: dict[str, Any], source: str) -> set[int]:
        raw = run.get("pull_requests")
        if raw is None:
            return set()
        if not isinstance(raw, list):
            raise GuardError(f"workflow recovery metadata has malformed {source} pull request list")
        numbers: set[int] = set()
        for item in raw:
            if not isinstance(item, dict):
                raise GuardError(f"workflow recovery metadata has malformed {source} pull request list")
            numbers.add(positive_int(item.get("number"), f"{source} pull request number"))
        return numbers

    def run_head_identity(run: dict[str, Any], source: str) -> tuple[str, str]:
        head_repo = run.get("head_repository")
        head_repo_name = head_repo.get("full_name") if isinstance(head_repo, dict) else None
        head_branch = run.get("head_branch")
        if (
            not isinstance(head_repo_name, str)
            or "/" not in head_repo_name
            or not isinstance(head_branch, str)
            or not head_branch
        ):
            raise GuardError(f"workflow recovery metadata missing {source} head repository or branch")
        return head_repo_name, head_branch

    workflow_run: dict[str, Any] = {}
    workflow_event: dict[str, Any] = {}
    if event_path is not None:
        try:
            event = json.loads(event_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise GuardError(f"unable to read workflow_run event metadata: {exc}") from exc
        workflow_run = event.get("workflow_run") if isinstance(event, dict) else None
        if not isinstance(workflow_run, dict):
            raise GuardError("workflow recovery event did not include workflow_run metadata")
        workflow_event = event.get("workflow")
        if not isinstance(workflow_event, dict):
            raise GuardError("workflow recovery event did not include workflow metadata")
        try:
            event_run_id = int(workflow_run.get("id") or 0)
        except (TypeError, ValueError) as exc:
            raise GuardError("workflow recovery event has a malformed run id") from exc
        if event_run_id != int(run_id):
            raise GuardError("workflow recovery run id does not match its event metadata")
        if workflow_run.get("head_sha") != head_sha:
            raise GuardError("workflow recovery head SHA does not match its event metadata")

    live_run = github_client.get_workflow_run(run_id)
    if live_run.get("head_sha") != head_sha:
        raise GuardError("live workflow run head SHA does not match the evaluated head")
    if live_run.get("path") != AUTOLOOP_GATE_WORKFLOW_PATH:
        raise GuardError("workflow recovery run did not come from the expected Autoloop Gate workflow")
    workflow_id = positive_int(live_run.get("workflow_id"), "workflow id")
    workflow = github_client.get_workflow(workflow_id)
    if not isinstance(workflow, dict):
        raise GuardError("GitHub API returned malformed workflow metadata")
    if (
        positive_int(workflow.get("id"), "workflow object id") != workflow_id
        or workflow.get("path") != AUTOLOOP_GATE_WORKFLOW_PATH
        or workflow.get("name") != AUTOLOOP_GATE_WORKFLOW_NAME
    ):
        raise GuardError("workflow recovery run did not come from the expected Autoloop Gate workflow")
    if workflow_run:
        if workflow_run.get("path") != AUTOLOOP_GATE_WORKFLOW_PATH:
            raise GuardError("workflow recovery event did not come from the expected Autoloop Gate workflow")
        if positive_int(workflow_run.get("workflow_id"), "event workflow id") != workflow_id:
            raise GuardError("workflow recovery event workflow id does not match the live workflow run")
        if (
            positive_int(workflow_event.get("id"), "event workflow object id") != workflow_id
            or workflow_event.get("path") != AUTOLOOP_GATE_WORKFLOW_PATH
            or workflow_event.get("name") != AUTOLOOP_GATE_WORKFLOW_NAME
        ):
            raise GuardError("workflow recovery event did not come from the expected Autoloop Gate workflow")

    jobs = github_client.get_workflow_run_jobs(run_id)
    integrity_jobs = [job for job in jobs if job.get("name") == context]
    if len(integrity_jobs) != 1:
        return skipped("integrity-job-not-unique")
    integrity_job = integrity_jobs[0]
    if integrity_job.get("conclusion") != "success":
        result = skipped("integrity-job-not-success")
        latest = github_client.get_latest_commit_status(head_sha, context)
        result["retracted"] = False
        if latest is not None and latest.get("state") == "success":
            success_time = _parse_github_timestamp(latest.get("created_at"), "success latch created_at")
            raw_job_time = (
                integrity_job.get("started_at")
                or live_run.get("run_started_at")
                or live_run.get("created_at")
                or integrity_job.get("completed_at")
            )
            job_time = _parse_github_timestamp(raw_job_time, "integrity job started_at")
            attributed_run_id = _extract_status_run_id(latest)
            preserved_other_run = (
                job_time <= success_time
                and attributed_run_id is not None
                and attributed_run_id != int(run_id)
            )
            if not preserved_other_run:
                github_client.create_commit_status(
                    head_sha,
                    state="failure",
                    context=context,
                    description=INTEGRITY_FAILURE_STATUS_DESCRIPTION,
                )
                result["retracted"] = True
        return result
    integrity_started = _parse_github_timestamp(integrity_job.get("started_at"), "integrity job started_at")

    if not isinstance(trusted_workflow_ref, str) or not trusted_workflow_ref:
        raise GuardError("recover-status-latch requires a trusted workflow ref")
    trusted_blob = github_client.get_contents_blob_sha(AUTOLOOP_GATE_WORKFLOW_PATH, trusted_workflow_ref)

    live_verified_pr_numbers = pull_request_numbers(live_run, "live workflow run")
    event_verified_pr_numbers = (
        pull_request_numbers(workflow_run, "workflow recovery event") if workflow_run else set()
    )
    if (
        live_verified_pr_numbers
        and event_verified_pr_numbers
        and live_verified_pr_numbers != event_verified_pr_numbers
    ):
        raise GuardError("workflow recovery event pull request metadata does not match the live workflow run")
    verified_pr_numbers = live_verified_pr_numbers | event_verified_pr_numbers

    live_head_repo_name, live_head_branch = run_head_identity(live_run, "live workflow run")
    if workflow_run:
        if run_head_identity(workflow_run, "workflow recovery event") != (live_head_repo_name, live_head_branch):
            raise GuardError("workflow recovery event head identity does not match the live workflow run")

    if len(verified_pr_numbers) != 1:
        message = (
            "autoloop recovery could not establish exactly one verified pull request "
            "from workflow-run PR association metadata; no success status was written. "
            "Owner action: re-run the Autoloop Gate or re-apply the required labels on the current head."
        )
        print(f"ERROR: {message}", file=sys.stderr)
        result = skipped("verified-pr-not-established")
        result["operator_message"] = message
        return result

    candidate_numbers: list[int] = []
    candidate_prs: dict[int, dict[str, Any]] = {}

    def add_candidate(value: Any) -> None:
        try:
            number = int(value)
        except (TypeError, ValueError):
            return
        if number > 0 and number not in candidate_numbers:
            candidate_numbers.append(number)

    for number in sorted(verified_pr_numbers):
        add_candidate(number)

    owner = live_head_repo_name.split("/", 1)[0]
    for item in github_client.get_pulls_for_head(owner, live_head_branch, state="all"):
        number = positive_int(item.get("number"), "head-branch pull request number")
        if item.get("state") == "open":
            add_candidate(number)

    for item in github_client.get_commit_pulls(head_sha):
        number = positive_int(item.get("number"), "commit pull request number")
        if item.get("state") == "open":
            add_candidate(number)

    live_matches: list[int] = []
    candidate_approval_labels: dict[int, set[str]] = {}
    approval_label_names = {"allow-rule-edit", "allow-auto-merge", "owner-approved"}
    for number in candidate_numbers:
        pr = github_client.get_pull_request(number)
        if not isinstance(pr, dict):
            raise GuardError(f"GitHub API returned malformed pull request {number}")
        candidate_prs[number] = pr
        raw_labels = pr.get("labels")
        if isinstance(raw_labels, list):
            candidate_approval_labels[number] = {
                item["name"]
                for item in raw_labels
                if isinstance(item, dict)
                and isinstance(item.get("name"), str)
                and item["name"] in approval_label_names
            }
        head = pr.get("head")
        if pr.get("state") == "open" and isinstance(head, dict) and head.get("sha") == head_sha:
            live_matches.append(number)
    if len(live_matches) != 1:
        return skipped("live-head-not-unique" if live_matches else "live-head-not-matching")
    pr_number = live_matches[0]
    verified_pr = candidate_prs[pr_number]
    if pr_number not in verified_pr_numbers:
        return skipped("live-pr-not-verified", pr_number)

    run_started = _parse_github_timestamp(
        live_run.get("run_started_at") or live_run.get("created_at"),
        "workflow run run_started_at",
    )
    pr_created = _parse_github_timestamp(verified_pr.get("created_at"), f"pull request {pr_number} created_at")
    if pr_created > run_started:
        return skipped("live-pr-created-after-workflow-run", pr_number)

    pull_head_ref = f"refs/pull/{pr_number}/head"
    evaluated_blob = github_client.get_contents_blob_sha(AUTOLOOP_GATE_WORKFLOW_PATH, pull_head_ref)
    if evaluated_blob != trusted_blob:
        return skipped("workflow-file-not-trusted", pr_number)

    relied_on_approval_labels = candidate_approval_labels.get(pr_number, set())

    unlabeled_events: list[datetime] = []
    for event in github_client.get_pr_events(pr_number):
        if not isinstance(event, dict) or event.get("event") != "unlabeled":
            continue
        event_time = _parse_github_timestamp(event.get("created_at"), "label retraction created_at")
        if event_time >= integrity_started:
            return skipped("label-input-changed-during-integrity-run", pr_number)
        unlabeled_events.append(event_time)

    def is_correlated_delayed_retraction(status: dict[str, Any]) -> bool:
        return (
            status.get("state") == "failure"
            and status.get("description") == LABEL_RETRACTION_STATUS_DESCRIPTION
            and bool(unlabeled_events)
        )

    latest = github_client.get_latest_commit_status(head_sha, context)
    if latest is not None:
        state = latest.get("state")
        if state == "success":
            return skipped("already-success", pr_number)
        if state != "failure":
            return skipped("latest-status-not-recoverable", pr_number)
        latch_time = _parse_github_timestamp(latest.get("created_at"), "failure latch created_at")
        if latch_time >= integrity_started:
            if not is_correlated_delayed_retraction(latest):
                return skipped("failure-latch-not-before-integrity-run", pr_number)
            if hasattr(github_client, "get_commit_statuses"):
                for status in github_client.get_commit_statuses(head_sha, context):
                    if not isinstance(status, dict):
                        raise GuardError(f"GitHub API returned malformed commit statuses for {head_sha}")
                    status_time = _parse_github_timestamp(
                        status.get("created_at"), "commit status created_at"
                    )
                    if status_time < integrity_started:
                        continue
                    if (
                        status.get("state") in {"failure", "error"}
                        and not is_correlated_delayed_retraction(status)
                    ):
                        return skipped("failure-latch-not-before-integrity-run", pr_number)

    def recheck_after_publication() -> None:
        try:
            live_pr = github_client.get_pull_request(pr_number)
            live_events = github_client.get_pr_events(pr_number)
        except GuardError:
            raise
        except Exception as exc:
            raise GuardError(f"post-recovery recheck failed: unable to read live PR state ({exc})") from exc

        if not isinstance(live_pr, dict):
            raise GuardError("post-recovery recheck failed: live PR response was malformed")
        live_head = live_pr.get("head")
        if not isinstance(live_head, dict) or not isinstance(live_head.get("sha"), str):
            raise GuardError("post-recovery recheck failed: live PR response did not include head.sha")
        if live_head["sha"] != head_sha:
            raise GuardError(
                "post-recovery recheck failed: live PR head "
                f"{live_head['sha']} differs from evaluated head {head_sha}"
            )

        raw_live_labels = live_pr.get("labels")
        if not isinstance(raw_live_labels, list):
            raise GuardError("post-recovery recheck failed: live PR response did not include a label list")
        live_labels: set[str] = set()
        for item in raw_live_labels:
            if not isinstance(item, dict) or not isinstance(item.get("name"), str):
                raise GuardError("post-recovery recheck failed: live PR label data was malformed")
            live_labels.add(item["name"])
        missing_labels = sorted(relied_on_approval_labels - live_labels)
        if missing_labels:
            raise GuardError(
                "post-recovery recheck failed: relied-on approval label(s) "
                f"{', '.join(missing_labels)} are no longer present on the live PR"
            )

        if not isinstance(live_events, list):
            raise GuardError("post-recovery recheck failed: live PR event data was malformed")
        for event in live_events:
            if not isinstance(event, dict):
                raise GuardError("post-recovery recheck failed: live PR event data was malformed")
            if event.get("event") != "unlabeled":
                continue
            event_time = _parse_github_timestamp(event.get("created_at"), "label retraction created_at")
            if event_time >= integrity_started:
                label = event.get("label")
                label_text = label if isinstance(label, str) else "unknown"
                raise GuardError(
                    "post-recovery recheck failed: label "
                    f"'{label_text}' was retracted during or after the integrity run"
                )

    github_client.create_commit_status(
        head_sha,
        state="success",
        context=context,
        description=_format_success_status_description(run_id),
    )
    try:
        recheck_after_publication()
    except Exception:
        try:
            github_client.create_commit_status(
                head_sha,
                state="failure",
                context=context,
                description=INTEGRITY_FAILURE_STATUS_DESCRIPTION,
            )
        except Exception as retract_error:
            raise GuardError(
                "post-recovery recheck failed after the success status was written, "
                f"and the failure status could not be written: {retract_error}"
            ) from retract_error
        raise
    return {
        "published": True,
        "reason": "recovered",
        "pr_number": pr_number,
        "run_id": int(run_id),
        "head_sha": head_sha,
        "context": context,
    }


def _read_object(path: Path) -> dict[str, Any]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise TypeError(f"{path} must contain a JSON object")
    return data


def _broker_repo_id(repo: Path, explicit: str | None = None) -> str:
    from autoloop.receipts import ReceiptError, checkout_repo_id

    repo_id = checkout_repo_id(repo)
    if repo_id and explicit and repo_id != explicit:
        raise ReceiptError("--repo-id differs from the checkout's Git origin")
    if not (repo_id or explicit):
        raise ReceiptError("a Git origin or explicit --repo-id is required")
    return repo_id or explicit


def _open_broker(repo: Path, repo_id: str | None = None) -> Broker:
    from autoloop.receipts import Broker

    return Broker(_broker_repo_id(repo, repo_id))


def _reserve_delegation(repo: Path, broker: Broker, run_id: str, shard_id: str,
                        worktree: Path | None, data: dict[str, Any]) -> dict[str, Any]:
    from autoloop.receipts import ReceiptError

    run, contract = load_verified_local_contract(repo, run_id)
    if shard_id not in contract["shards"]:
        raise ReceiptError(f"unknown shard {shard_id!r}")
    registered = run["shards"][shard_id].get("worktree_path")
    worktree = worktree or (Path(registered) if registered else repo)
    head = git_rev_parse(worktree, "HEAD")
    git = {"base": run["base_sha"], "head": head, "tree": compute_code_tree_sha256(worktree, head, run_id=run_id)}
    if "cache_key_digest" in data or data.get("role") == "check-execution":
        raise ReceiptError("check execution receipts are reserved by the check coordinator")
    return broker.reserve(**{
        **data, "run": run_id, "shard": shard_id, "contract_revision": contract["contract_revision"],
        "contract_hash": run["contract_sha256"], "git": git,
    })


def _delegation_command(repo: Path, args: argparse.Namespace) -> Any:
    broker = _open_broker(repo, args.repo_id)
    if args.action == "reserve":
        return _reserve_delegation(repo, broker, args.run_id, args.shard, args.worktree, _read_object(args.payload))
    if args.action == "status":
        return broker.by_request(args.request_id)
    if args.action == "settle":
        return broker.settle(args.reservation_id, **_read_object(args.payload))
    if args.action == "quarantine":
        return {"dispatch": broker.reconcile(args.reservation_id, no_dispatch_evidence_id=args.no_dispatch_evidence_id)}
    if args.action == "begin-dispatch":
        broker.begin_dispatch(args.reservation_id)
    elif args.action == "attach":
        broker.attach(args.reservation_id, args.task_id)
    else:
        broker.revoke(args.reservation_id, args.reason)
    return {"reservation_id": args.reservation_id, "action": args.action}


def _reserve_admission(repo: Path, repo_id: str | None, run_id: str, shard: str, data: dict[str, Any]) -> dict[str, Any]:
    require_phase2b("Admission reservation")
    from autoloop.admission import AdmissionError, Controller, EnforcedBounds, Usage

    _, contract = load_verified_local_contract(repo, run_id)
    if shard not in contract["shards"]:
        raise AdmissionError(f"unknown shard {shard!r}")
    controller = Controller(_broker_repo_id(repo, repo_id))
    params = dict(data)
    bounds = dict(params.pop("bounds"))
    bounds["limits"] = Usage(**bounds["limits"])
    params.update(run=run_id, shard=shard, bounds=EnforcedBounds(**bounds))
    return asdict(controller.reserve(**params))


def _admission_command(repo: Path, args: argparse.Namespace) -> Any:
    require_phase2b("Admission")
    from autoloop.admission import AdmissionError, Controller, Usage

    if args.action == "reserve":
        return _reserve_admission(repo, args.repo_id, args.run_id, args.shard, _read_object(args.payload))
    controller = Controller(_broker_repo_id(repo, args.repo_id))
    if args.action == "status":
        return controller.snapshot()
    if args.action == "begin-dispatch":
        return asdict(controller.begin_dispatch(args.reservation_id))
    if args.action == "attach":
        return asdict(controller.attach(args.reservation_id, args.task_id))
    data = _read_object(args.payload)
    if args.action == "settle":
        if data.get("actual") is not None:
            data["actual"] = Usage(**data["actual"])
        return asdict(controller.settle(args.reservation_id, **data))
    data["limits"] = Usage(**data["limits"])
    if args.action == "register-campaign":
        controller.register_campaign(**data)
    else:
        _, contract = load_verified_local_contract(repo, data["run"])
        if data["dag"].keys() != contract["shards"].keys():
            raise AdmissionError("admission DAG must list the frozen run shards")
        controller.register_run(**data)
    return {"action": args.action, "status": "registered"}


def _advise_admission() -> None:
    require_phase2b("Admission reservation")


def _parse_shard_specs(specs: list[str]) -> dict[str, list[str]]:
    """Parse `--shard shard_a=glob1,glob2` specs."""
    shards: dict[str, list[str]] = {}
    for raw in specs:
        if "=" not in raw:
            raise IllegalTransitionError(f"invalid --shard spec {raw!r}; expected shard_id=glob1,glob2")
        sid, globs_raw = raw.split("=", 1)
        sid = sid.strip()
        globs = [g.strip() for g in globs_raw.split(",") if g.strip()]
        if not sid or not globs:
            raise IllegalTransitionError(f"invalid --shard spec {raw!r}")
        shards[sid] = globs
    return shards


def _parse_shard_checks(specs: list[str]) -> dict[str, list[str]]:
    """Parse `--shard-check shard_id=command` specs."""
    checks: dict[str, list[str]] = {}
    for raw in specs:
        if "=" not in raw:
            raise IllegalTransitionError(f"invalid --shard-check spec {raw!r}; expected shard_id=command")
        sid, cmd = raw.split("=", 1)
        sid = sid.strip()
        cmd = cmd.strip()
        if not sid or not cmd:
            raise IllegalTransitionError(f"invalid --shard-check spec {raw!r}")
        checks.setdefault(sid, []).append(cmd)
    return checks


def _parse_shard_runners(specs: list[str]) -> dict[str, str]:
    runners: dict[str, str] = {}
    for raw in specs:
        sid, _, runner = (part.strip() for part in raw.partition("="))
        if not sid or not runner:
            raise IllegalTransitionError(f"invalid --shard-runner spec {raw!r}; expected shard_id=runner")
        if sid in runners:
            raise IllegalTransitionError(f"duplicate --shard-runner for shard {sid!r}")
        runners[sid] = runner
    return runners


def _infer_github_repo_slug(repo: Path) -> str:
    """Infer the GitHub owner/name slug for doctor's read-only API client."""
    env_slug = os.environ.get("GITHUB_REPOSITORY") or ""
    if re.fullmatch(r"[^/\s]+/[^/\s]+", env_slug):
        return env_slug
    proc = subprocess.run(
        [_GIT_BIN, "remote", "get-url", "origin"], cwd=repo, stdin=subprocess.DEVNULL,
        capture_output=True, text=True, check=False,
    )
    if proc.returncode != 0:
        raise GuardError("doctor --pr requires a GitHub origin remote or GITHUB_REPOSITORY")
    url = proc.stdout.strip()
    patterns = (
        r"^git@github\.com:([^/\s]+)/([^/\s]+?)(?:\.git)?$",
        r"^https://github\.com/([^/\s]+)/([^/\s]+?)(?:\.git)?/?$",
        r"^ssh://git@github\.com/([^/\s]+)/([^/\s]+?)(?:\.git)?/?$",
    )
    for pattern in patterns:
        match = re.match(pattern, url)
        if match:
            return f"{match.group(1)}/{match.group(2)}"
    raise GuardError(f"doctor --pr cannot infer a GitHub repository slug from origin {url!r}")


def _candidate_run_states(repo: Path, head_sha: str) -> dict[str, dict[str, Any]]:
    """Read candidate run checkpoints as Git blobs without executing candidate code."""
    states: dict[str, dict[str, Any]] = {}
    try:
        entries = git_ls_tree(repo, head_sha, paths=[".autoloop/runs"])
    except GuardError:
        return states
    for entry in entries:
        if entry.obj_type != "blob" or not re.fullmatch(r"\.autoloop/runs/[^/]+\.json", entry.path):
            continue
        blob = git_read_blob(repo, head_sha, entry.path)
        if blob is None:
            continue
        try:
            data = json.loads(blob.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            continue
        if isinstance(data, dict) and isinstance(data.get("run_id"), str):
            states[data["run_id"]] = data
    return states


def _doctor_run_state(repo: Path, snapshot: Any, run_id: str | None) -> dict[str, Any] | None:
    candidates = _candidate_run_states(repo, snapshot.head_sha)
    state: dict[str, Any] | None = None
    if run_id:
        state = candidates.get(run_id)
        if state is None:
            try:
                state = load_run(repo, run_id)
            except (IllegalTransitionError, OSError, json.JSONDecodeError):
                state = None
    else:
        matching = [item for item in candidates.values() if item.get("pr_number") == snapshot.pr_number]
        if len(matching) == 1:
            state = matching[0]
        elif len(candidates) == 1:
            state = next(iter(candidates.values()))
    if state is None:
        return None
    result = dict(state)
    evidence = getattr(snapshot, "doctor_evidence", None)
    if isinstance(evidence, dict):
        result["doctor_evidence"] = evidence
        if isinstance(evidence.get("owner_contract"), dict):
            result.setdefault("contract", evidence["owner_contract"])
    state_run_id = result.get("run_id")
    if isinstance(state_run_id, str) and state_run_id:
        try:
            loaded = _local_stack_contract(repo, state_run_id)
        except GuardError:
            loaded = None
        if loaded is not None:
            _, trusted_contract, _ = loaded
            if not isinstance(result.get("contract"), dict) or not result.get("contract"):
                result["contract"] = trusted_contract
            result["stack"] = trusted_contract.get("stack")
    return result


def _build_doctor_proof(repo: Path, snapshot: Any, contract: dict[str, Any], *, parent: Any = None) -> Any:
    if snapshot.contract is None:
        return None
    from autoloop.stack_proof import build_stack_proof

    raw_evidence = getattr(snapshot, "doctor_evidence", None)
    evidence = raw_evidence if isinstance(raw_evidence, dict) else {}
    digest = evidence.get("contract_digest") or contract_sha256(contract)
    base_ref = f"refs/heads/{snapshot.base_ref}"
    return build_stack_proof(
        repo,
        contract=snapshot.contract,
        contract_digest=digest,
        base_ref=base_ref,
        base_sha=snapshot.base_sha,
        head_sha=snapshot.head_sha,
        parent=parent,
    )


def _run_pr_doctor(repo: Path, args: argparse.Namespace) -> int:
    config = load_config(repo)
    client = _github_client_factory(_infer_github_repo_slug(repo))
    stage = FindingStage(args.stage)
    snapshot = collect_snapshot(client, repo, int(args.pr), config=config)
    run_state = _doctor_run_state(repo, snapshot, args.run_id)
    contract = ((run_state or {}).get("contract") or {}) if isinstance((run_state or {}).get("contract"), dict) else {}
    if not contract and snapshot.contract is not None:
        contract = {"stack": snapshot.contract.to_canonical()}
    parent = (
        _collect_parent_landing(client, repo, snapshot.contract, target_sha=snapshot.base_sha)
        if snapshot.contract is not None
        else None
    )
    proof = _build_doctor_proof(repo, snapshot, contract, parent=parent) if snapshot.contract is not None else None
    findings = evaluate_doctor(snapshot, config=config, proof=proof, run_state=run_state, stage=stage)
    print(render_doctor(findings, json_out=bool(args.json), stage=stage), end="")
    return doctor_exit_code(findings, stage)


def _local_stack_contract(repo: Path, run_id: str) -> tuple[dict[str, Any], dict[str, Any], Any] | None:
    """Return verified run/contract/stack when the trusted local contract opts into stacks."""
    latest = repo / ".autoloop/trusted-contracts" / f"{run_id}.json"
    if not latest.is_file():
        return None
    try:
        raw = json.loads(latest.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        raw = {}
    if not (isinstance(raw, dict) and raw.get("stack")):
        return None
    run, contract = load_verified_local_contract(repo, run_id)
    stack_contract = decode_stack_contract(contract.get("stack"))
    if stack_contract is None:
        return None
    return run, contract, stack_contract


def _run_git(repo: Path, argv: list[str]) -> str:
    proc = subprocess.run([_GIT_BIN, *argv], cwd=repo, capture_output=True, check=False)
    if proc.returncode != 0:
        raise GuardError(proc.stderr.decode("utf-8", "replace").strip() or f"git {' '.join(argv)} failed")
    return proc.stdout.decode("utf-8", "replace").strip()


def _stack_opt_in_payload(repo: Path, run_id: str, args: argparse.Namespace) -> dict[str, Any] | None:
    parent_pr = getattr(args, "stack_parent_pr", None)
    parent_sha = getattr(args, "stack_parent_sha", None)
    parent_run = getattr(args, "stack_parent_run", None)
    final_target = getattr(args, "stack_final_target", None)
    if parent_pr is None and parent_sha is None and parent_run is None and final_target is None:
        return None
    if final_target is None or (parent_pr is None) != (parent_sha is None):
        raise IllegalTransitionError(
            "stack opt-in requires --stack-final-target and either both --stack-parent-pr/--stack-parent-sha or neither"
        )
    pr_number = getattr(args, "pr", None)
    if pr_number is None:
        try:
            pr_number = load_run(repo, run_id).get("pr_number")
        except IllegalTransitionError:
            pr_number = None
    if pr_number is None:
        raise IllegalTransitionError("stack contract opt-in requires the run to be bound to a PR with --pr")
    parent = None
    if parent_pr is not None:
        parent = Dependency(
            repository=_infer_github_repo_slug(repo),
            pr_number=int(parent_pr),
            reviewed_head_sha=str(parent_sha),
            run_id=parent_run,
        )
    return StackContract(
        version=1,
        repository=_infer_github_repo_slug(repo),
        pr_number=int(pr_number),
        run_id=run_id,
        final_target_ref=str(final_target),
        parent=parent,
    ).to_canonical()


def _dirty_paths_except_checkpoint(repo: Path, checkpoint_path: str) -> list[str]:
    proc = subprocess.run(
        [_GIT_BIN, "status", "--porcelain=v1", "-z", "--untracked-files=all"],
        cwd=repo,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise GuardError(proc.stderr.decode("utf-8", "replace").strip() or "git status failed")
    dirty: list[str] = []
    for entry in proc.stdout.decode("utf-8", "surrogateescape").split(chr(0)):
        if len(entry) <= 3:
            continue
        path = entry[3:]
        if " -> " in path:
            path = path.split(" -> ", 1)[1]
        if path != checkpoint_path:
            dirty.append(path)
    return dirty


def _check_local_branch_update(
    repo: Path, branch: str, new_head_sha: str, expected_old_head_sha: str, checkpoint_path: str
) -> None:
    ref = branch if branch.startswith("refs/") else f"refs/heads/{branch}"
    current = _run_git(repo, ["rev-parse", "--verify", ref])
    if current not in (expected_old_head_sha, new_head_sha):
        raise GuardError(f"local branch lease mismatch for {ref}: expected {expected_old_head_sha}, observed {current}")
    if git_current_branch(repo) == branch.removeprefix("refs/heads/"):
        dirty = _dirty_paths_except_checkpoint(repo, checkpoint_path)
        if dirty:
            raise GuardError("refusing stacked refresh branch update with a dirty worktree: " + ", ".join(sorted(dirty)))


def _update_local_branch(
    repo: Path, branch: str, new_head_sha: str, expected_old_head_sha: str, checkpoint_path: str
) -> None:
    ref = branch if branch.startswith("refs/") else f"refs/heads/{branch}"
    current = _run_git(repo, ["rev-parse", "--verify", ref])
    _check_local_branch_update(repo, branch, new_head_sha, expected_old_head_sha, checkpoint_path)
    if current != new_head_sha:
        _run_git(repo, ["update-ref", ref, new_head_sha, expected_old_head_sha])
    if git_current_branch(repo) == branch.removeprefix("refs/heads/"):
        _run_git(repo, ["reset", "--hard", new_head_sha])


def _push_branch_with_lease(repo: Path) -> Any:
    def push(branch: str, new_head_sha: str, expected_old_head_sha: str) -> None:
        ref = branch if branch.startswith("refs/") else f"refs/heads/{branch}"
        _run_git(repo, ["push", "origin", f"--force-with-lease={ref}:{expected_old_head_sha}", f"{new_head_sha}:{ref}"])
    return push


def _refresh_base_stack(repo: Path, args: argparse.Namespace) -> dict[str, Any]:
    from autoloop import stack_proof, stack_refresh

    loaded = _local_stack_contract(repo, args.run_id)
    if loaded is None:
        raise IllegalTransitionError("refresh-base --stack requires a verified stack contract")
    run, contract, stack_contract = loaded
    old_head = git_rev_parse(repo, "HEAD")
    new_target_sha = git_rev_parse(repo, args.new_base_sha)
    old_branch = str(run.get("base_branch") or contract.get("base_branch") or "main")
    new_branch = str(args.new_base_branch or old_branch)
    digest = str(run.get("contract_sha256") or contract_sha256(contract))
    parent = None
    proof_parent = None
    if getattr(stack_contract, "parent", None) is not None:
        client = _github_client_factory(_infer_github_repo_slug(repo))
        parent = _collect_parent_landing(client, repo, stack_contract, target_sha=new_target_sha)
        if (
            parent is not None
            and parent.state == "merged"
            and parent.landed_on_target
            and parent.landing_sha
            and not git_is_ancestor(repo, parent.landing_sha, new_target_sha)
        ):
            raise IllegalTransitionError(
                stack_refresh._stale_landing_base_message(
                    parent.landing_sha,
                    new_target_sha,
                    stack_contract.final_target_ref,
                )
            )
        proof_parent = parent
        old_base_sha = str(run.get("base_sha") or "")
        old_base_is_target_history = bool(old_base_sha) and git_is_ancestor(repo, old_base_sha, new_target_sha)
        if (
            parent is not None
            and parent.state == "merged"
            and parent.landed_on_target
            and not old_base_is_target_history
        ):
            dependency = stack_contract.parent
            proof_parent = stack_proof.ParentLanding(
                state="open",
                live_head_sha=dependency.reviewed_head_sha,
                merged_head_sha=None,
                landing_sha=None,
                base_ref=None,
                landed_on_target=False,
            )
    proof = stack_proof.build_stack_proof(
        repo,
        contract=stack_contract,
        contract_digest=digest,
        base_ref=f"refs/heads/{old_branch}",
        base_sha=str(run.get("base_sha") or ""),
        head_sha=old_head,
        parent=proof_parent,
    )
    plan = stack_refresh.plan_refresh(
        repo,
        run,
        proof,
        landing=parent,
        current_target_ref=f"refs/heads/{new_branch}",
        current_target_sha=new_target_sha,
        candidate_head_sha=old_head,
    )
    return stack_refresh.apply_refresh(
        repo,
        args.run_id,
        plan,
        expected_old_base_sha=str(run.get("base_sha") or ""),
        expected_head_sha=old_head,
        expected_contract_digest=digest,
        push=_push_branch_with_lease(repo) if getattr(args, "push", False) else None,
        update_branch=lambda branch, new_head, expected: _update_local_branch(
            repo, branch, new_head, expected, f".autoloop/runs/{args.run_id}.json"
        ),
        prepare_branch=lambda branch, new_head, expected: _check_local_branch_update(
            repo, branch, new_head, expected, f".autoloop/runs/{args.run_id}.json"
        ),
    )


def _stack_submit_precheck(repo: Path, run_id: str) -> dict[str, Any] | None:
    loaded = _local_stack_contract(repo, run_id)
    if loaded is None:
        return None
    run, contract, stack_contract = loaded
    del stack_contract  # the live snapshot supplies the authoritative decoded contract
    pr_number = run.get("pr_number") or contract.get("pr_number")
    if pr_number is None:
        raise IllegalTransitionError("stack submit-for-review requires a PR binding")
    config = load_config(repo)
    client = _github_client_factory(_infer_github_repo_slug(repo))
    snapshot = collect_snapshot(client, repo, int(pr_number), config=config)
    eval_state = dict(run)
    eval_state["contract"] = contract
    evidence = getattr(snapshot, "doctor_evidence", None)
    if isinstance(evidence, dict):
        eval_state["doctor_evidence"] = evidence
    parent = _collect_parent_landing(client, repo, snapshot.contract, target_sha=snapshot.base_sha)
    proof = _build_doctor_proof(repo, snapshot, contract, parent=parent)
    findings = evaluate_doctor(
        snapshot, config=config, proof=proof, run_state=eval_state, stage=FindingStage.REVIEW
    )
    blocking = [finding for finding in findings if finding.is_blocking_at(FindingStage.REVIEW)]
    if blocking:
        ids = ", ".join(finding.check_id for finding in blocking)
        raise IllegalTransitionError(
            f"stack doctor review preflight blocks submit-for-review ({ids})\n"
            + render_doctor(blocking, json_out=False)
        )
    if proof is None:
        return None
    return proof.review_identity.to_canonical()


# This isolated CPython command only reads one named source file and compiles it
# without importing or running candidate code. Every other frozen command stays fresh.
_CACHEABLE_COMPILE = re.compile(
    r'''python -I -S -B -c "(compile\(open\('([a-zA-Z0-9_./-]+\.py)','rb'\)\.read\(\),'\2','exec'\))"'''
)


def _compile_cache_inputs(command: str, worktree: Path) -> tuple | None:
    from autoloop.verification import InputDigest

    match = _CACHEABLE_COMPILE.fullmatch(command)
    executable = shutil.which("python")
    if not match or not executable or sys.implementation.name != "cpython":
        return None
    if any(not Path(entry).is_absolute() for entry in os.get_exec_path()):
        return None
    if os.name == "nt" and any((worktree / f"python{suffix}").exists() for suffix in (".exe", ".com", ".bat", ".cmd")):
        return None
    executable = Path(executable).resolve()
    if executable != Path(sys.executable).resolve():
        return None
    script, relative = match.groups()
    if relative.startswith((".", "/")) or set(relative.split("/")) & {"", ".", ".."}:
        return None
    source = assert_safe_local_path(worktree, worktree / relative, allow_missing_leaf=False)
    if not source.is_file():
        return None
    runtime = Path(sysconfig.get_path("stdlib"))
    library = sysconfig.get_config_var("LDLIBRARY")
    libdir = Path(sysconfig.get_config_var("LIBDIR") or sys.base_prefix)
    runtime_files = {
        executable, *executable.parent.glob("python*.dll"), *runtime.glob("os.py"),
        *(runtime / "encodings").rglob("*"), *executable.parent.glob("python*.zip"),
        executable.parent / "pyvenv.cfg", executable.parent.parent / "pyvenv.cfg",
    }
    if library:
        runtime_files.add(libdir / library)
    installed = {
        str(path): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in sorted(runtime_files) if path.is_file()
    }
    environment = {name: os.environ[name] for name in ("SystemRoot",) if name in os.environ} if os.name == "nt" else {}
    return (
        (str(executable), "-I", "-S", "-B", "-c", script), environment,
        contract_sha256({"version": sys.version, "runtime": installed, "dependencies": "isolated-no-site"}),
        InputDigest(relative, hashlib.sha256(source.read_bytes()).hexdigest()),
    )


def _run_cacheable_check(
    repo: Path, worktree: Path, run: dict[str, Any], shard: str, command: str,
    head: str, tree: str, tooling: str, report: dict[str, Any],
) -> subprocess.CompletedProcess[str] | None:
    require_phase2b("Check caching")
    from autoloop.verification import (
        CheckCache,
        CheckCacheKey,
        CheckOutcome,
        InputDigest,
        env_allowlist_digest,
    )

    try:
        inputs = _compile_cache_inputs(command, worktree)
        if inputs is None:
            return None
        argv, environment, interpreter, source = inputs
        cache = CheckCache()
        broker = _open_broker(repo)
        key = CheckCacheKey(
            tree, tooling, argv, interpreter, env_allowlist_digest(environment, tuple(environment)),
            platform.platform(), str(worktree),
            (source, InputDigest("frozen-contract", run["contract_sha256"]), InputDigest("run-base", run["base_sha"])),
        )
        key_digest = cache.key_digest(key)
        report["eligible"] += 1
        found = cache.lookup(key, broker.validate_execution_receipt, cacheable=True)
        if found.hit and found.evidence is not None and found.outcome.exit_code == 0:
            # This adapter only stores silent successes. Recheck the original
            # publication before using its duration and accepting the hit.
            receipt = broker.current_publication(run["run_id"], shard, "check-execution",
                                                 cache_key_digest=key_digest)
            if (receipt and receipt["receipt_id"] == found.evidence.original_receipt_id
                    and found.outcome.output_digest == hashlib.sha256(b"").hexdigest()):
                report["hits"] += 1
                report["subprocess_seconds_avoided"] += receipt["duration_s"]
                report["references"].append(asdict(found.evidence))
                return subprocess.CompletedProcess(argv, 0, "")

        prefix = contract_sha256({"run": run["run_id"], "shard": shard, "key": key_digest})
        generation = 1
        while broker.by_request(f"check:{prefix}:{generation}") is not None:
            generation += 1
        git = {"base": run["base_sha"], "head": head, "tree": tree}
        reservation = broker.reserve(
            run=run["run_id"], shard=shard, role="check-execution", generation=generation,
            request_id=f"check:{prefix}:{generation}", request_digest=key_digest, brief_digest=key_digest,
            task_class="deterministic-check", difficulty="routine", contract_revision=run["contract_revision"],
            contract_hash=run["contract_sha256"], policy="check-cache-v1", epoch=str(run["contract_revision"]),
            git=git, provider="local", model="cpython", settings={}, limits={}, expires_at=time.time() + 3600,
            cache_key_digest=key_digest,
        )
    except (OSError, RuntimeError, ValueError) as exc:
        print(f"SHADOW-CACHE fresh fallback: {exc}", file=sys.stderr)
        return None

    started = time.monotonic()
    result = subprocess.run(argv, cwd=worktree, env=environment, stdin=subprocess.DEVNULL, capture_output=True,
                            encoding="utf-8", errors="replace", check=False)
    duration = time.monotonic() - started
    result.stdout += result.stderr
    try:
        if git_rev_parse(worktree, "HEAD") != head or hashlib.sha256(
            (worktree / source.path).read_bytes(),
        ).hexdigest() != source.digest:
            broker.revoke(reservation["reservation_id"], "check inputs changed during execution")
            return result
        output_digest = hashlib.sha256(result.stdout.encode()).hexdigest()
        evidence = contract_sha256({"key": key_digest, "output": output_digest, "exit": result.returncode})
        outcome = CheckOutcome(evidence, evidence, output_digest, result.returncode, int(time.time()))
        receipt = broker.settle_execution(
            reservation["reservation_id"], **asdict(outcome), duration_s=duration, git_before=git, git_after=git,
        )
        if result.returncode == 0 and not result.stdout:
            cache.store(key, outcome, receipt["receipt_id"], broker.validate_execution_receipt, cacheable=True)
    except (OSError, RuntimeError, ValueError) as exc:
        print(f"SHADOW-CACHE result was not retained: {exc}", file=sys.stderr)
    return result


def _run_checks_with_cache(
    repo: Path, worktree: Path, snapshot: Path, commands: list[tuple[str, str]], steps: dict[str, float],
    args: argparse.Namespace, run: dict[str, Any], verified: dict[str, Any], tooling: dict[str, Any],
    *, desktop_shards: frozenset[str],
) -> bool:
    require_phase2b("Check caching")
    report: dict[str, Any] = {"hits": 0, "eligible": 0, "subprocess_seconds_avoided": 0.0, "references": []}
    tooling["check_cache"] = report
    try:
        ran_fast_check = time_check_commands(
            snapshot, worktree, [], steps, skip_fast_check=args.skip_fast_check, lint_scope=verified["lint_scope"],
        )
        for index, (shard, command) in enumerate(commands, 1):
            started = time.monotonic()
            try:
                result = None
                if shard not in desktop_shards:
                    result = _run_cacheable_check(repo, worktree, run, shard, command, verified["head_sha"],
                                                  verified["code_tree_sha256"], tooling["sha256"], report)
                if result is None:
                    result = run_shard_check_command(command, worktree, desktop=shard in desktop_shards)
                if result.stdout:
                    print(result.stdout, end="", file=sys.stderr)
                if result.returncode:
                    raise CheckCommandError(
                        f"{shard}-check-{index}", f"shard {shard!r} check {command!r} failed with exit {result.returncode}",
                        result.stdout,
                    )
            finally:
                steps[f"{shard} #{index}: {command}"] = round(time.monotonic() - started, 3)
        return ran_fast_check
    finally:
        report["hit_rate"] = report["hits"] / report["eligible"] if report["eligible"] else 0.0
        print(f"SHADOW-CACHE {report['hits']}/{report['eligible']} eligible hits "
              f"({report['hit_rate']:.0%}), {report['subprocess_seconds_avoided']:.3f}s subprocess time avoided",
              file=sys.stderr)


def _default_review_code_tree_sha256(repo: Path, run_id: str) -> str:
    loaded = _local_stack_contract(repo, run_id)
    if loaded is None:
        return compute_code_tree_sha256(repo, "HEAD", run_id=run_id)
    run, _contract, stack_contract = loaded
    from autoloop.stack_proof import (
        compute_scoped_changes,
        compute_stack_code_tree_sha256,
        inventory_checkpoints,
        scope_anchor_for_base,
    )

    head = git_rev_parse(repo, "HEAD")
    inventory = inventory_checkpoints(
        repo,
        head,
        run_id=run_id,
        trusted_target_sha=run["base_sha"],
        pinned_parent_sha=stack_contract.parent.reviewed_head_sha if stack_contract.parent else None,
        pinned_parent_run_id=stack_contract.parent.run_id if stack_contract.parent else None,
    )
    if not inventory.ok:
        raise GuardError("checkpoint.inventory is not clean; refusing to infer stacked review hash")
    scope_anchor_sha = scope_anchor_for_base(
        stack_contract,
        base_ref=f"refs/heads/{run.get('base_branch') or 'main'}",
        base_sha=run["base_sha"],
        head_sha=head,
        repo=repo,
    )
    scoped_changes = compute_scoped_changes(
        repo,
        scope_anchor_sha,
        head,
        run_id=run_id,
        parent_head_sha=stack_contract.parent.reviewed_head_sha if stack_contract.parent else None,
    )
    return compute_stack_code_tree_sha256(
        repo, head, run_id=run_id, inventory=inventory, scoped_changes=scoped_changes
    )


def _run_check(repo: Path, args: argparse.Namespace) -> dict[str, Any]:
    try:
        return _run_legacy_check(repo, args)
    except ShadowOnlyError:
        raise
    except (RuntimeError, OSError):
        if bool(args.shard) != bool(args.all_shards):
            def record_rejection() -> None:
                state = load_run(repo, args.run_id)
                registered = (state["shards"].get(args.shard) or {}).get("worktree_path")
                worktree = args.worktree or (Path(registered) if registered else repo)
                record_legacy_rejection(
                    repo, args.run_id, "integrated" if args.all_shards else "shard",
                    {**_verification_options(args), "git_repo": worktree},
                    head=git_rev_parse(worktree, "HEAD"), shard_id=args.shard,
                )
            run_shadow("verification legacy rejection", record_rejection)
        raise


def _run_legacy_check(repo: Path, args: argparse.Namespace) -> dict[str, Any]:
    refuse_enforcement(args.verification_mode)
    if args.check_cache:
        require_phase2b("Check caching")
    if bool(args.shard) == bool(args.all_shards):
        raise IllegalTransitionError("check requires exactly one of --shard <id> or --all-shards")
    run, contract = load_verified_local_contract(repo, args.run_id)
    shards = run["shards"]
    registered = (shards.get(args.shard) or {}).get("worktree_path")
    worktree = (args.worktree or (Path(registered) if registered else repo)).resolve()
    if not worktree.is_dir():
        raise GuardError(f"target worktree {worktree} does not exist")
    actual = git_rev_parse(worktree, "HEAD")
    requested = actual if args.head_ref == "HEAD" else git_rev_parse(worktree, args.head_ref)
    if actual != requested:
        raise GuardError(f"refusing check: target checkout HEAD ({actual}) != --head-ref ({requested})")
    checked_contract = (run["contract_sha256"], run["base_sha"])
    verification = {**_verification_options(args), "git_repo": worktree}
    check_shards = sorted(shards) if args.all_shards else [args.shard]
    commands = []
    desktop_shards = set()
    for shard_id in check_shards:
        shard = shards.get(shard_id)
        if shard is None:
            raise IllegalTransitionError(f"unknown shard {shard_id!r}")
        if shard["status"] not in ("in_progress", "retrying", "passed"):
            raise IllegalTransitionError(
                f"check requires shard {shard_id!r} to be started first (current status={shard['status']!r})"
            )
        if args.all_shards and len(shards) > 1:
            if not shard.get("has_passed_individually"):
                raise IllegalTransitionError(
                    f"check --all-shards requires shard {shard_id!r} to pass individually first "
                    f"(current status={shard['status']!r})"
                )
            green = shard.get("last_green_sha")
            if green and not git_is_ancestor(worktree, green, requested):
                raise GuardError(
                    f"shard {shard_id!r} last_green_sha {green[:8]} is not an ancestor "
                    f"of integration HEAD {requested[:8]}"
                )
        frozen_shard = contract["shards"][shard_id]
        if desktop_scope(frozen_shard["allowed_paths"]):
            require_desktop_check(shard_id, frozen_shard, run_id=args.run_id, revision=contract["contract_revision"])
            desktop_shards.add(shard_id)
        commands.extend((shard_id, cmd) for cmd in frozen_shard["checks"])

    run_shadow("integrity", lambda: advise_test_integrity(worktree, run["base_sha"], requested, now=utc_now()))
    with TemporaryDirectory(prefix="autoloop-tooling-") as temp:
        snapshot = Path(temp)
        tooling = materialize_tooling(repo, snapshot, run, contract, checking_shard=args.shard)
        if args.verification_evidence is not None:
            def shadow_tooling() -> dict[str, Any]:
                from autoloop.verification import ToolingSource, tooling_sources_digest

                return {"checked_tooling_digest": tooling_sources_digest(tuple(
                    ToolingSource(path.relative_to(snapshot).as_posix(), hashlib.sha256(path.read_bytes()).hexdigest())
                    for path in snapshot.rglob("*") if path.is_file()
                ))}
            verification.update(run_shadow("verification tooling", shadow_tooling))
        steps: dict[str, float] = {}
        passed = False
        stage = "verify-untampered"
        try:
            verified = verify_with_trusted_tooling(
                snapshot, worktree, repo, args.run_id, shard_id=args.shard, base_ref=args.base_ref, head_sha=requested,
                lint_base_sha=run["base_sha"], uses_stack_contract=contract.get("stack") is not None,
            )
            head = verified["head_sha"]
            if not git_is_ancestor(worktree, run["base_sha"], head):
                merge_tree = git_merge_tree(worktree, run["base_sha"], head)
                require_tested_merge_tree(worktree, head, merge_tree)
            stack_contract = decode_stack_contract(contract.get("stack"))
            if stack_contract is not None:
                if verified.get("tree_hash_algorithm") != "stack-v1" or not isinstance(
                    verified.get("checkpoint_inventory"), dict
                ):
                    raise GuardError("trusted stack verification did not return stack-v1 evidence")
                tooling["tree_hash_algorithm"] = "stack-v1"
                tooling["checkpoint_inventory"] = verified["checkpoint_inventory"]
            tooling["static_lint"] = verified["static_lint"]
            stage = "check"
            if desktop_shards and args.skip_fast_check:
                policy_globs = load_config(snapshot).get("critical_policy_globs") or []
                require_desktop_fast_check(
                    skip=True, integrated=args.all_shards,
                    changed_paths=(verified["lint_scope"] or {}).get("changed_paths", []),
                    policy_globs=policy_globs,
                )
            if args.check_cache:
                tooling["fast_check_ran"] = _run_checks_with_cache(
                    repo, worktree, snapshot, commands, steps, args, run, verified, tooling,
                    desktop_shards=frozenset(desktop_shards),
                )
            else:
                tooling["fast_check_ran"] = time_check_commands(
                    snapshot, worktree, commands, steps, skip_fast_check=args.skip_fast_check,
                    lint_scope=verified["lint_scope"], desktop_shards=frozenset(desktop_shards),
                )
            if git_rev_parse(worktree, "HEAD") != head:
                raise GuardError("target checkout HEAD moved during check; run check again")
            assert_clean_worktree_for_check(worktree, run_id=args.run_id)
            passed = True
        except (GuardError, OSError) as exc:
            check_name, output = (exc.check_name, exc.output) if isinstance(exc, CheckCommandError) else (stage, str(exc))
            record_check_failure(
                repo, args.run_id, shard_id=args.shard, head_sha=requested, check_name=check_name,
                output=output, checked_contract=checked_contract,
            )
            raise
        finally:
            if steps:
                previous = record_check_timings(
                    repo, args.run_id, scope="all-shards" if args.all_shards else f"shard:{args.shard}",
                    head_sha=requested, steps=steps, passed=passed,
                )
                warn_slow_checks(steps, previous)

    code_hash = verified["code_tree_sha256"]
    evidence = {"head_sha": head, "code_tree_sha256": code_hash, "checked_contract": checked_contract, "tooling": tooling,
                "verification": verification}
    if args.all_shards:
        state = record_all_shards_pass(
            repo, args.run_id, worktree_path=str(worktree), branch_name=git_current_branch(worktree), **evidence,
        )
    else:
        state = record_shard_pass(repo, args.run_id, args.shard, **evidence)
    return {
        "ok": True, "status": state["status"], "code_tree_sha256": code_hash, "head_sha": head,
        "worktree": str(worktree), "tooling": tooling,
    }


def _run_repository_driver(repo: Path, worktree: Path, base_ref: str) -> dict[str, Any]:
    candidate = worktree.resolve()
    head = git_rev_parse(candidate, "HEAD")
    assert_clean_worktree_for_check(candidate)
    base = git_rev_parse(repo, base_ref)
    steps: dict[str, float] = {}
    with TemporaryDirectory(prefix="autoloop-tooling-") as directory:
        snapshot = Path(directory)
        evidence = materialize_tooling(repo, snapshot, {"base_sha": base, "shards": {}}, {}, checking_shard=None)
        time_check_commands(snapshot, candidate, [], steps, skip_fast_check=False, lint_scope=None)
    if git_rev_parse(candidate, "HEAD") != head:
        raise GuardError("target checkout HEAD moved during check; run check again")
    assert_clean_worktree_for_check(candidate)
    return {"ok": True, "head_sha": head, "base_sha": base, "tooling": evidence, "timings": steps}


def _skill_destinations(repo: Path, home: Path | None = None) -> list[tuple[Path, Path]]:
    """Return list of (containment_root, destination_path) for cross-agent skill sync."""
    user_home = home or Path.home()
    return [
        (repo, repo / ".devin/skills/autoloop/SKILL.md"),
        (repo, repo / ".claude/skills/autoloop/SKILL.md"),
        (repo, repo / ".agents/skills/autoloop/SKILL.md"),
        (user_home, user_home / ".claude/skills/autoloop/SKILL.md"),
        (user_home, user_home / ".codex/skills/autoloop/SKILL.md"),
        (user_home, user_home / ".gemini/antigravity/skills/autoloop/SKILL.md"),
        (user_home, user_home / ".agents/skills/autoloop/SKILL.md"),
    ]


def cmd_sync_skill(repo: Path, *, install: bool = False, home: Path | None = None) -> dict[str, Any]:
    source = repo / "tools/autoloop/skill/SKILL.md"
    assert_safe_local_path(repo, source, allow_missing_leaf=False)
    content = source.read_bytes()
    if content.startswith(b"\xef\xbb\xbf") or b"\r" in content:
        raise GuardError(f"{source} must use LF without UTF-8 BOM")

    results: list[dict[str, Any]] = []
    for root, dest in _skill_destinations(repo, home=home):
        safe_dest = assert_safe_local_path(root, dest, allow_missing_leaf=True)
        in_sync = safe_dest.is_file() and safe_dest.read_bytes() == content
        action = "in_sync" if in_sync else ("write" if install else "would_write")
        if install and not in_sync:
            safe_dest.parent.mkdir(parents=True, exist_ok=True)
            safe_dest.write_bytes(content)
        results.append(
            {
                "destination": str(safe_dest),
                "in_sync": in_sync,
                "action": action,
            }
        )
    return {
        "mode": "install" if install else "dry-run",
        "source": str(source),
        "targets": results,
    }


def cmd_bootstrap_repo(repo: Path, *, repo_slug: str | None = None, dry_run: bool = False) -> dict[str, Any]:
    config = load_config(repo)
    labels = [
        ("autoloop", "0E8A16", "PR enrolled in the opt-in /autoloop autonomous workflow"),
        ("allow-rule-edit", "D93F0B", "Owner-authorized edit to critical autoloop policy paths"),
        ("owner-approved", "0E8A16", "Trusted owner review approval after the latest push"),
        ("allow-auto-merge", "5319E7", "Owner-authorized auto-merge after required gates pass"),
    ]
    ruleset_payload = {
        "name": "Autoloop Main Protection",
        "target": "branch",
        "enforcement": "active",
        "conditions": {"ref_name": {"include": [f"refs/heads/{config.get('default_branch', 'main')}"], "exclude": []}},
        "rules": [
            {
                "type": "pull_request",
                "parameters": {
                    "require_code_owner_review": True,
                    "required_approving_review_count": 0,
                    "dismiss_stale_reviews_on_push": True,
                    "require_last_push_approval": False,
                    "required_review_thread_resolution": True,
                },
            },
            {
                "type": "required_status_checks",
                "parameters": {
                    "strict_required_status_checks_policy": True,
                    "required_status_checks": [
                        {"context": "autoloop-preflight", "integration_id": 15368},
                        {"context": "autoloop-candidate-checks", "integration_id": 15368},
                        {"context": "autoloop-integrity", "integration_id": 15368},
                    ],
                },
            },
        ],
    }

    if dry_run:
        return {
            "mode": "dry-run",
            "repo": repo_slug or "(current gh repo)",
            "labels": [{"name": n, "color": c, "description": d} for n, c, d in labels],
            "ruleset": ruleset_payload,
        }

    gh_repo_args = ["--repo", repo_slug] if repo_slug else []
    created_labels: list[str] = []
    for name, color, desc in labels:
        subprocess.run(
            ["gh", "label", "create", name, "--color", color, "--description", desc, "--force", *gh_repo_args],
            cwd=repo,
            check=True,
        )
        created_labels.append(name)

    target_slug = repo_slug
    if not target_slug:
        target_slug = subprocess.check_output(
            ["gh", "repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"],
            cwd=repo,
            text=True,
        ).strip()

    existing_rulesets = json.loads(
        subprocess.check_output(["gh", "api", f"repos/{target_slug}/rulesets"], cwd=repo, text=True)
    )
    existing = next((r for r in existing_rulesets if r.get("name") == ruleset_payload["name"]), None)
    if existing:
        endpoint = f"repos/{target_slug}/rulesets/{existing['id']}"
        method = "PUT"
    else:
        endpoint = f"repos/{target_slug}/rulesets"
        method = "POST"
    proc = subprocess.run(
        ["gh", "api", "--method", method, endpoint, "--input", "-"],
        cwd=repo,
        input=json.dumps(ruleset_payload),
        text=True,
        capture_output=True,
        check=True,
    )
    return {
        "mode": "applied",
        "repo": target_slug,
        "labels": created_labels,
        "ruleset_response": json.loads(proc.stdout) if proc.stdout.strip() else {},
    }


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="autoloop", description="Opt-in autonomous workflow loop CLI (V3)")
    parser.add_argument("--repo", type=Path, help="Repository root path")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("profile", add_help=False, help="Profile existing local agent usage")

    p_review_next = sub.add_parser("review-next", help="Print the advisory next review action")
    p_review_next.add_argument("--run-id", required=True)

    p_proof = sub.add_parser("red-proof", add_help=False, help="Deferred until issue #22")
    p_proof.add_argument("--run-id")
    p_proof.add_argument("--finding-id")
    p_proof.add_argument("--bound-tree-digest")
    p_proof.add_argument("--head-ref", default="HEAD")
    p_proof.add_argument("--mode")
    p_proof.add_argument("--expected-diagnostic")
    for name in ("old-gate", "new-gate", "counterexample", "control", "output-dir"):
        p_proof.add_argument(f"--{name}", type=Path)
    p_proof.add_argument("--timeout-seconds", type=float, default=5.0)

    # init
    p_init = sub.add_parser("init", help="Initialize a new /autoloop run in draft state")
    p_init.add_argument("--run-id", required=True)
    p_init.add_argument("--goal", required=True)
    p_init.add_argument("--issue", type=int, default=None)
    p_init.add_argument("--pr", type=int, default=None)
    p_init.add_argument("--base-branch", help="Target branch (defaults to the repository configuration)")
    p_init.add_argument("--base-sha", default=None)
    p_init.add_argument("--merge-mode", choices=("human", "auto"), default="human")
    p_init.add_argument("--no-cloud-review", action="store_true")
    p_init.add_argument("--no-deep-review", action="store_true")
    p_init.add_argument("--models-json", default="{}")
    p_init.add_argument("--paths", action="append", default=[], help="Tentative shard glob for lesson lookup; repeatable")

    # complete-grill
    p_grill = sub.add_parser("complete-grill", help="Record grill interview outcome and shard boundaries")
    p_grill.add_argument("--run-id", required=True)
    p_grill.add_argument("--summary", required=True)
    p_grill.add_argument("--shard", action="append", required=True, help="shard_id=glob1,glob2")
    p_grill.add_argument("--allowed-path", action="append", default=[])
    p_grill.add_argument("--allow-policy-path", action="append", default=[])
    p_grill.add_argument("--shard-check", action="append", default=[], help="shard_id=command")
    p_grill.add_argument("--shard-runner", action="append", default=[], help=f"shard_id=runner ({', '.join(SHARD_RUNNERS)})")
    p_grill.add_argument("--models-json", default=None)
    p_grill.add_argument("--no-cloud-review", action="store_true")
    p_grill.add_argument("--no-deep-review", action="store_true")

    # lock
    p_lock = sub.add_parser("lock", help="Freeze FrozenContractV1 and transition grilled -> locked")
    p_lock.add_argument("--run-id", required=True)
    p_lock.add_argument("--base-sha", default=None)
    p_lock.add_argument("--pr", type=int, default=None)
    p_lock.add_argument("--require-delegation-receipts", action="store_true",
                        help="Freeze the owner opt-in for delegation receipts")
    p_lock.add_argument("--verification-key", type=Path, help="OpenSSH Ed25519 verification public key to freeze")
    p_lock.add_argument("--verification-mode", choices=("shadow", "enforce"), default=None,
                        help="Enforcement is deferred to issue #22")
    p_lock.add_argument("--stack-parent-pr", type=int)
    p_lock.add_argument("--stack-parent-sha")
    p_lock.add_argument("--stack-parent-run")
    p_lock.add_argument("--stack-final-target")

    # bind-pr
    p_bind = sub.add_parser("bind-pr", help="Bind PR number into FrozenContractV1 and bump contract_revision")
    p_bind.add_argument("--run-id", required=True)
    p_bind.add_argument("--pr", type=int, required=True)

    # refresh-base
    p_rbase = sub.add_parser("refresh-base", help="Rebind run to an advanced base SHA and reopen shards for recheck")
    p_rbase.add_argument("--run-id", required=True)
    p_rbase.add_argument("--new-base-sha", required=True)
    p_rbase.add_argument("--new-base-branch")
    p_rbase.add_argument("--stack", action="store_true", help="Use the ADR 0010 stack-aware refresh planner")
    p_rbase.add_argument("--push", action="store_true", help="Push the refreshed published head with force-with-lease")

    # publish-contract
    p_pub = sub.add_parser("publish-contract", help="Emit FrozenContractV1 markdown comment for GitHub Issue")
    p_pub.add_argument("--run-id", required=True)

    # start-shard
    p_start = sub.add_parser("start-shard", help="Start a locked shard (supports concurrent multi-shard runs)")
    p_start.add_argument("--run-id", required=True)
    p_start.add_argument("--shard", required=True)
    p_start.add_argument("--worktree", default=None)
    p_start.add_argument("--last-green-sha", default=None)
    p_start.add_argument("--delegation-reservation", type=Path, help="Optional shadow reservation metadata JSON")
    p_start.add_argument("--admission-reservation", type=Path, help="Report the budget admission deferral (issue #22)")
    p_start.add_argument("--repo-id", help="Stable broker repository ID for a checkout without an origin")

    p_delegation = sub.add_parser("delegation", help="Record a delegation in the shadow receipts broker")
    p_delegation.add_argument("--repo-id", help="Stable repository ID for a checkout without an origin")
    delegation = p_delegation.add_subparsers(dest="action", required=True)
    reserve = delegation.add_parser("reserve")
    reserve.add_argument("--run-id", required=True)
    reserve.add_argument("--shard", required=True)
    reserve.add_argument("--worktree", type=Path)
    reserve.add_argument("--payload", type=Path, required=True, help="Delegation metadata JSON")
    delegation.add_parser("status").add_argument("request_id")
    for action in ("begin-dispatch", "attach", "settle", "quarantine", "revoke"):
        event = delegation.add_parser(action)
        event.add_argument("reservation_id")
        if action == "attach":
            event.add_argument("task_id")
        elif action == "settle":
            event.add_argument("--payload", type=Path, required=True, help="Settlement metadata JSON")
        elif action == "quarantine":
            event.add_argument("--no-dispatch-evidence-id")
        elif action == "revoke":
            event.add_argument("--reason", required=True)

    p_admission = sub.add_parser("admission", help="Budget admission is deferred to issue #22")
    p_admission.add_argument("--repo-id", help="Stable repository ID for a checkout without an origin")
    admission = p_admission.add_subparsers(dest="action", required=True)
    budget = admission.add_parser("reserve")
    budget.add_argument("--run-id", required=True)
    budget.add_argument("--shard", required=True)
    budget.add_argument("--payload", type=Path, required=True, help="Request, enforced bounds and expiry JSON")
    admission.add_parser("status")
    for action in ("register-campaign", "register-run", "begin-dispatch", "attach", "settle"):
        event = admission.add_parser(action)
        if action in ("begin-dispatch", "attach", "settle"):
            event.add_argument("reservation_id")
        if action == "attach":
            event.add_argument("task_id")
        if action in ("register-campaign", "register-run", "settle"):
            event.add_argument("--payload", type=Path, required=True)

    # retry-shard
    p_retry = sub.add_parser("retry-shard", help="Record a failed shard attempt with safe rollback guard")
    p_retry.add_argument("--run-id", required=True)
    p_retry.add_argument("--shard", required=True)
    p_retry.add_argument("--check-name", required=True)
    p_retry.add_argument("--error-output", required=True)
    p_retry.add_argument("--worktree", type=Path, default=None)
    p_retry.add_argument("--integrated", action="store_true", help="Record a failure on the integration checkout")
    rollback = p_retry.add_mutually_exclusive_group()
    rollback.add_argument("--rollback", action="store_true", help="Restore the last green tree at the retry limit")
    rollback.add_argument("--no-rollback", action="store_true", help="Record the failure only (default)")

    # verify-untampered
    p_vu = sub.add_parser("verify-untampered", help="Verify local branch/shard against FrozenContractV1")
    p_vu.add_argument("--run-id", required=True)
    p_vu.add_argument("--shard", default=None)
    p_vu.add_argument("--base-ref", default=None)
    p_vu.add_argument("--head-ref", default="HEAD")
    p_vu.add_argument("--main-ref", default="origin/main")
    p_vu.add_argument("--worktree", type=Path, default=None)

    # verify-pr-integrity
    p_vpi = sub.add_parser("verify-pr-integrity", help="CI trusted PR integrity check (read-only over Git blobs)")
    p_vpi.add_argument("--event-path", type=Path, default=None)
    p_vpi.add_argument("--repo-slug", "--repo-name", dest="repo_slug", default=None)
    p_vpi.add_argument("--base-sha", default=None)
    p_vpi.add_argument("--head-sha", default=None)
    p_vpi.add_argument("--pr-number", type=int, default=None)
    p_vpi.add_argument("--pr-author", default=None)
    p_vpi.add_argument("--pr-body", default=None)
    p_vpi.add_argument("--label", action="append", default=[])
    p_vpi.add_argument("--main-ref", default="origin/main")
    p_vpi.add_argument("--base-branch", default=None)
    p_vpi.add_argument("--mode", choices=("preflight", "finalize"), default="finalize")
    p_vpi.add_argument("--candidate-checks-result", default=None)
    p_vpi.add_argument("--trusted-shard-results-b64", default=None)
    p_vpi.add_argument("--github-output", type=Path, default=None)
    p_vpi.add_argument("--offline", action="store_true")
    p_vpi.add_argument(
        "--publish-status-context",
        default=None,
        help="Publish a same-name commit status after the finalize-time live PR recheck",
    )
    p_vpi.add_argument("--shadow-verification", action="store_true", help="Print the advisory Phase 2 decision")
    p_vpi.add_argument("--verification-evidence", type=Path, help="Offline signed coordinator evidence JSON")

    # recover-status-latch
    p_recover = sub.add_parser(
        "recover-status-latch",
        help="Trusted workflow_run recovery for a verified autoloop integrity commit status",
    )
    p_recover.add_argument("--repo-slug", "--repo-name", dest="repo_slug", required=True)
    p_recover.add_argument("--run-id", type=int, required=True)
    p_recover.add_argument("--head-sha", required=True)
    p_recover.add_argument("--context", default="autoloop-integrity")
    p_recover.add_argument("--trusted-workflow-ref", required=True)
    p_recover.add_argument("--event-path", type=Path, default=None)
    for gate in ("integrated", "finalize"):
        p_vpi.add_argument(f"--legacy-{gate}-result", choices=("success", "failure", "skipped", "cancelled"),
                           help="Trusted CI step result for shadow comparison")

    # code-hash
    p_hash = sub.add_parser("code-hash", help="Compute a trusted legacy or ADR 0010 stack code-tree hash")
    p_hash.add_argument("--algorithm", choices=("legacy", "stack-v1"), required=True)
    p_hash.add_argument("--run-id", required=True)
    p_hash.add_argument("--rev", required=True)
    p_hash.add_argument("--trusted-target-sha", default=None)
    p_hash.add_argument("--pinned-parent-sha", default=None)
    p_hash.add_argument("--pinned-parent-run-id", default=None)
    p_hash.add_argument("--scope-anchor-sha", default=None)

    # lease
    p_lease = sub.add_parser("lease", help="Acquire, renew, or release a cross-platform resource lease")
    p_lease.add_argument("action", choices=("acquire", "renew", "release", "status"))
    p_lease.add_argument("--resource", required=True)
    p_lease.add_argument("--compose-project", help="Compose project for a Docker stack lease")
    p_lease.add_argument("--docker-host", help="Canonical Docker endpoint for a stack lease (default: local)")
    p_lease.add_argument("--owner")
    p_lease.add_argument("--ttl", type=float, default=300.0)
    p_lease.add_argument("--holder-pid", type=int, default=None)
    p_lease.add_argument("--token", default=None)
    p_lease.add_argument("--purpose", choices=("perf", "timing", "functional"),
                         help="Required as perf or timing when acquiring khitmee-perf")
    p_lease.add_argument(
        "--receipt-generation",
        help="Require an exact acquisition generation and print a credential-free release receipt",
    )

    # lint
    p_lint = sub.add_parser("lint", help="Run full-tree static rules from .autoloop/rules/*.py")
    p_lint.add_argument("--tree", default=None, help="Optional Git tree-ish to lint pure blobs")

    # check
    p_check = sub.add_parser("check", help="Run local lint + untampered verification and record shard pass")
    p_check.add_argument("--run-id", required=True)
    p_check.add_argument("--shard", default=None)
    p_check.add_argument(
        "--all-shards", action="store_true",
        help="Merge each active shard's last_green_sha into the integration branch first. "
             "Then check verifies ancestry and gates the integrated tree.",
    )
    p_check.add_argument("--base-ref", "--base-sha", dest="base_ref", default=None)
    p_check.add_argument("--head-ref", default="HEAD")
    p_check.add_argument("--worktree", type=Path, default=None)
    p_check.add_argument("--skip-fast-check", action="store_true")
    p_check.add_argument("--check-cache", action="store_true", help="Check caching is deferred to issue #22")
    _add_verification_options(p_check)
    p_doctor = sub.add_parser("doctor", help="Inspect local prerequisites and configured repository diagnostics")
    p_driver = sub.add_parser("check-driver", help="Run the trusted base repository's verification driver against a checkout")
    p_driver.add_argument("--worktree", type=Path, required=True)
    p_driver.add_argument("--base-sha", default="HEAD")
    p_doctor.add_argument("--pr", type=int, default=None, help="Run read-only ADR 0010 PR mergeability preflight")
    p_doctor.add_argument("--stage", choices=tuple(stage.value for stage in FindingStage), default=FindingStage.PRE_REVIEW.value)
    p_doctor.add_argument("--json", action="store_true", help="Render doctor findings as stable JSON")
    p_doctor.add_argument("--run-id", default=None, help="Run checkpoint to use for stack/base evidence")

    # log-dead-end
    p_dead = sub.add_parser("log-dead-end", help="Record a dead-end hypothesis and outcome")
    p_dead.add_argument("--run-id", required=True)
    p_dead.add_argument("--shard", required=True)
    p_dead.add_argument("--signature", default=None)
    p_dead.add_argument("--hypothesis", required=True)
    p_dead.add_argument("--outcome", required=True)

    p_lesson = sub.add_parser("record-lesson", help="Save a reusable lesson")
    p_lesson.add_argument("--run-id", required=True)
    p_lesson.add_argument("--kind", choices=LESSON_KINDS, required=True)
    p_lesson.add_argument("--summary", required=True)
    p_lesson.add_argument("--evidence", required=True)
    p_lesson.add_argument("--applies-to", action="append", required=True, help="Path glob; repeatable")
    p_lesson.add_argument("--theme", default="", help="Canonical theme key, e.g. sale-idempotency")
    p_lesson.add_argument("--invariant", default="", help="One sentence: what must always hold")

    p_lessons = sub.add_parser("lessons", help="List lessons whose globs overlap the supplied paths")
    p_lessons.add_argument("--paths", action="append", default=[], help="Path glob; repeatable")
    p_lessons.add_argument("--all", action="store_true", help="Include superseded and retired lessons")
    p_lessons.add_argument("--unguarded", action="store_true", help="Only lessons without a proven guard")

    p_brief = sub.add_parser("brief", help="Print a ranked MUST FOLLOW block for a worker brief")
    p_brief.add_argument("--paths", action="append", required=True, help="Worker path glob; repeatable")
    p_brief.add_argument("--max", type=int, default=DEFAULT_BRIEF_LIMIT,
                         help=f"Maximum matching lessons to include (default: {DEFAULT_BRIEF_LIMIT})")

    # --- learning: consolidation (ADR 0012 §2) ---
    p_consolidate = sub.add_parser("consolidate-lessons", help="Plan or apply lesson consolidation")
    consolidate_mode = p_consolidate.add_mutually_exclusive_group(required=True)
    consolidate_mode.add_argument("--plan", type=Path, help="Write a consolidation plan JSON to this path")
    consolidate_mode.add_argument("--apply", type=Path, help="Apply a reviewed consolidation plan JSON")
    consolidate_mode.add_argument("--due", action="store_true", help="Report whether consolidation is due")

    # --- learning: guards (ADR 0012 §3) ---
    p_gplan = sub.add_parser("guard-plan", help="Propose the strongest feasible guard type for a lesson")
    p_gplan.add_argument("--lesson", required=True, help="Lesson id (L-...) or file name")
    p_gattach = sub.add_parser("guard-attach", help="Attach a guard to a lesson and verify its red proof")
    p_gattach.add_argument("--lesson", required=True)
    p_gattach.add_argument("--type", required=True, choices=GUARD_TYPES)
    p_gattach.add_argument("--ref", default="", help="static_rule: <module>::<rule id>; tests: <file>::<Case.test>; laws: canary JSON path; model_check: spec name")
    p_gattach.add_argument("--why-not", default="", help="Required for type none")
    p_gattach.add_argument("--run", action="store_true", help="Execute and record law canaries")
    p_gverify = sub.add_parser("guard-verify", help="Re-run every recorded guard proof")
    p_gverify.add_argument("--lesson", default=None)
    p_gverify.add_argument("--run", action="store_true", help="Replay archived law canaries")
    p_gverify.add_argument("--probe-seed", type=int, help="Explore the same canaries with an additional seed")

    p_attempt = sub.add_parser("record-attempt", help="Append a delegated attempt to the external routing log")
    p_attempt.add_argument("--log", type=Path)
    for field in (*REQUIRED_FIELDS, *OPTIONAL_FIELDS):
        options = {"required": field in REQUIRED_FIELDS}
        if field == "attempt":
            options["type"] = int
        elif field in NUMBER_FIELDS:
            options["type"] = float
        elif field == "checks_passed":
            options["choices"] = ("true", "false")
        p_attempt.add_argument("--" + field.replace("_", "-"), **options)
    p_routes = sub.add_parser("routing-report", help="Summarize acceptance, latency, and spend by route")
    p_routes.add_argument("--log", type=Path)

    # request-contract-change
    p_rc = sub.add_parser("request-contract-change", help="Request FrozenContractV1 amendment")
    p_rc.add_argument("--run-id", required=True)
    p_rc.add_argument("--shard")
    p_rc.add_argument("--stack-parent-pr", type=int)
    p_rc.add_argument("--stack-parent-sha")
    p_rc.add_argument("--stack-parent-run")
    p_rc.add_argument("--stack-final-target")
    p_rc.add_argument("--reason", required=True)
    p_rc.add_argument("--proposed-path", action="append", default=[])
    p_rc.add_argument("--drop", action="store_true", help="Request removal of an unused shard")

    # apply-replan
    p_replan = sub.add_parser("apply-replan", help="Apply a bounded replan after worker strikes")
    p_replan.add_argument("--run-id", required=True)
    p_replan.add_argument("--plan-summary", required=True)
    p_replan.add_argument("--shard", default=None)

    # resolve-contract-change
    p_res_cc = sub.add_parser("resolve-contract-change", help="Approve or reject pending contract amendments")
    p_res_cc.add_argument("--run-id", required=True)
    p_res_cc.add_argument("--decision", choices=("approve", "reject"), required=True)
    p_res_cc.add_argument("--add-shard-paths", action="append", default=[], help="shard_id=glob1,glob2")
    p_res_cc.add_argument("--allow-policy-path", action="append", default=[])
    p_res_cc.add_argument("--shard-check", action="append", default=[], help="shard_id=command")
    p_res_cc.add_argument("--shard-runner", action="append", default=[], help=f"shard_id=runner ({', '.join(SHARD_RUNNERS)})")
    p_res_cc.add_argument("--new-base-sha", default=None)
    p_res_cc.add_argument("--new-base-branch")

    # human-resolve
    p_hr = sub.add_parser("human-resolve", help="Resume or terminate a blocked_human run")
    p_hr.add_argument("--run-id", required=True)
    p_hr.add_argument("--action", choices=("resume", "terminate"), required=True)
    p_hr.add_argument("--note", default="")
    p_hr.add_argument("--shard", default=None)

    # submit-for-review
    p_sub = sub.add_parser("submit-for-review", help="Submit a gate_passed run for review (or direct zero-reviewer route)")
    p_sub.add_argument("--run-id", required=True)
    _add_verification_options(p_sub)

    p_finding = sub.add_parser("record-finding", help="Register a confirmed finding from any source")
    for flag in ("run-id", "finding-id", "summary", "evidence"):
        p_finding.add_argument("--" + flag, required=True)
    p_finding.add_argument("--severity", choices=FINDING_SEVERITIES, required=True)
    p_finding.add_argument("--source", choices=FINDING_SOURCES, required=True)
    p_finding.add_argument("--shard", help="Active shard associated with the finding")
    p_finding.add_argument("--fixed-by", help="Commit containing an already implemented fix")

    # resolve-finding
    p_rf = sub.add_parser("resolve-finding", help="Mark an open finding as fixed_pending_review")
    p_rf.add_argument("--run-id", required=True)
    p_rf.add_argument("--finding-id", required=True)
    p_rf.add_argument("--fix-summary", required=True)

    # record-review
    p_rev = sub.add_parser("record-review", help="Record cloud or deep review pass/reject outcome")
    p_rev.add_argument("--run-id", required=True)
    p_rev.add_argument("--stage", choices=("cloud", "deep"), required=True)
    p_rev.add_argument("--verdict", choices=("pass", "reject"), required=True)
    p_rev.add_argument("--reviewer", required=True)
    p_rev.add_argument("--code-tree-sha256", default=None)
    p_rev.add_argument("--findings-json", default=None)
    p_rev.add_argument("--oracle-mismatch", action="append", default=[], help="Reviewed mismatch ID; repeatable")
    _add_verification_options(p_rev)

    p_oracle = sub.add_parser("record-oracle-mismatch", help="Register a deliberate divergence from a reference oracle")
    for flag in ("run-id", "shard", "upstream-ref", "summary", "why-ours-is-correct", "test"):
        p_oracle.add_argument("--" + flag, required=True)

    # record-safeguard
    p_sg = sub.add_parser("record-safeguard", help="Record safeguard for a closed_needs_safeguard finding")
    p_sg.add_argument("--run-id", required=True)
    p_sg.add_argument("--finding-id", required=True)
    p_sg.add_argument(
        "--layer",
        choices=SAFEGUARD_LAYERS,
        required=True,
    )
    p_sg.add_argument("--artifact", required=True)
    p_sg.add_argument("--summary", required=True)
    p_sg.add_argument("--rule-id", help="Registered static rule ID (defaults to the finding ID)")
    p_sg.add_argument("--why-not-static", default=None)
    p_sg.add_argument("--lesson-id", default=None, help="Attach this safeguard as a proven guard on a lesson (ADR 0012)")
    _add_verification_options(p_sg)

    # resume
    p_resume = sub.add_parser("resume", help="Inspect current run state and next legal actions")
    p_resume.add_argument("--run-id", required=True)

    # sync-skill
    p_sync = sub.add_parser("sync-skill", help="Preview (default --dry-run) or install cross-agent SKILL.md copies")
    p_sync.add_argument("--dry-run", action="store_true", help="Default mode: preview target paths without writing")
    p_sync.add_argument("--install", action="store_true", help="Write synced SKILL.md copies to all targets")

    # bootstrap-repo
    p_boot = sub.add_parser("bootstrap-repo", help="Provision GitHub labels and main branch ruleset")
    p_boot.add_argument("--repo-slug", default=None)
    p_boot.add_argument("--dry-run", action="store_true")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    command_line = list(sys.argv[1:] if argv is None else argv)
    args, remaining = parser.parse_known_args(command_line)

    try:
        cmd = args.command
        refuse_enforcement(getattr(args, "verification_mode", None))
        if getattr(args, "check_cache", False):
            require_phase2b("Check caching")
        if cmd == "red-proof":
            require_phase2b("Red proof")
        if cmd == "admission":
            require_phase2b("Admission")
        if remaining and cmd != "profile":
            parser.error(f"unrecognized arguments: {' '.join(remaining)}")
        repo: Path = (args.repo if args.repo is not None else _default_repo()).resolve()
        if run_id := getattr(args, "run_id", None):
            refuse_local_enforcement(repo, run_id)
        if cmd == "profile":
            from autoloop.profile.__main__ import main as profile_main

            return profile_main(remaining)
        elif cmd == "review-next":
            from autoloop.supervision import import_run_state, next_action

            state = load_run(repo, args.run_id)
            imported = import_run_state(state)
            shards = tuple(state.get("shards", {}).values())
            hashes = {shard.get("passed_code_tree_sha256") for shard in shards}
            checks_valid = (
                len(hashes) == 1 and None not in hashes
                and all(shard["status"] == "passed" for shard in shards)
                and not state.get("pending_contract_amendments")
            )
            contract = {**(state.get("review_supervision") or {}), "checks_valid": checks_valid}
            action = next_action(imported.findings, imported.history, state.get("review_budget"), contract)
            _emit(action.to_dict())
        elif cmd == "red-proof":
            from autoloop.proofs import (
                ProofMode,
                ProofVerdict,
                RedProofSpec,
                run_red_proof,
                write_proof_record,
            )

            load_run(repo, args.run_id)
            actual_tree = compute_code_tree_sha256(repo, args.head_ref, run_id=args.run_id)
            proof = run_red_proof(RedProofSpec(
                finding_id=args.finding_id, bound_tree_digest=args.bound_tree_digest, actual_tree_digest=actual_tree,
                mode=ProofMode(args.mode), expected_diagnostic=args.expected_diagnostic,
                old_gate=args.old_gate, new_gate=args.new_gate, counterexample=args.counterexample,
                control=args.control, timeout_seconds=args.timeout_seconds,
            ))
            result = proof.to_dict()
            if args.output_dir is not None:
                result["record_path"] = str(write_proof_record(proof, args.output_dir))
            _emit(result)
            return EXIT_OK if proof.verdict is ProofVerdict.PASS else EXIT_ERROR
        elif cmd == "init":
            lessons = matching_lessons(repo, args.paths)
            models = json.loads(args.models_json) if args.models_json else {}
            config = load_config(repo) if (repo / ".autoloop/config.json").is_file() else {}
            base_branch = args.base_branch or config.get("default_branch") or "main"
            res = init_run(
                repo,
                args.run_id,
                args.goal,
                issue_number=args.issue,
                pr_number=args.pr,
                base_branch=base_branch,
                base_sha=args.base_sha,
                merge_mode=args.merge_mode,
                cloud_review=not args.no_cloud_review,
                deep_review=not args.no_deep_review,
                models=models,
            )
            _emit({**res, "lessons": lessons})
        elif cmd == "complete-grill":
            shards = _parse_shard_specs(args.shard)
            lessons = matching_lessons(repo, [path for paths in shards.values() for path in paths])
            shard_checks = _parse_shard_checks(args.shard_check) if args.shard_check else None
            models = json.loads(args.models_json) if args.models_json is not None else None
            res = complete_grill(
                repo,
                args.run_id,
                summary=args.summary,
                shards=shards,
                allowed_paths=args.allowed_path,
                allow_policy_paths=args.allow_policy_path,
                shard_checks=shard_checks,
                shard_runners=_parse_shard_runners(args.shard_runner),
                models=models,
                cloud_review=False if args.no_cloud_review else None,
                deep_review=False if args.no_deep_review else None,
            )
            _emit({**res, "lessons": lessons})
        elif cmd == "lock":
            _emit(lock_run(repo, args.run_id, base_sha=args.base_sha, pr_number=args.pr,
                           require_delegation_receipts=args.require_delegation_receipts,
                           verification_key=read_verification_key(args.verification_key) if args.verification_key else None,
                           verification_mode=args.verification_mode,
                           stack=_stack_opt_in_payload(repo, args.run_id, args)))
        elif cmd == "bind-pr":
            _emit(bind_pr(repo, args.run_id, pr_number=args.pr))
        elif cmd == "refresh-base":
            if args.stack:
                _emit(_refresh_base_stack(repo, args))
            else:
                _emit(refresh_base(repo, args.run_id, new_base_sha=args.new_base_sha, new_base_branch=args.new_base_branch))
        elif cmd == "publish-contract":
            _emit(publish_contract(repo, args.run_id))
        elif cmd == "start-shard":
            result = start_shard(
                repo, args.run_id, args.shard, worktree_path=args.worktree, last_green_sha=args.last_green_sha,
            )
            if args.delegation_reservation is not None:
                def advise_delegation() -> dict[str, Any]:
                    broker = _open_broker(repo, args.repo_id)
                    receipt = _reserve_delegation(
                        repo, broker, args.run_id, args.shard, None, _read_object(args.delegation_reservation),
                    )
                    return json.loads(json.dumps(receipt))

                result["shadow_delegation"] = run_shadow("delegation reservation", advise_delegation)
            if args.admission_reservation is not None:
                result["shadow_admission"] = run_shadow("admission", _advise_admission)
            _emit(result)
        elif cmd == "delegation":
            _emit(_delegation_command(repo, args))
        elif cmd == "admission":
            _emit(_admission_command(repo, args))
        elif cmd == "retry-shard":
            _emit(
                retry_shard(
                    repo,
                    args.run_id,
                    args.shard,
                    check_name=args.check_name,
                    error_output=args.error_output,
                    worktree=args.worktree,
                    integrated=args.integrated,
                    rollback=args.rollback,
                )
            )
        elif cmd == "verify-untampered":
            target_wt = args.worktree.resolve() if args.worktree is not None else None
            if target_wt is None and args.shard:
                run_data = load_run(repo, args.run_id)
                wt_str = ((run_data.get("shards") or {}).get(args.shard) or {}).get("worktree_path")
                if wt_str:
                    target_wt = Path(wt_str).resolve()
            _emit(
                verify_untampered(
                    repo,
                    args.run_id,
                    shard_id=args.shard,
                    base_ref=args.base_ref,
                    head_ref=args.head_ref,
                    main_ref=args.main_ref,
                    git_repo=target_wt,
                )
            )
        elif cmd == "recover-status-latch":
            client = _github_client_factory(args.repo_slug)
            _emit(
                recover_integrity_status(
                    client,
                    run_id=args.run_id,
                    head_sha=args.head_sha,
                    context=args.context,
                    trusted_workflow_ref=args.trusted_workflow_ref,
                    event_path=args.event_path,
                )
            )
        elif cmd == "verify-pr-integrity":
            base_sha = args.base_sha
            head_sha = args.head_sha
            pr_number = args.pr_number
            pr_author = args.pr_author
            pr_body = args.pr_body
            base_branch = args.base_branch
            labels = list(args.label or [])
            repo_slug = args.repo_slug
            pr_head_repo_slug = None
            pr_head_is_fork = False

            if args.event_path is not None:
                event = json.loads(args.event_path.read_text(encoding="utf-8"))
                pr = event.get("pull_request") or {}
                base_sha = base_sha or (pr.get("base") or {}).get("sha")
                base_branch = base_branch or (pr.get("base") or {}).get("ref")
                head_sha = head_sha or (pr.get("head") or {}).get("sha")
                pr_head_repo = (pr.get("head") or {}).get("repo") or {}
                pr_head_repo_slug = pr_head_repo.get("full_name")
                pr_head_is_fork = pr_head_repo.get("fork") is True
                pr_number = pr_number or pr.get("number")
                pr_author = pr_author or (pr.get("user") or {}).get("login")
                if pr_body is None:
                    pr_body = pr.get("body") or ""
                if not labels:
                    labels = [lb["name"] for lb in (pr.get("labels") or []) if isinstance(lb, dict) and lb.get("name")]
                repo_slug = repo_slug or (event.get("repository") or {}).get("full_name")

            if not (base_sha and head_sha and pr_number and pr_author):
                raise GuardError("verify-pr-integrity requires base_sha, head_sha, pr_number, and pr_author")

            trusted_shard_results: dict[str, str] | None = None
            if args.trusted_shard_results_b64:
                try:
                    decoded = json.loads(base64.b64decode(args.trusted_shard_results_b64).decode("utf-8"))
                except Exception as exc:
                    raise GuardError(f"invalid --trusted-shard-results-b64 payload: {exc}") from exc
                if not isinstance(decoded, dict):
                    raise GuardError("--trusted-shard-results-b64 must decode to a JSON object")
                trusted_shard_results = {str(k): str(v) for k, v in decoded.items()}

            client = None
            if not args.offline and repo_slug:
                client = _github_client_factory(repo_slug)

            legacy_outcomes = {
                obligation: outcome == "success"
                for obligation, outcome in (
                    ("integrated", args.legacy_integrated_result),
                    ("merge_eligibility", args.legacy_finalize_result),
                )
                if outcome in ("success", "failure")
            }
            integrated_output = os.environ.get("AUTOLOOP_LEGACY_INTEGRATED_OUTPUT")

            def report_legacy_integration(ok: bool) -> None:
                with Path(integrated_output).open("a", encoding="utf-8", newline="\n") as output:
                    output.write("legacy_integrated_result=success\n" if ok else "legacy_integrated_result=failure\n")

            def collect_verify_parent_landing(stack_contract: Any, target_sha: str) -> Any:
                assert client is not None
                return _collect_parent_landing(client, repo, stack_contract, target_sha=target_sha)

            publish_status_reporter = None
            same_repository_pr = (
                not pr_head_is_fork
                and (
                    not pr_head_repo_slug
                    or not repo_slug
                    or str(pr_head_repo_slug).lower() == str(repo_slug).lower()
                )
            )
            if args.publish_status_context:
                if args.mode != "finalize":
                    raise GuardError("--publish-status-context is only valid in finalize mode")
                if client is None:
                    raise GuardError("--publish-status-context requires a live GitHub client")
                if same_repository_pr:
                    publish_status_reporter = CommitStatusReporter(
                        client,
                        head_sha=str(head_sha),
                        context=str(args.publish_status_context),
                        run_id=os.environ.get("GITHUB_RUN_ID"),
                    )

            result = verify_pr_integrity(
                repo,
                base_sha=base_sha,
                head_sha=head_sha,
                pr_number=int(pr_number),
                pr_author=str(pr_author),
                pr_labels=labels,
                main_ref=args.main_ref,
                base_branch=base_branch,
                github_client=client,
                trusted_contracts_dir=(repo / ".autoloop/trusted-contracts") if args.offline else None,
                mode=args.mode,
                candidate_checks_result=args.candidate_checks_result,
                trusted_shard_results=trusted_shard_results,
                pr_body=str(pr_body or ""),
                shadow_verification=args.shadow_verification,
                shadow_evidence_path=args.verification_evidence,
                shadow_legacy_outcomes=legacy_outcomes,
                report_legacy_integration=report_legacy_integration if integrated_output else None,
                publish_status_reporter=publish_status_reporter,
                parent_landing_collector=collect_verify_parent_landing if client is not None else None,
            )
            if args.github_output is not None:
                shard_checks_list = result.get("shard_checks") or []
                manifest_bytes = json.dumps(
                    shard_checks_list, sort_keys=True, separators=(",", ":")
                ).encode("utf-8")
                shard_b64 = base64.b64encode(manifest_bytes).decode("ascii")
                shard_sha256 = hashlib.sha256(manifest_bytes).hexdigest()
                matrix_entries = [
                    {
                        "shard_id": str(item.get("shard_id") or ""),
                        "shard_key": hashlib.sha256(str(item.get("shard_id") or "").encode("utf-8")).hexdigest()[:16],
                        "runs_on": item.get("runs_on", DEFAULT_SHARD_RUNNER),
                    }
                    for item in shard_checks_list
                ]
                matrix_json = json.dumps(matrix_entries, sort_keys=True, separators=(",", ":"))
                with args.github_output.open("a", encoding="utf-8", newline="\n") as handle:
                    handle.write(f"enrolled={'true' if result['enrolled'] else 'false'}\n")
                    handle.write("bootstrap=false\n")
                    handle.write(f"run_id={result.get('run_id') or ''}\n")
                    handle.write(f"code_tree_sha256={result.get('code_tree_sha256') or ''}\n")
                    handle.write(f"tree_hash_algorithm={result.get('tree_hash_algorithm') or 'legacy'}\n")
                    handle.write(f"pinned_parent_sha={result.get('pinned_parent_sha') or ''}\n")
                    handle.write(f"pinned_parent_run_id={result.get('pinned_parent_run_id') or ''}\n")
                    if "scope_anchor_sha" in result:
                        handle.write(f"scope_anchor_sha={result.get('scope_anchor_sha') or ''}\n")
                    handle.write(f"shard_checks_b64={shard_b64}\n")
                    handle.write(f"shard_checks_sha256={shard_sha256}\n")
                    handle.write(f"shard_matrix_json={matrix_json}\n")
            _emit(result)
        elif cmd == "code-hash":
            if args.algorithm == "legacy":
                digest = compute_code_tree_sha256(repo, args.rev, run_id=args.run_id)
            else:
                from autoloop.stack_proof import (
                    compute_scoped_changes,
                    compute_stack_code_tree_sha256,
                    inventory_checkpoints,
                )

                if not args.trusted_target_sha:
                    raise GuardError("code-hash --algorithm stack-v1 requires --trusted-target-sha")
                inventory = inventory_checkpoints(
                    repo,
                    args.rev,
                    run_id=args.run_id,
                    trusted_target_sha=args.trusted_target_sha,
                    pinned_parent_sha=args.pinned_parent_sha or None,
                    pinned_parent_run_id=args.pinned_parent_run_id or None,
                )
                if not inventory.ok:
                    raise GuardError("code-hash stack-v1 checkpoint inventory is not clean")
                scoped_changes = compute_scoped_changes(
                    repo,
                    args.scope_anchor_sha or args.trusted_target_sha,
                    args.rev,
                    run_id=args.run_id,
                    parent_head_sha=args.pinned_parent_sha or None,
                )
                digest = compute_stack_code_tree_sha256(
                    repo,
                    args.rev,
                    run_id=args.run_id,
                    inventory=inventory,
                    scoped_changes=scoped_changes,
                )
            _emit(
                {
                    "algorithm": args.algorithm,
                    "run_id": args.run_id,
                    "rev": args.rev,
                    "sha256": digest,
                }
            )
        elif cmd == "lease":
            if args.receipt_generation is not None and args.action != "release":
                raise LeaseError("--receipt-generation requires lease release")
            resource = args.resource
            if args.action == "acquire":
                require_perf_lease_purpose(resource, args.purpose)
            lock_dir = resource_lock_dir()
            if args.compose_project is not None or args.docker_host is not None:
                resource = resource_lease_key(resource, compose_project=args.compose_project, docker_host=args.docker_host)
            if args.action != "status" and not args.owner:
                raise LeaseError(f"lease {args.action} requires --owner")
            if args.action == "acquire":
                _emit(
                    acquire_lease(
                        resource,
                        args.owner,
                        ttl_s=args.ttl,
                        holder_pid=args.holder_pid,
                        token=args.token,
                        lock_dir=lock_dir,
                    )
                )
            elif args.action == "renew":
                if not args.token:
                    raise LeaseError("lease renew requires --token")
                _emit(renew_lease(resource, args.owner, ttl_s=args.ttl, token=args.token, lock_dir=lock_dir))
            elif args.action == "release":
                if not args.token:
                    raise LeaseError("lease release requires --token")
                if args.receipt_generation is None:
                    _emit({"released": release_lease(resource, args.owner, token=args.token, lock_dir=lock_dir)})
                else:
                    _emit(release_lease_with_receipt(
                        resource, args.owner, token=args.token, generation=args.receipt_generation, lock_dir=lock_dir,
                    ))
            else:
                _emit({**lease_status(resource, lock_dir=lock_dir), "resource": args.resource})
        elif cmd == "lint":
            violations = lint_repo(repo, tree_ish=args.tree)
            if violations:
                for v in violations:
                    print(f"{v.rule_id}: {v.path}:{v.line}: {v.message}", file=sys.stderr)
                return 3
            _emit({"ok": True, "violations": 0})
        elif cmd == "doctor":
            if args.pr is not None:
                try:
                    return _run_pr_doctor(repo, args)
                except DoctorError as exc:
                    print(f"ERROR: {exc}", file=sys.stderr)
                    return 3
            result = doctor(repo)
            # ADR 0012 §2: surface the consolidation cadence; due is advisory, not a failure.
            try:
                result["learning"] = consolidation_due(repo)
            except (OSError, ValueError, GuardError) as exc:
                result["learning"] = {"due": None, "error": str(exc)}
            _emit(result)
            return EXIT_OK if result["ok"] else EXIT_ERROR
        elif cmd == "check":
            _emit(_run_check(repo, args))
        elif cmd == "check-driver":
            _emit(_run_repository_driver(repo, args.worktree, args.base_sha))
        elif cmd == "log-dead-end":
            _emit(
                log_dead_end(
                    repo,
                    args.run_id,
                    args.shard,
                    signature=args.signature,
                    hypothesis=args.hypothesis,
                    outcome=args.outcome,
                )
            )
        elif cmd == "record-lesson":
            _emit(record_lesson(
                repo, args.run_id, kind=args.kind, summary=args.summary, evidence=args.evidence,
                applies_to=args.applies_to, created_at=utc_now(), theme=args.theme, invariant=args.invariant,
            ))
        elif cmd == "lessons":
            _emit({"lessons": matching_lessons(repo, args.paths, include_all=args.all, unguarded_only=args.unguarded)})
        elif cmd == "brief":
            print(format_brief(repo, args.paths, limit=args.max))
        elif cmd == "consolidate-lessons":
            if args.due:
                _emit(consolidation_due(repo))
            elif args.plan:
                plan_data = consolidation_plan(repo)
                args.plan.parent.mkdir(parents=True, exist_ok=True)
                args.plan.write_text(json.dumps(plan_data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
                _emit({
                    "plan": str(args.plan), "clusters": len(plan_data["clusters"]),
                    "blocked": len(plan_data["blocked"]),
                    "candidates": len(plan_data["candidates"]),
                    "retire": len(plan_data["retire"]), "escalate": len(plan_data["escalate"]),
                    "active": plan_data["active_count"],
                })
            else:
                _emit(apply_consolidation(repo, json.loads(args.apply.read_text(encoding="utf-8"))))
        elif cmd == "guard-plan":
            _path, lesson = find_lesson(repo, args.lesson)
            _emit({"lesson": lesson["id"], "summary": lesson["summary"], **plan_guard(lesson)})
        elif cmd == "guard-attach":
            _emit(attach_guard(repo, args.lesson, guard_type=args.type, ref=args.ref, why_not=args.why_not, run=args.run))
        elif cmd == "guard-verify":
            result = verify_lessons(repo, wanted=args.lesson, run=args.run, probe_seed=args.probe_seed)
            _emit(result)
            if result["regressions"] or result["probe_failures"]:
                return EXIT_ERROR
        elif cmd == "record-attempt":
            fields = {key: getattr(args, key) for key in (*REQUIRED_FIELDS, *OPTIONAL_FIELDS)}
            if args.checks_passed is not None:
                fields["checks_passed"] = args.checks_passed == "true"
            _emit(record_attempt(repo, args.log, **fields))
        elif cmd == "routing-report":
            _emit(routing_report(repo, args.log))
        elif cmd == "request-contract-change":
            _emit(
                request_contract_change(
                    repo,
                    args.run_id,
                    args.shard,
                    reason=args.reason,
                    proposed_paths=args.proposed_path,
                    drop=args.drop,
                    stack=_stack_opt_in_payload(repo, args.run_id, args),
                )
            )
        elif cmd == "apply-replan":
            _emit(apply_replan(repo, args.run_id, plan_summary=args.plan_summary, shard_id=args.shard))
        elif cmd == "resolve-contract-change":
            add_paths = _parse_shard_specs(args.add_shard_paths) if args.add_shard_paths else None
            shard_checks = _parse_shard_checks(args.shard_check) if args.shard_check else None
            _emit(
                resolve_contract_change(
                    repo,
                    args.run_id,
                    decision=args.decision,
                    add_paths=add_paths,
                    allow_policy_paths=args.allow_policy_path or None,
                    shard_checks=shard_checks,
                    shard_runners=_parse_shard_runners(args.shard_runner),
                    new_base_sha=args.new_base_sha,
                    new_base_branch=args.new_base_branch,
                )
            )
        elif cmd == "human-resolve":
            _emit(
                human_resolve(
                    repo,
                    args.run_id,
                    action=args.action,
                    note=args.note,
                    shard_id=args.shard,
                )
            )
        elif cmd == "submit-for-review":
            verification = _verification_options(args)
            try:
                review_identity = _stack_submit_precheck(repo, args.run_id)
                _emit(submit_for_review(repo, args.run_id, verification=verification, review_identity=review_identity))
            except IllegalTransitionError:
                run_shadow("verification legacy rejection",
                           lambda: record_legacy_rejection(repo, args.run_id, "review_submission", verification))
                raise
        elif cmd == "record-oracle-mismatch":
            _emit(record_oracle_mismatch(
                repo, args.run_id, args.shard, upstream_ref=args.upstream_ref, summary=args.summary,
                why_ours_is_correct=args.why_ours_is_correct, test=args.test,
            ))
        elif cmd == "record-finding":
            _emit(record_finding(
                repo, args.run_id, args.finding_id, severity=args.severity, source=args.source,
                summary=args.summary, evidence=args.evidence, fixed_by=args.fixed_by, shard_id=args.shard,
            ))
        elif cmd == "resolve-finding":
            _emit(resolve_finding(repo, args.run_id, args.finding_id, fix_summary=args.fix_summary))
        elif cmd == "record-review":
            code_hash = args.code_tree_sha256 or _default_review_code_tree_sha256(repo, args.run_id)
            findings = json.loads(args.findings_json) if args.findings_json else None
            _emit(
                record_review(
                    repo,
                    args.run_id,
                    stage=args.stage,
                    verdict=args.verdict,
                    reviewer=args.reviewer,
                    code_tree_sha256=code_hash,
                    findings=findings,
                    oracle_mismatch_ids=args.oracle_mismatch,
                    verification=_verification_options(args),
                )
            )
        elif cmd == "record-safeguard":
            safeguarded = record_safeguard(
                    repo,
                    args.run_id,
                    args.finding_id,
                    layer=args.layer,
                    artifact=args.artifact,
                    summary=args.summary,
                    rule_id=args.rule_id,
                    why_not_static=args.why_not_static,
                    verification=_verification_options(args),
                    lesson_id=args.lesson_id,
                )
            # ADR 0012 §2: run closeout reports the consolidation cadence.
            if safeguarded.get("status") == "ready_to_merge":
                safeguarded = {**safeguarded, "consolidation_due": consolidation_due(repo)}
            _emit(safeguarded)
        elif cmd == "resume":
            _emit(resume_run(repo, args.run_id))
        elif cmd == "sync-skill":
            install = bool(args.install) and not bool(args.dry_run)
            _emit(cmd_sync_skill(repo, install=install))
        elif cmd == "bootstrap-repo":
            _emit(cmd_bootstrap_repo(repo, repo_slug=args.repo_slug, dry_run=args.dry_run))
        else:
            parser.error(f"unknown command: {cmd}")
        return EXIT_OK
    except (IllegalTransitionError, GuardError, LeaseError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return int(getattr(exc, "exit_code", EXIT_ERROR))
    except DoctorError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 3
    except Exception as exc:  # the CLI boundary converts every unexpected failure to exit 1
        print(f"ERROR: {exc}", file=sys.stderr)
        return EXIT_ERROR


if __name__ == "__main__":
    sys.exit(main())
