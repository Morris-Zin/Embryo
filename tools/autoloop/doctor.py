"""Read-only mergeability preflight for ADR 0010 stacked autoloop runs.

The collector in this module observes GitHub and trusted Git objects only. It
never executes candidate code; candidate JSON and workflow YAML are read as Git
blobs or API payloads and are treated as data throughout.
"""

from __future__ import annotations

import json
import urllib.parse
from collections.abc import Mapping
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from autoloop import stack_proof
from autoloop.guard import (
    EXTRA_SKILL_POLICY_GLOBS,
    GuardError,
    _run_git,
    contract_sha256,
    git_diff_tree_entries,
    git_ls_tree,
    git_merge_base,
    git_rev_parse,
    glob_match,
    matches_any_glob,
    parse_latest_owner_contract,
)
from autoloop.stack_model import (
    Finding,
    FindingStage,
    FindingStatus,
    LabelEvent,
    ReviewIdentity,
    Snapshot,
    StackModelError,
    canonical_digest,
    decode_stack_contract,
)
from autoloop.stack_proof import ParentLanding

CHECK_CONTRACT_PRESENT = "contract.present"
CHECK_AUTH_OWNER_LABELS = "auth.owner_labels"
CHECKS_PRODUCIBLE = "checks.producible"
CHECK_THREADS_RESOLVED = "threads.resolved"

RULES_READ_PERMISSION = "repository administration:read (rulesets/branch protection)"
RULE_EDIT_CONTEXT = "verify-rule-edit"
RULE_EDIT_WORKFLOW = ".github/workflows/verify-rule-edit.yml"
GITHUB_ACTIONS_APP = 15368
_STAGE_ORDER = {
    FindingStage.PRE_REVIEW: 0,
    FindingStage.REVIEW: 1,
    FindingStage.MERGE: 2,
    FindingStage.FINAL: 3,
}


class DoctorError(RuntimeError):
    """Base class for doctor evidence/collection failures (exit 3)."""

    exit_code = 3


class DoctorAccessError(DoctorError):
    """Raised when required GitHub evidence is not readable."""

    def __init__(self, message: str, *, permission: str | None = None) -> None:
        super().__init__(message)
        self.permission = permission


class DoctorMovedError(DoctorError):
    """Raised when a PR does not remain coherent while it is collected."""


class DoctorEvidenceError(DoctorError):
    """Raised when required evidence is malformed or internally inconsistent."""


def _api_get(client: Any, path: str) -> Any:
    """Thin GET wrapper over the client's existing request helper."""
    if path.startswith(("http://", "https://")):
        url = path
    else:
        url = f"{client.api_url}/repos/{client.repo_slug}/{path.lstrip('/')}"
    return client._request_json(url)


def _api_get_paginated(
    client: Any, path: str, *, list_key: str | None = None, require_total: bool = False
) -> list[Any]:
    """Thin paginated GET wrapper over the client's existing request helper."""
    items: list[Any] = []
    page = 1
    total = None
    while True:
        sep = "&" if "?" in path else "?"
        data = _api_get(client, f"{path}{sep}per_page=100&page={page}")
        if require_total:
            count = data.get("total_count") if isinstance(data, dict) else None
            if type(count) is not int or count < 0 or (total is not None and count != total):
                raise DoctorEvidenceError(f"inconsistent GitHub response total for {path}")
            total = count
            if not isinstance(data.get(list_key), list):
                raise DoctorEvidenceError(f"paginated GitHub response for {path} is not a list")
        batch = data.get(list_key) if list_key is not None else data
        if not batch:
            break
        if not isinstance(batch, list):
            raise DoctorEvidenceError(f"paginated GitHub response for {path} is not a list")
        items.extend(batch)
        if len(batch) < 100:
            break
        page += 1
    if require_total and len(items) != total:
        raise DoctorEvidenceError(f"incomplete GitHub response for {path}")
    return items


def get_pr(client: Any, pr_number: int) -> dict[str, Any]:
    data = _api_get(client, f"pulls/{int(pr_number)}")
    if not isinstance(data, dict):
        raise DoctorEvidenceError(f"GitHub PR #{pr_number} response is not an object")
    return data


def get_pr_files(client: Any, pr_number: int) -> list[dict[str, Any]]:
    return _api_get_paginated(client, f"pulls/{int(pr_number)}/files")


def get_branch_rules(client: Any, branch: str) -> list[dict[str, Any]]:
    quoted = urllib.parse.quote(branch, safe="")
    try:
        data = _api_get(client, f"rules/branches/{quoted}")
    except GuardError as exc:
        text = str(exc)
        if "403" in text or "404" in text:
            raise DoctorAccessError(
                f"cannot read effective rules for branch {branch!r}: missing permission "
                f"{RULES_READ_PERMISSION}",
                permission=RULES_READ_PERMISSION,
            ) from exc
        raise
    if isinstance(data, dict) and isinstance(data.get("rules"), list):
        return list(data["rules"])
    if not isinstance(data, list):
        raise DoctorEvidenceError(f"effective rules response for branch {branch!r} is not a list")
    return data


def extract_required_contexts(rules: list[dict[str, Any]]) -> tuple[str, ...]:
    """Extract required status contexts from effective branch rules."""
    contexts: list[str] = []

    def add_context(value: Any) -> None:
        if isinstance(value, str) and value:
            contexts.append(value)
        elif isinstance(value, dict):
            raw = value.get("context") or value.get("name")
            if isinstance(raw, str) and raw:
                contexts.append(raw)

    for rule in rules:
        if not isinstance(rule, dict):
            continue
        rule_type = rule.get("type")
        params = rule.get("parameters") if isinstance(rule.get("parameters"), dict) else {}
        if rule_type == "required_status_checks":
            for item in params.get("required_status_checks") or []:
                add_context(item)
            for item in params.get("contexts") or []:
                add_context(item)
        if rule_type in ("required_status_checks", "required_status_checks_policy"):
            for item in rule.get("required_status_checks") or []:
                add_context(item)
            for item in rule.get("contexts") or []:
                add_context(item)
        legacy = rule.get("required_status_checks")
        if isinstance(legacy, dict):
            for item in legacy.get("contexts") or []:
                add_context(item)
            for item in legacy.get("checks") or []:
                add_context(item)
    return tuple(dict.fromkeys(contexts))


def _rule_edit_integration(rules: list[dict[str, Any]]) -> bool:
    configs = [
        check.get("integration_id")
        for rule in rules
        if isinstance(rule, dict) and rule.get("type") == "required_status_checks"
        and isinstance(rule.get("parameters"), dict)
        for check in rule["parameters"].get("required_status_checks") or ()
        if isinstance(check, dict) and check.get("context") == RULE_EDIT_CONTEXT
    ]
    return bool(configs) and all(app == GITHUB_ACTIONS_APP for app in configs)


_REVIEW_THREADS_QUERY = """
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id
          isResolved
          comments(first: 1) {
            nodes { url databaseId }
          }
        }
      }
    }
  }
}
"""


def get_all_review_threads(client: Any, pr_number: int) -> list[dict[str, Any]]:
    """Collect every review thread, following GraphQL pagination."""
    if hasattr(client, "_graphql"):
        threads: list[dict[str, Any]] = []
        after = None
        while True:
            data = client._graphql(
                _REVIEW_THREADS_QUERY,
                {"owner": client.owner, "name": client.repo_name, "number": int(pr_number), "after": after},
            )
            node = ((data.get("repository") or {}).get("pullRequest") or {}).get("reviewThreads") or {}
            for item in node.get("nodes") or []:
                comments = ((item.get("comments") or {}).get("nodes") or [])
                first = comments[0] if comments and isinstance(comments[0], dict) else {}
                threads.append(
                    {
                        "id": item.get("id") or "",
                        "isResolved": bool(item.get("isResolved")),
                        "url": first.get("url") or "",
                    }
                )
            page_info = node.get("pageInfo") or {}
            if not page_info.get("hasNextPage"):
                break
            after = page_info.get("endCursor")
            if not after:
                raise DoctorEvidenceError(f"review thread pagination for PR #{int(pr_number)} missing endCursor")
        return threads

    threads = []
    for item in client.get_pr_review_threads(pr_number):
        comments = item.get("comments") or []
        first = comments[0] if comments and isinstance(comments[0], dict) else {}
        threads.append(
            {
                "id": item.get("id") or "",
                "isResolved": bool(item.get("isResolved")),
                "url": item.get("url") or first.get("url") or "",
            }
        )
    return threads


def _label_events(events: list[dict[str, Any]]) -> tuple[LabelEvent, ...]:
    converted: list[LabelEvent] = []
    for event in events:
        action = {"labeled": "added", "unlabeled": "removed"}.get(event.get("event") or event.get("action"))
        label = event.get("label")
        actor = event.get("actor")
        created_at = event.get("created_at")
        if action and label and actor is not None and created_at:
            try:
                converted.append(
                    LabelEvent(label=str(label), actor=str(actor), created_at=str(created_at), action=action)
                )
            except StackModelError:
                continue
    return tuple(converted)


def _owner_contract_candidates(client: Any, pr_number: int, trusted_owners: set[str]) -> list[tuple[int, dict[str, Any]]]:
    numbers = [int(pr_number)]
    if hasattr(client, "find_contract_issue_numbers"):
        for number in client.find_contract_issue_numbers(pr_number):
            if isinstance(number, int) and number > 0 and number not in numbers:
                numbers.append(number)

    candidates: list[tuple[int, dict[str, Any]]] = []
    for number in numbers:
        try:
            comments = client.get_issue_comments_graphql(number)
        except GuardError:
            if number == int(pr_number):
                raise
            continue
        contract = parse_latest_owner_contract(comments, trusted_owners)
        if contract is not None and contract.get("pr_number") is not None and int(contract["pr_number"]) == int(pr_number):
            candidates.append((number, contract))
    return candidates


def collect_owner_contract(client: Any, pr_number: int, trusted_owners: set[str]) -> dict[str, Any] | None:
    candidates = _owner_contract_candidates(client, pr_number, trusted_owners)
    if not candidates:
        return None
    max_rev = max(int(contract.get("contract_revision") or 0) for _, contract in candidates)
    latest = [(number, contract) for number, contract in candidates if int(contract.get("contract_revision") or 0) == max_rev]
    digests = {contract_sha256(contract) for _, contract in latest}
    if len(digests) > 1:
        raise DoctorEvidenceError(
            f"conflicting owner contracts at contract_revision={max_rev} for PR #{int(pr_number)}"
        )
    number, contract = latest[0]
    return {
        "contract": contract,
        "contract_digest": contract_sha256(contract),
        "contract_issue_number": number,
    }


def _git_show_bytes(repo: Path, ref: str, path: str) -> bytes | None:
    proc = _run_git(repo, ["show", f"{ref}:{path}"], check=False)
    if proc.returncode != 0:
        return None
    return proc.stdout


def _collect_trusted_workflows(repo: Path, default_branch: str) -> tuple[dict[str, str], str | None]:
    ref = f"origin/{default_branch}"
    try:
        entries = git_ls_tree(repo, ref, paths=[".github/workflows"])
    except (GuardError, OSError) as exc:
        return {}, f"cannot read trusted workflow tree {ref}: {exc}"
    workflows: dict[str, str] = {}
    for entry in entries:
        if entry.obj_type != "blob" or not entry.path.endswith((".yml", ".yaml")):
            continue
        blob = _git_show_bytes(repo, ref, entry.path)
        if blob is None:
            return workflows, f"cannot read trusted workflow blob {entry.path!r} from {ref}"
        try:
            workflows[entry.path] = blob.decode("utf-8")
        except UnicodeDecodeError:
            return workflows, f"trusted workflow blob {entry.path!r} is not UTF-8"
    return workflows, None


def _collect_changed_files(repo: Path, base_sha: str, head_sha: str) -> tuple[tuple[str, ...], str | None]:
    try:
        merge_base = git_merge_base(repo, base_sha, head_sha)
        files = tuple(sorted({entry.path for entry in git_diff_tree_entries(repo, merge_base, head_sha)}))
        return files, None
    except (GuardError, OSError) as exc:
        return (), f"cannot read candidate diff as Git blobs for {base_sha}..{head_sha}: {exc}"


def _is_ancestor_or_false(repo: Path, ancestor: str | None, descendant: str | None) -> bool:
    if not ancestor or not descendant:
        return False
    proc = _run_git(repo, ["merge-base", "--is-ancestor", ancestor, descendant], check=False)
    return proc.returncode == 0


def _trusted_final_target_tip(repo: Path, final_target_ref: str) -> str | None:
    """Resolve the authenticated final target through the trusted origin remote ref."""
    if not final_target_ref.startswith("refs/heads/"):
        return None
    branch = final_target_ref[len("refs/heads/"):]
    if not branch:
        return None
    try:
        return git_rev_parse(repo, f"refs/remotes/origin/{branch}")
    except GuardError:
        return None


def _same_pull_request(record: dict[str, Any], pr: dict[str, Any]) -> bool:
    return (
        record["number"] == pr["number"] and record["id"] == pr["id"]
        and all(
            (record[side]["ref"], record[side]["sha"], record[side]["repo"]["id"])
            == (pr[side]["ref"], pr[side]["sha"], pr[side]["repo"]["id"])
            for side in ("base", "head")
        )
    )


def _only_pull_request(records: list[dict[str, Any]], pr: dict[str, Any]) -> bool:
    if not isinstance(records, list) or len(records) != 1:
        raise DoctorEvidenceError("the rule-edit result has an ambiguous PR association")
    return _same_pull_request(records[0], pr)


def _latest_rule_edit_run(client: Any, pr: dict[str, Any], workflow_id: int) -> dict[str, Any] | None:
    head_sha = pr["head"]["sha"]
    query = urllib.parse.urlencode({"event": "pull_request_target", "head_sha": head_sha})
    runs = _api_get_paginated(
        client, f"actions/workflows/{workflow_id}/runs?{query}",
        list_key="workflow_runs", require_total=True,
    )
    matched = {}
    for run in runs:
        if (
            (run["workflow_id"], run["path"], run["event"], run["head_sha"])
            != (workflow_id, RULE_EDIT_WORKFLOW, "pull_request_target", head_sha)
            or run["repository"]["id"] != pr["base"]["repo"]["id"]
        ):
            raise DoctorEvidenceError("the rule-edit workflow has ambiguous run provenance")
        associations = run["pull_requests"]
        if not isinstance(associations, list) or len(associations) != 1:
            raise DoctorEvidenceError("the rule-edit result has an ambiguous PR association")
        association = associations[0]
        if association["number"] != pr["number"]:
            continue
        if association["id"] != pr["id"]:
            raise DoctorEvidenceError("the rule-edit run has a contradictory PR identity")
        if run["head_repository"]["id"] != pr["head"]["repo"]["id"]:
            raise DoctorEvidenceError("the rule-edit run's head repository differs")
        number = run["run_number"]
        if type(number) is not int or number < 1 or number in matched:
            raise DoctorEvidenceError("the latest rule-edit run cannot be determined")
        matched[number] = run
    return matched[max(matched)] if matched else None


def _current_rule_edit_run(
    client: Any, pr: dict[str, Any], created_at: datetime, changed_at: datetime,
) -> dict[str, Any]:
    workflow = _api_get(client, "actions/workflows/verify-rule-edit.yml")
    if workflow["path"] != RULE_EDIT_WORKFLOW or workflow["state"] != "active":
        raise DoctorEvidenceError("the registered rule-edit workflow is unavailable")
    workflow_id = workflow["id"]
    if type(workflow_id) is not int or workflow_id < 1:
        raise DoctorEvidenceError("the registered rule-edit workflow has no identity")
    head_sha = pr["head"]["sha"]
    run = _latest_rule_edit_run(client, pr, workflow_id)
    if run is None:
        return {"problem": "no trusted rule-edit run for the current PR, base, and head"}
    run_id, attempt, suite_id = run["id"], run["run_attempt"], run["check_suite_id"]
    if any(type(value) is not int or value < 1 for value in (run_id, attempt, suite_id)):
        raise DoctorEvidenceError("the latest rule-edit attempt has no stable identity")
    run_identity = {"run_id": run_id, "run_attempt": attempt, "suite_id": suite_id}
    if not _only_pull_request(run["pull_requests"], pr):
        return {**run_identity, "problem": "the latest rule-edit run does not match the current PR, base, and head"}
    started = _parse_time(run["run_started_at"])
    if started is None or started < created_at or started <= changed_at:
        return {**run_identity, "problem": "the latest rule-edit attempt predates a current PR change"}
    if run["status"] != "completed":
        return {**run_identity, "problem": "the latest rule-edit attempt is still running"}
    if run["conclusion"] != "success":
        return {**run_identity, "conclusion": run["conclusion"]}

    jobs = _api_get_paginated(
        client, f"actions/runs/{run_id}/attempts/{attempt}/jobs",
        list_key="jobs", require_total=True,
    )
    guard_jobs = [job for job in jobs if job["name"] == RULE_EDIT_CONTEXT]
    if len(guard_jobs) != 1:
        raise DoctorEvidenceError("the latest rule-edit attempt has no unique guard job")
    job = guard_jobs[0]
    check_id = job["id"]
    if type(check_id) is not int or check_id < 1:
        raise DoctorEvidenceError("the latest rule-edit job has no check run identity")
    check_path = f"check-runs/{check_id}"
    if (
        (job["run_id"], job["run_attempt"], job["head_sha"], job["status"], job["conclusion"])
        != (run_id, attempt, head_sha, "completed", "success")
        or job["check_run_url"].casefold() != f"{client.api_url}/repos/{client.repo_slug}/{check_path}".casefold()
    ):
        raise DoctorEvidenceError("the latest rule-edit job does not match the successful attempt")
    verdicts = [
        (step["status"], step["conclusion"])
        for step in job["steps"] if step["name"] == "Check PR judge-side changes"
    ]
    if verdicts != [("completed", "success")]:
        raise DoctorEvidenceError("the current trusted rule-edit verdict step did not succeed")
    check = _api_get(client, check_path)
    if (
        (check["id"], check["name"], check["head_sha"], check["status"], check["conclusion"])
        != (check_id, RULE_EDIT_CONTEXT, head_sha, "completed", "success")
        or check["app"]["id"] != GITHUB_ACTIONS_APP
        or check["check_suite"]["id"] != suite_id
        or not _only_pull_request(check["pull_requests"], pr)
    ):
        raise DoctorEvidenceError("the rule-edit check does not match the trusted attempt")
    current = _api_get(client, f"actions/runs/{run_id}")
    latest = _latest_rule_edit_run(client, pr, workflow_id)
    freshness_fields = (
        "id", "run_number", "run_attempt", "check_suite_id", "workflow_id", "event", "head_sha",
        "status", "conclusion", "run_started_at",
    )
    if latest is None or any(
        any(candidate[key] != run[key] for key in freshness_fields)
        or not _only_pull_request(candidate["pull_requests"], pr)
        for candidate in (current, latest)
    ):
        return {**run_identity, "problem": "the rule-edit workflow changed during collection"}
    return {
        **run_identity, "workflow_id": workflow_id, "check_id": check_id, "app_id": GITHUB_ACTIONS_APP,
        "base_sha": pr["base"]["sha"], "head_sha": head_sha, "conclusion": "success",
    }


def _collect_rule_edit_guard(
    client: Any, repo: Path, pr: dict[str, Any], default_branch: str,
    rules: list[dict[str, Any]], events: list[dict[str, Any]], pushed_at: str | None,
) -> dict[str, Any]:
    base = pr["base"]
    if (
        base["ref"] != default_branch
        or base["sha"] != _trusted_final_target_tip(repo, f"refs/heads/{default_branch}")
        or not _rule_edit_integration(rules)
    ):
        return {"problem": "rule-edit requires the exact trusted default base and GitHub Actions integration"}
    workflow = _git_show_bytes(repo, base["sha"], RULE_EDIT_WORKFLOW)
    if not workflow or not _git_show_bytes(repo, base["sha"], "tools/verify/rule_edit.py"):
        return {"problem": "the trusted base lacks the rule-edit workflow or gate"}
    try:
        contexts = workflow_job_contexts(
            workflow.decode("utf-8"), base_ref=base["ref"], changed_files=(), event="pull_request_target",
        )
    except (TypeError, ValueError):
        return {"problem": "the trusted rule-edit workflow is malformed"}
    if RULE_EDIT_CONTEXT not in contexts:
        return {"problem": "the trusted base lacks the rule-edit pull_request_target producer"}
    producer = {"producer": RULE_EDIT_WORKFLOW}
    created_at = pr.get("created_at")
    created = _parse_time(created_at) if isinstance(created_at, str) else None
    changes = [pushed_at, *(
        event.get("created_at") for event in events
        if event.get("event") == "base_ref_changed"
        or (event.get("label") == "allow-rule-edit" and event.get("event") in ("labeled", "unlabeled"))
    )]
    parsed = [_parse_time(value) if isinstance(value, str) else None for value in changes]
    if created is None or None in parsed:
        return {**producer, "problem": "the current PR creation, push, or authorization time is unavailable"}
    try:
        return {**producer, **_current_rule_edit_run(client, pr, created, max(parsed))}
    except GuardError:
        return {**producer, "problem": "cannot read rule-edit provenance; check GitHub Actions and Checks read access"}
    except DoctorEvidenceError as exc:
        return {**producer, "problem": str(exc)}
    except (AttributeError, KeyError, TypeError, ValueError):
        return {**producer, "problem": "malformed GitHub rule-edit provenance"}


def _collect_parent_landing(
    client: Any,
    repo: Path,
    contract: Any,
    *,
    target_sha: str | None,
) -> ParentLanding | None:
    """Collect read-only GitHub/Git facts for a contract's declared parent PR."""
    dependency = getattr(contract, "parent", None)
    if dependency is None:
        return None
    if dependency.repository != getattr(client, "repo_slug", ""):
        return ParentLanding(
            state="missing",
            live_head_sha=None,
            merged_head_sha=None,
            landing_sha=None,
            base_ref=None,
            landed_on_target=False,
        )
    try:
        pr = get_pr(client, dependency.pr_number)
    except GuardError as exc:
        if "404" not in str(exc):
            raise
        return ParentLanding(
            state="missing",
            live_head_sha=None,
            merged_head_sha=None,
            landing_sha=None,
            base_ref=None,
            landed_on_target=False,
        )

    head = pr.get("head") or {}
    base = pr.get("base") or {}
    live_head = str(head.get("sha") or "") or None
    base_name = str(base.get("ref") or "")
    base_ref = f"refs/heads/{base_name}" if base_name else None
    merged = bool(pr.get("merged") or pr.get("merged_at"))
    if str(pr.get("state") or "") == "open":
        state = "open" if live_head == dependency.reviewed_head_sha else "repinned"
        return ParentLanding(
            state=state,
            live_head_sha=live_head,
            merged_head_sha=None,
            landing_sha=None,
            base_ref=base_ref,
            landed_on_target=False,
        )
    if not merged:
        return ParentLanding(
            state="closed_unmerged",
            live_head_sha=live_head,
            merged_head_sha=None,
            landing_sha=None,
            base_ref=base_ref,
            landed_on_target=False,
        )

    merged_head = live_head
    landing_sha = str(pr.get("merge_commit_sha") or "") or None
    state = "merged" if merged_head == dependency.reviewed_head_sha else "repinned"
    trusted_target_tip = _trusted_final_target_tip(repo, contract.final_target_ref)
    return ParentLanding(
        state=state,
        live_head_sha=live_head,
        merged_head_sha=merged_head,
        landing_sha=landing_sha,
        base_ref=base_ref,
        landed_on_target=_is_ancestor_or_false(repo, landing_sha, trusted_target_tip),
    )


def _collect_once(client: Any, repo: Path, pr_number: int, *, config: dict[str, Any]) -> tuple[Snapshot, dict[str, Any]]:
    pr = get_pr(client, pr_number)
    base = pr.get("base") or {}
    head = pr.get("head") or {}
    base_ref = str(base.get("ref") or "")
    base_sha = str(base.get("sha") or "")
    head_sha = str(head.get("sha") or "")
    if not (base_ref and base_sha and head_sha):
        raise DoctorEvidenceError(f"GitHub PR #{pr_number} response is missing base or head identity")

    labels = tuple(sorted(str(item.get("name")) for item in (pr.get("labels") or []) if isinstance(item, dict) and item.get("name")))
    events = client.get_pr_events(pr_number)
    pushed_at = client.get_head_push_time(pr_number, head_sha)
    threads = get_all_review_threads(client, pr_number)
    unresolved_urls = tuple(sorted(str(t["url"]) for t in threads if not t.get("isResolved") and t.get("url")))
    rules = get_branch_rules(client, base_ref)
    required_contexts = extract_required_contexts(rules)
    raw_check_runs = client.get_check_runs(head_sha)
    check_runs = tuple(
        sorted(
            (
                (
                    str(item.get("name") or ""),
                    (str(item.get("conclusion")) if item.get("conclusion") else None),
                )
                for item in raw_check_runs
                if item.get("name")
            ),
            key=lambda item: (item[0], item[1] or ""),
        )
    )

    trusted_owners = set(config.get("trusted_owners") or [])
    owner = collect_owner_contract(client, pr_number, trusted_owners)
    owner_contract = owner["contract"] if owner is not None else None
    try:
        stack_contract = decode_stack_contract((owner_contract or {}).get("stack"))
    except StackModelError as exc:
        raise DoctorEvidenceError(f"malformed stack contract in owner contract for PR #{pr_number}: {exc}") from exc

    default_branch = str(config.get("default_branch") or "main")
    workflows, workflow_error = _collect_trusted_workflows(repo, default_branch)
    changed_files, diff_error = _collect_changed_files(repo, base_sha, head_sha)

    if diff_error is not None:
        try:
            changed_files = tuple(sorted(str(item.get("filename")) for item in get_pr_files(client, pr_number) if item.get("filename")))
            if changed_files:
                diff_error = None
        except (GuardError, DoctorEvidenceError) as exc:
            diff_error = f"{diff_error}; REST files fallback also failed: {exc}"

    evidence_errors = tuple(error for error in (workflow_error, diff_error) if error)
    evidence: dict[str, Any] = {
        "changed_files": changed_files,
        "workflow_sources": workflows,
        "evidence_errors": evidence_errors,
        "repository": getattr(client, "repo_slug", ""),
        "owner_contract": owner_contract,
        "contract_digest": owner["contract_digest"] if owner is not None else None,
        "contract_issue_number": owner["contract_issue_number"] if owner is not None else None,
        "review_threads": tuple(threads),
    }
    if RULE_EDIT_CONTEXT in required_contexts:
        evidence["rule_edit_guard"] = _collect_rule_edit_guard(
            client, repo, pr, default_branch, rules, events, pushed_at,
        )
        evidence["rule_edit_pr_updated_at"] = pr.get("updated_at")

    collected_at = datetime.now(UTC).replace(microsecond=0).isoformat()
    snapshot = Snapshot(
        pr_number=int(pr_number),
        base_ref=base_ref,
        base_sha=base_sha,
        head_sha=head_sha,
        labels=labels,
        label_events=_label_events(events),
        head_pushed_at=pushed_at,
        unresolved_thread_urls=unresolved_urls,
        required_contexts=required_contexts,
        check_runs=check_runs,
        contract=stack_contract,
        collected_at=collected_at,
    )
    object.__setattr__(snapshot, "doctor_evidence", evidence)
    return snapshot, {"base_ref": base_ref, "base_sha": base_sha, "head_sha": head_sha}


def collect_snapshot(client: Any, repo: Path, pr_number: int, *, config: dict[str, Any]) -> Snapshot:
    """Collect a coherent live PR snapshot, retrying once if the PR moves."""
    snapshot, identity = _collect_once(client, repo, pr_number, config=config)
    for attempt in range(2):
        current = get_pr(client, pr_number)
        current_identity = {
            "base_ref": str((current.get("base") or {}).get("ref") or ""),
            "base_sha": str((current.get("base") or {}).get("sha") or ""),
            "head_sha": str((current.get("head") or {}).get("sha") or ""),
        }
        rule_edit_unchanged = (
            RULE_EDIT_CONTEXT not in snapshot.required_contexts
            or current.get("updated_at") == snapshot.doctor_evidence["rule_edit_pr_updated_at"]
        )
        if current_identity == identity and rule_edit_unchanged:
            return snapshot
        if attempt == 1:
            raise DoctorMovedError(
                f"PR moved during collection for #{int(pr_number)}: collected {identity}, now {current_identity}"
            )
        snapshot, identity = _collect_once(client, repo, pr_number, config=config)
    raise DoctorMovedError(f"PR moved during collection for #{int(pr_number)}")


# ---- small trusted-workflow YAML subset parser --------------------------------


def _strip_yaml_comment(line: str) -> str:
    quote: str | None = None
    escaped = False
    for idx, char in enumerate(line):
        if escaped:
            escaped = False
            continue
        if char == "\\" and quote == '"':
            escaped = True
            continue
        if quote:
            if char == quote:
                quote = None
            continue
        if char in ('"', "'"):
            quote = char
            continue
        if char == "#" and (idx == 0 or line[idx - 1].isspace()):
            return line[:idx]
    return line


def _yaml_lines(text: str) -> list[tuple[int, str]]:
    rows: list[tuple[int, str]] = []
    for raw in text.splitlines():
        if raw.strip() in ("---", "..."):
            continue
        line = _strip_yaml_comment(raw).rstrip()
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip(" "))
        rows.append((indent, line.strip()))
    return rows


def _split_yaml_key(text: str) -> tuple[str, str] | None:
    quote: str | None = None
    depth = 0
    for idx, char in enumerate(text):
        if quote:
            if char == quote:
                quote = None
            continue
        if char in ('"', "'"):
            quote = char
        elif char in "[{":
            depth += 1
        elif char in "]}":
            depth = max(0, depth - 1)
        elif char == ":" and depth == 0 and (idx + 1 == len(text) or text[idx + 1].isspace()):
            raw_key = text[:idx].strip()
            key = _parse_yaml_scalar(raw_key) if raw_key.startswith(('"', "'")) else raw_key
            return str(key), text[idx + 1 :].strip()
    return None


def _parse_yaml_scalar(text: str) -> Any:
    text = text.strip()
    if len(text) >= 2 and text[0] == text[-1] and text[0] in ('"', "'"):
        return text[1:-1]
    if text.startswith("[") and text.endswith("]"):
        inner = text[1:-1].strip()
        if not inner:
            return []
        return [_parse_yaml_scalar(part.strip()) for part in inner.split(",")]
    lowered = text.lower()
    if lowered in ("null", "~"):
        return None
    if lowered == "true":
        return True
    if lowered == "false":
        return False
    return text


def _parse_yaml_block(lines: list[tuple[int, str]], index: int, indent: int) -> tuple[Any, int]:
    if index >= len(lines):
        return None, index
    is_list = lines[index][1].startswith("-") or lines[index][1] == "-"
    if is_list:
        values: list[Any] = []
        while index < len(lines):
            ind, content = lines[index]
            if ind < indent or not content.startswith("-"):
                break
            if ind > indent:
                break
            rest = content[1:].strip()
            index += 1
            if not rest:
                if index < len(lines) and lines[index][0] > ind:
                    child, index = _parse_yaml_block(lines, index, lines[index][0])
                    values.append(child)
                else:
                    values.append(None)
                continue
            split = _split_yaml_key(rest)
            if split is None:
                values.append(_parse_yaml_scalar(rest))
                continue
            key, raw_value = split
            item: dict[str, Any] = {}
            if raw_value in ("|", ">", "|-", ">-", "|+", ">+"):
                item[key] = ""
                while index < len(lines) and lines[index][0] > ind:
                    index += 1
            elif raw_value:
                item[key] = _parse_yaml_scalar(raw_value)
            elif index < len(lines) and lines[index][0] > ind:
                child, index = _parse_yaml_block(lines, index, lines[index][0])
                item[key] = child
            else:
                item[key] = None
            if index < len(lines) and lines[index][0] > ind:
                continuation, index = _parse_yaml_block(lines, index, lines[index][0])
                if isinstance(continuation, dict):
                    item.update(continuation)
            values.append(item)
        return values, index

    values: dict[str, Any] = {}
    while index < len(lines):
        ind, content = lines[index]
        if ind < indent or content.startswith("-"):
            break
        if ind > indent:
            index += 1
            continue
        split = _split_yaml_key(content)
        if split is None:
            index += 1
            continue
        key, raw_value = split
        index += 1
        if raw_value in ("|", ">", "|-", ">-", "|+", ">+"):
            values[key] = ""
            while index < len(lines) and lines[index][0] > ind:
                index += 1
        elif raw_value:
            values[key] = _parse_yaml_scalar(raw_value)
        elif index < len(lines) and lines[index][0] > ind:
            child, index = _parse_yaml_block(lines, index, lines[index][0])
            values[key] = child
        else:
            values[key] = None
    return values, index


def parse_workflow_yaml(text: str) -> dict[str, Any]:
    lines = _yaml_lines(text)
    if not lines:
        return {}
    parsed, _ = _parse_yaml_block(lines, 0, lines[0][0])
    return parsed if isinstance(parsed, dict) else {}


def _as_str_list(value: Any) -> list[str]:
    if value is None:
        return []
    if isinstance(value, str):
        return [value]
    if isinstance(value, (list, tuple)):
        return [str(item) for item in value if item is not None]
    return []


def _workflow_trigger_config(data: dict[str, Any], event: str) -> dict[str, Any] | None:
    trigger = data.get("on")
    if trigger is None and True in data:
        trigger = data[True]
    if isinstance(trigger, str):
        return {} if trigger == event else None
    if isinstance(trigger, (list, tuple)):
        return {} if event in trigger else None
    if isinstance(trigger, dict):
        if event not in trigger:
            return None
        value = trigger.get(event)
        return value if isinstance(value, dict) else {}
    return None


def _filter_match(path: str, patterns: list[str]) -> bool:
    return any(glob_match(path, pattern.lstrip("!")) for pattern in patterns)


def _paths_allow_change(changed_files: tuple[str, ...], patterns: list[str], *, ignore: bool = False) -> bool:
    if not patterns:
        return True
    if not changed_files:
        return False
    if ignore:
        return any(not _filter_match(path, patterns) for path in changed_files)
    positive = [pattern for pattern in patterns if not pattern.startswith("!")]
    negative = [pattern[1:] for pattern in patterns if pattern.startswith("!")]
    for path in changed_files:
        positive_match = not positive or _filter_match(path, positive)
        negative_match = bool(negative) and _filter_match(path, negative)
        if positive_match and not negative_match:
            return True
    return False


def workflow_job_contexts(
    text: str, *, base_ref: str, changed_files: tuple[str, ...], event: str = "pull_request",
) -> tuple[str, ...]:
    """Return job check contexts this trusted workflow can produce for the PR."""
    data = parse_workflow_yaml(text)
    pull_request = _workflow_trigger_config(data, event)
    if pull_request is None:
        return ()

    types = _as_str_list(pull_request.get("types"))
    if types and not ({"synchronize", "opened", "reopened"} & set(types)):
        return ()
    branches = _as_str_list(pull_request.get("branches"))
    if branches and not _filter_match(base_ref, branches):
        return ()
    branches_ignore = _as_str_list(pull_request.get("branches-ignore"))
    if branches_ignore and _filter_match(base_ref, branches_ignore):
        return ()
    paths = _as_str_list(pull_request.get("paths"))
    if paths and not _paths_allow_change(changed_files, paths):
        return ()
    paths_ignore = _as_str_list(pull_request.get("paths-ignore"))
    if paths_ignore and not _paths_allow_change(changed_files, paths_ignore, ignore=True):
        return ()

    jobs = data.get("jobs")
    if not isinstance(jobs, dict):
        return ()
    contexts: list[str] = []
    for job_id, job in sorted(jobs.items()):
        job_data = job if isinstance(job, dict) else {}
        condition = job_data.get("if")
        if condition is False or (isinstance(condition, str) and condition.strip().lower() == "false"):
            continue
        name = job_data.get("name")
        context = str(name) if isinstance(name, str) and name else str(job_id)
        if "${{" in context:
            continue
        contexts.append(context)
    return tuple(dict.fromkeys(contexts))


# ---- evaluation ---------------------------------------------------------------


def _snapshot_evidence(snapshot: Snapshot, run_state: dict[str, Any] | None) -> dict[str, Any]:
    evidence: dict[str, Any] = {}
    embedded = getattr(snapshot, "doctor_evidence", None)
    if isinstance(embedded, dict):
        evidence.update(embedded)
    if run_state:
        for key in (
            "changed_files",
            "workflow_sources",
            "evidence_errors",
            "owner_contract",
            "contract_digest",
            "contract_issue_number",
            "repository",
        ):
            if key in run_state and key not in evidence:
                evidence[key] = run_state[key]
        nested = run_state.get("doctor_evidence")
        if isinstance(nested, dict):
            for key, value in nested.items():
                evidence.setdefault(key, value)
    return evidence


def _changed_files(snapshot: Snapshot, proof: stack_proof.StackProof | None, evidence: Mapping[str, Any]) -> tuple[str, ...]:
    del snapshot
    files = evidence.get("changed_files")
    if files is not None:
        return tuple(sorted(str(path) for path in files))
    if proof is not None:
        return tuple(sorted({change.path for change in proof.scoped_changes}))
    return ()


def _owner_contract(snapshot: Snapshot, run_state: dict[str, Any] | None, evidence: Mapping[str, Any]) -> dict[str, Any]:
    contract = evidence.get("owner_contract")
    if isinstance(contract, dict):
        return contract
    if run_state and isinstance(run_state.get("contract"), dict):
        return dict(run_state["contract"])
    if snapshot.contract is not None:
        return {"stack": snapshot.contract.to_canonical()}
    return {}


def _contract_present_finding(
    snapshot: Snapshot,
    *,
    proof: stack_proof.StackProof | None,
    run_state: dict[str, Any] | None,
    evidence: Mapping[str, Any],
) -> Finding:
    run_id = str((run_state or {}).get("run_id") or (snapshot.contract.run_id if snapshot.contract else "") or "<run-id>")
    issue_number = evidence.get("contract_issue_number") or (run_state or {}).get("issue_number") or snapshot.pr_number
    expected_digest = (
        (run_state or {}).get("contract_sha256")
        or evidence.get("contract_digest")
        or (canonical_digest(snapshot.contract) if snapshot.contract is not None else "unknown")
    )
    repair = (
        f"contract issue #{issue_number}: expected digest {expected_digest}; publish the current owner contract "
        f"with `autoloop publish-contract --run-id {run_id}` and re-run doctor"
    )

    expected_stack = proof is not None or bool((run_state or {}).get("stack")) or bool(
        isinstance((run_state or {}).get("contract"), dict) and (run_state or {})["contract"].get("stack")
    )
    if snapshot.contract is None:
        if expected_stack:
            return Finding(
                check_id=CHECK_CONTRACT_PRESENT,
                stage=FindingStage.PRE_REVIEW,
                status=FindingStatus.BLOCK,
                observed={"contract": None, "pr_number": snapshot.pr_number},
                expected={"contract": "versioned stack contract bound to this PR", "digest": expected_digest},
                repair=repair,
            )
        return Finding(
            check_id=CHECK_CONTRACT_PRESENT,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.PASS,
            observed={"contract": None, "mode": "legacy"},
            expected="legacy run: no versioned stack contract required",
            repair="",
        )

    stale_reasons: list[str] = []
    if snapshot.contract.pr_number != snapshot.pr_number:
        stale_reasons.append(f"contract PR #{snapshot.contract.pr_number} != live PR #{snapshot.pr_number}")
    state_run_id = (run_state or {}).get("run_id")
    if state_run_id and snapshot.contract.run_id != state_run_id:
        stale_reasons.append(f"contract run {snapshot.contract.run_id!r} != run {state_run_id!r}")
    repository = evidence.get("repository")
    if repository and snapshot.contract.repository != repository:
        stale_reasons.append(f"contract repository {snapshot.contract.repository!r} != {repository!r}")
    if proof is not None and proof.contract != snapshot.contract:
        stale_reasons.append("live contract does not equal the proved contract")
    contract_digest = evidence.get("contract_digest")
    state_digest = (run_state or {}).get("contract_sha256")
    if contract_digest and state_digest and contract_digest != state_digest:
        stale_reasons.append(f"contract digest {contract_digest} != run digest {state_digest}")
    stack_digest = (run_state or {}).get("stack_contract_digest")
    if stack_digest and canonical_digest(snapshot.contract) != stack_digest:
        stale_reasons.append(f"stack contract digest {canonical_digest(snapshot.contract)} != {stack_digest}")

    if stale_reasons:
        return Finding(
            check_id=CHECK_CONTRACT_PRESENT,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.BLOCK,
            observed={"stale_reasons": stale_reasons, "digest": contract_digest},
            expected={"contract": "current owner-published contract for this PR/run", "digest": expected_digest},
            repair=repair,
        )
    return Finding(
        check_id=CHECK_CONTRACT_PRESENT,
        stage=FindingStage.PRE_REVIEW,
        status=FindingStatus.PASS,
        observed={
            "run_id": snapshot.contract.run_id,
            "pr_number": snapshot.contract.pr_number,
            "digest": contract_digest or canonical_digest(snapshot.contract),
        },
        expected="current owner-published stack contract bound to this PR/run",
        repair="",
    )


def _parse_time(value: str | None) -> datetime | None:
    if not value:
        return None
    try:
        parsed = datetime.fromisoformat(value[:-1] + "+00:00" if value.endswith("Z") else value)
    except ValueError:
        return None
    return parsed.replace(tzinfo=UTC) if parsed.tzinfo is None else parsed


def _latest_label_event(events: tuple[LabelEvent, ...], label: str) -> LabelEvent | None:
    for event in reversed(events):
        if event.label == label:
            return event
    return None


def _owner_label_finding(
    snapshot: Snapshot,
    *,
    config: dict[str, Any],
    run_state: dict[str, Any] | None,
    evidence: Mapping[str, Any],
    changed_files: tuple[str, ...],
) -> Finding:
    policy_globs = [*(config.get("critical_policy_globs") or []), *EXTRA_SKILL_POLICY_GLOBS]
    policy_paths = sorted(path for path in changed_files if matches_any_glob(path, policy_globs))
    owner_contract = _owner_contract(snapshot, run_state, evidence)
    merge_mode = owner_contract.get("merge_mode") or (run_state or {}).get("merge_mode")

    required = {"owner-approved"}
    if policy_paths:
        required.add("allow-rule-edit")
    if merge_mode == "auto" or "allow-auto-merge" in snapshot.labels:
        required.add("allow-auto-merge")

    trusted_owners = set(config.get("trusted_owners") or [])
    current = set(snapshot.labels)
    pushed_at = _parse_time(snapshot.head_pushed_at)
    fresh: list[str] = []
    stale: list[str] = []
    missing: list[str] = []
    details: dict[str, dict[str, Any]] = {}
    for label in sorted(required):
        event = _latest_label_event(snapshot.label_events, label)
        is_fresh = False
        reason = "label is absent"
        if label in current and event is not None and event.action == "added":
            applied_at = _parse_time(event.created_at)
            if event.actor not in trusted_owners:
                reason = f"latest application actor {event.actor!r} is not a trusted owner"
            elif pushed_at is None:
                reason = "head push time is unavailable"
            elif applied_at is None:
                reason = "label event timestamp is malformed"
            elif applied_at > pushed_at:
                is_fresh = True
                reason = "owner-applied after the head push"
            else:
                reason = "latest owner application predates the head push"
        elif label in current:
            reason = "label is present but its latest event is a removal or is missing"
        details[label] = {
            "actor": event.actor if event else None,
            "created_at": event.created_at if event else None,
            "action": event.action if event else None,
            "reason": reason,
        }
        if is_fresh:
            fresh.append(label)
        elif label in current:
            stale.append(label)
        else:
            missing.append(label)

    observed = {
        "required": sorted(required),
        "fresh": fresh,
        "stale": stale,
        "missing": missing,
        "head_pushed_at": snapshot.head_pushed_at,
        "policy_paths": policy_paths,
        "events": details,
    }
    expected = {
        "labels": sorted(required),
        "actor": sorted(trusted_owners),
        "applied_after": snapshot.head_pushed_at,
    }
    if not stale and not missing:
        return Finding(
            check_id=CHECK_AUTH_OWNER_LABELS,
            stage=FindingStage.MERGE,
            status=FindingStatus.PASS,
            observed=observed,
            expected=expected,
            repair="",
        )
    labels_needed = sorted(set(stale + missing))
    push_text = snapshot.head_pushed_at or "the current head push"
    repair = "; ".join(f"owner applies {label} after push {push_text}" for label in labels_needed)
    return Finding(
        check_id=CHECK_AUTH_OWNER_LABELS,
        stage=FindingStage.MERGE,
        status=FindingStatus.PENDING,
        observed=observed,
        expected=expected,
        repair=repair,
    )


def _checks_producible_finding(
    snapshot: Snapshot,
    *,
    changed_files: tuple[str, ...],
    evidence: Mapping[str, Any],
) -> Finding:
    required = tuple(snapshot.required_contexts)
    if not required:
        return Finding(
            check_id=CHECKS_PRODUCIBLE,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.PASS,
            observed={"required_contexts": []},
            expected="no required status contexts",
            repair="",
        )

    errors = list(evidence.get("evidence_errors") or ())
    workflow_sources = evidence.get("workflow_sources")
    if errors:
        return Finding(
            check_id=CHECKS_PRODUCIBLE,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.ERROR,
            observed={"errors": errors},
            expected="trusted default-branch workflow evidence readable as Git blobs",
            repair="fetch the trusted default branch and re-run doctor; do not execute candidate code",
        )
    if workflow_sources is None:
        return Finding(
            check_id=CHECKS_PRODUCIBLE,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.ERROR,
            observed={"workflow_sources": None},
            expected="trusted default-branch workflow evidence",
            repair="collect trusted workflows from the default branch before evaluation",
        )

    producers: dict[str, list[str]] = {}
    for path, text in sorted((workflow_sources or {}).items()):
        try:
            contexts = workflow_job_contexts(str(text), base_ref=snapshot.base_ref, changed_files=changed_files)
        except (TypeError, ValueError, KeyError, AttributeError) as exc:
            return Finding(
                check_id=CHECKS_PRODUCIBLE,
                stage=FindingStage.PRE_REVIEW,
                status=FindingStatus.ERROR,
                observed={"workflow": path, "error": str(exc)},
                expected="parseable trusted workflow YAML",
                repair=f"fix trusted workflow {path} on the default branch",
            )
        for context in contexts:
            if context != RULE_EDIT_CONTEXT:
                producers.setdefault(context, []).append(str(path))

    # Rule-edit provenance only comes from the live collector. A checkpoint
    # cannot supply this evidence or nominate a same-named ordinary job.
    rule_edit = (getattr(snapshot, "doctor_evidence", {}) or {}).get("rule_edit_guard", {})
    if rule_edit.get("producer") == RULE_EDIT_WORKFLOW:
        producers[RULE_EDIT_CONTEXT] = [RULE_EDIT_WORKFLOW]
    unproducible = [context for context in required if context not in producers]
    observed_runs: dict[str, str | None] = {}
    for context, conclusion in snapshot.check_runs:
        if context != RULE_EDIT_CONTEXT:
            observed_runs.setdefault(context, conclusion)
    if RULE_EDIT_CONTEXT in producers:
        observed_runs[RULE_EDIT_CONTEXT] = rule_edit.get("conclusion")
    incomplete = [context for context in required if context in producers and not observed_runs.get(context)]
    failing = [
        context
        for context in required
        if context in producers and observed_runs.get(context) not in (
            (None, "success") if context == RULE_EDIT_CONTEXT else (None, "success", "neutral", "skipped")
        )
    ]
    observed = {
        "required_contexts": list(required),
        "producers": {context: producers.get(context, []) for context in required},
        "changed_files": list(changed_files),
        "check_runs": {context: observed_runs.get(context) for context in required},
        "unproducible": unproducible,
        "incomplete": incomplete,
        "failing": failing,
    }
    expected = {"every_required_context": "a trusted workflow producer and a successful current check run"}
    if RULE_EDIT_CONTEXT in required:
        observed["rule_edit_guard"] = rule_edit
        expected[RULE_EDIT_CONTEXT] = "a successful current trusted-base pull_request_target attempt"
    if unproducible:
        repairs = []
        for context in unproducible:
            if context == RULE_EDIT_CONTEXT:
                repairs.append(
                    f"verify the trusted default-base producer in {RULE_EDIT_WORKFLOW}: "
                    f"{rule_edit.get('problem', 'live rule-edit producer evidence is unavailable')}"
                )
                continue
            candidate_workflow = next(iter(sorted((workflow_sources or {}).keys())), ".github/workflows/<workflow>.yml")
            repairs.append(
                f"required context {context} has no producer; fix {candidate_workflow} so a job named {context} "
                f"triggers on pull_request for {snapshot.base_ref} and this PR's paths"
            )
        return Finding(
            check_id=CHECKS_PRODUCIBLE,
            stage=FindingStage.PRE_REVIEW,
            status=FindingStatus.BLOCK,
            observed=observed,
            expected=expected,
            repair="; ".join(repairs),
        )
    if failing:
        return Finding(
            check_id=CHECKS_PRODUCIBLE,
            stage=FindingStage.MERGE,
            status=FindingStatus.BLOCK,
            observed=observed,
            expected=expected,
            repair="inspect and fix failing required check run(s): " + ", ".join(failing),
        )
    if incomplete:
        repair = "wait for required candidate CI context(s) to complete: " + ", ".join(incomplete)
        if RULE_EDIT_CONTEXT in incomplete:
            repair += f"; {rule_edit.get('problem', 'collect the current trusted rule-edit attempt')}"
        return Finding(
            check_id=CHECKS_PRODUCIBLE,
            stage=FindingStage.MERGE,
            status=FindingStatus.PENDING,
            observed=observed,
            expected=expected,
            repair=repair,
        )
    return Finding(
        check_id=CHECKS_PRODUCIBLE,
        stage=FindingStage.PRE_REVIEW,
        status=FindingStatus.PASS,
        observed=observed,
        expected=expected,
        repair="",
    )


def _threads_finding(snapshot: Snapshot) -> Finding:
    if not snapshot.unresolved_thread_urls:
        return Finding(
            check_id=CHECK_THREADS_RESOLVED,
            stage=FindingStage.MERGE,
            status=FindingStatus.PASS,
            observed={"unresolved_urls": []},
            expected="all review threads resolved",
            repair="",
        )
    urls = list(snapshot.unresolved_thread_urls)
    return Finding(
        check_id=CHECK_THREADS_RESOLVED,
        stage=FindingStage.MERGE,
        status=FindingStatus.PENDING,
        observed={"unresolved_urls": urls},
        expected="all review threads resolved",
        repair="resolve unresolved review thread(s) and re-run doctor: " + ", ".join(urls),
    )


def _decode_review_identity(value: Any) -> ReviewIdentity | None:
    if value is None or isinstance(value, ReviewIdentity):
        return value
    if isinstance(value, Mapping):
        return ReviewIdentity.from_canonical(value)
    return None


def _reviewed_identity(run_state: dict[str, Any] | None) -> ReviewIdentity | None:
    if not run_state:
        return None
    reviewers = run_state.get("reviewers") or {}
    if not isinstance(reviewers, Mapping):
        reviewers = {}
    required_stages = [
        stage
        for stage, enabled in (("cloud", reviewers.get("cloud", True)), ("deep", reviewers.get("deep", True)))
        if enabled
    ]
    if not required_stages:
        return None
    reviews = run_state.get("reviews")
    if not isinstance(reviews, list):
        return None
    passing: list[ReviewIdentity] = []
    for stage in required_stages:
        stage_identity = None
        for review in reversed(reviews):
            if (
                isinstance(review, dict)
                and review.get("stage") == stage
                and review.get("verdict") == "pass"
                and review.get("review_identity") is not None
            ):
                stage_identity = _decode_review_identity(review.get("review_identity"))
                break
        if stage_identity is None:
            return None
        passing.append(stage_identity)
    first = passing[0]
    return first if all(identity == first for identity in passing) else None


def evaluate(
    snapshot: Snapshot,
    *,
    config: dict[str, Any],
    proof: stack_proof.StackProof | None,
    run_state: dict[str, Any] | None,
    stage: FindingStage,
) -> list[Finding]:
    """Evaluate shared and doctor-owned gate predicates against a snapshot."""
    stage = FindingStage(stage)
    del stage  # stage is interpreted by Finding.is_blocking_at/exit_code, not by mutating evidence.
    evidence = _snapshot_evidence(snapshot, run_state)
    findings: list[Finding] = []

    run_base_sha = (run_state or {}).get("base_sha")
    if proof is not None:
        findings.extend(stack_proof.predicate_checkpoint(proof.inventory))
        findings.extend(
            stack_proof.predicate_base(
                snapshot.contract,
                pr_base_ref=snapshot.base_ref,
                pr_base_sha=snapshot.base_sha,
                run_base_sha=run_base_sha,
                parent=proof.parent,
            )
        )
        contract_obj = _owner_contract(snapshot, run_state, evidence)
        run_id = snapshot.contract.run_id if snapshot.contract is not None else str((run_state or {}).get("run_id") or proof.contract.run_id)
        findings.extend(stack_proof.predicate_scope(proof.scoped_changes, contract_obj, run_id=run_id))
        reviewed_identity = _reviewed_identity(run_state)
        reviewers = ((run_state or {}).get("reviewers") or contract_obj.get("reviewers") or {})
        if isinstance(reviewers, dict) and not reviewers.get("cloud", True) and not reviewers.get("deep", True):
            reviewed_identity = proof.review_identity
        findings.extend(stack_proof.predicate_review_identity(proof.review_identity, reviewed_identity))
    elif run_state is None:
        findings.append(
            Finding(
                check_id=stack_proof.CHECK_BASE_BINDING,
                stage=FindingStage.PRE_REVIEW,
                status=FindingStatus.PASS,
                observed="not enrolled",
                expected="ordinary non-enrolled PR",
                repair="",
            )
        )
    else:
        findings.extend(
            stack_proof.predicate_base(
                None,
                pr_base_ref=snapshot.base_ref,
                pr_base_sha=snapshot.base_sha,
                run_base_sha=run_base_sha,
                parent=None,
            )
        )

    changed_files = _changed_files(snapshot, proof, evidence)
    findings.append(_contract_present_finding(snapshot, proof=proof, run_state=run_state, evidence=evidence))
    findings.append(
        _owner_label_finding(
            snapshot,
            config=config,
            run_state=run_state,
            evidence=evidence,
            changed_files=changed_files,
        )
    )
    findings.append(_checks_producible_finding(snapshot, changed_files=changed_files, evidence=evidence))
    findings.append(_threads_finding(snapshot))
    return findings


# ---- rendering and exits ------------------------------------------------------


def _jsonable(value: Any) -> Any:
    if isinstance(value, tuple):
        return [_jsonable(item) for item in value]
    if isinstance(value, list):
        return [_jsonable(item) for item in value]
    if isinstance(value, dict):
        return {str(key): _jsonable(value[key]) for key in sorted(value, key=str)}
    return value


def _sort_key(finding: Finding) -> tuple[str, int, str, str]:
    canonical = json.dumps(_jsonable(finding.observed), sort_keys=True, separators=(",", ":"), default=str)
    return (finding.check_id, _STAGE_ORDER[finding.stage], finding.status.value, canonical)


def render(findings: list[Finding], *, json_out: bool, stage: FindingStage = FindingStage.PRE_REVIEW) -> str:
    rows = [
        {
            "check_id": finding.check_id,
            "stage": finding.stage.value,
            "status": finding.status.value,
            "observed": _jsonable(finding.observed),
            "expected": _jsonable(finding.expected),
            "repair": finding.repair,
        }
        for finding in sorted(findings, key=_sort_key)
    ]
    if json_out:
        return json.dumps({"stage": FindingStage(stage).value, "exit_code": exit_code(findings, FindingStage(stage)), "findings": rows}, indent=2) + "\n"

    headers = ("check_id", "stage", "status", "observed", "expected", "repair")
    rendered_rows = []
    for row in rows:
        rendered_rows.append(
            (
                row["check_id"],
                row["stage"],
                row["status"],
                json.dumps(row["observed"], sort_keys=True, separators=(",", ":"), default=str),
                json.dumps(row["expected"], sort_keys=True, separators=(",", ":"), default=str),
                row["repair"],
            )
        )
    widths = [len(header) for header in headers]
    for row in rendered_rows:
        for idx, cell in enumerate(row):
            widths[idx] = max(widths[idx], len(cell))
    lines = [" | ".join(header.ljust(widths[idx]) for idx, header in enumerate(headers))]
    lines.append("-+-".join("-" * width for width in widths))
    for row in rendered_rows:
        lines.append(" | ".join(cell.ljust(widths[idx]) for idx, cell in enumerate(row)))
    return "\n".join(lines) + "\n"


def exit_code(findings: list[Finding], stage: FindingStage | str) -> int:
    at_stage = FindingStage(stage)
    if any(finding.status is FindingStatus.ERROR for finding in findings):
        return 3
    if any(finding.is_blocking_at(at_stage) for finding in findings):
        return 2
    return 0


__all__ = [
    "CHECKS_PRODUCIBLE",
    "CHECK_AUTH_OWNER_LABELS",
    "CHECK_CONTRACT_PRESENT",
    "CHECK_THREADS_RESOLVED",
    "RULES_READ_PERMISSION",
    "DoctorAccessError",
    "DoctorError",
    "DoctorEvidenceError",
    "DoctorMovedError",
    "collect_snapshot",
    "evaluate",
    "exit_code",
    "extract_required_contexts",
    "get_all_review_threads",
    "get_branch_rules",
    "get_pr",
    "get_pr_files",
    "parse_workflow_yaml",
    "render",
    "workflow_job_contexts",
]
