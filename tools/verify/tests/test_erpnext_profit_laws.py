from __future__ import annotations

import sys
import unittest
from dataclasses import replace
from datetime import date, datetime
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Outcome, Rejected, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_laws
from verify.packs.erpnext import strategies
from verify.packs.erpnext.laws import clean_set_a_additivity, complete_query_differential, sale_return_zero_profit
from verify.packs.erpnext.protocol import ProfitFilters, Receipt, Return, Sale, SaleLine
from verify.packs.erpnext.world_model import ModelWorld, SummaryCountsSetBWorld

WAREHOUSE = "SHOP-A"
COMPANY = "Test Co"
LINE = SaleLine("ITEM-A", Decimal(2), Decimal(10), discount_amount=Decimal(2))
INITIAL_RECEIPT = Receipt("R1", WAREHOUSE, datetime(2026, 1, 1, 8), LINE.item_code, Decimal(20), Decimal(5))
DIRTY_SALE = Sale("S1", WAREHOUSE, datetime(2026, 1, 2, 10), (LINE,))
BACKDATED_RECEIPT = replace(INITIAL_RECEIPT, ref="R2", posting=datetime(2026, 1, 2, 9), rate=Decimal(6))
LINKED_SALE = replace(DIRTY_SALE, ref="S2", posting=datetime(2026, 1, 3, 10))
CLEAN_SALE = replace(DIRTY_SALE, ref="S3", posting=datetime(2026, 1, 4, 10))
RETURN_POSTING = datetime(2026, 1, 5, 10)
PARTIAL_RETURN = Return("RT1", LINKED_SALE.ref, RETURN_POSTING, (replace(LINE, qty=Decimal(1), discount_amount=Decimal(1)),))
FULL_RETURN = replace(PARTIAL_RETURN, lines=LINKED_SALE.lines)
SALES = (INITIAL_RECEIPT, DIRTY_SALE, BACKDATED_RECEIPT, LINKED_SALE, CLEAN_SALE)
CLASSES = frozenset({strategies.SALE, strategies.BACKDATED, strategies.VALUATION_CHANGE})
PARTIAL_DRAW = (SALES + (PARTIAL_RETURN,), CLASSES | {strategies.PARTIAL_RETURN})
FULL_DRAW = (SALES + (FULL_RETURN,), CLASSES | {strategies.FULL_RETURN})
FILTERS = ProfitFilters(COMPANY, "2026-01-02", "2026-01-05", group_by="Warehouse")
RANGE = (date.fromisoformat(FILTERS.from_date), date.fromisoformat(FILTERS.to_date))
SPLIT = date(2026, 1, 3)

ADD = "erpnext.clean_set_a_additivity"
DIFF = "erpnext.complete_query_differential"
INVERSE = "erpnext.sale_return_zero_profit"


class FixedContext(LawContext):
	def __init__(self, world, *draws):
		values = iter(draws)
		super().__init__(world, lambda _strategy: next(values))


class ProfitDriftWorld(ModelWorld):
	def profit_query(self, filters):
		first, *rest = super().profit_query(filters)
		return ({**first, "gross_profit": first["gross_profit"] + Decimal("0.01")}, *rest)


class RangeDriftWorld(ModelWorld):
	def summary_rows(self, from_date, to_date):
		rows = super().summary_rows(from_date, to_date)
		if (from_date, to_date) == (FILTERS.from_date, FILTERS.to_date):
			first, *rest = rows
			return ({**first, "normal_base_amount": first["normal_base_amount"] + Decimal("0.01")}, *rest)
		return rows

	def clean_set_a_contributions(self, from_date, to_date):
		return self.summary_rows(from_date, to_date)


class ProfitLawsTests(unittest.TestCase):
	def test_clean_set_a_additivity_matches_direct_contributions(self):
		ctx = FixedContext(ModelWorld(), PARTIAL_DRAW, RANGE, SPLIT)
		clean_set_a_additivity.clean_set_a_additivity(ctx)
		self.assertEqual(ctx.commit(), {strategies.SALE})

	def test_clean_set_a_additivity_detects_set_b_rows(self):
		ctx = FixedContext(SummaryCountsSetBWorld(), PARTIAL_DRAW, RANGE, SPLIT)
		with self.assertRaisesRegex(AssertionError, "Clean Set A contributions"):
			clean_set_a_additivity.clean_set_a_additivity(ctx)

	def test_clean_set_a_additivity_detects_range_split_drift(self):
		ctx = FixedContext(RangeDriftWorld(), PARTIAL_DRAW, RANGE, SPLIT)
		with self.assertRaisesRegex(AssertionError, "Clean Set A range split"):
			clean_set_a_additivity.clean_set_a_additivity(ctx)

	def test_complete_query_matches_oracle(self):
		for group_by in ("Warehouse", "Monthly"):
			with self.subTest(group_by=group_by):
				ctx = FixedContext(ModelWorld(), PARTIAL_DRAW, replace(FILTERS, group_by=group_by))
				complete_query_differential.complete_query_differential(ctx)
				self.assertEqual(ctx.commit(), {strategies.BACKDATED, strategies.PARTIAL_RETURN})

	def test_complete_query_detects_set_b_double_counting(self):
		ctx = FixedContext(SummaryCountsSetBWorld(), PARTIAL_DRAW, FILTERS)
		with self.assertRaisesRegex(AssertionError, "differs from Oracle"):
			complete_query_differential.complete_query_differential(ctx)

	def test_complete_query_detects_one_cent_drift(self):
		ctx = FixedContext(ProfitDriftWorld(), PARTIAL_DRAW, FILTERS)
		with self.assertRaisesRegex(AssertionError, "differs from Oracle"):
			complete_query_differential.complete_query_differential(ctx)

	def test_full_return_nets_zero_with_other_sales_in_range(self):
		ctx = FixedContext(ModelWorld(), FULL_DRAW)
		sale_return_zero_profit.sale_return_zero_profit(ctx)
		self.assertEqual(ctx.commit(), {strategies.FULL_RETURN})

	def test_full_return_detects_nonzero_profit(self):
		ctx = FixedContext(ProfitDriftWorld(), FULL_DRAW)
		with self.assertRaisesRegex(AssertionError, "must net to zero gross profit"):
			sale_return_zero_profit.sale_return_zero_profit(ctx)

	def test_partial_return_does_not_count_as_full_return(self):
		ctx = FixedContext(ModelWorld(), PARTIAL_DRAW)
		with self.assertRaises(Rejected):
			sale_return_zero_profit.sale_return_zero_profit(ctx)
		self.assertEqual(ctx.commit(), set())

	def test_pr_and_nightly_require_live_law_without_bench_world(self):
		registry = Registry()
		complete_query_differential.register(registry)
		live_id = f"{DIFF}.live"
		self.assertEqual(registry.freeze(Tier.EDIT), (DIFF,))
		for tier in (Tier.PR, Tier.NIGHTLY):
			with self.subTest(tier=tier):
				self.assertEqual(registry.freeze(tier), (DIFF, live_id))
				results = {result.law_id: result for result in run_laws(registry, tier, only=(live_id,))}
				self.assertIs(results[live_id].outcome, Outcome.ERROR)
				self.assertIn("missing world 'erpnext.bench'", results[live_id].detail)

	def test_registration(self):
		registry = Registry()
		registry.register_world("erpnext.bench", object)
		for module in (clean_set_a_additivity, complete_query_differential, sale_return_zero_profit):
			module.register(registry)

		model_ids = (ADD, DIFF, INVERSE)
		live_id = f"{DIFF}.live"
		self.assertEqual(registry.freeze(Tier.EDIT), model_ids)
		for tier in (Tier.PR, Tier.NIGHTLY):
			self.assertEqual(registry.freeze(tier), (ADD, DIFF, live_id, INVERSE))
		for law_id, kind, live in (
			(ADD, LawKind.ADDITIVITY, False),
			(DIFF, LawKind.DIFFERENTIAL, True),
			(INVERSE, LawKind.INVERSE, False),
		):
			with self.subTest(law=law_id):
				spec = registry.get(law_id)
				self.assertIs(spec.kind, kind)
				self.assertEqual(spec.world, "erpnext.model")
				self.assertFalse(spec.needs_bench)
				self.assertIs(spec.live, live)

		spec = registry.get(live_id)
		self.assertIs(spec.kind, LawKind.DIFFERENTIAL)
		self.assertEqual(spec.world, "erpnext.bench")
		self.assertTrue(spec.needs_bench)
		self.assertTrue(spec.live)
		self.assertIs(spec.func, registry.get(DIFF).func)


if __name__ == "__main__":
	unittest.main()
