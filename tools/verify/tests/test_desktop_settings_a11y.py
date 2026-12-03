from __future__ import annotations

import sys
import unittest
from pathlib import Path

from hypothesis import Phase

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import Canary, CanaryCorpus, assert_all_killed, run_canaries
from verify.kernel.context import LawContext
from verify.kernel.model import Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.desktop import register
from verify.packs.desktop.canaries import canaries as desktop_canaries
from verify.packs.desktop.laws.a11y_tree import REQUIRED_CLASSES as A11Y_CLASSES
from verify.packs.desktop.laws.a11y_tree import a11y_tree
from verify.packs.desktop.laws.user_settings import REQUIRED_CLASSES as SETTINGS_CLASSES
from verify.packs.desktop.laws.user_settings import user_settings_shared
from verify.packs.desktop.worlds import (
	FakeA11yUnlabeledWorld,
	FakeA11yUnreachableWorld,
	FakeDesktopPairWorld,
	FakeUserSettingsLostWorld,
)


def _registry() -> Registry:
	registry = Registry()
	register(registry)
	return registry


def _run(law_id: str, world_factory, *, examples: int = 1):
	return run_law(
		_registry().get(law_id),
		world_factory,
		tier=Tier.PR,
		max_examples=examples,
		seed=0,
		phases=(Phase.generate,),
	)


class DesktopUserSettingsLawTests(unittest.TestCase):
	def test_registration_has_pr_obligations_and_live_oracle_world(self):
		spec = _registry().get("desktop.user_settings_shared")
		self.assertIn(Tier.PR, spec.tiers)
		self.assertEqual(spec.required_classes, SETTINGS_CLASSES)
		self.assertEqual(spec.world, "desktop.live")
		self.assertTrue(spec.live)
		self.assertTrue(spec.needs_bench)

	def test_fake_settings_roundtrip_passes_and_is_not_vacuous(self):
		result = _run("desktop.user_settings_shared", FakeDesktopPairWorld)
		self.assertEqual(result.outcome, Outcome.PASS, result.detail)
		self.assertEqual(result.examples, 1)
		self.assertEqual(result.covered_classes, SETTINGS_CLASSES)
		self.assertFalse(result.missing_classes)

	def test_lost_setting_canary_fails(self):
		result = _run("desktop.user_settings_shared", FakeUserSettingsLostWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)
		self.assertIsNotNone(result.counterexample)

	def test_missing_restore_fails_closed(self):
		world = FakeDesktopPairWorld()
		probe = world.user_settings_probe({"doctype": "Sales Invoice", "seed": 0})
		probe["restore"]["restored_exactly"] = False

		class RestoreBrokenWorld(FakeDesktopPairWorld):
			def user_settings_probe(self, case):
				return probe

		result = _run("desktop.user_settings_shared", RestoreBrokenWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)

	def test_effective_settings_canaries_fail_in_both_directions(self):
		for direction, source, key, wrong in (
			("native_to_web", "saved", "sort_by", "name"),
			("native_to_web", "saved", "filters", [["Sales Invoice", "docstatus", "=", 1]]),
			("web_to_native", "reader_observed", "filters", []),
			("web_to_native", "reader_observed", "fields", ["ID"]),
			("web_to_native", "reader_observed", "page_length", 2500),
		):
			with self.subTest(direction=direction, source=source, key=key):
				class IncorrectSettingsWorld(FakeDesktopPairWorld):
					def user_settings_probe(self, case):
						probe = super().user_settings_probe(case)
						probe["directions"][direction][source][key] = wrong
						return probe

				result = _run("desktop.user_settings_shared", IncorrectSettingsWorld)
				self.assertEqual(result.outcome, Outcome.FAIL, result.detail)

	def test_live_shape_leaves_columns_and_page_length_uncovered(self):
		class UndrivenPreferencesWorld(FakeDesktopPairWorld):
			def user_settings_probe(self, case):
				probe = super().user_settings_probe(case)
				for evidence in probe["directions"].values():
					for key in ("fields", "page_length"):
						del evidence["expected_write"][key]
				return probe

		result = _run("desktop.user_settings_shared", UndrivenPreferencesWorld)
		missing = {"settings:columns", "settings:page_length"}
		self.assertEqual(result.outcome, Outcome.VACUOUS, result.detail)
		self.assertEqual(result.missing_classes, missing)
		self.assertEqual(result.covered_classes, SETTINGS_CLASSES - missing)

	def test_preference_credit_requires_both_directions(self):
		class NativeOnlyPageLengthWorld(FakeDesktopPairWorld):
			def user_settings_probe(self, case):
				probe = super().user_settings_probe(case)
				del probe["directions"]["web_to_native"]["expected_write"]["page_length"]
				return probe

		result = _run("desktop.user_settings_shared", NativeOnlyPageLengthWorld)
		self.assertEqual(result.outcome, Outcome.VACUOUS, result.detail)
		self.assertEqual(result.missing_classes, {"settings:page_length"})

	def test_seeded_preference_cannot_count_as_an_edit(self):
		for direction in ("native_to_web", "web_to_native"):
			for key in ("fields", "page_length"):
				with self.subTest(direction=direction, key=key):
					class NoOpWriteWorld(FakeDesktopPairWorld):
						def user_settings_probe(self, case):
							probe = super().user_settings_probe(case)
							evidence = probe["directions"][direction]
							evidence["before_saved"][key] = evidence["expected_write"][key]
							return probe

					ctx = LawContext(NoOpWriteWorld(), lambda strategy: {"doctype": "Sales Invoice", "seed": 0})
					with self.assertRaisesRegex(AssertionError, "already matched before the edit"):
						user_settings_shared(ctx)

	def test_direct_law_invocation_commits_coverage(self):
		world = FakeDesktopPairWorld()
		ctx = LawContext(world, lambda strategy: {"doctype": "Sales Invoice", "route": "/app/sales-invoice", "seed": 0})
		user_settings_shared(ctx)
		self.assertEqual(ctx.commit(), SETTINGS_CLASSES)


class DesktopA11yLawTests(unittest.TestCase):
	def test_registration_has_pr_obligations_and_live_oracle_world(self):
		spec = _registry().get("desktop.a11y_tree")
		self.assertIn(Tier.PR, spec.tiers)
		self.assertEqual(spec.required_classes, A11Y_CLASSES)
		self.assertEqual(spec.world, "desktop.live")
		self.assertTrue(spec.live)
		self.assertTrue(spec.needs_bench)

	def test_fake_a11y_tree_passes_and_is_not_vacuous(self):
		result = _run("desktop.a11y_tree", FakeDesktopPairWorld)
		self.assertEqual(result.outcome, Outcome.PASS, result.detail)
		self.assertEqual(result.examples, 1)
		self.assertEqual(result.covered_classes, A11Y_CLASSES)
		self.assertFalse(result.missing_classes)

	def test_unlabeled_and_unreachable_canaries_fail(self):
		for world_factory, detail in (
			(FakeA11yUnlabeledWorld, "without an accessible role and label"),
			(FakeA11yUnreachableWorld, "not reached by keyboard Tab order"),
		):
			with self.subTest(world=world_factory.__name__):
				result = _run("desktop.a11y_tree", world_factory)
				self.assertEqual(result.outcome, Outcome.FAIL)
				self.assertIsNotNone(result.counterexample)
				world = world_factory()
				ctx = LawContext(world, lambda strategy: {"route": "/app/sales-invoice", "seed": 0})
				with self.assertRaisesRegex(AssertionError, detail):
					a11y_tree(ctx)

	def test_missing_tab_order_evidence_fails_closed(self):
		probe = FakeDesktopPairWorld().a11y_probe({"route": "/app/sales-invoice", "seed": 0})
		del probe["tab_order"]

		class MissingTabOrderWorld(FakeDesktopPairWorld):
			def a11y_probe(self, case):
				return probe

		result = _run("desktop.a11y_tree", MissingTabOrderWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)

	def test_control_identity_mismatch_fails_closed(self):
		probe = FakeDesktopPairWorld().a11y_probe({"route": "/app/sales-invoice", "seed": 0})
		probe["native_tree"]["elements"][0]["accessibleLabel"] = "Native only search"

		class IdentityMismatchWorld(FakeDesktopPairWorld):
			def a11y_probe(self, case):
				return probe

		result = _run("desktop.a11y_tree", IdentityMismatchWorld)
		self.assertEqual(result.outcome, Outcome.FAIL)

	def test_direct_law_invocation_commits_coverage(self):
		world = FakeDesktopPairWorld()
		ctx = LawContext(world, lambda strategy: {"route": "/app/sales-invoice", "seed": 0})
		a11y_tree(ctx)
		self.assertEqual(ctx.commit(), A11Y_CLASSES)


class DesktopSettingsA11yPinnedCanaryTests(unittest.TestCase):
	def test_pinned_canaries_are_killed(self):
		pinned = {entry["case_id"]: entry for entry in desktop_canaries()}
		selected = (
			pinned["desktop-user-settings-lost"],
			pinned["desktop-user-settings-columns-not-written"],
			pinned["desktop-user-settings-page-length-not-written"],
			pinned["desktop-a11y-unlabeled-control"],
			pinned["desktop-a11y-unreachable-control"],
		)
		corpus = CanaryCorpus(Canary(**entry) for entry in selected)
		registry = _registry()
		matrix = run_canaries(corpus, registry, tier=Tier.PR, seed=0)
		assert_all_killed(matrix)
		for entry in selected:
			self.assertEqual(matrix[entry["case_id"], entry["law_ids"][0]], "killed")


if __name__ == "__main__":
	unittest.main()
