from __future__ import annotations

import importlib
import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import Outcome, Tier
from verify.packs import kernelself


class KernelselfTests(unittest.TestCase):
	def kernel_module(self, name):
		module_name = f"verify.kernel.{name}"
		try:
			return importlib.import_module(module_name)
		except ModuleNotFoundError as exc:
			if exc.name == module_name:
				self.skipTest(f"awaiting-shard: {module_name}")
			raise

	def kernelself_modules(self):
		return {
			name: self.kernel_module(name)
			for name in ("registry", "context", "runner", "verdict", "fixtures", "manifest", "weakening", "reuse", "report")
		}

	def registry(self):
		registry_module = self.kernel_module("registry")
		registry = registry_module.Registry()
		kernelself.register(registry)
		return registry

	def test_pack_registers_laws_worlds_and_consistent_canaries(self):
		registry = self.registry()
		law_ids = {spec.id for spec in registry.laws()}
		world_names = {name for name in tuple(kernelself.DEFECTIVE_WORLDS)}
		self.assertEqual(len(kernelself.LAW_IDS), 13)
		self.assertTrue(set(kernelself.LAW_IDS).issubset(law_ids))
		for entry in kernelself.canaries():
			self.assertIn(entry["law_ids"][0], law_ids)
			self.assertIn(entry["world"].removeprefix("kernelself."), world_names | {"honest"})
			self.assertIsNotNone(registry.world(entry["world"]))

	def test_honest_kernel_world_satisfies_every_kernelself_law(self):
		modules = self.kernelself_modules()
		registry = self.registry()
		runner = modules["runner"]
		for spec in registry.laws():
			with self.subTest(law=spec.id):
				result = runner.run_law(spec, registry.world(spec.world), tier=Tier.EDIT, seed=0, max_examples=1)
				self.assertEqual(result.outcome, Outcome.PASS, result.counterexample or result.detail)

	def test_every_kernelself_canary_is_killed(self):
		modules = self.kernelself_modules()
		registry = self.registry()
		runner = modules["runner"]
		for entry in kernelself.canaries():
			with self.subTest(case=entry["case_id"]):
				spec = registry.get(entry["law_ids"][0])
				result = runner.run_law(spec, registry.world(entry["world"]), tier=Tier.EDIT, seed=0, max_examples=1)
				self.assertEqual(result.outcome, Outcome.FAIL, entry["description"])

	def test_permanent_regression_fixtures_are_valid(self):
		fixtures_module = self.kernel_module("fixtures")
		root = Path(__file__).resolve().parents[3]
		fixtures = fixtures_module.load_fixtures(root / "tools/verify/fixtures")
		by_law = {}
		for fixture in fixtures:
			by_law.setdefault(fixture.law_id, []).append(fixture.case_id)
		self.assertIn("kernel.verdict_json_round_trip", by_law)
		self.assertIn("kernel.reuse_fail_closed", by_law)


if __name__ == "__main__":
	unittest.main()
