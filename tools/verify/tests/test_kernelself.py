from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import assert_all_killed, corpus_from_pack, run_canaries
from verify.kernel.fixtures import load_fixtures
from verify.kernel.model import Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs import kernelself


class KernelselfTests(unittest.TestCase):
	def registry(self):
		registry = Registry()
		kernelself.register(registry)
		return registry

	def test_pack_registers_laws_worlds_and_consistent_canaries(self):
		registry = self.registry()
		law_ids = {spec.id for spec in registry.laws()}
		world_names = {name for name in tuple(kernelself.DEFECTIVE_WORLDS)}
		self.assertEqual(set(kernelself.LAW_IDS), law_ids)
		self.assertEqual({law for entry in kernelself.canaries() for law in entry["law_ids"]}, law_ids)
		for entry in kernelself.canaries():
			self.assertIn(entry["law_ids"][0], law_ids)
			self.assertIn(entry["world"].removeprefix("kernelself."), world_names | {"honest"})
			self.assertIsNotNone(registry.world(entry["world"]))

	def test_honest_kernel_world_satisfies_every_kernelself_law(self):
		registry = self.registry()
		for spec in registry.laws():
			with self.subTest(law=spec.id):
				result = run_law(spec, registry.world(spec.world), tier=Tier.EDIT, seed=0, max_examples=1)
				self.assertEqual(result.outcome, Outcome.PASS, result.counterexample or result.detail)

	def test_every_kernelself_canary_is_killed(self):
		registry = self.registry()
		corpus = corpus_from_pack("verify.packs.kernelself")
		matrix = run_canaries(corpus, registry)
		assert_all_killed(matrix)
		expected = {(entry["case_id"], law) for entry in kernelself.canaries() for law in entry["law_ids"]}
		self.assertEqual(set(matrix), expected)

	def test_permanent_regression_fixtures_pass(self):
		registry = self.registry()
		root = Path(__file__).resolve().parents[3]
		fixtures = load_fixtures(root / "tools/verify/fixtures")
		by_law = {}
		for fixture in fixtures:
			by_law.setdefault(fixture.law_id, []).append(fixture.case_id)
		self.assertIn("kernel.verdict_json_round_trip", by_law)
		self.assertIn("kernel.reuse_fail_closed", by_law)
		self.assertIn("kernel.runner_evidence_classification", by_law)
		for fixture in fixtures:
			if fixture.law_id not in kernelself.LAW_IDS:
				continue
			with self.subTest(case_id=fixture.case_id):
				spec = registry.get(fixture.law_id)
				result = run_law(
					spec,
					registry.world(spec.world),
					tier=Tier.EDIT,
					seed=0,
					max_examples=0,
					fixtures=(fixture,),
				)
				self.assertEqual(result.outcome, Outcome.PASS, result.counterexample or result.detail)


if __name__ == "__main__":
	unittest.main()
