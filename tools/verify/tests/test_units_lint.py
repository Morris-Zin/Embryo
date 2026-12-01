from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.units_lint import scan_source


def scan(source: str):
	return scan_source(source, "example.py")


def rules(source: str):
	return [violation.rule for violation in scan(source)]


class UnitsLintBadExampleTests(unittest.TestCase):
	def test_flags_money_plus_quantity(self):
		violations = scan("qty = 2\namount = 10.0\nbad = amount + qty\n")

		self.assertEqual([violation.rule for violation in violations], ["unit-add-mismatch"])
		self.assertIn("Money", violations[0].message)
		self.assertIn("Qty", violations[0].message)

	def test_flags_direct_transaction_qty_to_stock_qty_assignment(self):
		violations = scan("qty = 3\nstock_qty = qty\n")

		self.assertEqual([violation.rule for violation in violations], ["unit-assign-mismatch"])
		self.assertIn("StockQty", violations[0].message)

	def test_flags_direct_stock_qty_to_transaction_qty_assignment(self):
		violations = scan("stock_qty = 24\nqty = stock_qty\n")

		self.assertEqual([violation.rule for violation in violations], ["unit-assign-mismatch"])

	def test_flags_base_money_plus_transaction_money(self):
		violations = scan("base_amount = 10\npaid_amount = 10\nbad = base_amount + paid_amount\n")

		self.assertEqual([violation.rule for violation in violations], ["unit-add-mismatch"])
		self.assertIn("Money[base]", violations[0].message)
		self.assertIn("Money[txn]", violations[0].message)

	def test_flags_stock_qty_written_to_qty_dict_field(self):
		violations = scan('delivery = {"qty": delivered_row.get("stock_qty")}\n')

		self.assertEqual([violation.rule for violation in violations], ["unit-dict-mismatch"])
		self.assertIn("'qty'", violations[0].message)

	def test_flags_quantity_comparison_across_stock_boundary(self):
		violations = scan("qty = 1\nstock_qty = 2\nif qty > stock_qty:\n	pass\n")

		self.assertEqual([violation.rule for violation in violations], ["unit-compare-mismatch"])

	def test_flags_currency_precision_on_quantity(self):
		violations = scan("qty = 2\nx = flt(qty, currency_precision)\n")

		self.assertEqual([violation.rule for violation in violations], ["unit-rounding-mismatch"])

	def test_flags_dimensionally_wrong_buying_amount_return(self):
		violations = scan(
			'def buying_amount_from_sle_pair(qty, matched_sle):\n'
			'	return qty * matched_sle["stock_value"]\n'
		)

		self.assertEqual([violation.rule for violation in violations], ["unit-return-mismatch"])
		self.assertIn("Money[base]", violations[0].message)


class UnitsLintCleanExampleTests(unittest.TestCase):
	def test_qty_times_rate_can_be_amount(self):
		self.assertEqual(scan("qty = 3\nrate = 12.5\namount = qty * rate\n"), [])

	def test_conversion_factor_round_trip_is_clean(self):
		self.assertEqual(
			scan(
				"qty = 3\n"
				"conversion_factor = 12\n"
				"stock_qty = qty * conversion_factor\n"
				"qty = stock_qty / conversion_factor\n"
			),
			[],
		)

	def test_generic_money_can_be_specialized_to_base_money(self):
		self.assertEqual(scan("amount = 3\nbase_amount = amount\n"), [])

	def test_same_stock_quantities_can_add(self):
		self.assertEqual(scan("stock_qty = 2\nactual_qty = 3\ntotal_stock_qty = stock_qty + actual_qty\n"), [])

	def test_expected_rounding_precisions_are_clean(self):
		self.assertEqual(
			scan(
				"qty = 2\n"
				"base_amount = 10\n"
				"x = flt(base_amount, currency_precision)\n"
				"y = flt(qty, float_precision)\n"
			),
			[],
		)

	def test_percentage_derivation_is_clean(self):
		self.assertEqual(
			scan(
				"gross_profit = 2\n"
				"base_amount = 10\n"
				"gross_profit_percent = (gross_profit / base_amount) * 100.0\n"
			),
			[],
		)

	def test_currency_conversion_shape_is_clean(self):
		self.assertEqual(
			scan(
				"paid_amount = 10\n"
				"conversion_rate = 1\n"
				"base_paid_amount = paid_amount * conversion_rate\n"
			),
			[],
		)


if __name__ == "__main__":
	unittest.main()
