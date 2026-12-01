from __future__ import annotations

import sys
import unittest
from datetime import date, datetime
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import LawKind, Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.erpnext.laws import (
	dirty_range_completeness,
	invoice_pagination_completeness,
)
from verify.packs.erpnext.protocol import (
	Cancel,
	ProfitFilters,
	Receipt,
	Return,
	Sale,
	SaleLine,
)
from verify.packs.erpnext.world_gap import (
	GapModelWorld,
	IgnoresValuationDirtyWorld,
	InvoicePaginationWorld,
	InvoiceSpec,
	OffsetSkipsTiesPaginationWorld,
	SaleWithoutStockUpdate,
	ValuationMasterDataChange,
)

DIRTY_LAW = "erpnext.dirty_range_completeness"
PAGINATION_LAW = "erpnext.invoice_pagination_completeness"
WAREHOUSE = "SHOP-A"
ITEM = "ITEM-A"


def fixed_dirty_ops():
	def line(qty: int) -> SaleLine:
		return SaleLine(ITEM, Decimal(qty), Decimal("10.00"))

	return (
		SaleWithoutStockUpdate("GAP-S-FALLBACK", WAREHOUSE, datetime(2026, 1, 1, 8), (line(1),)),
		Receipt("GAP-R-INITIAL", WAREHOUSE, datetime(2026, 1, 2, 8), ITEM, Decimal(12), Decimal("5.00")),
		Sale("GAP-S-PARTIAL", WAREHOUSE, datetime(2026, 1, 3, 9), (line(2),)),
		Sale("GAP-S-FULL", WAREHOUSE, datetime(2026, 1, 3, 10), (line(2),)),
		Sale("GAP-S-CANCEL", WAREHOUSE, datetime(2026, 1, 3, 11), (line(1),)),
		Sale("GAP-S-CLEAN", WAREHOUSE, datetime(2026, 1, 3, 12), (line(1),)),
		Return("GAP-RT-PARTIAL", "GAP-S-PARTIAL", datetime(2026, 1, 4, 9), (line(1),)),
		Return("GAP-RT-FULL", "GAP-S-FULL", datetime(2026, 1, 4, 10), (line(2),)),
		Cancel("GAP-S-CANCEL"),
		Receipt("GAP-R-BACKDATED", WAREHOUSE, datetime(2026, 1, 2, 20), ITEM, Decimal(4), Decimal("6.00")),
		ValuationMasterDataChange(ITEM, Decimal("7.00")),
	)


class DirtyRangeCompletenessTests(unittest.TestCase):
	def law_spec(self):
		registry = Registry()
		dirty_range_completeness.register(registry)
		return registry.get(DIRTY_LAW)

	def test_item_edit_changes_live_replay_and_preserves_stored_summary_and_ledgers(self):
		world = GapModelWorld()
		for op in fixed_dirty_ops()[:-1]:
			world.apply(op)
		replay_filters = ProfitFilters(world.company, "2026-01-01", "2026-01-01", group_by="Warehouse")
		clean_filters = ProfitFilters(world.company, "2026-01-03", "2026-01-03", group_by="Warehouse")
		stored = world.summary_rows("2026-01-01", "2026-01-04")
		clean_profit = world.oracle_profit(clean_filters)
		stock_entries = world.stock_entries()
		gl_entries = world.gl_entries()
		self.assertEqual(world.summary_rows("2026-01-01", "2026-01-01"), ())
		self.assertTrue(stored)
		self.assertEqual(world.profit_query(replay_filters)[0]["buying_amount"], Decimal(0))

		world.apply(fixed_dirty_ops()[-1])

		self.assertEqual(world.dirty_days(), frozenset())
		self.assertEqual(world.summary_rows("2026-01-01", "2026-01-04"), stored)
		self.assertEqual(world.stock_entries(), stock_entries)
		self.assertEqual(world.gl_entries(), gl_entries)
		self.assertEqual(world.oracle_profit(clean_filters), clean_profit)
		self.assertEqual(world.oracle_profit(replay_filters)[0]["buying_amount"], Decimal("7.00"))
		self.assertEqual(world.profit_query(replay_filters), world.oracle_profit(replay_filters))

	def test_defective_world_keeps_stale_set_a_after_backdated_receipt(self):
		world = IgnoresValuationDirtyWorld()
		for op in fixed_dirty_ops()[:-2]:
			world.apply(op)
		day = "2026-01-03"
		self.assertEqual(world.summary_rows(day, day), world.clean_set_a_contributions(day, day))

		world.apply(fixed_dirty_ops()[-2])

		self.assertEqual(world.dirty_days(), frozenset())
		self.assertNotEqual(world.summary_rows(day, day), world.clean_set_a_contributions(day, day))

	def test_dirty_law_passes_correct_model(self):
		result = run_law(self.law_spec(), GapModelWorld, tier=Tier.EDIT, seed=0, max_examples=2)
		self.assertIs(result.outcome, Outcome.PASS)
		self.assertEqual(result.missing_classes, frozenset())

	def test_dirty_law_kills_dirty_marking_canary(self):
		result = run_law(self.law_spec(), IgnoresValuationDirtyWorld, tier=Tier.EDIT, seed=0, max_examples=1)
		self.assertIs(result.outcome, Outcome.FAIL)
		self.assertIn("GAP-R-BACKDATED", result.detail)

	def test_dirty_law_registration(self):
		spec = self.law_spec()
		self.assertIs(spec.kind, LawKind.METAMORPHIC)
		self.assertEqual(spec.world, "erpnext.model")
		self.assertFalse(spec.needs_bench)
		self.assertFalse(spec.live)
		self.assertIn("valuation_master_change", spec.required_classes)


class InvoicePaginationCompletenessTests(unittest.TestCase):
	def law_spec(self):
		registry = Registry()
		invoice_pagination_completeness.register(registry)
		return registry.get(PAGINATION_LAW)

	def fixed_invoices(self):
		return (
			InvoiceSpec(1, date(2026, 1, 2), 3600, "SI-A", 3),
			InvoiceSpec(1, date(2026, 1, 2), 3600, "SI-B", 2),
			InvoiceSpec(0, date(2026, 1, 1), 3500, "RET-00", 2),
		)

	def test_correct_model_concatenates_split_families_ties_phases_and_total(self):
		world = InvoicePaginationWorld()
		invoices = self.fixed_invoices()
		pages = world.read_invoice_pages(invoices, page_size=4, key_batch_size=1)
		concatenated = tuple(row for page in pages for row in page)
		self.assertEqual(concatenated, world.expected_rows(invoices))
		self.assertEqual(concatenated[:5], ("SI-A#0", "SI-A#1", "SI-A#2", "SI-B#0", "SI-B#1"))
		self.assertEqual(concatenated[-3:], ("RET-00#0", "RET-00#1", "Total"))

	def test_pagination_law_passes_correct_model(self):
		result = run_law(self.law_spec(), InvoicePaginationWorld, tier=Tier.EDIT, seed=0, max_examples=2)
		self.assertIs(result.outcome, Outcome.PASS)
		self.assertEqual(result.missing_classes, frozenset())

	def test_pagination_law_kills_offset_tie_canary(self):
		result = run_law(self.law_spec(), OffsetSkipsTiesPaginationWorld, tier=Tier.EDIT, seed=0, max_examples=1)
		self.assertIs(result.outcome, Outcome.FAIL)

	def test_pagination_law_registration_records_real_helper_finding(self):
		spec = self.law_spec()
		self.assertIs(spec.kind, LawKind.INVARIANT)
		self.assertEqual(spec.world, "erpnext.model.invoice_pagination")
		self.assertFalse(spec.needs_bench)
		self.assertFalse(spec.live)
		self.assertIn("cursor_tie_crossing_batch", spec.required_classes)
		self.assertIn("no extract-free", invoice_pagination_completeness.REAL_PAGINATION_FINDING)
		self.assertIn("not applicable", invoice_pagination_completeness.REAL_PAGINATION_FINDING)


if __name__ == "__main__":
	unittest.main()
