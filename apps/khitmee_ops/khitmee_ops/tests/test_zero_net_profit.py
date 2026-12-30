import sys
import unittest
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

APP_ROOT = Path(__file__).resolve().parents[2]
if str(APP_ROOT) not in sys.path:
	sys.path.insert(0, str(APP_ROOT))

from khitmee_ops.khitmee_ops.report.fast_gross_profit import fast_gross_profit
from khitmee_ops.profit_summary.query import format_summary_groups


class ZeroNetProfitTest(unittest.TestCase):
	def test_sales_and_returns_net_to_zero_across_warehouses(self):
		groups = {
			shop: {
				"group_id": shop,
				"qty": 1 if sale > 0 else -1,
				"base_amount": Decimal(sale) / 100,
				"buying_amount": Decimal(cost) / 100,
			}
			for shop, sale, cost in [("A", 10, 5), ("B", 20, 15), ("C", -30, -10)]
		}
		rows = format_summary_groups(
			groups, {"group_by": "Warehouse", "currency": "USD"}, currency_precision=2
		)
		self.assertEqual(rows[-1]["gross_profit_%"], 0)
		self.assertEqual(rows[-1]["selling_amount"], 0)
		self.assertEqual(rows[-1]["gross_profit"], -0.10)
		for group in groups.values():
			group["buying_amount"] = group["base_amount"]
		reversed_total = format_summary_groups(groups, {"group_by": "Warehouse"}, currency_precision=2)[-1]
		self.assertEqual(reversed_total["buying_amount"], 0)
		self.assertEqual(reversed_total["gross_profit"], 0)

	def test_sales_and_returns_net_to_zero_across_invoices(self):
		stub = SimpleNamespace(db=SimpleNamespace(get_default=lambda key: 2), _dict=dict)
		with patch.object(fast_gross_profit, "frappe", stub):
			total = fast_gross_profit.invoice_total_row(
				SimpleNamespace(currency="USD"), 0.10 + 0.20 - 0.30, 0.05 + 0.15 - 0.10
			)
		self.assertEqual(total["gross_profit_%"], 0)
		self.assertEqual(total["selling_amount"], 0)
		self.assertEqual(total["gross_profit"], -0.10)

	def test_positive_and_negative_one_cent_sales_still_have_a_margin(self):
		stub = SimpleNamespace(db=SimpleNamespace(get_default=lambda key: 2), _dict=dict)
		with patch.object(fast_gross_profit, "frappe", stub):
			for sale, margin in [(0.01, -900.0), (-0.01, -1100.0)]:
				with self.subTest(sale=sale):
					total = fast_gross_profit.invoice_total_row(SimpleNamespace(currency="USD"), sale, 0.10)
					self.assertEqual(total["selling_amount"], sale)
					self.assertEqual(total["gross_profit_%"], margin)
