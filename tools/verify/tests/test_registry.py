from __future__ import annotations

import sys
import types
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import BASE_NAMESPACE, KernelError, LawKind, LawSpec, Tier
from verify.kernel.registry import Registry, candidate_registry, check_no_collisions


class DummyWorld:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def law_func(ctx):
	pass


def other_law_func(ctx):
	pass


class RegistryTests(unittest.TestCase):
	def test_duplicate_ids_fail_closed(self):
		registry = Registry()
		registry.register(LawSpec(id="law", kind=LawKind.INVARIANT, func=law_func))
		with self.assertRaises(KernelError):
			registry.register(LawSpec(id="law", kind=LawKind.INVARIANT, func=other_law_func))

	def test_register_forces_namespace(self):
		registry = Registry()
		spec = LawSpec(id="law", kind=LawKind.INVARIANT, func=law_func, namespace="foreign")
		registered = registry.register(spec)
		self.assertEqual(registered.namespace, BASE_NAMESPACE)
		self.assertIs(registry.get("law"), registered)

	def test_law_decorator_registers_and_returns_function_unchanged(self):
		registry = Registry()

		@registry.law(
			"decorated",
			LawKind.INVERSE,
			tiers={Tier.PR},
			required_classes={"cancel"},
			world="shop",
			needs_bench=True,
			live=True,
			version=2,
			description="desc",
		)
		def decorated(ctx):
			pass

		spec = registry.get("decorated")
		self.assertIs(spec.func, decorated)
		self.assertEqual(spec.kind, LawKind.INVERSE)
		self.assertEqual(spec.tiers, frozenset({Tier.PR}))
		self.assertEqual(spec.required_classes, frozenset({"cancel"}))
		self.assertEqual(spec.world, "shop")
		self.assertTrue(spec.needs_bench)
		self.assertTrue(spec.live)
		self.assertEqual(spec.version, 2)
		self.assertEqual(spec.description, "desc")

	def test_get_missing_law_fails_closed(self):
		with self.assertRaises(KernelError):
			Registry().get("missing")

	def test_laws_are_sorted_and_filter_by_tier(self):
		registry = Registry()
		registry.register(LawSpec(id="z", kind=LawKind.INVARIANT, func=law_func, tiers=frozenset({Tier.PR})))
		registry.register(LawSpec(id="a", kind=LawKind.INVARIANT, func=law_func))
		registry.register(LawSpec(id="m", kind=LawKind.INVARIANT, func=law_func, tiers=frozenset({Tier.EDIT})))
		self.assertEqual([spec.id for spec in registry.laws()], ["a", "m", "z"])
		self.assertEqual([spec.id for spec in registry.laws(Tier.PR)], ["a", "z"])
		self.assertEqual([spec.id for spec in registry.laws(Tier.EDIT)], ["a", "m"])

	def test_freeze_is_sorted_per_tier(self):
		registry = Registry()
		registry.register(LawSpec(id="z", kind=LawKind.INVARIANT, func=law_func, tiers=frozenset({Tier.PR})))
		registry.register(LawSpec(id="a", kind=LawKind.INVARIANT, func=law_func))
		registry.register(LawSpec(id="m", kind=LawKind.INVARIANT, func=law_func, tiers=frozenset({Tier.EDIT, Tier.NIGHTLY})))
		self.assertEqual(registry.freeze(Tier.EDIT), ("a", "m"))
		self.assertEqual(registry.freeze(Tier.PR), ("a", "z"))
		self.assertEqual(registry.freeze(Tier.NIGHTLY), ("a", "m"))

	def test_world_registration_and_lookup(self):
		registry = Registry()
		registry.register_world("shop", DummyWorld)
		factory = registry.world("shop")
		self.assertIs(factory, DummyWorld)
		self.assertIsInstance(factory(), DummyWorld)

	def test_missing_world_fails_closed(self):
		with self.assertRaises(KernelError):
			Registry().world("missing")

	def test_load_pack_calls_register(self):
		module_name = "verify_test_pack_with_register"
		module = types.ModuleType(module_name)
		seen = []

		def register(registry):
			seen.append(registry)
			registry.register(LawSpec(id="pack-law", kind=LawKind.INVARIANT, func=law_func))

		module.register = register
		sys.modules[module_name] = module
		try:
			registry = Registry()
			registry.load_pack(module_name)
			self.assertEqual(seen, [registry])
			self.assertIn("pack-law", [spec.id for spec in registry.laws()])
		finally:
			sys.modules.pop(module_name, None)

	def test_load_pack_without_register_fails_closed(self):
		module_name = "verify_test_pack_without_register"
		sys.modules[module_name] = types.ModuleType(module_name)
		try:
			with self.assertRaises(KernelError):
				Registry().load_pack(module_name)
		finally:
			sys.modules.pop(module_name, None)

	def test_candidate_registry_uses_candidate_namespace(self):
		registry = candidate_registry("pr-1")
		registered = registry.register(LawSpec(id="law", kind=LawKind.INVARIANT, func=law_func))
		self.assertEqual(registry.namespace, "candidate:pr-1")
		self.assertEqual(registered.namespace, "candidate:pr-1")
		self.assertEqual(registered.qualified_id, "candidate:pr-1/law")

	def test_check_no_collisions_accepts_disjoint_ids(self):
		base = Registry()
		candidate = candidate_registry("pr-1")
		base.register(LawSpec(id="base-law", kind=LawKind.INVARIANT, func=law_func))
		candidate.register(LawSpec(id="candidate-law", kind=LawKind.INVARIANT, func=law_func))
		check_no_collisions(base, candidate)

	def test_check_no_collisions_rejects_equal_ids(self):
		base = Registry()
		candidate = candidate_registry("pr-1")
		base.register(LawSpec(id="same", kind=LawKind.INVARIANT, func=law_func))
		candidate.register(LawSpec(id="same", kind=LawKind.INVARIANT, func=law_func))
		with self.assertRaises(KernelError):
			check_no_collisions(base, candidate)


if __name__ == "__main__":
	unittest.main()
