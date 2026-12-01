from __future__ import annotations

import sys
import unittest
from datetime import datetime
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.packs.erpnext.protocol import Cancel, ProfitFilters, Receipt, Return, Sale, SaleLine
from verify.packs.erpnext.world_model import (
	FloatValuationWorld,
	ModelWorld,
	StockLeakOnReturnWorld,
	SummaryCountsSetBWorld,
	UnbalancedGLWorld,
)

ZERO = Decimal(0)


def dt(day: int, hour: int = 10) -> datetime:
	return datetime(2026, 1, day, hour)


def warehouse_filters(group_by: str = "Warehouse") -> ProfitFilters:
	return ProfitFilters(company="Test Co", from_date="2026-01-01", to_date="2026-01-31", group_by=group_by)


def receipt(ref: str, item_code: str, qty: str, rate: str, day: int = 1) -> Receipt:
	return Receipt(
		ref=ref,
		warehouse="W1",
		posting=dt(day, 8),
		item_code=item_code,
		qty=Decimal(qty),
		rate=Decimal(rate),
	)


def sale(ref: str, lines: tuple[SaleLine, ...], day: int = 2) -> Sale:
	return Sale(ref=ref, warehouse="W1", posting=dt(day), lines=lines)


def sale_line(item_code: str, qty: str, rate: str, **kwargs) -> SaleLine:
	values = {
		"item_code": item_code,
		"qty": Decimal(qty),
		"rate": Decimal(rate),
	}
	values.update(kwargs)
	return SaleLine(**values)


def voucher_totals(entries) -> dict[str, dict[str, Decimal]]:
	totals: dict[str, dict[str, Decimal]] = {}
	for entry in entries:
		voucher = totals.setdefault(entry.voucher_ref, {"debit": ZERO, "credit": ZERO})
		voucher["debit"] += entry.debit
		voucher["credit"] += entry.credit
	return totals


def active_stock_qty(world: ModelWorld, item_code: str, warehouse: str) -> Decimal:
	return sum(
		(entry.actual_qty for entry in world.stock_entries() if not entry.is_cancelled and entry.item_code == item_code and entry.warehouse == warehouse),
		ZERO,
	)


def active_stock_value(world: ModelWorld, warehouse: str) -> Decimal:
	return sum(
		(entry.stock_value_difference for entry in world.stock_entries() if not entry.is_cancelled and entry.warehouse == warehouse),
		ZERO,
	)


def report_total(rows, group_field: str = "warehouse") -> dict:
	return next(row for row in rows if row.get(group_field) == "Total")


class CorrectModelWorldTests(unittest.TestCase):
	def test_double_entry_stock_conservation_and_stock_gl_match(self):
		world = ModelWorld()
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.apply(receipt("R2", "ITEM-B", "4", "3"))
		world.apply(
			sale(
				"S1",
				(
					sale_line("ITEM-A", "2", "10", discount_amount=Decimal("1")),
					sale_line("ITEM-B", "1", "8", conversion_factor=Decimal("2")),
				),
			)
		)

		totals = voucher_totals(world.gl_entries())
		self.assertEqual(set(totals), {"R1", "R2", "S1"})
		for voucher, total in totals.items():
			with self.subTest(voucher=voucher):
				self.assertEqual(total["debit"], total["credit"])
		self.assertEqual(
			sum((entry.debit for entry in world.gl_entries()), ZERO),
			sum((entry.credit for entry in world.gl_entries()), ZERO),
		)

		self.assertEqual(active_stock_qty(world, "ITEM-A", "W1"), Decimal("8"))
		self.assertEqual(active_stock_qty(world, "ITEM-B", "W1"), Decimal("2"))
		self.assertEqual(world.stock_on_hand("ITEM-A", "W1"), active_stock_qty(world, "ITEM-A", "W1"))
		self.assertEqual(world.stock_on_hand("ITEM-B", "W1"), active_stock_qty(world, "ITEM-B", "W1"))
		self.assertEqual(active_stock_value(world, "W1"), Decimal("46"))
		self.assertEqual(world.stock_account_balance("W1"), active_stock_value(world, "W1"))

	def test_cancel_marks_entries_posts_reversals_and_restores_balances(self):
		world = ModelWorld()
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.apply(sale("S1", (sale_line("ITEM-A", "2", "10"),)))
		self.assertEqual(world.stock_on_hand("ITEM-A", "W1"), Decimal("8"))
		self.assertEqual(world.stock_account_balance("W1"), Decimal("40"))

		world.apply(Cancel("S1"))

		gl_rows = [entry for entry in world.gl_entries() if entry.voucher_ref == "S1"]
		self.assertEqual(len(gl_rows), 8)
		self.assertTrue(all(entry.is_cancelled for entry in gl_rows))
		for original, reversal in zip(gl_rows[:4], gl_rows[4:], strict=True):
			self.assertEqual(original.account, reversal.account)
			self.assertEqual(original.debit, reversal.credit)
			self.assertEqual(original.credit, reversal.debit)
			self.assertEqual(original.posting, reversal.posting)

		stock_rows = [entry for entry in world.stock_entries() if entry.voucher_ref == "S1"]
		self.assertEqual(len(stock_rows), 2)
		self.assertTrue(all(entry.is_cancelled for entry in stock_rows))
		self.assertEqual(stock_rows[0].actual_qty, -stock_rows[1].actual_qty)
		self.assertEqual(stock_rows[0].stock_value_difference, -stock_rows[1].stock_value_difference)
		self.assertEqual(world.stock_on_hand("ITEM-A", "W1"), Decimal("10"))
		self.assertEqual(world.stock_account_balance("W1"), Decimal("50"))
		self.assertEqual(world.oracle_profit(warehouse_filters()), ())

	def test_profit_query_matches_oracle_through_summary_replay_and_dirty_recompute(self):
		world = ModelWorld()
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.apply(sale("S1", (sale_line("ITEM-A", "2", "10"),), day=2))
		world.apply(sale("S2", (sale_line("ITEM-A", "1", "12"),), day=3))
		filters = warehouse_filters()

		self.assertNotEqual(world.summary_rows("2026-01-01", "2026-01-31"), ())
		self.assertEqual(
			world.summary_rows("2026-01-01", "2026-01-31"),
			world.clean_set_a_contributions("2026-01-01", "2026-01-31"),
		)
		self.assertEqual(world.profit_query(filters), world.oracle_profit(filters))

		world.apply(Return("RT1", "S1", dt(4), (sale_line("ITEM-A", "1", "10"),)))
		clean_rows = world.summary_rows("2026-01-01", "2026-01-31")
		self.assertEqual(len(clean_rows), 1)
		self.assertEqual(clean_rows[0]["posting_date"], "2026-01-03")
		self.assertEqual(clean_rows, world.clean_set_a_contributions("2026-01-01", "2026-01-31"))
		self.assertEqual(world.profit_query(filters), world.oracle_profit(filters))
		before_dirty_total = report_total(world.oracle_profit(filters))
		self.assertEqual(before_dirty_total["buying_amount"], Decimal("10"))

		world.apply(receipt("R2", "ITEM-A", "2", "8", day=1))
		self.assertIn("2026-01-02", world.snapshot()["dirty_days"])
		self.assertEqual(world.profit_query(filters), world.oracle_profit(filters))
		after_dirty_total = report_total(world.oracle_profit(filters))
		self.assertEqual(after_dirty_total["buying_amount"], Decimal("11.0"))

	def test_profit_query_matches_oracle_for_default_invoice_grouping(self):
		world = ModelWorld()
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.apply(sale("S1", (sale_line("ITEM-A", "2", "10"),)))
		world.apply(Return("RT1", "S1", dt(3), (sale_line("ITEM-A", "1", "10"),)))
		filters = warehouse_filters(group_by="Invoice")
		self.assertEqual(world.profit_query(filters), world.oracle_profit(filters))
		self.assertTrue(any(row.get("sales_invoice") == "S1" for row in world.oracle_profit(filters)))

	def test_full_linked_return_contributes_zero_profit(self):
		world = ModelWorld()
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.apply(sale("S1", (sale_line("ITEM-A", "10", "10"),)))
		world.apply(Return("RT1", "S1", dt(3), (sale_line("ITEM-A", "10", "10"),)))
		total = report_total(world.oracle_profit(warehouse_filters()))
		self.assertEqual(total["qty"], ZERO)
		self.assertEqual(total["selling_amount"], ZERO)
		self.assertEqual(total["buying_amount"], ZERO)
		self.assertEqual(total["gross_profit"], ZERO)
		self.assertEqual(world.profit_query(warehouse_filters()), world.oracle_profit(warehouse_filters()))

	def test_reset_clears_state_and_float_inputs_are_rejected(self):
		world = ModelWorld()
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.reset()
		self.assertEqual(world.gl_entries(), ())
		self.assertEqual(world.stock_entries(), ())
		self.assertEqual(world.stock_on_hand("ITEM-A", "W1"), ZERO)

		bad_sale = sale("S-FLOAT", (SaleLine(item_code="ITEM-A", qty=Decimal("1"), rate=10.0),))
		with self.assertRaises(TypeError):
			world.apply(bad_sale)


class DefectiveModelWorldTests(unittest.TestCase):
	def seed_sale_and_return(self, world: ModelWorld) -> None:
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.apply(sale("S1", (sale_line("ITEM-A", "2", "10"),), day=2))
		world.apply(Return("RT1", "S1", dt(3), (sale_line("ITEM-A", "1", "10"),)))

	def test_unbalanced_gl_world_violates_double_entry(self):
		world = UnbalancedGLWorld()
		world.apply(receipt("R1", "ITEM-A", "10", "5"))
		world.apply(sale("S1", (sale_line("ITEM-A", "2", "10"),)))
		totals = voucher_totals(world.gl_entries())
		self.assertEqual(totals["R1"]["debit"], totals["R1"]["credit"])
		self.assertNotEqual(totals["S1"]["debit"], totals["S1"]["credit"])
		self.assertEqual(totals["S1"]["debit"] - totals["S1"]["credit"], Decimal("0.01"))

	def test_stock_leak_on_return_world_violates_stock_conservation(self):
		world = StockLeakOnReturnWorld()
		self.seed_sale_and_return(world)
		self.assertEqual(world.stock_on_hand("ITEM-A", "W1"), Decimal("9"))
		self.assertEqual(active_stock_qty(world, "ITEM-A", "W1"), Decimal("8.99"))
		self.assertNotEqual(world.stock_on_hand("ITEM-A", "W1"), active_stock_qty(world, "ITEM-A", "W1"))

	def test_summary_counts_set_b_world_double_counts_replay_candidates(self):
		world = SummaryCountsSetBWorld()
		self.seed_sale_and_return(world)
		self.assertNotEqual(world.summary_rows("2026-01-01", "2026-01-31"), ())
		self.assertEqual(world.clean_set_a_contributions("2026-01-01", "2026-01-31"), ())
		filters = warehouse_filters()
		self.assertNotEqual(world.profit_query(filters), world.oracle_profit(filters))
		self.assertEqual(report_total(world.profit_query(filters))["gross_profit"], Decimal("10"))
		self.assertEqual(report_total(world.oracle_profit(filters))["gross_profit"], Decimal("5"))

	def test_float_valuation_world_breaks_stock_gl_match_on_precision_edges(self):
		world = FloatValuationWorld()
		world.apply(receipt("R1", "ITEM-A", "3", "0.1"))
		world.apply(sale("S1", (sale_line("ITEM-A", "1", "1"),)))
		self.assertEqual(world.stock_account_balance("W1"), Decimal("0.20"))
		self.assertNotEqual(active_stock_value(world, "W1"), world.stock_account_balance("W1"))

		correct = ModelWorld()
		correct.apply(receipt("R1", "ITEM-A", "3", "0.1"))
		correct.apply(sale("S1", (sale_line("ITEM-A", "1", "1"),)))
		self.assertEqual(active_stock_value(correct, "W1"), correct.stock_account_balance("W1"))

	def test_defective_worlds_are_exposed_as_model_world_attributes(self):
		self.assertIs(ModelWorld.unbalanced_gl, UnbalancedGLWorld)
		self.assertIs(ModelWorld.stock_leak_on_return, StockLeakOnReturnWorld)
		self.assertIs(ModelWorld.summary_counts_set_b, SummaryCountsSetBWorld)
		self.assertIs(ModelWorld.float_valuation, FloatValuationWorld)


if __name__ == "__main__":
	unittest.main()
