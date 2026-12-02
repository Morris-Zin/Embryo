from __future__ import annotations

import json
import sys
import unittest
from dataclasses import dataclass
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from hypothesis import strategies as st

from verify.kernel.canaries import Canary, CanaryCorpus, run_canaries
from verify.kernel.codec import encode
from verify.kernel.context import LawViolation
from verify.kernel.model import (
	KernelError,
	LawKind,
	LawSpec,
	Level,
	Outcome,
	Rejected,
	Tier,
)
from verify.kernel.runner import run_law, run_laws


class FakeContext:
	def __init__(self, world, draw):
		self.world = world
		self._draw = draw
		self.drawn = []
		self._pending = set()
		self._checks = 0

	def draw(self, strategy):
		value = self._draw(strategy)
		self.drawn.append(encode(value))
		return value

	def cover(self, cls):
		self._pending.add(cls)

	def reject(self, reason=""):
		raise Rejected(reason)

	def check(self, condition, message=""):
		self._checks += 1
		if not condition:
			raise LawViolation(message)

	def check_equal(self, actual, expected, message=""):
		self.check(actual == expected, message or f"{actual!r} != {expected!r}")

	def commit(self):
		committed = frozenset(self._pending) if self._checks else frozenset()
		self._pending.clear()
		return committed


class FakeLedger:
	def __init__(self, required):
		self.required = frozenset(required)
		self.examples = 0
		self.rejected = 0
		self._covered = set()

	def record_example(self, committed):
		self.examples += 1
		self._covered.update(committed)

	def record_rejected(self):
		self.rejected += 1

	@property
	def covered(self):
		return frozenset(self._covered)

	@property
	def missing(self):
		return self.required - self._covered

	@property
	def is_vacuous(self):
		return self.examples == 0 or bool(self.missing)


@dataclass(frozen=True)
class FakeFixture:
	case_id: str
	law_id: str
	law_version: int
	drawn: tuple


class FakeWorld:
	def __init__(self):
		self.reset_count = 0

	def reset(self):
		self.reset_count += 1

	def snapshot(self):
		return None


class FakeRegistry:
	def __init__(self, specs, worlds):
		self._specs = dict(specs)
		self._worlds = dict(worlds)

	def freeze(self, tier):
		return tuple(sorted(self._specs))

	def laws(self, tier):
		return tuple(self._specs[law_id] for law_id in sorted(self._specs))

	def get(self, law_id):
		return self._specs[law_id]

	def world(self, name):
		try:
			return self._worlds[name]
		except KeyError as exc:
			raise KernelError(f"missing world {name}") from exc


def spec_for(law_id, func, **kwargs):
	return LawSpec(id=law_id, kind=LawKind.INVARIANT, func=func, **kwargs)


def run_spec(spec, **kwargs):
	kwargs.setdefault("tier", Tier.EDIT)
	kwargs.setdefault("max_examples", 4)
	kwargs.setdefault("context_cls", FakeContext)
	kwargs.setdefault("ledger_cls", FakeLedger)
	return run_law(spec, FakeWorld, **kwargs)


class RunnerTests(unittest.TestCase):
	def test_bench_laws_use_the_live_example_budget(self):
		from verify.kernel.runner import LIVE_TIER_SETTINGS, TIER_SETTINGS

		def law(ctx):
			ctx.draw(st.integers(min_value=0, max_value=1_000_000))
			ctx.cover("integer")
			ctx.check(True)

		live = spec_for("law.live", law, required_classes=frozenset({"integer"}), needs_bench=True, live=True)
		offline = spec_for("law.offline", law, required_classes=frozenset({"integer"}))
		self.assertEqual(run_spec(live, tier=Tier.PR, max_examples=None).examples, LIVE_TIER_SETTINGS[Tier.PR])
		self.assertEqual(run_spec(offline, tier=Tier.PR, max_examples=None).examples, TIER_SETTINGS[Tier.PR])
		self.assertLess(LIVE_TIER_SETTINGS[Tier.PR], TIER_SETTINGS[Tier.PR])

	def test_pass_is_capped_at_tested_and_records_coverage(self):
		def law(ctx):
			value = ctx.draw(st.integers(min_value=0, max_value=3))
			ctx.cover("integer")
			ctx.check(isinstance(value, int))

		spec = spec_for(
			"law.pass",
			law,
			required_classes=frozenset({"integer"}),
			max_level=Level.PROVEN_MODEL,
		)
		result = run_spec(spec)

		self.assertEqual(result.outcome, Outcome.PASS)
		self.assertEqual(result.level, Level.TESTED)
		self.assertEqual(result.examples, 4)
		self.assertEqual(result.covered_classes, frozenset({"integer"}))
		self.assertEqual(result.missing_classes, frozenset())

	def test_failure_reports_drawn_json_replay_and_proposed_fixture(self):
		def law(ctx):
			value = ctx.draw(st.integers(min_value=0, max_value=0))
			ctx.check(value != 0, "zero is forbidden")

		result = run_spec(spec_for("law.fail", law), pack="example.pack", seed=17)

		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertLessEqual(len(result.counterexample.splitlines()), 10)
		self.assertEqual(json.loads(result.counterexample), [0])
		self.assertEqual(
			result.replay,
			"python tools/verify replay --pack example.pack --tier edit --law law.fail --seed 17",
		)
		self.assertEqual(json.loads(result.detail), {"drawn": [0], "law_id": "law.fail"})

	def test_exception_in_law_is_an_error_without_a_counterexample(self):
		def law(ctx):
			ctx.draw(st.integers(min_value=1, max_value=1))
			raise RuntimeError("broken law")

		result = run_spec(spec_for("law.exception", law))

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("RuntimeError: broken law", result.detail)
		self.assertIsNone(result.counterexample)
		self.assertIsNone(result.replay)

	def test_kernel_error_raised_by_law_body_is_an_error(self):
		def law(ctx):
			raise KernelError("operation under test rejected its inputs")

		spec = spec_for("law.operation", law)
		fixture = FakeFixture("fx-operation", spec.id, 1, ())
		for fixtures in ((), (fixture,)):
			with self.subTest(fixtures=fixtures):
				result = run_law(spec, FakeWorld, tier=Tier.EDIT, max_examples=1, fixtures=fixtures)
				self.assertEqual(result.outcome, Outcome.ERROR)
				self.assertIn("KernelError: operation under test rejected its inputs", result.detail)

	def test_observed_violation_cannot_be_swallowed_or_reclassified(self):
		for reaction in ("return", "reject", "cleanup error"):
			def law(ctx):
				value = ctx.draw(st.booleans())
				ctx.cover("representative")
				try:
					ctx.check_equal(value, False)
				except AssertionError:
					if reaction == "reject":
						ctx.reject("misclassified failed check")
					if reaction == "cleanup error":
						raise RuntimeError("cleanup failed")

			spec = spec_for("law.violation", law, required_classes=frozenset({"representative"}))
			fixture = FakeFixture("fx-violation", spec.id, 1, (True,))
			for fixtures in ((), (fixture,)):
				with self.subTest(reaction=reaction, fixtures=fixtures):
					result = run_law(spec, FakeWorld, tier=Tier.EDIT, max_examples=2, fixtures=fixtures)
					self.assertEqual(result.outcome, Outcome.FAIL)
					self.assertEqual(json.loads(result.detail), {"law_id": spec.id, "drawn": [True]})

	def test_non_boolean_check_cannot_be_swallowed_or_counted(self):
		def law(ctx):
			try:
				ctx.check(lambda: False)
			except Exception:
				pass
			ctx.check(True)

		result = run_law(spec_for("law.non-boolean", law), FakeWorld, tier=Tier.EDIT, max_examples=1)

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("check condition must be a bool", result.detail)

	def test_equality_error_cannot_be_swallowed(self):
		class BrokenComparison:
			def __eq__(self, other):
				raise RuntimeError("comparison failed")

		def law(ctx):
			try:
				ctx.check_equal(BrokenComparison(), 2)
			except Exception:
				pass
			ctx.check(True)

		result = run_law(spec_for("law.comparison", law), FakeWorld, tier=Tier.EDIT, max_examples=1)

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("context equality check: comparison failed", result.detail)

	def test_draw_encoding_error_cannot_kill_a_canary(self):
		def law(ctx):
			ctx.draw(st.just(object()))
			ctx.check(True)

		spec = spec_for("law.unsupported-draw", law)
		result = run_law(spec, FakeWorld, tier=Tier.EDIT, max_examples=1)

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("unsupported fixture value type", result.detail)
		self.assertIsNone(result.counterexample)

		canary = Canary("unsupported-draw", (spec.id,), "defective", "")
		registry = FakeRegistry({spec.id: spec}, {canary.world: FakeWorld})
		matrix = run_canaries(CanaryCorpus((canary,)), registry)
		self.assertEqual(matrix[(canary.case_id, spec.id)], "error")

	def test_law_cannot_swallow_a_coverage_accounting_error(self):
		def law(ctx):
			try:
				ctx.cover([])
			except Exception:
				pass
			ctx.check(True)

		result = run_law(spec_for("law.bad-class", law), FakeWorld, tier=Tier.EDIT, max_examples=1)

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("context coverage", result.detail)

	def test_world_setup_errors_name_the_phase_for_generation_and_replay(self):
		class BrokenReset(FakeWorld):
			def reset(self):
				raise RuntimeError("cannot reset")

		def broken_factory():
			raise RuntimeError("cannot construct")

		def law(ctx):
			self.fail("setup failed before the law could run")

		spec = spec_for("law.setup", law)
		fixture = FakeFixture("fx-setup", spec.id, 1, ())
		for factory, phase in ((broken_factory, "world_factory()"), (BrokenReset, "world.reset()")):
			for fixtures in ((), (fixture,)):
				with self.subTest(phase=phase, fixtures=fixtures):
					result = run_law(spec, factory, tier=Tier.EDIT, max_examples=1, fixtures=fixtures)

					self.assertEqual(result.outcome, Outcome.ERROR)
					self.assertIn(phase, result.detail)

	def test_context_commit_error_is_not_a_law_failure(self):
		class BrokenCommit(FakeContext):
			def commit(self):
				raise RuntimeError("broken commit")

		def law(ctx):
			ctx.check(True)

		result = run_spec(spec_for("law.commit", law), context_cls=BrokenCommit)

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn("context commit", result.detail)

	def test_fixtures_run_first_and_replay_drawn_values(self):
		seen = []

		def law(ctx):
			left = ctx.draw(st.integers(min_value=0, max_value=10))
			right = ctx.draw(st.integers(min_value=0, max_value=10))
			seen.append((left, right))
			ctx.cover("pair")
			ctx.check(isinstance(left, int) and isinstance(right, int))

		spec = spec_for("law.fixture", law, required_classes=frozenset({"pair"}))
		fixture = FakeFixture("fx-a", "law.fixture", 1, (1, 2))
		result = run_spec(spec, fixtures=(fixture,), max_examples=2)

		self.assertEqual(result.outcome, Outcome.PASS)
		self.assertEqual(seen[0], (1, 2))
		self.assertEqual(result.examples, 3)

	def test_failing_fixture_is_the_counterexample(self):
		seen = []

		def law(ctx):
			left = ctx.draw(st.integers(min_value=0, max_value=10))
			right = ctx.draw(st.integers(min_value=0, max_value=10))
			seen.append((left, right))
			ctx.check(left <= right)

		fixture = FakeFixture("fx-a", "law.fixture", 1, (5, 4))
		result = run_spec(spec_for("law.fixture", law), fixtures=(fixture,))

		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertEqual(seen, [(5, 4)])
		self.assertEqual(json.loads(result.counterexample), [5, 4])
		self.assertEqual(json.loads(result.detail), {"drawn": [5, 4], "law_id": "law.fixture"})

	def test_rejected_fixture_fails_even_when_generated_examples_pass(self):
		def law(ctx):
			value = ctx.draw(st.just(1))
			if value == 0:
				ctx.reject("preconditions unmet")
			ctx.check(value == 1)

		spec = spec_for("law.fixture", law)
		fixture = FakeFixture("fx-rejected", spec.id, 1, (0,))

		result = run_law(spec, FakeWorld, tier=Tier.EDIT, fixtures=(fixture,))

		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertEqual(result.detail, "fixture fx-rejected no longer reaches a checked outcome")
		self.assertEqual(json.loads(result.counterexample), [0])

	def test_unchecked_fixture_fails_even_when_generated_examples_pass(self):
		def law(ctx):
			value = ctx.draw(st.just(1))
			ctx.cover("positive")
			if value > 0:
				ctx.check(value == 1)

		spec = spec_for("law.fixture", law, required_classes=frozenset({"positive"}))
		fixture = FakeFixture("fx-unchecked", spec.id, 1, (0,))

		result = run_law(spec, FakeWorld, tier=Tier.EDIT, fixtures=(fixture,))

		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertEqual(result.detail, "fixture fx-unchecked no longer reaches a checked outcome")
		self.assertEqual(result.examples, 0)

	def test_fixture_with_unconsumed_draws_is_an_error(self):
		def law(ctx):
			ctx.check(ctx.draw(st.just(1)) == 1)

		spec = spec_for("law.fixture", law)
		fixture = FakeFixture("fx-leftover", spec.id, 1, (1, 2))

		result = run_law(spec, FakeWorld, tier=Tier.EDIT, fixtures=(fixture,))

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn(fixture.case_id, result.detail)
		self.assertIn("unconsumed draws", result.detail)

	def test_rejected_fixture_with_unconsumed_draws_is_an_error(self):
		def law(ctx):
			ctx.draw(st.just(1))
			ctx.reject("preconditions unmet")

		spec = spec_for("law.fixture", law)
		fixture = FakeFixture("fx-rejected-leftover", spec.id, 1, (1, 2))

		result = run_law(spec, FakeWorld, tier=Tier.EDIT, fixtures=(fixture,))

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn(fixture.case_id, result.detail)
		self.assertIn("1 unconsumed draws", result.detail)
		self.assertIsNone(result.counterexample)

	def test_fixture_with_too_few_draws_is_an_error(self):
		def law(ctx):
			ctx.check(ctx.draw(st.just(1)) == 1)

		spec = spec_for("law.fixture", law)
		fixture = FakeFixture("fx-exhausted", spec.id, 1, ())

		result = run_law(spec, FakeWorld, tier=Tier.EDIT, fixtures=(fixture,))

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertIn(fixture.case_id, result.detail)
		self.assertIn("draw sequence exhausted", result.detail)

	def test_checked_fixture_without_coverage_passes_on_its_own(self):
		def law(ctx):
			ctx.check(ctx.draw(st.just(1)) == 1)

		spec = spec_for("law.fixture", law)
		fixture = FakeFixture("fx-checked", spec.id, 1, (1,))

		result = run_law(spec, FakeWorld, tier=Tier.EDIT, fixtures=(fixture,), max_examples=0)

		self.assertEqual(result.outcome, Outcome.PASS)
		self.assertEqual(result.examples, 1)

	def test_rejection_of_every_generated_example_is_vacuous(self):
		def law(ctx):
			ctx.reject("preconditions unmet")

		result = run_spec(spec_for("law.reject", law), max_examples=2)

		self.assertEqual(result.outcome, Outcome.VACUOUS)
		self.assertEqual(result.examples, 0)
		self.assertIsNone(result.counterexample)

	def test_missing_required_coverage_is_vacuous(self):
		def law(ctx):
			ctx.check(True)

		spec = spec_for("law.coverage", law, required_classes=frozenset({"required"}))
		result = run_spec(spec)

		self.assertEqual(result.outcome, Outcome.VACUOUS)
		self.assertEqual(result.missing_classes, frozenset({"required"}))

	def test_generation_exhaustion_after_one_checked_example_is_not_a_pass(self):
		for required, outcome in (
			(frozenset({"first"}), Outcome.INCONCLUSIVE),
			(frozenset({"first", "second"}), Outcome.VACUOUS),
		):
			with self.subTest(required=required):
				checked = False

				def law(ctx):
					nonlocal checked
					ctx.draw(st.integers())
					if checked:
						ctx.reject("no more checked examples")
					ctx.cover("first")
					ctx.check(True)
					checked = True

				spec = spec_for("law.exhausted", law, required_classes=required)
				result = run_law(spec, FakeWorld, tier=Tier.EDIT, max_examples=8)

				self.assertEqual(result.outcome, outcome)
				self.assertEqual(result.examples, 1)
				self.assertEqual(result.missing_classes, required - {"first"})

	def test_hypothesis_flaky_is_nondeterministic_error(self):
		calls = {"count": 0}

		def law(ctx):
			calls["count"] += 1
			ctx.check(calls["count"] != 1)

		result = run_spec(spec_for("law.flaky", law), max_examples=2)

		self.assertEqual(result.outcome, Outcome.ERROR)
		self.assertEqual(result.detail, "nondeterministic")

	def test_zero_budget_is_inconclusive_before_creating_worlds(self):
		created = {"count": 0}

		def factory():
			created["count"] += 1
			return FakeWorld()

		def law(ctx):
			ctx.check(True)

		result = run_law(
			spec_for("law.budget", law),
			factory,
			tier=Tier.EDIT,
			max_examples=1,
			budget_s=0,
			context_cls=FakeContext,
			ledger_cls=FakeLedger,
		)

		self.assertEqual(result.outcome, Outcome.INCONCLUSIVE)
		self.assertEqual(result.detail, "budget exceeded")
		self.assertEqual(created["count"], 0)

	def test_budget_during_failure_confirmation_preserves_first_counterexample(self):
		now = 0.0

		def law(ctx):
			ctx.draw(st.just(17))
			ctx.check(False)

		def collect_drawn(ctx):
			nonlocal now
			now = 2.0
			return list(ctx.drawn)

		with (
			mock.patch("verify.kernel.runner.time.monotonic", side_effect=lambda: now),
			mock.patch("verify.kernel.runner._drawn_values", side_effect=collect_drawn) as collect,
		):
			result = run_spec(spec_for("law.failure-budget", law), max_examples=1, budget_s=1.0)

		collect.assert_called_once()
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertEqual(json.loads(result.counterexample), [17])
		self.assertEqual(json.loads(result.detail), {"law_id": "law.failure-budget", "drawn": [17]})

	def test_run_laws_returns_sorted_results_and_contains_failures(self):
		def passing(ctx):
			ctx.check(True)

		def failing(ctx):
			ctx.check(False, "bad")

		specs = {
			"z.pass": spec_for("z.pass", passing, world="good"),
			"a.fail": spec_for("a.fail", failing, world="good"),
			"m.missing": spec_for("m.missing", passing, world="missing"),
		}
		registry = FakeRegistry(specs, {"good": FakeWorld})

		results = run_laws(
			registry,
			Tier.EDIT,
			seed=3,
			context_cls=FakeContext,
			ledger_cls=FakeLedger,
		)

		self.assertEqual([result.law_id for result in results], ["a.fail", "m.missing", "z.pass"])
		self.assertEqual(
			[result.outcome for result in results],
			[Outcome.FAIL, Outcome.ERROR, Outcome.PASS],
		)

	def test_run_laws_marks_deselected_required_laws_skipped(self):
		def passing(ctx):
			ctx.check(True)

		specs = {
			"a": spec_for("a", passing, world="good"),
			"b": spec_for("b", passing, world="good"),
		}
		registry = FakeRegistry(specs, {"good": FakeWorld})

		results = run_laws(
			registry,
			Tier.EDIT,
			only=("b",),
			context_cls=FakeContext,
			ledger_cls=FakeLedger,
		)

		self.assertEqual([result.law_id for result in results], ["a", "b"])
		self.assertEqual(results[0].outcome, Outcome.SKIPPED)
		self.assertEqual(results[1].outcome, Outcome.PASS)


if __name__ == "__main__":
	unittest.main()
