from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from verify.kernel.fixtures import save_fixture

VERIFY_DIR = Path(__file__).resolve().parents[1]
PACK = """\
from verify.kernel.model import LawKind, LawSpec

class ToyWorld:
    def reset(self):
        pass

    def snapshot(self):
        return False

def law(ctx):
    ctx.check(ctx.world.snapshot())

def register(registry):
    registry.register_world("toy.false", ToyWorld)
    registry.register(LawSpec(id="toy.check", kind=LawKind.INVARIANT, func=law, world="toy.false"))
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
		self.assertEqual(self.git("worktree", "list", "--porcelain").count("worktree "), 1)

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
