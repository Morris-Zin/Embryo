from __future__ import annotations

import sys
import unittest
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import LawKind
from verify.packs.toyledger.canaries import canaries
from verify.packs.toyledger import register
from verify.packs.toyledger.laws.cancel_inverse import cancel_inverse
from verify.packs.toyledger.laws.double_entry import double_entry
from verify.packs.toyledger.laws.no_float_money import no_float_money
from verify.packs.toyledger.world import (
	CancelLeaksLedger,
	FloatRoundingLedger,
	ToyLedger,
	UnbalancedPostLedger,
)

ZERO = Decimal(0)


def fixed_voucher(voucher_id="v-fixed", amount=Decimal("10.00")):
	return {
		"voucher_id": voucher_id,
		"lines": [
			{"account": "cash", "debit": amount, "credit": ZERO},
			{"account": "income", "debit": ZERO, "credit": amount},
		],
	}


class FakeReject(Exception):
	pass


class FakeCtx:
	def __init__(self, world, drawn):
		self.world = world
		self._drawn = list(drawn)
		self.covered = []
		self.checks = 0

	def draw(self, strategy):
		if not self._drawn:
			raise AssertionError("law drew more values than the fake provided")
		return self._drawn.pop(0)

	def cover(self, cls):
		self.covered.append(cls)

	def reject(self, reason=""):
		raise FakeReject(reason)

	def check(self, condition, message=""):
		self.checks += 1
		if not condition:
			raise AssertionError(message)

	def check_equal(self, actual, expected, message=""):
		self.checks += 1
		if actual != expected:
			raise AssertionError(message or f"{actual!r} != {expected!r}")


class FakeRegistry:
	def __init__(self):
		self.worlds = {}
		self.law_calls = []

	def register_world(self, name, factory):
		self.worlds[name] = factory

	def law(self, law_id, kind, **kwargs):
		def decorator(func):
			self.law_calls.append({"id": law_id, "kind": kind, "kwargs": kwargs, "func": func})
			return func

		return decorator


class ToyLedgerWorldTests(unittest.TestCase):
	def test_post_cancel_balances_reset_and_snapshot(self):
		ledger = ToyLedger()
		posted = ledger.post(fixed_voucher())
		self.assertEqual(len(posted.lines), 2)
		self.assertEqual(ledger.accounts, ("cash", "income"))
		self.assertEqual(ledger.balances(), {"cash": Decimal("10.00"), "income": Decimal("-10.00")})

		snapshot = ledger.snapshot()
		snapshot["balances"]["cash"] = Decimal(999)
		self.assertEqual(ledger.balances()["cash"], Decimal("10.00"))

		ledger.cancel(fixed_voucher())
		self.assertEqual(ledger.balances(), {"cash": Decimal("0.00"), "income": Decimal("0.00")})
		ledger.reset()
		self.assertEqual(ledger.accounts, ())
		self.assertEqual(ledger.balances(), {})
		self.assertEqual(ledger.snapshot()["vouchers"], ())

	def test_post_rejects_unbalanced_and_float_money_input(self):
		ledger = ToyLedger()
		unbalanced = fixed_voucher()
		unbalanced["lines"][1]["credit"] = Decimal("9.99")
		with self.assertRaises(ValueError):
			ledger.post(unbalanced)

		with_float = fixed_voucher(voucher_id="v-float")
		with_float["lines"][0]["debit"] = 10.0
		with self.assertRaises(TypeError):
			ledger.post(with_float)

	def test_unbalanced_post_world_drops_a_line(self):
		ledger = UnbalancedPostLedger()
		posted = ledger.post(fixed_voucher())
		self.assertEqual(len(posted.lines), 1)
		self.assertNotEqual(sum(ledger.balances().values(), ZERO), ZERO)

	def test_cancel_leaks_world_leaves_residual_balance(self):
		ledger = CancelLeaksLedger()
		voucher = fixed_voucher()
		ledger.post(voucher)
		ledger.cancel(voucher)
		self.assertEqual(ledger.balances()["cash"], Decimal("0.01"))

	def test_float_rounding_world_stores_float_amounts(self):
		ledger = FloatRoundingLedger()
		ledger.post(fixed_voucher())
		self.assertIsInstance(ledger.balances()["cash"], float)


class ToyLedgerLawTests(unittest.TestCase):
	def run_law(self, law, world):
		ctx = FakeCtx(world, [fixed_voucher()])
		law(ctx)
		return ctx

	def test_double_entry_passes_on_good_world(self):
		ctx = self.run_law(double_entry, ToyLedger())
		self.assertGreater(ctx.checks, 0)

	def test_double_entry_fails_on_unbalanced_post_world(self):
		ctx = FakeCtx(UnbalancedPostLedger(), [fixed_voucher()])
		with self.assertRaises(AssertionError):
			double_entry(ctx)

	def test_cancel_inverse_passes_on_good_world_and_covers_required_classes(self):
		two_pairs = fixed_voucher()
		two_pairs["lines"] = two_pairs["lines"] + [
			{"account": "inventory", "debit": Decimal("2.50"), "credit": ZERO},
			{"account": "payable", "debit": ZERO, "credit": Decimal("2.50")},
		]
		ctx = FakeCtx(ToyLedger(), [two_pairs])
		cancel_inverse(ctx)
		self.assertIn("multi_line", ctx.covered)
		self.assertIn("cancel", ctx.covered)
		self.assertGreater(ctx.checks, 0)

	def test_single_pair_voucher_is_not_multi_line(self):
		ctx = self.run_law(cancel_inverse, ToyLedger())
		self.assertNotIn("multi_line", ctx.covered)
		self.assertIn("cancel", ctx.covered)

	def test_laws_are_discovered_one_module_per_law(self):
		from verify.kernel.registry import Registry

		registry = Registry()
		register(registry)
		self.assertEqual(registry.freeze("pr"), ("toy.cancel_inverse", "toy.double_entry", "toy.no_float_money"))

	def test_cancel_inverse_fails_on_cancel_leaks_world(self):
		ctx = FakeCtx(CancelLeaksLedger(), [fixed_voucher()])
		with self.assertRaises(AssertionError):
			cancel_inverse(ctx)

	def test_no_float_money_passes_on_good_world(self):
		ctx = self.run_law(no_float_money, ToyLedger())
		self.assertGreater(ctx.checks, 0)

	def test_no_float_money_fails_on_float_rounding_world(self):
		ctx = FakeCtx(FloatRoundingLedger(), [fixed_voucher()])
		with self.assertRaises(AssertionError):
			no_float_money(ctx)


class ToyLedgerRegistrationTests(unittest.TestCase):
	def test_register_registers_worlds_and_laws(self):
		registry = FakeRegistry()
		register(registry)
		self.assertEqual(
			registry.worlds,
			{
				"toyledger": ToyLedger,
				"toyledger.unbalanced_post": UnbalancedPostLedger,
				"toyledger.cancel_leaks": CancelLeaksLedger,
				"toyledger.float_rounding": FloatRoundingLedger,
			},
		)

		by_id = {call["id"]: call for call in registry.law_calls}
		self.assertEqual(set(by_id), {"toy.double_entry", "toy.cancel_inverse", "toy.no_float_money"})
		self.assertIs(by_id["toy.double_entry"]["kind"], LawKind.INVARIANT)
		self.assertIs(by_id["toy.double_entry"]["func"], double_entry)
		self.assertIs(by_id["toy.cancel_inverse"]["kind"], LawKind.INVERSE)
		self.assertEqual(by_id["toy.cancel_inverse"]["kwargs"]["required_classes"], {"multi_line", "cancel"})
		self.assertIs(by_id["toy.no_float_money"]["kind"], LawKind.ROUNDING)
		for call in registry.law_calls:
			self.assertEqual(call["kwargs"]["world"], "toyledger")

	def test_canaries_name_each_defective_world_and_catching_law(self):
		entries = canaries()
		self.assertEqual(len(entries), 3)
		self.assertEqual(
			{entry["world"] for entry in entries},
			{"toyledger.unbalanced_post", "toyledger.cancel_leaks", "toyledger.float_rounding"},
		)
		for entry in entries:
			self.assertEqual(set(entry), {"case_id", "law_ids", "world", "description"})
			self.assertTrue(entry["case_id"])
			self.assertTrue(entry["description"])
		by_world = {entry["world"]: entry for entry in entries}
		self.assertEqual(by_world["toyledger.unbalanced_post"]["law_ids"], ("toy.double_entry",))
		self.assertEqual(by_world["toyledger.cancel_leaks"]["law_ids"], ("toy.cancel_inverse",))
		self.assertEqual(by_world["toyledger.float_rounding"]["law_ids"], ("toy.no_float_money",))


if __name__ == "__main__":
	unittest.main()
