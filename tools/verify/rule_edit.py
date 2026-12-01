"""Require fresh owner approval for changes that can alter the judge."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
from collections.abc import Sequence
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

from autoloop.guard import GitHubAPIClient, GuardError, _has_owner_label_event, git_rev_parse, load_config
from verify.kernel.manifest import classify_changes, manifest_from_git, requires_rule_edit
from verify.kernel.model import KernelError

LABEL = "allow-rule-edit"
WEAKENING_LOG = "docs/verification/weakening-log.jsonl"
TOOLING_ROOT = Path(__file__).resolve().parents[2]


@dataclass(frozen=True)
class RuleEditResult:
	required_paths: tuple[str, ...]
	label_ok: bool
	passed: bool
	log_error: str | None = None


def _log_blob(repo: Path, rev: str) -> bytes | None:
	def git(*args: str) -> bytes:
		return subprocess.run(
			["git", *args], cwd=repo, stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=20,
		).stdout

	entry = git("ls-tree", "-z", rev, "--", WEAKENING_LOG)
	if not entry:
		return None
	mode, object_type, oid = entry.split(b"\t", 1)[0].split()
	if (mode, object_type) != (b"100644", b"blob"):
		raise ValueError("weakening log must be a regular non-executable file")
	return git("cat-file", "blob", oid.decode("ascii"))


def _unique_fields(fields: list[tuple[str, Any]]) -> dict[str, Any]:
	entry = dict(fields)
	if len(entry) != len(fields):
		raise ValueError("weakening log entry contains duplicate JSON keys")
	return entry


def _check_log(
	repo: Path, base_rev: str, head_rev: str, required: tuple[str, ...], pr_number: int | None,
) -> None:
	base = _log_blob(repo, base_rev)
	head = _log_blob(repo, head_rev)
	if not required:
		if base != head:
			raise ValueError("weakening log can only change with a judge-side edit")
		return
	if head is None or head == base:
		raise ValueError("append one JSON line")
	base = base or b""
	if not head.startswith(base) or (base and not base.endswith(b"\n")):
		raise ValueError("existing log entries must be preserved byte for byte")
	added = head[len(base):]
	if not added.endswith(b"\n") or added.count(b"\n") != 1 or b"\r" in added:
		raise ValueError("append exactly one newline-terminated JSON line")
	entry = json.loads(added.decode("utf-8"), object_pairs_hook=_unique_fields)
	if not isinstance(entry, dict):
		raise ValueError("weakening log entry must be a JSON object")
	if entry.keys() - {"pr", "reason", "paths", "report_digest"}:
		raise ValueError("weakening log entry contains unknown fields")
	if type(entry.get("pr")) is not int or entry["pr"] != pr_number:
		raise ValueError("pr must be the current PR number")
	if not isinstance(entry.get("reason"), str) or not entry["reason"].strip():
		raise ValueError("reason must be a non-empty string")
	if entry.get("paths") != list(required):
		raise ValueError("paths must match the sorted judge-side paths requiring approval")
	if "report_digest" in entry and (
		not isinstance(entry["report_digest"], str) or not re.fullmatch(r"[0-9a-f]{64}", entry["report_digest"])
	):
		raise ValueError("report_digest must be a lowercase SHA-256 digest")


def check(
	repo: str | Path, base_rev: str, head_rev: str, *, label_ok: bool, pr_number: int | None = None,
) -> RuleEditResult:
	"""Compare committed judge inventories and validate the log from Git objects."""
	root = Path(repo)
	return _check_revisions(root, git_rev_parse(root, base_rev), git_rev_parse(root, head_rev), label_ok, pr_number)


def _check_revisions(
	repo: Path, base_sha: str, head_sha: str, label_ok: bool, pr_number: int | None,
) -> RuleEditResult:
	base = manifest_from_git(repo, base_sha)
	head = manifest_from_git(repo, head_sha)
	required = requires_rule_edit(classify_changes(base, head))
	return _check_approval(repo, base_sha, head_sha, RuleEditResult(required, label_ok, False), pr_number)


def _check_approval(
	repo: Path, base_sha: str, head_sha: str, result: RuleEditResult, pr_number: int | None,
) -> RuleEditResult:
	if result.required_paths and not result.label_ok:
		return result
	try:
		_check_log(repo, base_sha, head_sha, result.required_paths, pr_number)
	except (ValueError, RecursionError, OSError, subprocess.SubprocessError) as exc:
		return replace(result, passed=False, log_error=" ".join(str(exc).splitlines()))
	return replace(result, passed=True)


class _GhClient(GitHubAPIClient):
	"""Use gh for transport while retaining the guard's REST lookups."""

	def __init__(self, repo_slug: str, gh: str | Path | Sequence[str]) -> None:
		super().__init__(repo_slug)
		self.command = [str(gh)] if isinstance(gh, (str, Path)) else list(gh)

	def _request_json(self, url: str, *, method: str = "GET", payload: dict[str, Any] | None = None) -> Any:
		if method != "GET" or payload is not None:
			raise GuardError("rule-edit authentication only reads GitHub REST data")
		endpoint = url.removeprefix(f"{self.api_url}/")
		result = subprocess.run(
			[
				*self.command, "api", "--hostname", "github.com", "--method", method,
				"-H", "X-GitHub-Api-Version: 2022-11-28", "--", endpoint,
			],
			stdin=subprocess.DEVNULL,
			capture_output=True,
			check=True,
			timeout=20,
		)
		return json.loads(result.stdout)


def authenticate_label(
	repo_slug: str, pr_number: int, head_sha: str, *, gh: str | Path | Sequence[str] = "gh",
) -> bool:
	"""Check the live PR label and the guard's owner label-event rule."""
	if pr_number < 1 or not re.fullmatch(r"[\w.-]+/[\w.-]+", repo_slug, flags=re.ASCII):
		return False
	try:
		owners = set(load_config(TOOLING_ROOT)["trusted_owners"])
		client = _GhClient(repo_slug, gh)
		pr = client._request_json(f"{client.api_url}/repos/{repo_slug}/pulls/{pr_number}")
		if pr["head"]["sha"] != head_sha or not any(label["name"] == LABEL for label in pr["labels"]):
			return False
		events = client.get_pr_events(pr_number)
		pushed_at = client.get_head_push_time(pr_number, head_sha)
		return _has_owner_label_event(events, LABEL, owners, pushed_at)
	except (GuardError, OSError, subprocess.SubprocessError, ValueError, KeyError, AttributeError, TypeError):
		return False


def main(argv: Sequence[str] | None = None) -> int:
	parser = argparse.ArgumentParser(prog="rule-edit-check")
	parser.add_argument("--repo", type=Path, required=True)
	parser.add_argument("--base", required=True)
	parser.add_argument("--head", required=True)
	parser.add_argument("--pr", type=int)
	parser.add_argument("--repo-slug")
	args = parser.parse_args(argv)
	if (args.pr is None) != (args.repo_slug is None):
		parser.error("--pr and --repo-slug must be supplied together")

	try:
		head_sha = git_rev_parse(args.repo, args.head)
		base_sha = git_rev_parse(args.repo, args.base)
		result = _check_revisions(args.repo, base_sha, head_sha, False, args.pr)
	except (GuardError, KernelError, OSError) as exc:
		detail = " ".join(str(exc).splitlines())
		print(f"rule-edit: BLOCKED — {detail}")
		return 1

	if result.required_paths and args.pr is not None:
		label_ok = authenticate_label(args.repo_slug, args.pr, head_sha)
		result = _check_approval(args.repo, base_sha, head_sha, replace(result, label_ok=label_ok), args.pr)
	if result.log_error is not None:
		if result.required_paths:
			print(f"rule-edit: BLOCKED — {LABEL} requires a weakening-log entry: {result.log_error}")
		else:
			print(f"rule-edit: BLOCKED — {result.log_error}")
	elif not result.required_paths:
		print("rule-edit: ok (no judge-side changes)")
	elif result.passed:
		print("rule-edit: ok (allow-rule-edit authenticated)")
	else:
		paths = ", ".join(repr(path)[1:-1] for path in result.required_paths)
		print(f"rule-edit: BLOCKED — {len(result.required_paths)} judge-side paths changed without {LABEL}: {paths}")
	return 0 if result.passed else 1
