from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from verify.kernel.canaries import KillMatrix
from verify.kernel.fixtures import save_fixture
from verify.kernel.registry import Registry
from verify.weakening_ci import _canary_world_digest, _render

VERIFY_DIR = Path(__file__).resolve().parents[1]
PACK = """\
from verify.kernel.model import LawKind, LawSpec
from .worlds import ToyWorld

def law(ctx):
    ctx.check(ctx.world.snapshot())

def register(registry):
    registry.register_world("toy.false", ToyWorld)
    registry.register(LawSpec(id="toy.check", kind=LawKind.INVARIANT, func=law, world="toy.false"))
"""
WORLDS = """\
class ToyWorld:
    def reset(self):
        pass

    def snapshot(self):
        return False
"""
CANARIES = """\
def canaries():
    return [{"case_id": "toy.false", "law_ids": ["toy.check"], "world": "toy.false", "description": "Defect"}]
"""


class WeakeningCITests(unittest.TestCase):
	def setUp(self):
		directory = tempfile.TemporaryDirectory()
		self.addCleanup(directory.cleanup)
		self.root = Path(directory.name)
		self.repo = self.root / "repo"
		self.repo.mkdir()
		self.git("init", "--quiet")
		verify = self.repo / "tools/verify"
		self.pack = verify / "packs/toy/__init__.py"
		self.pack.parent.mkdir(parents=True)
		for package in (verify, verify / "packs"):
			(package / "__init__.py").touch()
		shutil.copytree(VERIFY_DIR / "kernel", verify / "kernel", ignore=shutil.ignore_patterns("__pycache__"))
		self.pack.write_text(PACK, encoding="utf-8")
		self.worlds = self.pack.with_name("worlds.py")
		self.worlds.write_text(WORLDS, encoding="utf-8")
		self.canaries = self.pack.with_name("canaries.py")
		self.canaries.write_text(CANARIES, encoding="utf-8")
		self.base = self.commit()
		self.report = self.root / "weakening-report.md"
		self.summary = self.root / "summary.md"

	def git(self, *args):
		return subprocess.run(
			["git", "-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false", *args],
			cwd=self.repo, capture_output=True, text=True, check=True,
		).stdout.strip()

	def commit(self):
		self.git("add", "-A")
		self.git("commit", "--quiet", "-m", "Test revision")
		return self.git("rev-parse", "HEAD")

	def run_report(self, head):
		self.git("checkout", "--quiet", "--detach", self.base)
		return subprocess.run(
			[sys.executable, "-IB", str(VERIFY_DIR / "weakening_ci.py"), "--head", head, "--out", str(self.report)],
			cwd=self.repo, env={**os.environ, "GITHUB_STEP_SUMMARY": str(self.summary)},
			capture_output=True, text=True, timeout=45, check=False,
		)

	def test_lost_kill_from_frozen_base_canary_is_disclosed_and_succeeds(self):
		fixtures = self.repo / "tools/verify/fixtures"
		fixture = save_fixture(fixtures, "toy.check", 1, ())
		self.base = self.commit()
		self.pack.write_text(PACK.replace("ctx.check(ctx.world.snapshot())", "ctx.check(True)"), encoding="utf-8")
		self.canaries.unlink()
		(fixtures / f"{fixture.case_id}.json").unlink()
		head = self.commit()
		result = self.run_report(head)
		self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
		report = self.report.read_text(encoding="utf-8")
		self.assertIn("## Lost kills\n- `toy.false` / `toy.check`", report)
		self.assertIn("<code>killed</code> | <code>survived</code>", report)
		self.assertIn(f"<code>{fixture.case_id}</code> | <code>toy.check</code> | <code>fail</code> | <code>pass</code>", report)
		self.assertIn(head, report)
		self.assertEqual(self.summary.read_text(encoding="utf-8"), report)
		body = report.split("\n## Revisions and log entry\n", 1)[0]
		digest = hashlib.sha256(body.encode("utf-8")).hexdigest()
		self.assertIn(f"- `report_sha256` `{digest}`", report)
		self.assertEqual(self.git("worktree", "list", "--porcelain").count("worktree "), 1)

	def test_changed_defective_world_makes_two_kills_incomparable(self):
		self.pack.write_text(
			PACK.replace("ctx.check(ctx.world.snapshot())", "ctx.world.snapshot()\n    ctx.check(True)"), encoding="utf-8",
		)
		self.worlds.write_text(WORLDS.replace("return False", 'raise AssertionError("cannot snapshot")'), encoding="utf-8")
		result = self.run_report(self.commit())
		self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
		report = self.report.read_text(encoding="utf-8")
		self.assertIn("Status: weakened", report)
		self.assertNotIn("## Lost kills", report)
		row = next(line for line in report.splitlines() if line.startswith("| <code>toy.false</code>"))
		self.assertRegex(row, r"<code>toy\.check</code> \| <code>killed</code> \| <code>killed</code>")
		self.assertIn("<code>incomparable</code>", row)
		base_digest, head_digest = row.split(" | ")[4:6]
		self.assertRegex(base_digest, r"<code>[0-9a-f]{64}</code>")
		self.assertRegex(head_digest, r"<code>[0-9a-f]{64}</code>")
		self.assertNotEqual(base_digest, head_digest)

	def test_fails_if_candidate_cannot_produce_matrix(self):
		self.pack.write_text('raise RuntimeError("broken toy pack")\n', encoding="utf-8")
		result = self.run_report(self.commit())
		self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
		self.assertIn("could not produce report: candidate worker exited", result.stdout)
		self.assertFalse(self.report.exists())

	def test_non_judge_change_skips_report(self):
		(self.repo / "README.md").write_text("Doc change\n", encoding="utf-8")
		result = self.run_report(self.commit())
		self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
		self.assertEqual(result.stdout.strip(), "weakening: n/a")
		self.assertFalse(self.report.exists())


class WorldDigestTests(unittest.TestCase):
	def test_factories_in_the_same_module_have_distinct_digests(self):
		def first_world():
			return object()

		def second_world():
			return object()

		registry = Registry()
		registry.register_world("first", first_world)
		registry.register_world("second", second_world)
		self.assertNotEqual(_canary_world_digest(registry, "first"), _canary_world_digest(registry, "second"))


class FixtureStatusTests(unittest.TestCase):
	def test_fixture_failures_make_otherwise_clean_report_weakened(self):
		def judge(outcome):
			return {
				"canaries": KillMatrix().to_json(),
				"canary_worlds": {},
				"fixtures": KillMatrix({("fx-toy", "toy.check"): outcome} if outcome else {}).to_json(),
				"obligations": {},
				"levels": {},
			}

		for base, head in (("pass", None), ("pass", "missing"), ("pass", "fail"), ("fail", "skipped"), ("fail", "error")):
			with self.subTest(base=base, head=head):
				self.assertIn("Status: weakened", _render(judge(base), judge(head)))
		for base, head in (("pass", "pass"), ("fail", "pass"), ("fail", "fail")):
			with self.subTest(base=base, head=head):
				self.assertIn("Status: clean", _render(judge(base), judge(head)))


class TierObligationTests(unittest.TestCase):
	def judge(self, tiers):
		return {
			"canaries": KillMatrix().to_json(),
			"canary_worlds": {},
			"fixtures": KillMatrix().to_json(),
			"obligations": {"toy.law": []},
			"levels": {"toy.law": "model_conformance"},
			"tiers": tiers,
		}

	def test_dropping_a_tier_is_reported_as_weakening(self):
		report = _render(self.judge({"toy.law": ["edit", "nightly", "pr"]}), self.judge({"toy.law": ["edit"]}))
		self.assertIn("Status: weakened", report)
		self.assertIn("Removed tier obligations", report)
		self.assertIn("nightly, pr", report)

	def test_unchanged_or_added_tiers_stay_clean(self):
		self.assertIn("Status: clean", _render(self.judge({"toy.law": ["edit"]}), self.judge({"toy.law": ["edit", "pr"]})))



class WrappedFactoryDigestTests(unittest.TestCase):
	def test_editing_the_world_behind_a_lambda_factory_changes_the_digest(self):
		import importlib
		import sys
		import tempfile

		from verify.kernel.registry import Registry

		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			package = root / "wrappedpack"
			package.mkdir()
			(package / "__init__.py").write_text(
				"from wrappedpack.worlds import World\nFACTORY = lambda: World()\n", encoding="utf-8"
			)
			worlds = package / "worlds.py"
			worlds.write_text("class World:\n\tleak = 1\n", encoding="utf-8")
			sys.path.insert(0, directory)
			try:
				module = importlib.import_module("wrappedpack")
				registry = Registry()
				registry.register_world("wrapped", module.FACTORY)
				before = _canary_world_digest(registry, "wrapped")
				# Different length, so linecache sees the edit even within one mtime tick.
				worlds.write_text("class World:\n\tleak = 22\n", encoding="utf-8")
				after = _canary_world_digest(registry, "wrapped")
			finally:
				sys.path.remove(directory)
				for name in [name for name in sys.modules if name.startswith("wrappedpack")]:
					del sys.modules[name]
			self.assertIsNotNone(before)
			self.assertNotEqual(before, after)

	def test_factory_that_cannot_be_built_is_incomparable(self):
		from verify.kernel.registry import Registry

		def broken():
			raise RuntimeError("no world")

		registry = Registry()
		registry.register_world("broken", broken)
		self.assertIsNone(_canary_world_digest(registry, "broken"))

