"""Offline unit tests for tools/rust_oracle_diff.py paired differential engine."""

from __future__ import annotations

import copy
import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

import perf_parity
import rust_oracle_diff as rod


@contextmanager
def _diff_oracle_cache(cache_dir, *, manifest_path=None, manifest_sha256=None, fingerprint="dbfp-test", precision=None):
	precision = precision or {"currency_precision": 3, "float_precision": 2, "rounding_method": "Banker's Rounding (legacy)"}
	with mock.patch.object(perf_parity, "capture_db_fingerprint", return_value=fingerprint), mock.patch.object(
		perf_parity, "capture_precision_settings", return_value=precision
	), mock.patch.object(perf_parity, "capture_erpnext_gp_source_sha256", return_value="gp-source-sha"), mock.patch.object(
		perf_parity, "capture_erpnext_stock_balance_source_sha256", return_value="sb-source-sha"
	):
		yield rod.DiffOracleReportCache(
			perf_parity,
			object(),
			cache_dir=cache_dir,
			manifest_path=manifest_path,
			manifest_sha256=manifest_sha256,
			site="bench-loadtest.localhost",
			user="Administrator",
		)


def _sample_sale_snapshot(*, voucher_no="ACC-SINV-2026-317830", grand_total="76.18", sle_queue="[[10.0, 26.46]]"):
	return {
		"tables": {
			"sales_invoice": {
				"company": "Khit Me Distribution",
				"customer": "KM-CUST-0030",
				"posting_date": "2026-12-05",
				"currency": "USD",
				"conversion_rate": "1.0",
				"selling_price_list": "Standard Selling",
				"price_list_currency": "USD",
				"plc_conversion_rate": "1.0",
				"is_pos": 1,
				"update_stock": 1,
				"set_warehouse": "Shop 1 - KMD",
				"cost_center": None,
				"tax_category": "",
				"po_no": "",
				"language": "en",
				"title": None,
				"letter_head": "Company Letterhead - Grey",
				"total_qty": "2.0",
				"base_total": grand_total,
				"total": grand_total,
				"base_net_total": grand_total,
				"net_total": grand_total,
				"base_grand_total": grand_total,
				"grand_total": grand_total,
				"rounding_adjustment": "0",
				"base_rounding_adjustment": "0",
				"rounded_total": grand_total,
				"base_rounded_total": grand_total,
				"amount_eligible_for_commission": grand_total,
				"in_words": "USD Seventy Six and Eighteen Cent only.",
				"base_in_words": "USD Seventy Six and Eighteen Cent only.",
				"disable_rounded_total": 0,
				"paid_amount": grand_total,
				"base_paid_amount": grand_total,
				"outstanding_amount": "0",
				"change_amount": "0",
				"base_change_amount": "0",
				"discount_amount": "0",
				"total_taxes_and_charges": "0",
				"status": "Paid",
				"debit_to": "Debtors - KMD",
				"is_return": 0,
				"docstatus": 1,
			},
			"sales_invoice_items": [
				{
					"idx": 1,
					"item_code": "KM-00001",
					"item_name": "Item 1",
					"qty": "2",
					"stock_qty": "2",
					"uom": "Nos",
					"stock_uom": "Nos",
					"conversion_factor": "1",
					"price_list_rate": "38.09",
					"base_price_list_rate": "38.09",
					"margin_type": None,
					"margin_rate_or_amount": "0",
					"rate_with_margin": "38.09",
					"discount_percentage": "0",
					"discount_amount": "0",
					"base_rate_with_margin": "38.09",
					"rate": "38.09",
					"amount": grand_total,
					"net_rate": "38.09",
					"net_amount": grand_total,
					"base_rate": "38.09",
					"base_amount": grand_total,
					"base_net_rate": "38.09",
					"base_net_amount": grand_total,
					"incoming_rate": "26.46",
					"company_total_stock": "12",
					"image": "",
					"warehouse": "Shop 1 - KMD",
					"income_account": "Sales - KMD",
					"expense_account": "Cost of Goods Sold - KMD",
					"cost_center": "Main - KMD",
				}
			],
			"sales_invoice_payments": [
				{"mode_of_payment": "Cash", "type": "Cash", "account": "Cash - KMD", "amount": grand_total, "base_amount": grand_total}
			],
			"stock_ledger_entries": [
				{
					"item_code": "KM-00001",
					"warehouse": "Shop 1 - KMD",
					"posting_date": "2026-12-05",
					"voucher_type": "Sales Invoice",
					"actual_qty": "-2",
					"qty_after_transaction": "10",
					"incoming_rate": "0",
					"outgoing_rate": "0",
					"valuation_rate": "26.46",
					"stock_value": "264.6",
					"stock_value_difference": "-52.92",
					"stock_queue": sle_queue,
					"is_cancelled": 0,
					"fiscal_year": "2026",
					"company": "Khit Me Distribution",
				}
			],
			"bin_deltas": {
				"KM-00001|Shop 1 - KMD": {
					"actual_qty": "-2",
					"projected_qty": "-2",
					"reserved_qty": "0",
					"valuation_rate": "0",
					"stock_value": "-52.92",
				}
			},
			"gl_entries": [
				{
					"account": "Debtors - KMD",
					"party_type": "Customer",
					"party": "KM-CUST-0030",
					"debit": grand_total,
					"credit": "0",
					"debit_in_account_currency": grand_total,
					"credit_in_account_currency": "0",
					"account_currency": "USD",
					"against": "Sales - KMD",
					"against_voucher_type": "Sales Invoice",
					"cost_center": "Main - KMD",
					"fiscal_year": "2026",
					"is_opening": "No",
					"is_advance": "No",
					"is_cancelled": 0,
				},
				{
					"account": "Sales - KMD",
					"party_type": None,
					"party": None,
					"debit": "0",
					"credit": grand_total,
					"debit_in_account_currency": "0",
					"credit_in_account_currency": grand_total,
					"account_currency": "USD",
					"against": "KM-CUST-0030",
					"against_voucher_type": None,
					"cost_center": "Main - KMD",
					"fiscal_year": "2026",
					"is_opening": "No",
					"is_advance": "No",
					"is_cancelled": 0,
				},
			],
			"payment_ledger_entries": [
				{
					"posting_date": "2026-12-05",
					"account_type": "Receivable",
					"account": "Debtors - KMD",
					"party_type": "Customer",
					"party": "KM-CUST-0030",
					"voucher_type": "Sales Invoice",
					"against_voucher_type": "Sales Invoice",
					"amount": grand_total,
					"account_currency": "USD",
					"amount_in_account_currency": grand_total,
					"delinked": 0,
					"company": "Khit Me Distribution",
					"cost_center": "Main - KMD",
					"due_date": "2026-12-05",
				}
			],
			"series_deltas": {"ACC-SINV-2026-": 1, "MAT-SLE-2026-": 1, "ACC-GLE-2026-": 2, "ACC-PLE-2026-": 1},
			"idempotency_log": {
				"idempotency_key": "Administrator:sale:v1",
				"reference_doctype": "Sales Invoice",
				"reference_name": voucher_no,
				"request_fingerprint": "abc",
			},
			"profit_day_state": {
				"company": "Khit Me Distribution",
				"posting_date": "2026-12-05",
				"status": "dirty",
				"dirty_generation_delta": 1,
			},
		},
		"http": {
			"status_code": 200,
			"body": {
				"message": {
					"voucher_no": voucher_no,
					"doctype": "Sales Invoice",
					"grand_total": float(grand_total),
					"receipt_payload": {"voucher_no": voucher_no, "total": float(grand_total)},
				}
			},
		},
	}


def _transfer_gl_row(account, debit, credit, against):
	return {
		"account": account,
		"party_type": None,
		"party": None,
		"debit": debit,
		"credit": credit,
		"debit_in_account_currency": debit,
		"credit_in_account_currency": credit,
		"account_currency": "USD",
		"against": against,
		"against_voucher_type": None,
		"cost_center": "Main - KMD",
		"fiscal_year": "2026",
		"is_opening": "No",
		"is_advance": "No",
		"is_cancelled": 0,
	}


def _sample_transfer_snapshot(
	*,
	voucher_no="MAT-STE-2026-00001",
	residual="credit",
	adjustment_against="Stock - Dist Hub 1 - KMD",
):
	source = "Stock - Dist Hub 1 - KMD"
	target = "Stock - Shop 2 - KMD"
	adjustment = "Stock Adjustment - KMD"
	if residual == "credit":
		gl_rows = [
			_transfer_gl_row(target, "0.75", "0", adjustment),
			_transfer_gl_row(source, "0", "0.74", adjustment),
			_transfer_gl_row(adjustment, "0", "0.01", adjustment_against),
		]
	elif residual == "debit":
		gl_rows = [
			_transfer_gl_row(target, "0.74", "0", adjustment),
			_transfer_gl_row(source, "0", "0.75", adjustment),
			_transfer_gl_row(adjustment, "0.01", "0", adjustment_against),
		]
	elif residual == "zero":
		gl_rows = [
			_transfer_gl_row(target, "0.74", "0", adjustment),
			_transfer_gl_row(source, "0", "0.74", adjustment),
		]
	else:
		raise ValueError(residual)
	return {
		"tables": {
			"stock_entry": {
				"stock_entry_type": "Material Transfer",
				"purpose": "Material Transfer",
				"company": "Khit Me Distribution",
				"posting_date": "2026-12-05",
				"from_warehouse": "Dist Hub 1 - KMD",
				"to_warehouse": "Shop 2 - KMD",
				"add_to_transit": 0,
				"total_outgoing_value": "0.74",
				"total_incoming_value": "0.74",
				"value_difference": "0",
				"total_amount": "0.74",
				"docstatus": 1,
			},
			"stock_entry_details": [
				{
					"idx": 1,
					"item_code": "KM-00001",
					"s_warehouse": "Dist Hub 1 - KMD",
					"t_warehouse": "Shop 2 - KMD",
					"qty": "1",
					"transfer_qty": "1",
					"uom": "Nos",
					"stock_uom": "Nos",
					"conversion_factor": "1",
					"basic_rate": "0.74",
					"valuation_rate": "0.74",
					"basic_amount": "0.74",
					"amount": "0.74",
					"expense_account": adjustment,
					"cost_center": "Main - KMD",
				}
			],
			"transfer_context": {
				"source_warehouse": "Dist Hub 1 - KMD",
				"target_warehouse": "Shop 2 - KMD",
				"source_stock_account": source,
				"target_stock_account": target,
				"stock_adjustment_account": adjustment,
				"item_wise_inventory_account": False,
			},
			"stock_ledger_entries": [],
			"bin_deltas": {},
			"gl_entries": gl_rows,
			"payment_ledger_entries": [],
			"series_deltas": {},
			"idempotency_log": {
				"idempotency_key": "Administrator:transfer:v1",
				"reference_doctype": "Stock Entry",
				"reference_name": voucher_no,
				"request_fingerprint": "abc",
			},
			"profit_dirty_range_added": 0,
		},
		"http": {
			"status_code": 200,
			"body": {
				"message": {
					"voucher_no": voucher_no,
					"doctype": "Stock Entry",
					"receipt_payload": {"voucher_no": voucher_no},
				}
			},
		},
	}


class TestRustOracleDiff(unittest.TestCase):
	def test_refuses_live_stack_urls_and_sites(self):
		for bad_url in ("http://khitmee.localhost:8080", "http://127.0.0.1:18085"):
			with self.assertRaises(ValueError):
				rod.assert_safe_url(bad_url)
		with self.assertRaises(ValueError):
			rod.assert_safe_site("khitmee.localhost")
		with mock.patch.dict(os.environ, {"COMPOSE_PROJECT_NAME": "khitmee-erpnext"}), self.assertRaises(SystemExit):
			rod.main(["--edge-url", "http://127.0.0.1:18088"])

	def test_live_http_requires_explicit_allow_writes(self):
		with self.assertRaises(SystemExit):
			rod.main(["--edge-url", "http://127.0.0.1:18088", "--mode", "live-http"])

	def test_live_http_refuses_oracle_cache(self):
		with self.assertRaises(SystemExit) as raised:
			rod.main(["--edge-url", "http://127.0.0.1:18088", "--mode", "live-http", "--allow-writes", "--oracle-cache-dir", "/nonexistent-cache"])
		self.assertIn("--oracle-cache-dir", str(raised.exception))

	def test_identical_sale_snapshots_pass_even_with_different_voucher_no(self):
		rust = _sample_sale_snapshot(voucher_no="ACC-SINV-2026-317830", sle_queue="[[10, 26.46000000]]")
		oracle = _sample_sale_snapshot(voucher_no="ACC-SINV-2026-317831", sle_queue="[[10.0, 26.46]]")
		diffs = rod.diff_voucher_snapshots(rust, oracle, voucher_kind="sale")
		self.assertEqual(diffs, [])

	def test_new_sale_business_fields_are_diffed_exactly(self):
		oracle = _sample_sale_snapshot()
		for mutate, path in (
			(lambda snap: snap["tables"]["sales_invoice"].update(cost_center="Main - KMD"), "tabSales Invoice.cost_center"),
			(lambda snap: snap["tables"]["sales_invoice"].update(title="Customer 30"), "tabSales Invoice.title"),
			(lambda snap: snap["tables"]["sales_invoice"].update(language=None), "tabSales Invoice.language"),
			(lambda snap: snap["tables"]["sales_invoice"].update(tax_category=None), "tabSales Invoice.tax_category"),
			(lambda snap: snap["tables"]["sales_invoice"].update(po_no=None), "tabSales Invoice.po_no"),
			(lambda snap: snap["tables"]["sales_invoice"].update(letter_head=None), "tabSales Invoice.letter_head"),
			(lambda snap: snap["tables"]["sales_invoice"].update(amount_eligible_for_commission="0"), "tabSales Invoice.amount_eligible_for_commission"),
			(lambda snap: snap["tables"]["sales_invoice"].update(in_words="wrong"), "tabSales Invoice.in_words"),
			(lambda snap: snap["tables"]["sales_invoice"].update(base_in_words="wrong"), "tabSales Invoice.base_in_words"),
			(lambda snap: snap["tables"]["sales_invoice_items"][0].update(company_total_stock="11"), "company_total_stock"),
			(lambda snap: snap["tables"]["sales_invoice_items"][0].update(image=None), "image"),
			(lambda snap: snap["tables"]["sales_invoice_items"][0].update(margin_type=""), "margin_type"),
		):
			with self.subTest(path=path):
				rust = _sample_sale_snapshot()
				mutate(rust)
				diffs = rod.diff_voucher_snapshots(rust, oracle, voucher_kind="sale")
				self.assertTrue(any(d["path"].endswith(path) for d in diffs), (path, diffs))

	def test_transfer_against_equivalence_accepts_pair_for_both_residual_signs(self):
		source = "Stock - Dist Hub 1 - KMD"
		target = "Stock - Shop 2 - KMD"
		for residual in ("credit", "debit"):
			for rust_against, oracle_against in ((source, source), (source, target), (target, source), (target, target)):
				with self.subTest(residual=residual, rust_against=rust_against, oracle_against=oracle_against):
					rust = _sample_transfer_snapshot(residual=residual, adjustment_against=rust_against)
					oracle = _sample_transfer_snapshot(residual=residual, adjustment_against=oracle_against)
					events = []
					diffs = rod.diff_voucher_snapshots(
						rust,
						oracle,
						voucher_kind="transfer",
						against_equivalence_events=events,
					)
					self.assertEqual(diffs, [])
					self.assertEqual(len(events), 1)
					self.assertEqual(events[0]["kind"], "against_equivalence")
					self.assertEqual(rust["tables"]["gl_entries"][2]["against"], rust_against)
					self.assertEqual(oracle["tables"]["gl_entries"][2]["against"], oracle_against)

	def test_transfer_against_negative_mutations_still_reject(self):
		oracle = _sample_transfer_snapshot(adjustment_against="Stock - Shop 2 - KMD")

		def wrong_counterpart(snap):
			snap["tables"]["gl_entries"][2]["against"] = "Sales - KMD"

		def wrong_amount(snap):
			snap["tables"]["gl_entries"][2]["credit"] = "0.02"

		def wrong_account(snap):
			snap["tables"]["gl_entries"][2]["account"] = "Stock Expenses - KMD"

		def wrong_cost_center(snap):
			snap["tables"]["gl_entries"][2]["cost_center"] = "Other - KMD"

		def wrong_row_count(snap):
			snap["tables"]["gl_entries"].append(dict(snap["tables"]["gl_entries"][0]))

		def unrelated_voucher(snap):
			snap["tables"]["stock_entry"]["purpose"] = "Material Issue"
			snap["tables"]["stock_entry"]["stock_entry_type"] = "Material Issue"

		for label, mutate in (
			("wrong_counterpart", wrong_counterpart),
			("wrong_amount", wrong_amount),
			("wrong_account", wrong_account),
			("wrong_cost_center", wrong_cost_center),
			("wrong_row_count", wrong_row_count),
			("unrelated_voucher", unrelated_voucher),
		):
			with self.subTest(label=label):
				rust = _sample_transfer_snapshot()
				mutate(rust)
				events = []
				diffs = rod.diff_voucher_snapshots(
					rust,
					oracle,
					voucher_kind="transfer",
					against_equivalence_events=events,
				)
				self.assertTrue(diffs, label)

		for mutate_side in ("rust", "oracle"):
			with self.subTest(mutate_side=mutate_side):
				rust = _sample_transfer_snapshot()
				oracle_snap = copy.deepcopy(oracle)
				(wrong_counterpart(rust) if mutate_side == "rust" else wrong_counterpart(oracle_snap))
				self.assertTrue(rod.diff_voucher_snapshots(rust, oracle_snap, voucher_kind="transfer"))

	def test_transfer_exact_shape_outside_equivalence_stays_exact(self):
		zero_rust = _sample_transfer_snapshot(residual="zero")
		zero_oracle = _sample_transfer_snapshot(residual="zero")
		events = []
		self.assertEqual(
			rod.diff_voucher_snapshots(
				zero_rust,
				zero_oracle,
				voucher_kind="transfer",
				against_equivalence_events=events,
			),
			[],
		)
		self.assertEqual(events, [])

		source = "Stock In Hand - KMD"
		adjustment = "Stock Adjustment - KMD"
		same_account = _sample_transfer_snapshot()
		same_account["tables"]["transfer_context"]["source_stock_account"] = source
		same_account["tables"]["transfer_context"]["target_stock_account"] = source
		same_account["tables"]["gl_entries"] = [
			_transfer_gl_row(source, "0.01", "0", adjustment),
			_transfer_gl_row(adjustment, "0", "0.01", source),
		]
		self.assertEqual(
			rod.diff_voucher_snapshots(
				copy.deepcopy(same_account),
				same_account,
				voucher_kind="transfer",
				against_equivalence_events=events,
			),
			[],
		)
		self.assertEqual(events, [])

		mismatched_zero = copy.deepcopy(zero_oracle)
		mismatched_zero["tables"]["gl_entries"][0]["against"] = "Sales - KMD"
		self.assertTrue(rod.diff_voucher_snapshots(zero_rust, mismatched_zero, voucher_kind="transfer"))

	def test_detects_exact_decimal_stock_queue_and_gl_imbalance(self):
		rust = _sample_sale_snapshot(grand_total="76.19", sle_queue="[[9.0, 26.46]]")
		rust["tables"]["gl_entries"][0]["debit"] = "76.20"
		oracle = _sample_sale_snapshot(grand_total="76.18", sle_queue="[[10.0, 26.46]]")
		diffs = rod.diff_voucher_snapshots(rust, oracle, voucher_kind="sale")
		kinds = {d["kind"] for d in diffs}
		self.assertIn("decimal_exact", kinds)
		self.assertIn("stock_queue_numeric", kinds)
		self.assertIn("double_entry_violation", kinds)

	def test_equal_money_is_not_proof_of_voucher_identity(self):
		oracle = _sample_sale_snapshot()
		for mutate, path in (
			(lambda snap: snap["http"]["body"]["message"]["receipt_payload"].update(voucher_no="another-invoice"), "receipt_payload.voucher_no"),
			(lambda snap: snap["tables"]["idempotency_log"].update(reference_name="another-invoice"), "reference_name"),
			(lambda snap: snap.pop("http"), "http"),
			(lambda snap: snap["tables"]["gl_entries"][1].pop("party_type"), "party_type"),
		):
			with self.subTest(path=path):
				rust = _sample_sale_snapshot()
				mutate(rust)
				diffs = rod.diff_voucher_snapshots(rust, oracle, voucher_kind="sale")
				self.assertTrue(any(d["path"].endswith(path) for d in diffs), diffs)

	def test_wire_types_and_presence_survive_money_normalization(self):
		oracle = _sample_sale_snapshot()
		for value in ("76.18", True):
			rust = _sample_sale_snapshot()
			rust["http"]["body"]["message"]["grand_total"] = value
			self.assertTrue(rod.diff_voucher_snapshots(rust, oracle, voucher_kind="sale"))
		oracle["http"]["body"]["message"]["optional"] = None
		self.assertTrue(rod.diff_voucher_snapshots(_sample_sale_snapshot(), oracle, voucher_kind="sale"))

	def test_wire_comparison_does_not_unwrap_away_missing_or_extra_envelope(self):
		oracle = _sample_sale_snapshot()["http"]
		for body in (oracle["body"]["message"], {**oracle["body"], "exception": "broken"}, {"message": None}):
			self.assertTrue(rod.diff_http_voucher_response({**oracle, "body": body}, oracle))

	def test_rollback_does_not_allow_in_place_edits_even_with_identical_table_counts(self):
		before = {"bins": {"item|wh": {"actual_qty": "2"}}, "series": {"INV-": 10}}
		self.assertEqual(rod.diff_rollback_state(before, before), [])
		after = {"bins": {"item|wh": {"actual_qty": "1"}}, "series": {"INV-": 11}}
		self.assertEqual({d["path"] for d in rod.diff_rollback_state(before, after)}, {"rollback.bins", "rollback.series"})

	def test_csv_equal_totals_do_not_prove_detail_and_absence_is_not_evidence(self):
		oracle = "Party,Amount\nA,10\nB,20\nTotal,30\n"
		for candidate in ("Party,Amount\nA,20\nB,10\nTotal,30\n", "Party,Amount\nA,10\nA,10\nTotal,30\n"):
			self.assertTrue(rod.diff_csv_exports(candidate, oracle))
		for truncated in ("", "Party,Amount\n", "Party,Amount\nA,10\n"):
			self.assertTrue(rod.diff_csv_exports(truncated, truncated))
		self.assertTrue(rod.diff_csv_exports("Party,Amount\nTotal,1,2\n", "Party,Amount\nTotal,1\n"))

	def test_fallback_is_not_native_evidence_even_with_equal_report_rows(self):
		for section in ("voucher", "search", "gp", "sb"):
			case = {"section": section, "handled_by": "fallback", "fallback_reason": "unsupported_endpoint", "passed": True}
			self.assertEqual(rod.execution_claim(case), "oracle_fallback")
			self.assertTrue(rod.handler_diffs(case, require_rust=True))
			self.assertEqual(rod.handler_diffs(case, require_rust=False), [])
			for handler, reason in (("unknown", None), ("fallback", None), ("rust", "unsupported_endpoint")):
				ambiguous = dict(case, handled_by=handler, fallback_reason=reason)
				self.assertTrue(rod.handler_diffs(ambiguous, require_rust=False))
			self.assertEqual(rod.execution_claim(dict(case, passed=False)), "failed")
			missed_session = dict(case, fallback_reason="unauthenticated_or_session_miss")
			self.assertTrue(rod.handler_diffs(missed_session, require_rust=False))

	def test_search_diff_catches_sensitive_field_leak(self):
		oracle = {"items": [{"item_code": "KM-00001", "item_name": "A", "stock_uom": "Nos", "barcode": "", "rate": 10.0, "actual_qty": 5.0}]}
		rust = {"items": [{**oracle["items"][0], "valuation_rate": 4.2}]}
		diffs = rod.diff_search_responses(rust, oracle)
		self.assertEqual(len(diffs), 1)
		self.assertEqual(diffs[0]["kind"], "sensitive_field_leak")
		self.assertEqual(diffs[0]["sensitive"], ["valuation_rate"])

	def test_csv_diff_multiset_and_total_row(self):
		oracle_csv = "Invoice,Qty,Profit\nINV-1,2,10.00\nINV-2,1,5.00\nTotal,3,15.00\n"
		# Reordered detail rows pass Issue #28 multiset rule
		rust_csv_ok = "Invoice,Qty,Profit\nINV-2,1,5.00\nINV-1,2,10.00\nTotal,3,15.00\n"
		self.assertEqual(rod.diff_csv_exports(rust_csv_ok, oracle_csv), [])

		# Total mismatch fails
		rust_csv_bad = "Invoice,Qty,Profit\nINV-2,1,5.00\nINV-1,2,10.00\nTotal,3,15.50\n"
		diffs = rod.diff_csv_exports(rust_csv_bad, oracle_csv)
		self.assertEqual(len(diffs), 1)
		self.assertEqual(diffs[0]["path"], "csv.total[2]")
		for changed in ("15.001", "15.0005"):
			candidate = rust_csv_ok.replace("Total,3,15.00", f"Total,3,{changed}")
			self.assertTrue(rod.diff_csv_exports(candidate, oracle_csv))
		self.assertEqual(rod.diff_csv_exports(rust_csv_ok.replace("Total,3,15.00", "Total,3,15.0004"), oracle_csv), [])

	def test_default_edge_url_and_parity_token_match_radical_profile(self):
		with mock.patch.dict(os.environ, {}, clear=False):
			os.environ.pop("KHITMEE_EDGE_URL", None)
			os.environ.pop("KHITMEE_PARITY_TOKEN", None)
			args = rod.parse_args([])
			self.assertEqual(args.edge_url, "http://khitmee-edge:8088")
			self.assertEqual(args.parity_token, "khitmee-local-parity")

	def test_all_sections_exclude_unimplemented_and_zero_case_guard_fails_closed(self):
		self.assertEqual(rod.ALL_SECTIONS, ("voucher", "search", "gp", "sb", "fs", "permissions"))
		self.assertNotIn("export", rod.ALL_SECTIONS)
		self.assertNotIn("returns", rod.ALL_SECTIONS)
		missing = rod.validate_section_coverage({"voucher", "search", "gp"}, [{"section": "search"}])
		self.assertEqual(missing, ["gp", "voucher"])
		self.assertEqual(rod.validate_section_coverage({"search"}, [{"section": "search"}]), [])

	def test_empty_rust_tables_and_missing_parent_fail_closed(self):
		oracle = _sample_sale_snapshot()
		rust_empty = {"tables": {}, "http": oracle["http"]}
		diffs = rod.diff_voucher_snapshots(rust_empty, oracle, voucher_kind="sale")
		kinds = {d["kind"] for d in diffs}
		self.assertIn("empty_rust_tables", kinds)
		self.assertIn("missing_parent_row", kinds)
		self.assertIn("missing_idempotency_log", kinds)

	def test_missing_idempotency_log_on_one_side_fails_closed(self):
		oracle = _sample_sale_snapshot()
		rust = _sample_sale_snapshot()
		rust["tables"]["idempotency_log"] = None
		diffs = rod.diff_voucher_snapshots(rust, oracle, voucher_kind="sale")
		self.assertEqual(len(diffs), 1)
		self.assertEqual(diffs[0]["kind"], "missing_idempotency_log")
		self.assertFalse(diffs[0]["rust_present"])
		self.assertTrue(diffs[0]["oracle_present"])

	def test_disable_edge_bridge_clears_and_restores_env(self):
		with mock.patch.dict(
			os.environ,
			{"KHITMEE_EDGE_URL": "http://khitmee-edge:8088", "KHITMEE_EDGE_STRICT": "1"},
			clear=False,
		):
			with rod._disable_edge_bridge():
				self.assertNotIn("KHITMEE_EDGE_URL", os.environ)
				self.assertNotIn("KHITMEE_EDGE_STRICT", os.environ)
			self.assertEqual(os.environ.get("KHITMEE_EDGE_URL"), "http://khitmee-edge:8088")
			self.assertEqual(os.environ.get("KHITMEE_EDGE_STRICT"), "1")

	def test_extract_handler_and_fallback_reason(self):
		handler, reason = rod._extract_handler_and_reason(
			{"x-khitmee-edge-handler": "fallback", "x-khitmee-edge-fallback-reason": "set_b_dirty_day"}
		)
		self.assertEqual(handler, "fallback")
		self.assertEqual(reason, "set_b_dirty_day")
		handler2, reason2 = rod._extract_handler_and_reason(
			{}, {"handled_by": "fallback", "fallback_reason": "repost_active"}
		)
		self.assertEqual(handler2, "fallback")
		self.assertEqual(reason2, "repost_active")

	def test_diff_paginated_invoice_page_handles_bundle_order_and_catches_column_or_value_diffs(self):
		cols = [
			{"fieldname": "sales_invoice", "fieldtype": "Link", "label": "Sales Invoice", "options": "Item", "width": 300},
			{"fieldname": "brand", "fieldtype": "Link", "label": "Brand", "options": "Brand", "width": 100},
		]
		hdr = {"indent": 0.0, "sales_invoice": "ACC-SINV-1", "selling_amount": 100.0, "buying_amount": 45.26}
		bnd = {"indent": 1.0, "parent_invoice": "ACC-SINV-1", "sales_invoice": "KM-BUNDLE-1", "selling_amount": 100.0, "buying_amount": 45.26}
		c1 = {"indent": 2.0, "parent_invoice": "KM-BUNDLE-1", "sales_invoice": "KM-00093", "item_code": "KM-00093", "warehouse": "Shop 1 - KMD", "qty": 1.0, "buying_amount": 35.65}
		c2 = {"indent": 2.0, "parent_invoice": "KM-BUNDLE-1", "sales_invoice": "KM-00113", "item_code": "KM-00113", "warehouse": "Shop 1 - KMD", "qty": 2.0, "buying_amount": 9.61}
		oracle_rows = [hdr, bnd, c2, c1, {"sales_invoice": "Total", "selling_amount": 100.0, "buying_amount": 45.26}]

		# Reordered indent=2.0 bundle components match on page_size=4
		self.assertEqual(rod.diff_paginated_invoice_page(cols, [hdr, bnd, c1, c2], cols, oracle_rows, page_size=4), [])

		# Missing column fieldname fails closed
		bad_cols = [cols[0], {"fieldtype": "Link", "label": "Brand", "options": "Brand", "width": 100}]
		col_diffs = rod.diff_paginated_invoice_page(bad_cols, [hdr, bnd, c1, c2], cols, oracle_rows, page_size=4)
		self.assertEqual(len(col_diffs), 1)
		self.assertEqual(col_diffs[0]["kind"], "column_metadata")

		# Numeric drift fails closed
		bad_c1 = {**c1, "buying_amount": 35.75}
		val_diffs = rod.diff_paginated_invoice_page(cols, [hdr, bnd, bad_c1, c2], cols, oracle_rows, page_size=4)
		self.assertTrue(any(d["kind"] == "float_tol" for d in val_diffs))

		# Wrong row count fails closed
		cnt_diffs = rod.diff_paginated_invoice_page(cols, [hdr, bnd], cols, oracle_rows, page_size=4)
		self.assertEqual(cnt_diffs[0]["kind"], "row_count")

	def test_diff_oracle_cache_hit_miss_type_identity_and_key_fields(self):
		from datetime import date as _date, datetime as _datetime, timedelta as _timedelta
		from decimal import Decimal as _Decimal

		filters = {
			"company": "Khit Me Distribution",
			"from_date": "2026-10-27",
			"to_date": "2026-11-26",
			"group_by": "Warehouse",
			"include_returned_invoices": 0,
		}
		cols = [{"fieldname": "posting_date", "fieldtype": "Date"}, {"fieldname": "amount", "fieldtype": "Currency"}]
		rows = [
			{
				"posting_date": _date(2026, 11, 26),
				"modified": _datetime(2026, 11, 26, 1, 2, 3, 4),
				"duration": _timedelta(seconds=3723, microseconds=5),
				"amount": _Decimal("1.230"),
				"qty": 2.5,
				"pair": (1, "a"),
			}
		]
		with tempfile.TemporaryDirectory() as tmpdir:
			with _diff_oracle_cache(tmpdir) as cache:
				live_calls = []

				def live_oracle():
					live_calls.append(filters.copy())
					return copy.deepcopy(cols), copy.deepcopy(rows)

				miss_cols, miss_rows, miss_hit = cache.get_or_run("Gross Profit", filters, live_oracle)
				self.assertFalse(miss_hit)
				self.assertEqual(len(live_calls), 1)
				hit_cols, hit_rows, hit = cache.get_or_run("Gross Profit", filters, live_oracle)
				self.assertTrue(hit)
				self.assertEqual(len(live_calls), 1)
				self.assertEqual(hit_cols, miss_cols)
				self.assertEqual(hit_rows, miss_rows)
				for field, expected in rows[0].items():
					self.assertIs(type(hit_rows[0][field]), type(expected), field)
				self.assertIs(type(hit_rows[0]["posting_date"]), _date)
				self.assertIs(type(hit_rows[0]["modified"]), _datetime)
				self.assertIs(type(hit_rows[0]["amount"]), _Decimal)
				self.assertIs(type(hit_rows[0]["pair"]), tuple)

				key = cache.key("Gross Profit", filters)
				self.assertEqual(key["db_fingerprint"], "dbfp-test")
				self.assertEqual(key["erpnext_source_sha256"], "gp-source-sha")
				self.assertEqual(key["report"], "Gross Profit")
				self.assertEqual(key["filters"], filters)
				self.assertEqual(key["user"], "Administrator")
				self.assertEqual(key["precision_settings"]["currency_precision"], 3)
				sb_key = cache.key("Stock Balance", filters)
				self.assertEqual(sb_key["erpnext_source_sha256"], "sb-source-sha")
				self.assertNotEqual(sb_key["erpnext_source_sha256"], key["erpnext_source_sha256"])
				with self.assertRaises(perf_parity.OracleCacheDriftError):
					cache.key("search_items", {})

				manifest = json.loads((Path(tmpdir) / "manifest.json").read_text(encoding="utf-8"))
				self.assertEqual(len(manifest["entries"]), 1)
				self.assertEqual(next(iter(manifest["entries"].values()))["key"], key)

	def test_diff_oracle_cache_fails_closed_on_drift_and_tampered_payload(self):
		filters = {"company": "Khit Me Distribution", "from_date": "2026-11-26", "to_date": "2026-11-26"}
		cols = [{"fieldname": "amount", "fieldtype": "Currency"}]
		rows = [{"amount": 100.0}]
		with tempfile.TemporaryDirectory() as tmpdir:
			with _diff_oracle_cache(tmpdir) as cache:
				cache.get_or_run("Gross Profit", filters, lambda: (cols, rows))
				key = cache.key("Gross Profit", filters)
				with self.assertRaises(perf_parity.OracleCacheDriftError):
					cache.cache.get(key, expected_db_fingerprint="dbfp-different")
				with self.assertRaises(perf_parity.OracleCacheDriftError):
					cache.cache.get(key, expected_source_sha256="gp-source-sha-different")
				drifted_precision = dict(cache.precision_settings)
				drifted_precision["currency_precision"] = 2
				with self.assertRaises(perf_parity.OracleCacheDriftError):
					cache.cache.get(key, expected_precision=drifted_precision)

				manifest = json.loads((Path(tmpdir) / "manifest.json").read_text(encoding="utf-8"))
				entry = next(iter(manifest["entries"].values()))
				payload_path = Path(tmpdir) / entry["payload_path"]
				payload_path.write_text(payload_path.read_text(encoding="utf-8") + " ", encoding="utf-8")
				with self.assertRaises(perf_parity.OracleCacheDriftError):
					cache.cache.get(key)

	def test_diff_oracle_cache_pinned_replay_refuses_to_extend(self):
		import hashlib

		filters = {"company": "Khit Me Distribution", "group_by": "Warehouse"}
		cols = [{"fieldname": "qty", "fieldtype": "Float"}]
		rows = [{"qty": 2.5}]
		with tempfile.TemporaryDirectory() as tmpdir:
			cache_dir = Path(tmpdir) / "cache"
			manifest_path = Path(tmpdir) / "trust" / "manifest.json"
			with _diff_oracle_cache(cache_dir, manifest_path=manifest_path) as writer:
				_, _, hit = writer.get_or_run("Gross Profit", filters, lambda: (copy.deepcopy(cols), copy.deepcopy(rows)))
				self.assertFalse(hit)
			pin = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
			pinned_manifest_bytes = manifest_path.read_bytes()

			with _diff_oracle_cache(cache_dir, manifest_path=manifest_path, manifest_sha256=pin) as reader:
				live_calls = []

				def unexpected_live():
					live_calls.append("unexpected")
					return cols, rows

				_, _, hit = reader.get_or_run("Gross Profit", filters, unexpected_live)
				self.assertTrue(hit)
				self.assertEqual(live_calls, [])
				missed_filters = dict(filters, include_returned_invoices=1)
				_, _, miss_hit = reader.get_or_run("Gross Profit", missed_filters, unexpected_live)
				self.assertFalse(miss_hit)
				self.assertEqual(live_calls, ["unexpected"])
				with self.assertRaises(perf_parity.OracleCacheDriftError):
					reader.cache.put(reader.key("Gross Profit", missed_filters), cols, rows)
				self.assertEqual(manifest_path.read_bytes(), pinned_manifest_bytes)
				manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
				self.assertEqual(len(manifest["entries"]), 1)

	def test_oracle_cache_cli_flags_and_validation(self):
		args = rod.parse_args([])
		self.assertIsNone(args.oracle_cache_dir)
		self.assertIsNone(args.oracle_manifest)
		self.assertIsNone(args.oracle_manifest_sha256)
		args = rod.parse_args(["--oracle-cache-dir", "cache", "--oracle-manifest", "trust/manifest.json", "--oracle-manifest-sha256", "a" * 64])
		self.assertEqual(args.oracle_cache_dir, "cache")
		self.assertEqual(args.oracle_manifest, "trust/manifest.json")
		self.assertEqual(args.oracle_manifest_sha256, "a" * 64)
		for argv in (
			["--oracle-manifest-sha256", "a" * 64],
			["--oracle-manifest", "trust/manifest.json"],
		):
			with self.subTest(argv=argv), mock.patch("sys.stderr", new=io.StringIO()):
				with self.assertRaises(SystemExit):
					rod.parse_args(argv)

	def test_launch_sidecar_mounts_oracle_cache_and_rewrites_inner_paths(self):
		import types

		with tempfile.TemporaryDirectory() as tmpdir:
			cache_dir = Path(tmpdir) / "cache"
			manifest = Path(tmpdir) / "trust" / "manifest.json"
			args = rod.parse_args(
				[
					"--sections",
					"gp",
					"sb",
					"--oracle-cache-dir",
					str(cache_dir),
					"--oracle-manifest",
					str(manifest),
					"--oracle-manifest-sha256",
					"a" * 64,
				]
			)
			completed = types.SimpleNamespace(returncode=0)
			with mock.patch.object(rod, "_read_perf_env", return_value={}), mock.patch.object(
				perf_parity, "prepare_sidecar_oracle_cache_dir", return_value=str(cache_dir)
			) as cache_prep, mock.patch.object(
				perf_parity, "prepare_sidecar_oracle_manifest_dir", return_value=(str(manifest.parent), manifest.name)
			) as manifest_prep, mock.patch.object(rod.subprocess, "run", return_value=completed) as run:
				self.assertEqual(rod.launch_in_sidecar(args), 0)
			cache_prep.assert_called_once_with(str(cache_dir))
			manifest_prep.assert_called_once_with(str(manifest), str(cache_dir))
			cmd = run.call_args.args[0]
			mounts = [cmd[idx + 1] for idx, token in enumerate(cmd[:-1]) if token == "-v"]
			self.assertTrue(any(mount.endswith(":/tmp/khitmee-oracle-cache") for mount in mounts), mounts)
			self.assertTrue(any(mount.endswith(":/tmp/khitmee-oracle-manifest") for mount in mounts), mounts)
			self.assertEqual(cmd[cmd.index("--oracle-cache-dir") + 1], "/tmp/khitmee-oracle-cache")
			self.assertEqual(cmd[cmd.index("--oracle-manifest") + 1], "/tmp/khitmee-oracle-manifest/manifest.json")
			self.assertEqual(cmd[cmd.index("--oracle-manifest-sha256") + 1], "a" * 64)

	def test_diff_financial_statement_response_exact_equality_type_and_key_order(self):
		oracle_msg = {
			"columns": [{"fieldname": "account", "label": "Account", "fieldtype": "Link", "options": "Account", "width": 300}],
			"result": [{"account": "Sales - KMD", "dec_2026": 100.0, "has_value": True}],
			"message": None,
			"chart": {"data": {"labels": ["2026"], "datasets": [{"name": "Income", "values": [100.0]}]}, "type": "bar"},
			"report_summary": [{"value": 100.0, "label": "Profit This Year", "datatype": "Currency", "currency": "USD"}],
			"skip_total_row": 100.0,
			"status": None,
			"execution_time": 96.1,
			"add_total_row": 0,
		}
		rust_ok = copy.deepcopy(oracle_msg)
		rust_ok["execution_time"] = 16.2
		self.assertEqual(rod.diff_financial_statement_response(rust_ok, oracle_msg), [])

		rust_int_zero = copy.deepcopy(rust_ok)
		rust_int_zero["skip_total_row"] = 100
		diffs = rod.diff_financial_statement_response(rust_int_zero, oracle_msg)
		self.assertEqual(len(diffs), 1)
		self.assertEqual(diffs[0]["kind"], "type")

		rust_reordered = copy.deepcopy(rust_ok)
		rust_reordered["result"] = [{"dec_2026": 100.0, "account": "Sales - KMD", "has_value": True}]
		diffs = rod.diff_financial_statement_response(rust_reordered, oracle_msg)
		self.assertEqual(len(diffs), 1)
		self.assertEqual(diffs[0]["kind"], "key_order")

		rust_drift = copy.deepcopy(rust_ok)
		rust_drift["result"][0]["dec_2026"] = 100.001
		diffs = rod.diff_financial_statement_response(rust_drift, oracle_msg)
		self.assertEqual(len(diffs), 1)
		self.assertEqual(diffs[0]["kind"], "exact")

		oracle_bs = copy.deepcopy(oracle_msg)
		oracle_bs["result"][0]["opening_balance"] = 49821846.679998204
		rust_bs_exact = copy.deepcopy(oracle_bs)
		rust_bs_exact["result"][0]["opening_balance"] = 49821846.679998204
		self.assertEqual(rod.diff_financial_statement_response(rust_bs_exact, oracle_bs), [])

		rust_bs_bad = copy.deepcopy(oracle_bs)
		rust_bs_bad["result"][0]["opening_balance"] = 49821846.68
		diffs = rod.diff_financial_statement_response(rust_bs_bad, oracle_bs)
		self.assertEqual(len(diffs), 1)
		self.assertEqual(diffs[0]["kind"], "exact")


if __name__ == "__main__":
	unittest.main()
