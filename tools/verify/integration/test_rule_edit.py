from __future__ import annotations

import io
import json
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.rule_edit import WEAKENING_LOG, RuleEditResult, authenticate_label, check, main

REPO_SLUG = "Morris-Zin/Embryo"
PR = 42
LABEL = "allow-rule-edit"
OWNER = "Morris-Zin"
PUSHED_AT = "2026-01-01T10:00:00Z"
APPROVED_AT = "2026-01-01T10:01:00Z"
JUDGE_PATH = "tools/verify/kernel/example.py"


def log_entry(**overrides):
	return json.dumps({
		"pr": PR, "reason": "Update the judge", "paths": [JUDGE_PATH], "report_sha256": "a" * 64, **overrides,
	}) + "\n"


def label_event(*, actor=OWNER, applied_at=APPROVED_AT, event="labeled"):
	return {
		"event": event, "actor": {"login": actor}, "label": {"name": LABEL}, "created_at": applied_at,
	}


def fake_gh(head, events, *, labels=(LABEL,)):
	responses = {
		f"repos/{REPO_SLUG}/pulls/{PR}": {
			"head": {"sha": head, "ref": "feature", "repo": {"full_name": REPO_SLUG}},
			"labels": [{"name": label} for label in labels],
		},
		f"repos/{REPO_SLUG}/issues/{PR}/events": events,
		f"repos/{REPO_SLUG}/activity": [{"after": head, "timestamp": PUSHED_AT}],
	}
	# A missing endpoint fails the command, as gh would on an unreadable API response.
	return (
		sys.executable, "-c",
		"import sys, json\nprint(json.dumps(json.loads(sys.argv[1])[sys.argv[-1].split('?')[0]]))",
		json.dumps(responses),
	)


class RuleEditTests(unittest.TestCase):
	def setUp(self):
		directory = tempfile.TemporaryDirectory()
		self.addCleanup(directory.cleanup)
		self.repo = Path(directory.name)
		self.git("init", "--quiet")
		self.base = self.commit(JUDGE_PATH, "value = 1\n")

	def git(self, *args):
		result = subprocess.run(
			[
				"git", "-c", f"user.name={OWNER}", "-c", "user.email=owner@example.com",
				"-c", "commit.gpgsign=false", *args,
			],
			cwd=self.repo, capture_output=True, text=True, check=True,
		)
		return result.stdout.strip()

	def commit(self, path, content):
		file = self.repo / path
		file.parent.mkdir(parents=True, exist_ok=True)
		file.write_text(content, encoding="utf-8")
		self.git("add", "--", path)
		self.git("commit", "--quiet", "-m", f"Change {path}")
		return self.git("rev-parse", "HEAD")

	def check_cli(self, head, gh_command):
		def authenticate(repo_slug, pr, head_sha):
			return authenticate_label(repo_slug, pr, head_sha, gh=gh_command)

		stdout = io.StringIO()
		with patch("verify.rule_edit.authenticate_label", side_effect=authenticate), redirect_stdout(stdout):
			status = main([
				"--repo", str(self.repo), "--base", self.base, "--head", head,
				"--pr", str(PR), "--repo-slug", REPO_SLUG,
			])
		return status, stdout.getvalue()

	def test_no_judge_side_changes(self):
		head = self.commit("README.md", "Docs\n")
		self.assertEqual(check(self.repo, self.base, head, label_ok=False), RuleEditResult((), False, True))

	def test_additive_law_passes_without_approval(self):
		head = self.commit("tools/verify/packs/example/laws/new_law.py", "law = True\n")
		self.assertEqual(check(self.repo, self.base, head, label_ok=False), RuleEditResult((), False, True))

	def test_owner_commit_is_blocked_until_label_is_authenticated(self):
		self.commit(JUDGE_PATH, "value = 2\n")
		head = self.commit(WEAKENING_LOG, log_entry())
		blocked = (1, f"rule-edit: BLOCKED — 1 judge-side paths changed without {LABEL}: {JUDGE_PATH}\n")
		self.assertEqual(self.check_cli(head, fake_gh(head, [], labels=())), blocked)
		self.assertEqual(
			self.check_cli("HEAD", fake_gh(head, [label_event()])),
			(0, f"rule-edit: ok ({LABEL} authenticated)\n"),
		)

	def test_label_requires_log_entry(self):
		head = self.commit(JUDGE_PATH, "value = 2\n")
		self.assertEqual(
			self.check_cli(head, fake_gh(head, [label_event()])),
			(1, f"rule-edit: BLOCKED — {LABEL} requires a weakening-log entry: append one JSON line\n"),
		)
		self.assertFalse(check(self.repo, self.base, head, label_ok=True, pr_number=PR).passed)

	def test_log_entry_matches_pr_and_all_sorted_judge_paths(self):
		second_path = "tools/verify/kernel/other.py"
		self.commit(JUDGE_PATH, "value = 2\n")
		self.commit(second_path, "value = 3\n")
		paths = [JUDGE_PATH, second_path]
		for overrides in ({"pr": PR + 1, "paths": paths}, {"paths": paths[::-1]}, {"reason": " ", "paths": paths}):
			with self.subTest(overrides=overrides):
				head = self.commit(WEAKENING_LOG, log_entry(**overrides))
				status, output = self.check_cli(head, fake_gh(head, [label_event()]))
				self.assertEqual(status, 1)
				self.assertIn("requires a weakening-log entry", output)
		head = self.commit(WEAKENING_LOG, log_entry(paths=paths))
		self.assertTrue(check(self.repo, self.base, head, label_ok=True, pr_number=PR).passed)

	def test_log_entry_requires_report_sha256_in_lowercase_hex(self):
		self.commit(JUDGE_PATH, "value = 2\n")
		missing = json.loads(log_entry())
		del missing["report_sha256"]
		for invalid in (json.dumps(missing) + "\n", log_entry(report_sha256="A" * 64), log_entry(report_sha256="a" * 63)):
			with self.subTest(entry=invalid):
				head = self.commit(WEAKENING_LOG, invalid)
				result = check(self.repo, self.base, head, label_ok=True, pr_number=PR)
				self.assertFalse(result.passed)
				self.assertIn("report_sha256 must be a lowercase SHA-256 digest", result.log_error)

	def test_log_entry_must_preserve_existing_entries(self):
		previous = log_entry(pr=PR - 1)
		self.base = self.commit(WEAKENING_LOG, previous)
		self.commit(JUDGE_PATH, "value = 2\n")
		for invalid in (log_entry(), log_entry(pr=PR - 1, reason="Rewrite") + log_entry(), previous + log_entry() * 2):
			with self.subTest(invalid=invalid):
				head = self.commit(WEAKENING_LOG, invalid)
				status, output = self.check_cli(head, fake_gh(head, [label_event()]))
				self.assertEqual(status, 1)
				self.assertIn("requires a weakening-log entry", output)
		head = self.commit(WEAKENING_LOG, previous + log_entry())
		self.assertTrue(check(self.repo, self.base, head, label_ok=True, pr_number=PR).passed)

	def test_existing_log_cannot_change_in_docs_only_pr(self):
		self.base = self.commit(WEAKENING_LOG, log_entry(pr=PR - 1))
		head = self.commit(WEAKENING_LOG, "")
		self.assertEqual(
			self.check_cli(head, fake_gh(head, [], labels=())),
			(1, "rule-edit: BLOCKED — weakening log can only change with a judge-side edit\n"),
		)

	def test_gh_failure_blocks_judge_changes(self):
		head = self.commit(JUDGE_PATH, "value = 2\n")
		status, output = self.check_cli(head, (sys.executable, "-c", "raise SystemExit(1)"))
		self.assertEqual(status, 1)
		self.assertIn("rule-edit: BLOCKED", output)


class AuthenticationTests(unittest.TestCase):
	def test_label_before_last_push_is_stale(self):
		head = "a" * 40
		gh = fake_gh(head, [label_event(applied_at="2026-01-01T09:59:00Z")])
		self.assertFalse(authenticate_label(REPO_SLUG, PR, head, gh=gh))

	def test_latest_label_from_non_owner_is_rejected(self):
		head = "a" * 40
		gh = fake_gh(head, [label_event(), label_event(event="unlabeled"), label_event(actor="contributor")])
		self.assertFalse(authenticate_label(REPO_SLUG, PR, head, gh=gh))

	def test_owner_label_must_still_be_present(self):
		head = "a" * 40
		gh = fake_gh(head, [label_event()], labels=())
		self.assertFalse(authenticate_label(REPO_SLUG, PR, head, gh=gh))

	def test_pr_head_must_match(self):
		gh = fake_gh("b" * 40, [label_event()])
		self.assertFalse(authenticate_label(REPO_SLUG, PR, "a" * 40, gh=gh))
