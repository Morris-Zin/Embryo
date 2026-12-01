from __future__ import annotations

import sys
import unittest
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.context import CoverageLedger, LawContext
from verify.kernel.model import KernelError, Rejected


def _draw_values(values):
	def draw(_strategy):
		return values.pop(0)

	return draw


class LawContextTests(unittest.TestCase):
	def test_draw_delegates_and_records_jsonable_values(self):
		strategy = object()
		seen_strategies = []

		def draw(value):
			seen_strategies.append(value)
			return {"qty": 2, "uom": "Nos"}

		ctx = LawContext(world="world", draw=draw)
		value = ctx.draw(strategy)
		self.assertEqual(value, {"qty": 2, "uom": "Nos"})
		self.assertEqual(seen_strategies, [strategy])
		self.assertEqual(ctx.drawn, [{"qty": 2, "uom": "Nos"}])
		self.assertEqual(ctx.world, "world")

	def test_draw_records_typed_json_for_non_jsonable_values(self):
		value = {"amount": Decimal("0.005"), "pair": (1, "x")}
		ctx = LawContext(world=None, draw=lambda _strategy: value)
		self.assertIs(ctx.draw(None), value)
		self.assertEqual(
			ctx.drawn,
			[
				{
					"amount": {"__t": "decimal", "value": "0.005"},
					"pair": {"__t": "tuple", "items": [1, "x"]},
				}
			],
		)

	def test_draw_rejects_unknown_types_without_repr_fallback(self):
		non_jsonable = object()
		ctx = LawContext(world=None, draw=lambda _strategy: non_jsonable)
		with self.assertRaises(KernelError):
			ctx.draw(None)
		self.assertEqual(ctx.drawn, [])

	def test_coverage_counts_only_after_completed_checked_example(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.cover("return")
		self.assertEqual(ctx.commit(), frozenset())

		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.cover("return")
		ctx.check(True, "return completed")
		self.assertEqual(ctx.commit(), frozenset({"return"}))

	def test_commit_clears_pending_classes(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.cover("sale")
		ctx.check(True)
		self.assertEqual(ctx.commit(), frozenset({"sale"}))
		self.assertEqual(ctx.commit(), frozenset())

	def test_reject_discards_pending_classes(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.cover("return")
		ctx.check(True)
		with self.assertRaisesRegex(Rejected, "not a return"):
			ctx.reject("not a return")
		self.assertEqual(ctx.commit(), frozenset())

	def test_check_raises_assertion_error_with_message(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		with self.assertRaisesRegex(AssertionError, "balance mismatch"):
			ctx.check(False, "balance mismatch")

	def test_check_equal_compares_values(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.check_equal(4, 4)
		with self.assertRaisesRegex(AssertionError, "total mismatch"):
			ctx.check_equal(4, 5, "total mismatch")


class CoverageLedgerTests(unittest.TestCase):
	def test_empty_ledger_is_vacuous(self):
		ledger = CoverageLedger(frozenset({"sale"}))
		self.assertEqual(ledger.examples, 0)
		self.assertEqual(ledger.rejected, 0)
		self.assertEqual(ledger.covered, frozenset())
		self.assertEqual(ledger.missing, frozenset({"sale"}))
		self.assertTrue(ledger.is_vacuous)

	def test_missing_required_class_keeps_ledger_vacuous(self):
		ledger = CoverageLedger(frozenset({"sale", "return"}))
		ledger.record_example(frozenset({"sale"}))
		self.assertEqual(ledger.examples, 1)
		self.assertEqual(ledger.covered, frozenset({"sale"}))
		self.assertEqual(ledger.missing, frozenset({"return"}))
		self.assertTrue(ledger.is_vacuous)

		ledger.record_example(frozenset({"return"}))
		self.assertEqual(ledger.examples, 2)
		self.assertEqual(ledger.covered, frozenset({"sale", "return"}))
		self.assertEqual(ledger.missing, frozenset())
		self.assertFalse(ledger.is_vacuous)

	def test_unchecked_example_does_not_count_or_cover(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.cover("return")
		ledger = CoverageLedger(frozenset({"return"}))
		ledger.record_example(ctx.commit())
		self.assertEqual(ledger.examples, 0)
		self.assertEqual(ledger.covered, frozenset())
		self.assertTrue(ledger.is_vacuous)

	def test_checked_example_counts_even_without_coverage_class(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.check(True)
		ledger = CoverageLedger(frozenset())
		ledger.record_example(ctx.commit())
		self.assertEqual(ledger.examples, 1)
		self.assertEqual(ledger.covered, frozenset())
		self.assertFalse(ledger.is_vacuous)

	def test_return_whose_preconditions_failed_does_not_count(self):
		ctx = LawContext(world=None, draw=_draw_values([]))
		ctx.cover("return")
		ctx.check(True)
		ledger = CoverageLedger(frozenset({"return"}))
		try:
			ctx.reject("precondition failed")
		except Rejected:
			ledger.record_rejected()
		ledger.record_example(ctx.commit())
		self.assertEqual(ledger.rejected, 1)
		self.assertEqual(ledger.examples, 0)
		self.assertEqual(ledger.covered, frozenset())
		self.assertEqual(ledger.missing, frozenset({"return"}))
		self.assertTrue(ledger.is_vacuous)


if __name__ == "__main__":
	unittest.main()
