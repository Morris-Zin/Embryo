from __future__ import annotations

import sys
import tempfile
import unittest
from dataclasses import replace
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from fast_verify import StockOracleCache, compare_gross_profit_reports

from verify.kernel.model import KernelError, Tier
from verify.packs.erpnext.oracle import OfflineOracleInputs, compare_profit, profit_oracle
from verify.packs.erpnext.protocol import ProfitFilters

FILTERS = ProfitFilters("Test Co", "2026-01-01", "2026-01-02", warehouse="Shop 1", user="reader@example.com")
COLUMNS = [
	{"fieldname": "sales_invoice", "label": "Sales Invoice", "fieldtype": "Link"},
	{"fieldname": "selling_amount", "label": "Selling Amount", "fieldtype": "Currency"},
	{"fieldname": "buying_amount", "label": "Buying Amount", "fieldtype": "Currency"},
]
ROWS = [
	{"sales_invoice": "SINV-001", "selling_amount": 120, "buying_amount": 80},
	{"sales_invoice": "Total", "selling_amount": 120, "buying_amount": 80},
]
PRECISION = {"currency_precision": 2, "float_precision": 3, "rounding_method": "Banker's Rounding (legacy)"}
OFFLINE_INPUTS = OfflineOracleInputs("offline-db-snapshot", "a" * 64, PRECISION)


class OracleTests(unittest.TestCase):
	def test_recorded_rows_equal_with_reordered_dict_keys(self):
		actual = [dict(reversed(tuple(row.items())), _row_index=index) for index, row in enumerate(ROWS)]
		self.assertEqual(compare_profit(actual, tuple(ROWS)), [])

	def test_one_cent_buying_amount_change_is_reported(self):
		actual = [dict(ROWS[0], buying_amount=Decimal("80.01")), ROWS[1]]
		differences = compare_profit(actual, ROWS, precision_settings=PRECISION)
		self.assertEqual(len(differences), 1)
		self.assertIn("buying_amount", differences[0])
		self.assertIn("row:0", differences[0])

	def test_positional_rows_column_metadata_and_row_order_match_fast_verify(self):
		positional = [[row[column["fieldname"]] for column in COLUMNS] for row in ROWS]
		self.assertEqual(compare_profit(ROWS, positional, actual_columns=COLUMNS, oracle_columns=COLUMNS), [])
		for columns, rows in ((COLUMNS[::-1], [row[::-1] for row in positional]), (COLUMNS, positional[::-1])):
			with self.subTest(columns=columns, rows=rows):
				expected = compare_gross_profit_reports(columns, rows, COLUMNS, positional)
				self.assertTrue(expected)
				self.assertEqual(
					compare_profit(rows, positional, actual_columns=columns, oracle_columns=COLUMNS),
					[str(difference) for difference in expected],
				)

	def test_cache_rejects_live_pr_and_nightly_requests(self):
		with tempfile.TemporaryDirectory() as directory:
			cache = StockOracleCache(directory)
			for subject, tier in (
				("verify.local", Tier.EDIT),
				(SimpleNamespace(site="verify.local"), Tier.EDIT),
				(OFFLINE_INPUTS, Tier.PR),
				(OFFLINE_INPUTS, Tier.NIGHTLY),
			):
				with self.subTest(subject=subject, tier=tier), patch.object(cache, "get") as read:
					with self.assertRaisesRegex(KernelError, "requires offline inputs in the edit tier"):
						profit_oracle(subject, FILTERS, tier=tier, cache=cache)
					read.assert_not_called()

	def test_cache_requires_the_complete_recorded_identity(self):
		with tempfile.TemporaryDirectory() as directory:
			cache = StockOracleCache(directory)
			cache.put(
				{
					"db_fingerprint": OFFLINE_INPUTS.db_fingerprint,
					"erpnext_source_sha256": OFFLINE_INPUTS.erpnext_source_sha256,
					"report": "Gross Profit",
					"filters": {
						"company": "Test Co",
						"from_date": "2026-01-01",
						"to_date": "2026-01-02",
						"group_by": "Invoice",
						"warehouse": "Shop 1",
					},
					"user": FILTERS.user,
					"precision_settings": PRECISION,
				},
				COLUMNS,
				ROWS,
			)
			result = profit_oracle(OFFLINE_INPUTS, FILTERS, tier=Tier.EDIT, cache=cache)
			self.assertFalse(result.fresh)
			self.assertEqual(result.rows, ROWS)
			self.assertEqual(result.columns, COLUMNS)
			self.assertEqual(result.precision_settings, PRECISION)
			for inputs, filters in (
				(replace(OFFLINE_INPUTS, db_fingerprint="another-db"), FILTERS),
				(replace(OFFLINE_INPUTS, erpnext_source_sha256="b" * 64), FILTERS),
				(replace(OFFLINE_INPUTS, precision_settings=dict(PRECISION, currency_precision=3)), FILTERS),
				(OFFLINE_INPUTS, replace(FILTERS, user="Administrator")),
				(OFFLINE_INPUTS, replace(FILTERS, warehouse=None)),
			):
				with self.subTest(inputs=inputs, filters=filters):
					with self.assertRaisesRegex(KernelError, "no Gross Profit oracle recording matches"):
						profit_oracle(inputs, filters, tier=Tier.EDIT, cache=cache)

	def test_world_is_queried_on_each_pr_invocation(self):
		world = SimpleNamespace(oracle_profit=Mock(return_value=tuple(ROWS)))
		for _ in range(2):
			result = profit_oracle(world, FILTERS, tier=Tier.PR)
			self.assertTrue(result.fresh)
			self.assertEqual(result.rows, ROWS)
		self.assertEqual(world.oracle_profit.call_count, 2)
		world.oracle_profit.assert_called_with(FILTERS)

	def test_stock_execution_uses_requested_user_and_preserves_active_connection(self):
		frappe = Mock()
		frappe.local = SimpleNamespace(site="verify.local", db=frappe.db)
		frappe.session = SimpleNamespace(user="Administrator")
		frappe.set_user.side_effect = lambda user: setattr(frappe.session, "user", user)
		frappe._dict.side_effect = dict
		frappe.db.get_default.side_effect = PRECISION.get

		def execute(filters):
			self.assertEqual(frappe.session.user, FILTERS.user)
			self.assertEqual(filters, {
				"company": "Test Co",
				"from_date": "2026-01-01",
				"to_date": "2026-01-02",
				"group_by": "Invoice",
				"warehouse": "Shop 1",
				"include_returned_invoices": 1,
			})
			return COLUMNS, ROWS

		stock_execute = Mock(side_effect=execute)
		with patch.dict(sys.modules, {
			"frappe": frappe,
			"frappe.utils": SimpleNamespace(cint=int),
			"erpnext.accounts.report.gross_profit.gross_profit": SimpleNamespace(execute=stock_execute),
		}):
			filters = replace(FILTERS, extra=(("include_returned_invoices", 1),))
			for _ in range(2):
				result = profit_oracle("verify.local", filters, tier=Tier.PR)
				self.assertTrue(result.fresh)
				self.assertIs(result.rows, ROWS)
				self.assertIs(result.columns, COLUMNS)
				self.assertEqual(result.precision_settings, PRECISION)
				self.assertEqual(frappe.session.user, "Administrator")
		self.assertEqual(stock_execute.call_count, 2)
		frappe.init.assert_not_called()
		frappe.destroy.assert_not_called()
