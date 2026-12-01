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
TOOLING_ROOT = Path(__file__).resolve().parents[2]


@dataclass(frozen=True)
class RuleEditResult:
	required_paths: tuple[str, ...]
	label_ok: bool
	passed: bool


def check(repo: str | Path, base_rev: str, head_rev: str, *, label_ok: bool) -> RuleEditResult:
	"""Compare committed judge inventories using the base gate's rules."""
	base = manifest_from_git(repo, base_rev)
	head = manifest_from_git(repo, head_rev)
	required = requires_rule_edit(classify_changes(base, head))
	return RuleEditResult(required, label_ok, not required or label_ok)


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
		result = check(args.repo, args.base, head_sha, label_ok=False)
	except (GuardError, KernelError, OSError) as exc:
		detail = " ".join(str(exc).splitlines())
		print(f"rule-edit: BLOCKED — {detail}")
		return 1

	if result.required_paths and args.pr is not None:
		label_ok = authenticate_label(args.repo_slug, args.pr, head_sha)
		result = replace(result, label_ok=label_ok, passed=label_ok)
	if not result.required_paths:
		print("rule-edit: ok (no judge-side changes)")
	elif result.passed:
		print("rule-edit: ok (allow-rule-edit authenticated)")
	else:
		paths = ", ".join(repr(path)[1:-1] for path in result.required_paths)
		print(f"rule-edit: BLOCKED — {len(result.required_paths)} judge-side paths changed without {LABEL}: {paths}")
	return 0 if result.passed else 1
