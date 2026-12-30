import runpy
import sys
import unittest
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

APP_ROOT = Path(__file__).resolve().parents[2]
if str(APP_ROOT) not in sys.path:
	sys.path.insert(0, str(APP_ROOT))

from khitmee_ops.khitmee_ops.report.fast_gross_profit import fast_gross_profit as profit
from khitmee_ops.profit_summary import query, rebuilder


def offline_preview():
	def flt(value, precision=None):
		number = float(value or 0)
		return number if precision is None else round(number, precision)

	unavailable = Mock(side_effect=AssertionError("unexpected ERPNext call"))
	modules = {
		"frappe": SimpleNamespace(
			_=str,
			whitelist=lambda **kwargs: lambda fn: fn,
			get_meta=lambda doctype: SimpleNamespace(has_field=lambda name: name == "stock_qty"),
		),
		"frappe.utils": SimpleNamespace(cint=int, flt=flt),
		"erpnext.accounts.doctype.pricing_rule.pricing_rule": SimpleNamespace(
			apply_pricing_rule=unavailable, remove_pricing_rule_for_item=unavailable
		),
		"erpnext.accounts.doctype.pricing_rule.utils": SimpleNamespace(get_applied_pricing_rules=unavailable),
		"erpnext.stock.get_item_details": SimpleNamespace(
			apply_price_list=unavailable, get_item_tax_template=unavailable
		),
	}
	with patch.dict(sys.modules, modules):
		return SimpleNamespace(**runpy.run_path(str(APP_ROOT / "khitmee_ops/api/transaction_preview.py")))


class Item(dict):
	__getattr__ = dict.__getitem__
	__setattr__ = dict.__setitem__
	set = dict.__setitem__

	def precision(self, field):
		return 3 if field == "stock_qty" else 2


class TestTeaShopPreview(unittest.TestCase):
	@classmethod
	def setUpClass(cls):
		cls.preview = offline_preview()

	def test_percentage_discount_is_applied_after_margin(self):
		item = Item(
			price_list_rate=8,
			margin_type="Percentage",
			margin_rate_or_amount=25,
			discount_percentage=15,
			discount_amount=0,
			rate=8.50,
		)
		self.preview.update_manual_rate(item)
		self.assertEqual(item.discount_percentage, 15)
		self.assertEqual(item.discount_amount, 1.50)
		self.assertEqual(item.margin_rate_or_amount, 25)

	def test_manual_discount_replaces_previous_margin_and_percentage(self):
		item = Item(
			price_list_rate=10,
			margin_type="Amount",
			margin_rate_or_amount=2,
			discount_percentage=10,
			rate=7.25,
		)
		self.preview.update_manual_rate(item)
		self.assertEqual(item.discount_percentage, 0)
		self.assertEqual(item.margin_rate_or_amount, 0)
		self.assertEqual(item.rate_with_margin, 10)
		self.assertEqual(item.discount_amount, 2.75)

	def test_markup_after_full_discount_does_not_keep_a_discount(self):
		item = Item(price_list_rate=6.25, rate=0)
		self.preview.update_manual_rate(item)
		self.assertEqual(item.discount_amount, 6.25)
		item.rate = 7
		self.preview.update_manual_rate(item)
		self.assertEqual(item.margin_type, "Amount")
		self.assertEqual(item.margin_rate_or_amount, 0.75)
		self.assertEqual(item.rate_with_margin, 7)
		self.assertEqual((item.discount_percentage, item.discount_amount), (0, 0))

	def test_mapped_purchase_receipt_and_supplier_return_preserve_signed_stock_and_weight(self):
		self.check_packs("Purchase Receipt", "purchase_order_item", 2.5, 15, 3.75)
		self.check_packs("Purchase Receipt", "purchase_receipt_item", -0.5, -3, -0.75)
		self.check_packs("Purchase Invoice", "pr_detail", 2, 12, 3)

	def test_invoice_and_customer_return_preserve_signed_stock_and_weight(self):
		self.check_packs("Sales Invoice", "so_detail", 1.5, 9, 2.25)
		self.check_packs("Sales Invoice", "sales_invoice_item", -1, -6, -1.5)

	def check_packs(self, doctype, linked_field, qty, units, weight):
		doc = Mock(doctype=doctype)
		item = Item(
			doctype=f"{doctype} Item",
			item_code="TEA",
			qty=qty,
			conversion_factor=6,
			weight_per_unit=0.25,
			rate=24,
		)
		item[linked_field] = "prior-line"
		self.preview.update_quantity(doc, item)
		self.assertEqual(item.stock_qty, units)
		self.assertEqual(item.total_weight, weight)
		self.assertEqual(item.rate, 24)

	def test_removing_last_item_clears_the_customer_balance_and_amounts(self):
		doc = Item(total_qty=3, grand_total=24, rounded_total=24, outstanding_amount=14, customer="Jo")
		self.preview.clear_empty_invoice_totals(doc)
		self.assertEqual(
			(doc.total_qty, doc.grand_total, doc.rounded_total, doc.outstanding_amount), (0, 0, 0, 0)
		)
		self.assertEqual(doc.customer, "Jo")


class TestTeaShopProfit(unittest.TestCase):
	def test_full_return_after_stockout_reverses_cost_without_a_usable_predecessor_value(self):
		sold = profit.buying_amount_from_sle_pair(
			3, {"stock_value": 0, "qty": -3}, {"stock_value": 14.25}, average_rate=99
		)
		returned = profit.buying_amount_from_sle_pair(
			-3, {"stock_value": 14.25, "qty": 3}, {"stock_value": 0}, average_rate=4.75
		)
		self.assertEqual(sold, 3 * Decimal("4.75"))
		self.assertEqual(sold + returned, 0)

	def test_discounted_fifo_sale_and_unlinked_customer_return(self):
		day = "2026-01-03"
		sale = ("TEA", "Pier", "Sales Invoice", "SI-1", "sale-line")
		credit = ("TEA", "Pier", "Sales Invoice", "CN-1", "return-line")
		ledger = profit.process_sales_invoice_sle_rows(
			[
				(*sale, 8, -23, -8, "10:00:00", "t1"),
				(*credit, 13.75, 5.75, 2, "11:00:00", "t2"),
			],
			[sale, credit],
			currency_precision=2,
		)
		opening_value = 6 * Decimal("2.50") + 4 * Decimal("4")
		sold_cost = opening_value - 2 * Decimal("4")
		self.assertEqual(ledger["predecessors"][sale]["stock_value"], opening_value)
		rows = []
		for key, qty in ((sale, 8), (credit, -2)):
			cost = profit.buying_amount_from_sle_pair(
				qty, ledger["matched"][key], ledger["predecessors"][key], average_rate=99
			)
			self.assertEqual(cost, sold_cost * qty / 8)
			rows.append(
				dict(
					sales_invoice=key[3],
					posting_date=day,
					warehouse=key[1],
					qty=qty,
					base_amount=qty * (Decimal("6.25") - Decimal("1.25")),
					buying_amount=cost,
					is_return=int(qty < 0),
					update_stock=1,
					valuation_source="sle",
					is_precision_safe=True,
				)
			)

		with patch.object(
			rebuilder.store, "current_day_flags", return_value={"rounding_method": "Banker's Rounding"}
		):
			stored, replay, _ = rebuilder.partition_day_contributions(
				{"contributions": rows, "currency_precision": 2, "float_precision": 2}, "Tea House", day
			)
		self.assertEqual(replay, [])
		for include, expected in ((0, (8, 40, 23, 17)), (1, (6, 30, 17.25, 12.75))):
			with self.subTest(include_returned_invoices=include):
				filters = dict(
					group_by="Warehouse", from_date=day, to_date=day, include_returned_invoices=include
				)
				result = query.aggregate_summary_rows(stored, [], filters, currency_precision=2)
				shop, total = query.format_summary_groups(result["groups"], filters, currency_precision=2)
				self.assertEqual(shop["warehouse"], "Pier")
				self.assertEqual(shop["qty"], expected[0])
				for row in (shop, total):
					self.assertEqual(
						(row["selling_amount"], row["buying_amount"], row["gross_profit"]), expected[1:]
					)
					self.assertEqual(row["gross_profit_%"], 42.5)
