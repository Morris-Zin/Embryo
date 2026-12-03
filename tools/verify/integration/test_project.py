"""Portable verifier acceptance in repositories unrelated to the checkout."""

from __future__ import annotations

import json
import os
import py_compile
import shlex
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.fixtures import save_fixture
from verify.kernel.model import ExitCode

_DESCRIPTOR = """
schema_version = 1
inventory = ["judge-policy/**"]
fixtures = ".embryo/fixtures"
[packs.checks]
all_tiers = ["example.price"]
canaries = ".embryo/canaries"
"""

_PACK = """
from hypothesis import strategies as st

from application import price
from verify.kernel.model import LawKind


class World:
	def reset(self):
		pass

	def price(self, quantity):
		return price(quantity)


class DefectiveWorld(World):
	def price(self, quantity):
		return price(quantity) + 5


def register(registry):
	registry.register_world("healthy", World)
	registry.register_world("defect", DefectiveWorld)

	@registry.law("example.price", LawKind.INVARIANT, world="healthy", description="price is twice quantity")
	def law(ctx):
		quantity = ctx.draw(st.just(1))
		ctx.check_equal(ctx.world.price(quantity), quantity * 2)
"""


class PortableProjectTests(unittest.TestCase):
	def setUp(self):
		storage = self.enterContext(tempfile.TemporaryDirectory(prefix="verify-project-"))
		self.outside = Path(storage)
		self.project = self.outside / "independent host"
		self.project.mkdir()
		self.descriptor = self.project / ".embryo" / "verify.toml"
		self.verdict = self.outside / "verdict.json"
		self.git("init", "--quiet")
		# Hermetic against host Git config such as Git for Windows core.autocrlf=true.
		self.git("config", "core.autocrlf", "false")
		self.write(".embryo/verify.toml", _DESCRIPTOR)
		self.write("checks.py", _PACK)
		self.write("application.py", "def price(quantity):\n\treturn quantity * 2 + (quantity == 2) * 0\n")
		self.write_canary("defect")
		save_fixture(self.project / ".embryo" / "fixtures", "example.price", 1, (2,))
		self.commit()

	def git(self, *args):
		return subprocess.run(
			["git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", *args],
			cwd=self.project, capture_output=True, text=True, check=True,
		).stdout.strip()

	def write(self, relative, text):
		path = self.project / relative
		path.parent.mkdir(parents=True, exist_ok=True)
		path.write_text(textwrap.dedent(text).lstrip(), encoding="utf-8")

	def write_canary(self, world):
		self.write(".embryo/canaries/bad-price.json", json.dumps({
			"case_id": "bad-price", "law_ids": ["example.price"], "world": world,
			"description": "adds an arbitrary adjustment to price",
		}))

	def commit(self):
		self.git("add", "-A")
		self.git("commit", "--quiet", "-m", "Record project evidence")

	def execute(self, *args, expected=ExitCode.PASS):
		result = subprocess.run(
			[sys.executable, "-B", str(TOOLS_DIR / "verify"), "--project", str(self.descriptor), *args],
			cwd=self.outside, capture_output=True, text=True, timeout=30, check=False,
		)
		output = result.stdout + result.stderr
		self.assertEqual(result.returncode, int(expected), output)
		return output.strip()

	def test_committed_fixture_and_manifest_separate_judge_from_application(self):
		digest = self.execute("manifest")
		self.execute("run", "--tier", "edit", "--json", str(self.verdict), "--manifest-digest", digest)
		verdict = json.loads(self.verdict.read_text(encoding="utf-8"))
		self.assertEqual(verdict["required_ids"], ["example.price"])
		self.assertEqual(verdict["results"][0]["examples"], 2)
		self.assertIn("price is twice quantity", self.execute("report", "--verdict", str(self.verdict)))

		# Simulate a same-size edit inside a timestamp cache's resolution.
		application = self.project / "application.py"
		previous = application.stat()
		py_compile.compile(str(application), doraise=True)
		self.write("application.py", "def price(quantity):\n\treturn quantity * 2 + (quantity == 2) * 1\n")
		os.utime(application, ns=(previous.st_atime_ns, previous.st_mtime_ns))
		self.assertEqual(self.execute("manifest"), digest)
		self.execute("run", "--tier", "edit", "--json", str(self.verdict), "--manifest-digest", digest, expected=ExitCode.FAIL)
		verdict = json.loads(self.verdict.read_text(encoding="utf-8"))
		result, = verdict["results"]
		self.assertEqual(json.loads(result["counterexample"]), [2])
		self.assertEqual(shlex.split(result["replay"])[:4], ["embryo-verify", "--project", str(self.descriptor), "replay"])
		self.execute("replay", "--pack", "checks", "--law", "example.price", expected=ExitCode.FAIL)

		self.write("checks.py", _PACK.replace("twice quantity", "two times quantity"))
		self.assertNotEqual(self.execute("manifest"), digest)
		self.assertIn("digest mismatch", self.execute("report", "--verdict", str(self.verdict), expected=ExitCode.KERNEL))

	def test_committed_canary_world_is_executed_and_dirty_corpus_is_rejected(self):
		self.write_canary("healthy")
		uncommitted = self.execute("run", "--tier", "edit", expected=ExitCode.KERNEL)
		self.assertIn("differ from their committed versions", uncommitted)
		self.commit()
		survivor = self.execute("run", "--tier", "edit", expected=ExitCode.KERNEL)
		self.assertIn("pinned canaries survived: bad-price", survivor)

	def test_pack_cannot_remove_declared_required_law(self):
		self.write("checks.py", "def register(registry):\n\tpass\n")
		self.execute("run", "--tier", "edit", "--json", str(self.verdict), expected=ExitCode.KERNEL)
		verdict = json.loads(self.verdict.read_text(encoding="utf-8"))
		self.assertEqual(verdict["required_ids"], ["example.price"])
		self.assertEqual(verdict["results"][0]["outcome"], "missing")


if __name__ == "__main__":
	unittest.main()
