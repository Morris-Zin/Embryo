from __future__ import annotations

import sys
import unittest
from dataclasses import replace
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import assert_all_killed, corpus_from_pack, run_canaries
from verify.kernel.context import LawContext, LawViolation
from verify.kernel.fixtures import Fixture, case_id_for, load_fixtures
from verify.kernel.model import ExitCode, Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs import kernelself
from verify.packs.kernelself.worlds import KernelWorld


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

	def test_finite_verdict_reference_detects_lost_binding_on_kernel_failure(self):
		class BindingLoss(KernelWorld):
			def aggregate(self, *args, **kwargs):
				verdict = super().aggregate(*args, **kwargs)
				if verdict.exit is ExitCode.KERNEL:
					return replace(verdict, binding=replace(verdict.binding, parent_pins=()))
				return verdict

		spec = self.registry().get("kernel.aggregate_fail_closed")
		clean = run_law(spec, KernelWorld, tier=Tier.EDIT)
		self.assertEqual(clean.outcome, Outcome.PASS)
		self.assertEqual(clean.examples, 1)

		# The faulty implementation still reports the expected exit and verdict.
		# This assertion identifies the lost binding as the cause of rejection.
		context = LawContext(BindingLoss(), lambda _strategy: False)
		with self.assertRaisesRegex(LawViolation, "kernel_error=True.*binding metadata"):
			spec.func(context)
		self.assertEqual(run_law(spec, BindingLoss, tier=Tier.EDIT).outcome, Outcome.FAIL)

	def test_finite_verdict_reference_retains_disclosed_faults(self):
		class CandidateAlias(KernelWorld):
			def aggregate(self, required_ids, results, *, candidate_results=(), **kwargs):
				missing = set(required_ids) - {row.law_id for row in results}
				credited = tuple(
					replace(row, law_id=law_id)
					for row in candidate_results
					if (law_id := row.law_id.partition("/")[2]) in missing and row.outcome is Outcome.PASS
				)
				return super().aggregate(required_ids, results + credited, candidate_results=candidate_results, **kwargs)

		class WitnessLoss(KernelWorld):
			def aggregate(self, *args, **kwargs):
				verdict = super().aggregate(*args, **kwargs)
				rows = tuple(replace(row, counterexample=None, replay=None) for row in verdict.results)
				return replace(verdict, results=rows)

		spec = self.registry().get("kernel.aggregate_fail_closed")
		for world, detail in ((CandidateAlias, "absent, candidate pass.*exit and verdict"), (WitnessLoss, "result metadata")):
			with self.subTest(world=world.__name__):
				context = LawContext(world(), lambda _strategy: False)
				with self.assertRaisesRegex(LawViolation, detail):
					spec.func(context)

	def test_finite_aggregate_laws_replay_previous_single_draw_fixtures(self):
		registry = self.registry()
		for suffix, value in (
			("aggregate_candidate_fail_closed", True),
			("aggregate_fail_closed", True),
			("aggregate_inconclusive_never_pass", True),
			("aggregate_kernel_errors_win", 20),
		):
			with self.subTest(law=suffix):
				spec = registry.get(f"kernel.{suffix}")
				drawn = (value,)
				fixture = Fixture(case_id_for(spec.id, drawn), spec.id, 1, drawn)
				result = run_law(spec, KernelWorld, tier=Tier.EDIT, max_examples=0, fixtures=(fixture,))
				self.assertEqual(result.outcome, Outcome.PASS, result.detail)
				self.assertEqual(result.examples, 1)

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
