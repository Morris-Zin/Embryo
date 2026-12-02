from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify import launcher
from verify.kernel.canaries import KillMatrix
from verify.kernel.model import Tier


class PinnedCanaryTests(unittest.TestCase):
	def setUp(self):
		self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
		self.enterContext(patch.object(launcher, "REPO_ROOT", self.root))
		self.enterContext(patch.dict(os.environ))
		for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
			os.environ.pop(key, None)
		self.git("init", "-q")
		self.directory = self.root / "tools" / "verify" / "packs" / "toyledger" / "canaries"
		self.directory.mkdir(parents=True)
		self.descriptor("first", ["toy.double_entry", "toy.cancel_inverse"])
		self.descriptor("second", ["toy.no_float_money"])
		self.git("add", ".")
		self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "-qm", "Declare canaries")

	def git(self, *args):
		return subprocess.run(["git", *args], cwd=self.root, capture_output=True, check=True).stdout

	def descriptor(self, case_id, law_ids):
		(self.directory / f"{case_id}.json").write_text(json.dumps({
			"case_id": case_id, "law_ids": law_ids, "world": f"toyledger.{case_id}", "description": "Synthetic observation",
		}), encoding="utf-8")

	def measure(self, cells):
		# Model a candidate loader that reports exactly the cells it ran.
		with (
			patch.object(launcher, "_canary_inventory", return_value=set(cells)),
			patch.object(launcher, "_run_canary_worker", return_value=KillMatrix(cells)),
		):
			return launcher._canary_errors(("verify.packs.toyledger",), Tier.EDIT, 0, budget_s=None, timeout_s=None)

	def test_loader_and_worker_cannot_both_omit_a_committed_case(self):
		(self.directory / "second.json").unlink()
		errors = self.measure({("first", "toy.double_entry"): "killed", ("first", "toy.cancel_inverse"): "killed"})
		self.assertIn("missing cells [('second', 'toy.no_float_money')]", "\n".join(errors))

	def test_every_pinned_cell_completes_and_each_case_has_a_kill(self):
		cells = {
			("first", "toy.double_entry"): "killed",
			("first", "toy.cancel_inverse"): "survived",
			("second", "toy.no_float_money"): "killed",
		}
		self.assertEqual(self.measure(cells), ())
		for state in ("error", "inconclusive", "vacuous", "unknown"):
			with self.subTest(state=state):
				errors = self.measure(cells | {("first", "toy.cancel_inverse"): state})
				self.assertIn("nonterminal or invalid observations", "\n".join(errors))
