from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

from hypothesis import settings

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import (
	Canary,
	CanaryCorpus,
	KillMatrix,
	assert_all_killed,
	corpus_from_pack,
	run_canaries,
)
from verify.kernel.model import KernelError, LawKind, Level, Tier
from verify.kernel.registry import Registry
from verify.kernel.weakening import compare


def toy_registry() -> Registry:
	registry = Registry()
	registry.load_pack("verify.packs.toyledger")
	return registry


def toy_corpus() -> CanaryCorpus:
	return corpus_from_pack("verify.packs.toyledger")


class CanaryCorpusTests(unittest.TestCase):
	def test_duplicate_case_id_raises(self):
		corpus = CanaryCorpus()
		canary = Canary("case", ("toy.double_entry",), "toyledger.unbalanced_post", "defect")
		corpus.add(canary)

		with self.assertRaises(KernelError):
			corpus.add(Canary("case", ("toy.no_float_money",), "toyledger.float_rounding", "other"))

	def test_corpus_from_pack_validates_shape_and_sorts(self):
		corpus = toy_corpus()

		self.assertEqual(
			[canary.case_id for canary in corpus.canaries()],
			["toyledger-cancel-leaks", "toyledger-float-rounding", "toyledger-unbalanced-post"],
		)
		for canary in corpus.canaries():
			self.assertIsInstance(canary.law_ids, tuple)
			self.assertTrue(canary.world)
			self.assertTrue(canary.description)

	def test_corpus_from_pack_rejects_missing_module_or_bad_entry(self):
		with self.assertRaises(KernelError):
			corpus_from_pack("verify.packs.no_such_pack")
		with self.assertRaises(KernelError):
			Canary("bad", (), "world", "no laws")
		with self.assertRaises(KernelError):
			Canary("bad", ("law", "law"), "world", "duplicate laws")


class KillMatrixTests(unittest.TestCase):
	def test_json_round_trip(self):
		matrix = KillMatrix(
			{
				("case-z", "law-b"): "survived",
				("case-a", "law-a"): "killed",
			}
		)

		restored = KillMatrix.from_json(matrix.to_json())

		self.assertEqual(restored, matrix)
		self.assertIsInstance(restored, KillMatrix)
		payload = json.loads(matrix.to_json())
		self.assertEqual(
			payload,
			{
				"cells": [
					{"case_id": "case-a", "law_id": "law-a", "state": "killed"},
					{"case_id": "case-z", "law_id": "law-b", "state": "survived"},
				]
			},
		)

	def test_survivors_are_cases_with_no_killed_cell(self):
		matrix = KillMatrix(
			{
				("dead", "law-a"): "killed",
				("dead", "law-b"): "survived",
				("alive", "law-a"): "survived",
			}
		)

		self.assertEqual(matrix.survivors(), ("alive",))
		with self.assertRaises(KernelError):
			assert_all_killed(matrix)

	def test_json_rejects_duplicate_cell_state_key(self):
		with self.assertRaisesRegex(KernelError, "duplicate kill matrix JSON key 'state'"):
			KillMatrix.from_json(
				'{"cells":[{"case_id":"case","law_id":"law","state":"error","state":"killed"}]}'
			)

	def test_compare_reports_lost_kill_as_not_clean(self):
		key = ("case", "law")
		base = KillMatrix({key: "killed"})
		candidate = KillMatrix({key: "survived"})

		report = compare(
			base,
			candidate,
			{"law": frozenset({"class"})},
			{"law": frozenset({"class"})},
			{"law": Level.TESTED},
			{"law": Level.TESTED},
		)

		self.assertFalse(report.is_clean)
		self.assertEqual(report.lost_kills, (key,))


_TOY_MATRIX = None


def _toy_matrix(registry):
	# unittest_parallel --level test (the fast-check runner) never calls setUpClass,
	# so share the expensive canary run through a module-level cache instead.
	global _TOY_MATRIX
	if _TOY_MATRIX is None:
		_TOY_MATRIX = run_canaries(toy_corpus(), registry, tier=Tier.EDIT, seed=0)
	return _TOY_MATRIX


class RunCanariesTests(unittest.TestCase):
	def setUp(self):
		self.registry = toy_registry()
		self.matrix = _toy_matrix(self.registry)

	def test_real_toy_pack_corpus_is_fully_killed(self):
		self.assertEqual(set(self.matrix.values()), {"killed"})
		self.assertEqual(self.matrix.survivors(), ())
		assert_all_killed(self.matrix)

	def test_good_world_survives_without_changing_hypothesis_profiles(self):
		corpus = CanaryCorpus(
			[Canary("good-world", ("toy.double_entry",), "toyledger", "the good world passes")]
		)

		default_settings = settings.default
		world = self.registry.world
		observed_settings = []

		def lookup_world(name):
			observed_settings.append(settings.default)
			return world(name)

		with patch.object(self.registry, "world", side_effect=lookup_world):
			matrix = run_canaries(corpus, self.registry, tier=Tier.EDIT, seed=0)

		self.assertEqual(len(observed_settings), 1)
		self.assertIs(observed_settings[0], default_settings)
		self.assertIs(settings.default, default_settings)
		self.assertEqual(matrix[("good-world", "toy.double_entry")], "survived")
		with self.assertRaises(KernelError):
			assert_all_killed(matrix)

	def test_missing_world_gives_non_killed_cell_not_crash(self):
		corpus = CanaryCorpus(
			[Canary("missing-world", ("toy.double_entry",), "toyledger.missing", "missing world")]
		)

		matrix = run_canaries(corpus, self.registry, tier=Tier.EDIT, seed=0)

		self.assertIn(("missing-world", "toy.double_entry"), matrix)
		self.assertNotEqual(matrix[("missing-world", "toy.double_entry")], "killed")
		with self.assertRaises(KernelError):
			assert_all_killed(matrix)

	def test_world_setup_errors_cannot_kill_canaries(self):
		class BrokenConstructor:
			def __init__(self):
				raise RuntimeError("constructor error")

		class BrokenReset:
			def reset(self):
				raise RuntimeError("reset error")

		corpus = CanaryCorpus(
			[
				Canary("broken-constructor", ("toy.double_entry",), "broken.constructor", "constructor error"),
				Canary("broken-reset", ("toy.double_entry",), "broken.reset", "reset error"),
			]
		)
		self.registry.register_world("broken.constructor", BrokenConstructor)
		self.registry.register_world("broken.reset", BrokenReset)

		matrix = run_canaries(corpus, self.registry, tier=Tier.EDIT, seed=0)

		self.assertEqual(matrix[("broken-constructor", "toy.double_entry")], "error")
		self.assertEqual(matrix[("broken-reset", "toy.double_entry")], "error")
		with self.assertRaisesRegex(KernelError, "broken-constructor, broken-reset"):
			assert_all_killed(matrix)

	def test_only_an_explicit_law_violation_kills_a_canary(self):
		class World:
			def __init__(self, value):
				self.value = value

			def reset(self):
				pass

			def balance(self):
				if isinstance(self.value, Exception):
					raise self.value
				return self.value

		@self.registry.law("probe.balance", LawKind.INVARIANT)
		def law(ctx):
			ctx.check_equal(ctx.world.balance(), 2)

		worlds = {
			"correct": 2,
			"wrong-value": 3,
			"operation-crash": RuntimeError("adapter error"),
			"operation-assert": AssertionError("incidental assertion"),
		}
		for name, value in worlds.items():
			self.registry.register_world(name, lambda value=value: World(value))
		corpus = CanaryCorpus(Canary(name, ("probe.balance",), name, "") for name in worlds)

		matrix = run_canaries(corpus, self.registry)

		self.assertEqual(matrix[("correct", "probe.balance")], "survived")
		self.assertEqual(matrix[("wrong-value", "probe.balance")], "killed")
		self.assertEqual(matrix[("operation-crash", "probe.balance")], "error")
		self.assertEqual(matrix[("operation-assert", "probe.balance")], "error")


if __name__ == "__main__":
	unittest.main()
