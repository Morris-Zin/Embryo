import hashlib
import hmac
import json
import sys
import types
import unittest
from datetime import datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import Mock, patch

APP_ROOT = Path(__file__).resolve().parents[2]
if str(APP_ROOT) not in sys.path:
	sys.path.insert(0, str(APP_ROOT))


def _install_frappe_and_erpnext_stubs():
	try:
		import frappe
		import erpnext
		return
	except ImportError:
		pass

	frappe = types.ModuleType("frappe")
	frappe.ValidationError = type("ValidationError", (Exception,), {})
	frappe.QueryDeadlockError = type("QueryDeadlockError", (Exception,), {})
	frappe.PermissionError = PermissionError
	frappe._ = lambda message, *args: message
	frappe.session = SimpleNamespace(user="counter@example.com")
	frappe.has_permission = unittest.mock.Mock(return_value=True)
	frappe.get_doc = unittest.mock.Mock()
	frappe.get_cached_value = unittest.mock.Mock(return_value=None)
	frappe.parse_json = json.loads
	frappe.throw = lambda message, exc=None: (_ for _ in ()).throw((exc or Exception)(message))
	frappe.log_error = lambda *args, **kwargs: None
	frappe.cache = None
	frappe.db = SimpleNamespace(
		exists=lambda *args, **kwargs: True,
		get_value=lambda *args, **kwargs: None,
		is_duplicate_entry=lambda exc: False,
		sql=lambda *args, **kwargs: [],
		rollback=unittest.mock.Mock(),
		set_single_value=lambda *args, **kwargs: None,
		after_commit=SimpleNamespace(add=lambda fn: None),
		after_rollback=SimpleNamespace(add=lambda fn: None),
	)

	def whitelist(*args, **kwargs):
		if args and callable(args[0]):
			return args[0]
		return lambda fn: fn

	frappe.whitelist = whitelist

	utils = types.ModuleType("frappe.utils")
	utils.cint = lambda value: int(value or 0)
	utils.cstr = lambda value: "" if value is None else str(value)

	def flt(value, precision=None):
		value = float(value or 0)
		return round(value, precision) if precision is not None else value

	utils.flt = flt
	utils.nowdate = lambda: "2026-11-26"
	utils.nowtime = lambda: "12:00:00"
	utils.random_string = lambda length: "x" * length

	sys.modules["frappe"] = frappe
	sys.modules["frappe.utils"] = utils

	for module_name in (
		"erpnext",
		"erpnext.stock",
		"erpnext.stock.doctype",
		"erpnext.stock.doctype.stock_entry",
	):
		sys.modules.setdefault(module_name, types.ModuleType(module_name))

	stock_entry_module = types.ModuleType("erpnext.stock.doctype.stock_entry.stock_entry")
	stock_entry_module.make_stock_in_entry = lambda name: {}
	sys.modules["erpnext.stock.doctype.stock_entry.stock_entry"] = stock_entry_module

	get_item_details_module = types.ModuleType("erpnext.stock.get_item_details")
	get_item_details_module.get_conversion_factor = lambda item_code, uom, throw_if_missing=True: {
		"conversion_factor": 1
	}
	sys.modules["erpnext.stock.get_item_details"] = get_item_details_module


_install_frappe_and_erpnext_stubs()

from khitmee_ops.api import profit_export, stock_locks, vouchers
from khitmee_ops.api.payloads import (
	idempotency_key,
	make_receipt_payload,
	normalize_client_voucher_id,
	public_item_row,
)


class AttrDict(dict):
	__getattr__ = dict.get
	__setattr__ = dict.__setitem__


class FakePayment:
	def __init__(self, mode_of_payment=None, amount=0):
		self.mode_of_payment = mode_of_payment
		self.amount = amount
		self.account = None


class FakeSalesInvoice:
	def __init__(self, payable_total=100):
		self.doctype = "Sales Invoice"
		self.name = "SI-TEST-0001"
		self.docstatus = 0
		self.payments = []
		self.flags = AttrDict()
		self.is_pos = 0
		self.rounded_total = payable_total
		self.grand_total = payable_total
		self.paid_amount = 0
		self.events = []
		self.insert_calls = 0
		self.save_calls = 0
		self.submit_calls = 0

	def append(self, fieldname, row):
		if fieldname != "payments":
			raise AssertionError(f"unexpected child table {fieldname}")
		self.payments.append(FakePayment(row.get("mode_of_payment"), row.get("amount", 0)))

	def set_missing_values(self):
		self.events.append("set_missing_values")

	def calculate_taxes_and_totals(self):
		self.events.append("calculate_taxes_and_totals")

	def set_paid_amount(self):
		self.events.append("set_paid_amount")
		self.paid_amount = sum(float(payment.amount or 0) for payment in self.payments)

	def set_account_for_mode_of_payment(self):
		self.events.append("set_account_for_mode_of_payment")
		for payment in self.payments:
			payment.account = f"Cash - {payment.mode_of_payment}"

	def validate_pos(self):
		self.events.append("validate_pos")

	def validate_pos_paid_amount(self):
		self.events.append("validate_pos_paid_amount")

	def insert(self):
		self.events.append("insert")
		self.insert_calls += 1

	def save(self):
		self.events.append("save")
		self.save_calls += 1

	def submit(self):
		self.events.append("submit")
		self.submit_calls += 1
		self.docstatus = 1


class DriftingSalesInvoice(FakeSalesInvoice):
	def set_paid_amount(self):
		self.events.append("set_paid_amount")
		if self.insert_calls:
			self.paid_amount = sum(float(payment.amount or 0) for payment in self.payments)
		else:
			self.paid_amount = sum(float(payment.amount or 0) for payment in self.payments) - 0.01


class FakeStockEntry:
	def __init__(self):
		self.doctype = "Stock Entry"
		self.name = "SE-TEST-0001"
		self.docstatus = 0
		self.insert_calls = 0
		self.submit_calls = 0

	def insert(self):
		self.insert_calls += 1

	def submit(self):
		self.submit_calls += 1
		self.docstatus = 1


def create_invoice(doc, payment_mode="Cash", item_code="ITEM-1"):
	with (
		patch.object(vouchers, "_validate_warehouse", return_value=SimpleNamespace(company="Company")),
		patch.object(vouchers, "_validate_sale_inputs", return_value=None),
		patch.object(vouchers.frappe, "get_doc", return_value=doc) as get_doc,
	):
		result = vouchers._create_sales_invoice(
			"client-1",
			"Main Warehouse",
			"Customer",
			"Standard Selling",
			[{"item_code": item_code, "qty": 1, "uom": "Nos", "rate": 100}],
			payment_mode,
			False,
		)
	return result, get_doc.call_args.args[0]


class TestSinglePassVoucherSubmit(unittest.TestCase):
	def test_bundle_components_are_locked_with_parent_before_submit(self):
		warehouse = "Main Warehouse"
		doc = FakeSalesInvoice()
		doc.update_stock = 1
		doc.set_warehouse = warehouse
		doc.items = [{"item_code": "Z-BUNDLE", "warehouse": warehouse}]
		lock_queries = []

		def submit():
			# ERPNext builds the packed table before running the hook.
			doc.packed_items = [
				{"item_code": "A-COMP", "warehouse": warehouse},
				{"item_code": "B-COMP", "warehouse": "Service Warehouse"},
			]
			stock_locks.lock_stock_voucher_before_submit(doc)

		def sql(query, params=()):
			if "JOIN `tabProduct Bundle Item`" in query:
				return [("B-COMP", "Service Warehouse"), ("A-COMP", warehouse), ("A-COMP", warehouse)]
			if "FOR UPDATE" in query:
				lock_queries.append(params)
			return []

		stock_locks.clear_transaction_stock_locks()
		self.addCleanup(stock_locks.clear_transaction_stock_locks)
		after_commit, after_rollback = [], []
		with (
			patch.object(doc, "insert", side_effect=submit),
			patch.object(vouchers.frappe.db, "sql", side_effect=sql),
			patch.object(stock_locks.frappe.db, "after_commit", SimpleNamespace(add=after_commit.append), create=True),
			patch.object(stock_locks.frappe.db, "after_rollback", SimpleNamespace(add=after_rollback.append), create=True),
		):
			create_invoice(doc, payment_mode=None, item_code="Z-BUNDLE")

		self.assertEqual(after_commit, [stock_locks.clear_transaction_stock_locks])
		self.assertEqual(after_rollback, after_commit)
		self.assertEqual(
			lock_queries,
			[
				("A-COMP", "B-COMP", "Z-BUNDLE"),
				("A-COMP", warehouse, "B-COMP", "Service Warehouse", "Z-BUNDLE", warehouse),
			],
		)

	def test_sales_invoice_currency_defaults_come_from_cached_metadata(self):
		doc = FakeSalesInvoice(payable_total=100)
		cached_values = {
			("Company", "Company", "default_currency"): "USD",
			("Customer", "Customer", "default_currency"): "EUR",
			("Price List", "Standard Selling", "currency"): "JPY",
		}

		def get_cached_value(doctype, name, fieldname):
			return cached_values.get((doctype, name, fieldname))

		with patch.object(vouchers.frappe, "get_cached_value", side_effect=get_cached_value):
			_result, payload = create_invoice(doc)

		self.assertEqual(payload["currency"], "EUR")
		self.assertEqual(payload["price_list_currency"], "JPY")

	def test_paid_sales_invoice_uses_one_insert_and_defers_autopay_to_validate_hook(self):
		doc = FakeSalesInvoice(payable_total=100)

		result, payload = create_invoice(doc)

		self.assertIs(result, doc)
		self.assertEqual(payload["is_pos"], 1)
		self.assertEqual(payload["payments"], [{"mode_of_payment": "Cash", "amount": 0}])
		self.assertTrue(doc.flags.khitmee_counter_autopay)
		self.assertTrue(doc.flags.ignore_pos_profile)
		self.assertEqual(doc.docstatus, 1)
		self.assertEqual(doc.insert_calls, 1)
		self.assertEqual(doc.save_calls, 0)
		self.assertEqual(doc.submit_calls, 0)
		for redundant_event in (
			"set_missing_values",
			"calculate_taxes_and_totals",
			"set_paid_amount",
			"set_account_for_mode_of_payment",
		):
			self.assertNotIn(redundant_event, doc.events)

	def test_non_pos_sales_invoice_uses_single_pass_insert_without_autopay(self):
		doc = FakeSalesInvoice(payable_total=100)

		_create_result, payload = create_invoice(doc, payment_mode=None)

		self.assertEqual(payload["is_pos"], 0)
		self.assertEqual(payload["payments"], [])
		self.assertFalse(doc.flags.get("khitmee_counter_autopay"))
		self.assertEqual(doc.docstatus, 1)
		self.assertEqual(doc.insert_calls, 1)
		self.assertEqual(doc.save_calls, 0)
		self.assertEqual(doc.submit_calls, 0)

	def test_counter_autopay_validate_hook_syncs_payment_before_pos_validation(self):
		doc = FakeSalesInvoice(payable_total=100)
		doc.is_pos = 1
		doc.flags.khitmee_counter_autopay = True
		doc.payments = [FakePayment("Cash", 0)]

		vouchers.sync_counter_autopay_payment(doc)

		self.assertEqual(doc.payments[0].amount, 100)
		self.assertEqual(doc.paid_amount, 100)
		self.assertEqual(doc.base_paid_amount, 100)
		self.assertEqual(doc.outstanding_amount, 0.0)
		self.assertEqual(doc.change_amount, 0.0)
		self.assertEqual(doc.base_change_amount, 0.0)
		self.assertEqual(doc.payments[0].account, "Cash - Cash")
		self.assertEqual(
			doc.events,
			[
				"set_paid_amount",
				"set_account_for_mode_of_payment",
				"validate_pos",
				"validate_pos_paid_amount",
			],
		)

	def test_counter_autopay_falls_back_to_recalculate_for_multicurrency_or_advances(self):
		for extra in (
			{"conversion_rate": 1.25},
			{"total_advance": 10},
			{"write_off_amount": 1},
			{"loyalty_amount": 5},
			{"base_paid_amount": 99.99},
		):
			doc = FakeSalesInvoice(payable_total=100)
			doc.is_pos = 1
			doc.flags.khitmee_counter_autopay = True
			doc.payments = [FakePayment("Cash", 0)]
			for key, val in extra.items():
				setattr(doc, key, val)

			vouchers.sync_counter_autopay_payment(doc)

			self.assertIn("calculate_taxes_and_totals", doc.events)

	def test_counter_autopay_rejects_small_precision3_drift_and_falls_back(self):
		doc = FakeSalesInvoice(payable_total=100.0)
		doc.is_pos = 1
		doc.flags.khitmee_counter_autopay = True
		doc.payments = [FakePayment("Cash", 0)]
		# 0.002 drift (< 0.005 old tolerance, > 1e-9 exact tolerance) must fall back!
		doc.set_paid_amount = lambda: setattr(doc, "paid_amount", 99.998)

		vouchers.sync_counter_autopay_payment(doc)

		self.assertIn("calculate_taxes_and_totals", doc.events)

	def test_posting_timestamp_is_captured_strictly_after_lock_acquisition(self):
		events = []
		doc = FakeSalesInvoice(payable_total=100)

		def record_lock(pairs, item_codes=None):
			events.append("lock")
			return {"items": ["ITEM-1"], "bins": [], "pairs": list(pairs)}

		def record_nowdate():
			events.append("nowdate")
			return "2026-11-28"

		def record_nowtime():
			events.append("nowtime")
			return "12:00:00"

		with (
			patch.object(vouchers, "_validate_warehouse", return_value=SimpleNamespace(company="Company")),
			patch.object(vouchers, "_validate_sale_inputs", return_value=None),
			patch.object(vouchers, "lock_stock_coordinates", side_effect=record_lock),
			patch.object(vouchers, "nowdate", side_effect=record_nowdate),
			patch.object(vouchers, "nowtime", side_effect=record_nowtime),
			patch.object(vouchers.frappe, "get_doc", return_value=doc),
		):
			vouchers._create_sales_invoice(
				"client-1",
				"Main Warehouse",
				"Customer",
				"Standard Selling",
				[{"item_code": "ITEM-1", "qty": 1, "uom": "Nos", "rate": 100}],
				"Cash",
				False,
			)

		self.assertEqual(events, ["lock", "nowdate", "nowtime"])

	def test_run_idempotent_rolls_back_pre_lock_snapshot_before_reserving(self):
		events = []
		fresh_seen = []
		lock = TestIdempotencyLockCleanup.Lock()
		doc = FakeSalesInvoice(payable_total=100)

		with (
			patch.object(vouchers, "_lookup_idempotency", side_effect=lambda *a, **kw: events.append("lookup") or None),
			patch.object(vouchers.frappe.db, "transaction_writes", 0, create=True),
			patch.object(vouchers.frappe.db, "rollback", side_effect=lambda: events.append("rollback"), create=True),
			patch.object(vouchers, "_acquire_idempotency_lock", return_value=lock),
			patch.object(vouchers, "_reserve_idempotency_key", side_effect=lambda *a, **kw: events.append("reserve") or True),
			patch.object(vouchers, "_bind_reservation", return_value=None),
			patch.object(vouchers, "_release_lock_after_transaction", return_value=None),
		):
			vouchers._run_idempotent(
				"client-1",
				"sale",
				"Sales Invoice",
				"fp",
				lambda prepared, fresh_snapshot: (fresh_seen.append(fresh_snapshot), events.append("create"), doc)[2],
				prepare=lambda: events.append("prepare") or {"company": "C"},
			)

		self.assertEqual(events, ["lookup", "prepare", "rollback", "reserve", "create"])
		self.assertEqual(fresh_seen, [True])

	def test_run_idempotent_skips_rollback_and_fails_closed_when_outer_transaction_has_writes(self):
		events = []
		fresh_seen = []
		lock = TestIdempotencyLockCleanup.Lock()
		doc = FakeSalesInvoice(payable_total=100)

		with (
			patch.object(vouchers, "_lookup_idempotency", side_effect=lambda *a, **kw: events.append("lookup") or None),
			patch.object(vouchers.frappe.db, "transaction_writes", 2, create=True),
			patch.object(vouchers.frappe.db, "rollback", side_effect=AssertionError("must not rollback outer writes"), create=True),
			patch.object(vouchers, "_acquire_idempotency_lock", return_value=lock),
			patch.object(vouchers, "_reserve_idempotency_key", side_effect=lambda *a, **kw: events.append("reserve") or True),
			patch.object(vouchers, "_bind_reservation", return_value=None),
			patch.object(vouchers, "_release_lock_after_transaction", return_value=None),
		):
			vouchers._run_idempotent(
				"client-1",
				"sale",
				"Sales Invoice",
				"fp",
				lambda prepared, fresh_snapshot: (fresh_seen.append(fresh_snapshot), events.append("create"), doc)[2],
				prepare=lambda: events.append("prepare") or {"company": "C"},
			)

		self.assertEqual(events, ["lookup", "prepare", "reserve", "create"])
		self.assertEqual(fresh_seen, [False])

	def test_create_sales_invoice_disables_future_sle_fastpath_when_fresh_snapshot_is_false(self):
		doc = FakeSalesInvoice(payable_total=100)
		seen_enabled = []

		from contextlib import contextmanager

		@contextmanager
		def spy_fastpath(d, pairs, *, enabled=True):
			seen_enabled.append(enabled)
			yield None

		with (
			patch.object(vouchers, "_validate_warehouse", return_value=SimpleNamespace(company="Company")),
			patch.object(vouchers, "_validate_sale_inputs", return_value=None),
			patch.object(vouchers, "proven_empty_future_sle_fastpath", side_effect=spy_fastpath),
			patch.object(vouchers.frappe, "get_doc", return_value=doc),
		):
			vouchers._create_sales_invoice(
				"client-1",
				"Main Warehouse",
				"Customer",
				"Standard Selling",
				[{"item_code": "ITEM-1", "qty": 1, "uom": "Nos", "rate": 100}],
				"Cash",
				False,
				fresh_snapshot=False,
			)

		self.assertEqual(seen_enabled, [False])

	def test_counter_autopay_validate_hook_leaves_credit_and_unflagged_invoices_untouched(self):
		for is_pos, flagged in ((0, True), (1, False)):
			doc = FakeSalesInvoice(payable_total=100)
			doc.is_pos = is_pos
			doc.flags.khitmee_counter_autopay = flagged
			doc.payments = [FakePayment("Cash", 0)]

			vouchers.sync_counter_autopay_payment(doc)

			self.assertEqual(doc.payments[0].amount, 0)
			self.assertEqual(doc.events, [])

	def test_direct_stock_entry_uses_single_pass_insert(self):
		doc = FakeStockEntry()
		with (
			patch.object(vouchers, "_validate_warehouse", return_value=SimpleNamespace(company="Company")),
			patch.object(vouchers.frappe, "get_doc", return_value=doc),
		):
			result = vouchers._create_direct_or_dispatch_transfer(
				"Source", "Target", "direct", [{"item_code": "ITEM-1", "qty": 1, "uom": "Nos"}]
			)

		self.assertIs(result, doc)
		self.assertEqual(doc.docstatus, 1)
		self.assertEqual(doc.insert_calls, 1)
		self.assertEqual(doc.submit_calls, 0)


class TestSalesInvoicePayableTotal(unittest.TestCase):
	def test_zero_rounded_total_is_payable_when_rounding_adjusted_the_invoice(self):
		doc = SimpleNamespace(rounded_total=0, rounding_adjustment=-0.4, grand_total=0.4)
		self.assertEqual(vouchers._sales_invoice_payable_total(doc), 0)

	def test_zero_rounded_total_falls_back_when_rounding_is_disabled(self):
		doc = SimpleNamespace(rounded_total=0, rounding_adjustment=0, grand_total=0.4)
		self.assertEqual(vouchers._sales_invoice_payable_total(doc), 0.4)


class TestReceiveTransferAllocation(unittest.TestCase):
	def prepare_receipt(self, rows, requests, *, precision=3, request_factor=1):
		outgoing = SimpleNamespace(
			docstatus=1, purpose="Material Transfer", add_to_transit=1,
			items=[SimpleNamespace(t_warehouse="Transit")],
		)
		mapped = SimpleNamespace(items=[SimpleNamespace(**row, as_dict=Mock(return_value=row)) for row in rows])
		mapped.append = lambda field, row: getattr(mapped, field).append(row)
		with (
			patch.object(vouchers, "_validate_warehouse"),
			patch.object(vouchers.frappe, "get_doc", return_value=outgoing),
			patch.object(vouchers.frappe, "get_precision", return_value=precision, create=True),
			patch.object(vouchers, "make_stock_in_entry", return_value=mapped),
			patch.object(vouchers, "get_conversion_factor", return_value={"conversion_factor": request_factor}),
		):
			return vouchers._prepare_receive_transfer("Transit", "Target", "Dispatch", requests)

	def test_fractional_stock_quantities_preserve_dispatch_rows_and_reject_over_receipt(self):
		cases = (
			(3, "Kg", 1, 0.8, 0.9, ((0.2, 1, 0.2), (0.6, 1, 0.6))),
			(4, "Bag", 5, 0.160124, 0.16014, ((0.1, 2, 0.2), (0.2002, 3, 0.6006))),
		)
		for precision, request_uom, request_factor, exact_qty, excess_qty, splits in cases:
			with self.subTest(precision=precision, request_uom=request_uom):
				rows = []
				for idx, (qty, factor, _) in enumerate(splits, start=1):
					row = dict(
						item_code="RICE", qty=qty, conversion_factor=factor, s_warehouse="Transit",
						ste_detail=f"dispatch-row-{idx}", against_stock_entry="Dispatch",
					)
					rows.append(row)
				request = {"item_code": "RICE", "uom": request_uom, "qty": excess_qty}
				with self.assertRaisesRegex(Exception, "Requested qty for RICE exceeds the remaining transfer qty"):
					self.prepare_receipt(rows, [request], precision=precision, request_factor=request_factor)
				request["qty"] = exact_qty
				result = self.prepare_receipt(rows, [request], precision=precision, request_factor=request_factor)

				self.assertEqual(len(result.items), len(splits))
				for idx, (row, (qty, factor, stock_qty)) in enumerate(zip(result.items, splits), start=1):
					self.assertEqual(row["ste_detail"], f"dispatch-row-{idx}")
					self.assertEqual(row["against_stock_entry"], "Dispatch")
					self.assertEqual(row["s_warehouse"], "Transit")
					self.assertEqual(row["t_warehouse"], "Target")
					self.assertEqual(row["conversion_factor"], factor)
					self.assertEqual(row["transfer_qty"], stock_qty)
					self.assertAlmostEqual(row["qty"], qty)

	def test_rejects_a_requested_item_that_rounds_to_zero(self):
		rows = [dict(item_code=item, qty=1, conversion_factor=1, s_warehouse="Transit") for item in ("RICE", "SPICE")]
		requests = [{"item_code": "RICE", "uom": "Kg", "qty": 1}, {"item_code": "SPICE", "uom": "Kg", "qty": 0.0001}]

		with self.assertRaisesRegex(Exception, "Requested qty for SPICE is below stock quantity precision"):
			self.prepare_receipt(rows, requests)

	def test_preserves_the_quantity_of_a_fully_allocated_whole_pack(self):
		rows = [dict(item_code="RICE", qty=1, uom="Box", conversion_factor=0.3333, s_warehouse="Transit")]
		requests = [{"item_code": "RICE", "uom": "Box", "qty": 1}]

		result = self.prepare_receipt(rows, requests, request_factor=0.3333)

		self.assertEqual(result.items[0]["qty"], 1)
		self.assertEqual(result.items[0]["transfer_qty"], 0.333)


class TestIdempotencyLockCleanup(unittest.TestCase):
	def setUp(self):
		if not hasattr(vouchers.frappe.db, "rollback"):
			vouchers.frappe.db.rollback = Mock()

	class Lock:
		def __init__(self):
			self.release_calls = 0

		def acquire(self, blocking=False):
			return True

		def release(self):
			self.release_calls += 1

	class ModernCache:
		def __init__(self):
			self.lock_instance = TestIdempotencyLockCleanup.Lock()

		def __call__(self):
			raise AssertionError("modern cache objects must not be called")

		def make_key(self, key):
			return key

		def lock(self, key, timeout=60):
			return self.lock_instance

	def test_acquire_lock_uses_modern_cache_object_without_calling_it(self):
		cache = self.ModernCache()
		with patch.object(vouchers.frappe, "cache", cache):
			lock = vouchers._acquire_idempotency_lock("client-1")

		self.assertIs(lock, cache.lock_instance)

	def test_acquire_lock_supports_legacy_callable_cache_accessor(self):
		cache = self.ModernCache()
		with patch.object(vouchers.frappe, "cache", lambda: cache):
			lock = vouchers._acquire_idempotency_lock("client-1")

		self.assertIs(lock, cache.lock_instance)

	def test_non_duplicate_database_exception_still_releases_redis_lock(self):
		lock = self.Lock()
		with (
			patch.object(vouchers, "_lookup_idempotency", return_value=None),
			patch.object(vouchers, "_acquire_idempotency_lock", return_value=lock),
			patch.object(vouchers, "_reserve_idempotency_key", side_effect=RuntimeError("database down")),
		):
			with self.assertRaisesRegex(RuntimeError, "database down"):
				vouchers._run_idempotent(
					"client-1", "sale", "Sales Invoice", "fingerprint", lambda: FakeSalesInvoice()
				)

		self.assertEqual(lock.release_calls, 1)

	def test_duplicate_reservation_releases_lock_before_waiting_for_winner(self):
		lock = self.Lock()
		winning_doc = FakeSalesInvoice()
		with (
			patch.object(vouchers, "_lookup_idempotency", return_value=None),
			patch.object(vouchers, "_acquire_idempotency_lock", return_value=lock),
			patch.object(vouchers, "_reserve_idempotency_key", return_value=False),
			patch.object(vouchers, "_wait_for_idempotent_document", return_value=winning_doc) as wait,
		):
			doc, created = vouchers._run_idempotent(
				"client-1", "sale", "Sales Invoice", "fingerprint", lambda: FakeSalesInvoice()
			)

		self.assertIs(doc, winning_doc)
		self.assertFalse(created)
		self.assertEqual(lock.release_calls, 1)
		wait.assert_called_once()


class TestCancelledVoucherReplay(unittest.TestCase):
	def test_immediate_replay_rejects_cancelled_sales_and_transfers(self):
		for doctype in ("Sales Invoice", "Stock Entry"):
			with self.subTest(doctype=doctype):
				existing = AttrDict(
					reference_doctype=doctype,
					reference_name=f"{doctype}-CANCELLED",
					request_fingerprint="fingerprint",
				)
				doc = SimpleNamespace(doctype=doctype, name=existing.reference_name, docstatus=2)
				with patch.object(vouchers, "_load_idempotent_document", return_value=doc):
					with self.assertRaisesRegex(vouchers.frappe.ValidationError, "was cancelled"):
						vouchers._load_replay_document(existing, "fingerprint", "key", None, None)

	def test_lock_contention_wait_rejects_a_cancelled_voucher_instead_of_printing_it(self):
		existing = AttrDict(
			reference_doctype="Stock Entry",
			reference_name="STE-CANCELLED",
			request_fingerprint="fingerprint",
		)
		doc = SimpleNamespace(doctype="Stock Entry", name=existing.reference_name, docstatus=2)
		with (
			patch.object(vouchers, "_lookup_idempotency", return_value=existing),
			patch.object(vouchers, "_load_idempotent_document", return_value=doc),
		):
			with self.assertRaisesRegex(vouchers.frappe.ValidationError, "was cancelled"):
				vouchers._wait_for_idempotent_document("key", "fingerprint", attempts=1)


class TestIdempotencySchemaCompatibility(unittest.TestCase):
	def test_durable_reservation_uses_only_the_existing_schema_columns(self):
		with patch.object(vouchers.frappe.db, "sql", return_value=[]) as sql:
			self.assertTrue(vouchers._reserve_idempotency_key("key", "fingerprint"))

		statement, params = sql.call_args.args[:2]
		self.assertNotIn("`printer_type`", statement)
		self.assertEqual(len(params), 5)
		self.assertEqual(params[3:], ("key", "fingerprint"))

	def test_idempotency_lookup_does_not_select_a_printer_type_column(self):
		with patch.object(vouchers.frappe.db, "sql", return_value=[]) as sql:
			self.assertIsNone(vouchers._lookup_idempotency("key"))

		self.assertNotIn("printer_type", sql.call_args.args[0])


class TestPass3IdempotencyAndDeadlockCorrectness(unittest.TestCase):
	def setUp(self):
		if not hasattr(vouchers.frappe.db, "rollback"):
			vouchers.frappe.db.rollback = Mock()
		if not hasattr(vouchers.frappe.db, "exists"):
			vouchers.frappe.db.exists = lambda *args, **kwargs: True

	def test_load_idempotent_document_for_update_uses_locking_read_and_locked_get_doc(self):
		existing = AttrDict(reference_doctype="Sales Invoice", reference_name="SI-LOCK-1")
		doc = SimpleNamespace(doctype="Sales Invoice", name="SI-LOCK-1")

		with (
			patch.object(vouchers.frappe.db, "sql", return_value=[("SI-LOCK-1",)]) as sql,
			patch.object(vouchers.frappe.db, "exists", side_effect=AssertionError("exists bypasses locking read")),
			patch.object(vouchers.frappe, "get_doc", return_value=doc) as get_doc,
			patch.object(vouchers.frappe, "has_permission", return_value=True),
		):
			result = vouchers._load_idempotent_document(existing, for_update=True)

		self.assertIs(result, doc)
		self.assertIn("SELECT name FROM `tabSales Invoice` WHERE name = %s FOR UPDATE", sql.call_args.args[0])
		self.assertEqual(sql.call_args.args[1], ("SI-LOCK-1",))
		get_doc.assert_called_once_with("Sales Invoice", "SI-LOCK-1", for_update=True)

	def test_load_idempotent_document_rejects_unexpected_reference_doctype(self):
		existing = AttrDict(reference_doctype="Customer", reference_name="CUST-1")

		with self.assertRaises(vouchers.frappe.ValidationError):
			vouchers._load_idempotent_document(existing, for_update=True)

	def test_waiter_rolls_back_before_sleeping_when_winner_is_not_visible(self):
		events = []
		with (
			patch.object(vouchers, "_lookup_idempotency", return_value=None),
			patch.object(vouchers.frappe.db, "rollback", side_effect=lambda: events.append("rollback")),
			patch.object(vouchers.time, "sleep", side_effect=lambda amount: events.append("sleep")),
		):
			self.assertIsNone(vouchers._wait_for_idempotent_document("key", "fingerprint", attempts=1))

		self.assertEqual(events, ["rollback", "sleep"])

	def test_waiter_loads_bound_document_with_for_update(self):
		existing = AttrDict(reference_doctype="Stock Entry", reference_name="SE-1")
		doc = SimpleNamespace(doctype="Stock Entry", name="SE-1")
		with (
			patch.object(vouchers, "_lookup_idempotency", return_value=existing),
			patch.object(vouchers, "_verify_replay", return_value=None),
			patch.object(vouchers, "_load_idempotent_document", return_value=doc) as load,
		):
			self.assertIs(vouchers._wait_for_idempotent_document("key", "fingerprint", attempts=1), doc)

		load.assert_called_once_with(existing, for_update=True)

	def test_deadlock_retry_rolls_back_sleeps_and_retries_exactly_once(self):
		calls = []

		def flaky():
			calls.append(1)
			if len(calls) == 1:
				raise vouchers.frappe.QueryDeadlockError("deadlock")
			return "created"

		with (
			patch.object(vouchers.frappe.db, "rollback") as rollback,
			patch.object(vouchers.time, "sleep") as sleep,
			patch.object(vouchers.random, "uniform", return_value=0.03),
		):
			self.assertEqual(vouchers._execute_with_deadlock_retry(flaky), "created")

		self.assertEqual(len(calls), 2)
		rollback.assert_called_once_with()
		sleep.assert_called_once_with(0.03)

	def test_stock_restart_carries_exclusive_hint_only_after_rollback(self):
		events = []

		def attempt():
			events.append(stock_locks.stock_retry_items())
			if not stock_locks.stock_retry_items():
				error = stock_locks.StockLockRestart(["ITEM-1"])
				error.retryable = True
				raise error
			return "created"

		with (
			patch.object(vouchers.frappe.db, "rollback", side_effect=lambda: events.append("rollback")),
			patch.object(vouchers.time, "sleep", side_effect=lambda _: events.append("jitter")),
		):
			self.assertEqual(vouchers._execute_with_deadlock_retry(attempt), "created")
		self.assertEqual(events, [set(), "rollback", "jitter", {"ITEM-1"}])
		self.assertEqual(stock_locks.stock_retry_items(), set())

	def test_deadlock_retry_is_bounded_to_three_retries_by_default(self):
		calls = []

		def always_deadlocked():
			calls.append(1)
			raise vouchers.frappe.QueryDeadlockError("deadlock")

		with (
			patch.object(vouchers.frappe.db, "rollback"),
			patch.object(vouchers.time, "sleep"),
			patch.object(vouchers.random, "uniform", return_value=0.03),
		):
			with self.assertRaises(vouchers.frappe.QueryDeadlockError):
				vouchers._execute_with_deadlock_retry(always_deadlocked)

		self.assertEqual(len(calls), 4)

	def test_validation_errors_are_never_retried_as_deadlocks(self):
		calls = []

		def invalid():
			calls.append(1)
			raise vouchers.frappe.ValidationError("invalid")

		with patch.object(vouchers.frappe.db, "rollback") as rollback:
			with self.assertRaises(vouchers.frappe.ValidationError):
				vouchers._execute_with_deadlock_retry(invalid)

		self.assertEqual(len(calls), 1)
		rollback.assert_not_called()

	def test_failure_after_naming_rolls_back_voucher_and_reuses_next_stock_serial(self):
		committed_series = 41
		pending = {}
		lock = TestIdempotencyLockCleanup.Lock()

		def stock_allocate():
			pending["series"] = pending.get("series", committed_series) + 1
			return f"ACC-SINV-2026-{pending['series']:05d}"

		def create_invoice():
			name = stock_allocate()
			pending["invoice"] = name
			pending["stock_ledger"] = name
			pending["general_ledger"] = name
			return SimpleNamespace(doctype="Sales Invoice", name=name)

		def reserve(key, fingerprint):
			pending["idempotency"] = key
			return True

		def fail_after_naming(key, doctype, name):
			self.assertEqual(name, stock_name)
			self.assertEqual(set(pending), {"series", "invoice", "stock_ledger", "general_ledger", "idempotency"})
			raise RuntimeError("injected after naming")

		with (
			patch.object(vouchers.frappe.db, "commit", side_effect=AssertionError("request owns commit"), create=True) as commit,
			patch.object(vouchers.frappe.db, "rollback", side_effect=pending.clear),
			patch.object(vouchers, "_lookup_idempotency", return_value=None),
			patch.object(vouchers, "_acquire_idempotency_lock", return_value=lock),
			patch.object(vouchers, "_reserve_idempotency_key", side_effect=reserve),
			patch.object(vouchers, "_bind_reservation", side_effect=fail_after_naming),
		):
			stock_name = stock_allocate()
			vouchers.frappe.db.rollback()
			with self.assertRaisesRegex(RuntimeError, "injected after naming"):
				try:
					vouchers._run_idempotent("client-1", "sale", "Sales Invoice", "fingerprint", create_invoice)
				except RuntimeError:
					# Model the surrounding Frappe request's exception rollback.
					vouchers.frappe.db.rollback()
					raise

			self.assertEqual(pending, {})
			self.assertEqual(stock_allocate(), stock_name)
			commit.assert_not_called()
			self.assertEqual(lock.release_calls, 1)

	def test_submit_sale_runs_voucher_creation_through_deadlock_retry_helper(self):
		with (
			patch.object(vouchers.sale_posting, "request_for_key", return_value=None),
			patch.object(vouchers, "_require_logged_in", return_value=None),
			patch.object(vouchers.frappe, "has_permission", return_value=True),
			patch.object(vouchers, "_validate_items", return_value=[{"item_code": "ITEM-1", "qty": 1, "uom": "Nos", "rate": None}]),
			patch.object(vouchers, "request_fingerprint", return_value="fingerprint"),
			patch.object(vouchers, "_execute_with_deadlock_retry", return_value=(object(), True)) as retry,
			patch.object(vouchers, "_check_voucher_read_permission", return_value=None),
			patch.object(vouchers, "_sale_response", return_value={"ok": True}),
		):
			result = vouchers.submit_sale(
				"client-1", "W", "Customer", "PL", json.dumps([{"item_code": "ITEM-1", "qty": 1}])
			)

		self.assertEqual(result, {"ok": True})
		retry.assert_called_once()

	def test_submit_transfer_runs_voucher_creation_through_deadlock_retry_helper(self):
		with (
			patch.object(vouchers, "_require_logged_in", return_value=None),
			patch.object(vouchers.frappe, "has_permission", return_value=True),
			patch.object(vouchers, "_validate_items", return_value=[{"item_code": "ITEM-1", "qty": 1, "uom": "Nos", "rate": None}]),
			patch.object(vouchers, "request_fingerprint", return_value="fingerprint"),
			patch.object(vouchers, "_execute_with_deadlock_retry", return_value=(object(), True)) as retry,
			patch.object(vouchers, "_check_voucher_read_permission", return_value=None),
			patch.object(vouchers, "_transfer_response", return_value={"ok": True}),
		):
			result = vouchers.submit_transfer(
				"client-1", "Source", "Target", "direct", items=json.dumps([{"item_code": "ITEM-1", "qty": 1}])
			)

		self.assertEqual(result, {"ok": True})
		retry.assert_called_once()


class TestPermissionDeduplication(unittest.TestCase):
	def test_legacy_item_link_candidate_cannot_bypass_denied_item_permission(self):
		def permission(doctype, **kwargs):
			if doctype == "Item" and kwargs.get("doc") == "DENIED":
				raise PermissionError("DENIED")
			return True

		with (
			patch.object(vouchers.frappe, "conf", {"khitmee_legacy_item_link_cache": 1}, create=True),
			patch.object(vouchers.sale_posting, "request_for_key", return_value=None),
			patch.object(vouchers.frappe, "has_permission", side_effect=permission),
			patch.object(vouchers, "_item_permission_restrictions_active", return_value=True),
			patch.object(vouchers, "_execute_with_deadlock_retry") as submit,
		):
			with self.assertRaisesRegex(PermissionError, "DENIED"):
				vouchers.submit_sale("denied", "WH", "CUST", "Standard", json.dumps([{"item_code": "DENIED", "qty": 1}]))
			submit.assert_not_called()

	def test_validate_items_checks_permissions_once_per_unique_item_code(self):
		with (
			patch.object(vouchers, "_item_permission_restrictions_active", return_value=True),
			patch.object(vouchers.frappe, "has_permission", return_value=True) as has_permission,
		):
			cleaned = vouchers._validate_items(
				[
					{"item_code": "ITEM-1", "qty": 1},
					{"item_code": "ITEM-1", "qty": 2},
					{"item_code": "ITEM-2", "qty": 1},
					{"item_code": "ITEM-1", "qty": 3},
				]
			)

		self.assertEqual(len(cleaned), 4)
		item_calls = [
			call.kwargs.get("doc")
			for call in has_permission.call_args_list
			if call.args[0] == "Item" and call.kwargs.get("doc") is not None
		]
		self.assertEqual(item_calls, ["ITEM-1", "ITEM-2"])

	def test_validate_items_skips_per_item_permission_checks_when_unrestricted(self):
		with (
			patch.object(vouchers, "_item_permission_restrictions_active", return_value=False),
			patch.object(vouchers.frappe, "has_permission", return_value=True) as has_permission,
		):
			cleaned = vouchers._validate_items(
				[{"item_code": f"ITEM-{i}", "qty": 1} for i in range(10)]
			)

		self.assertEqual(len(cleaned), 10)
		self.assertEqual(has_permission.call_count, 1)
		self.assertEqual(has_permission.call_args.args, ("Item",))
		self.assertIsNone(has_permission.call_args.kwargs.get("doc"))

	def test_item_permission_restrictions_fail_closed_for_has_permission_if_owner_and_applicable_for(self):
		orig_user = vouchers.frappe.session.user
		try:
			vouchers.frappe.session.user = "cashier@example.com"
			clean_perms = SimpleNamespace(
				get_role_permissions=lambda doctype, user=None: {"read": 1, "if_owner": {}},
				get_user_permissions=lambda user: {"Warehouse": [{"doc": "WH-1", "applicable_for": None}]},
			)
			with (
				patch.object(vouchers.frappe, "get_hooks", return_value={}, create=True),
				patch.object(vouchers.frappe, "permissions", clean_perms, create=True),
			):
				self.assertFalse(vouchers._item_permission_restrictions_active())

			# 1) has_permission hook for Item -> restricted
			with (
				patch.object(
					vouchers.frappe,
					"get_hooks",
					side_effect=lambda name, default=None: {"Item": ["custom.check"]} if name == "has_permission" else {},
					create=True,
				),
				patch.object(vouchers.frappe, "permissions", clean_perms, create=True),
			):
				self.assertTrue(vouchers._item_permission_restrictions_active())

			# 2) if_owner=1 on Item read -> restricted
			if_owner_perms = SimpleNamespace(
				get_role_permissions=lambda doctype, user=None: {"read": 1, "if_owner": {"read": 1}},
				get_user_permissions=lambda user: {},
			)
			with (
				patch.object(vouchers.frappe, "get_hooks", return_value={}, create=True),
				patch.object(vouchers.frappe, "permissions", if_owner_perms, create=True),
			):
				self.assertTrue(vouchers._item_permission_restrictions_active())

			# 3) User Permission with applicable_for='Item' -> restricted
			applicable_perms = SimpleNamespace(
				get_role_permissions=lambda doctype, user=None: {"read": 1, "if_owner": {}},
				get_user_permissions=lambda user: {"Warehouse": [{"doc": "WH-1", "applicable_for": "Item"}]},
			)
			with (
				patch.object(vouchers.frappe, "get_hooks", return_value={}, create=True),
				patch.object(vouchers.frappe, "permissions", applicable_perms, create=True),
			):
				self.assertTrue(vouchers._item_permission_restrictions_active())

			# 4) Zero-valued if_owner['read'] = 0 (Frappe owner-only marker) or missing read -> restricted
			zero_if_owner_perms = SimpleNamespace(
				get_role_permissions=lambda doctype, user=None: {"read": 1, "if_owner": {"read": 0}},
				get_user_permissions=lambda user: {},
			)
			with (
				patch.object(vouchers.frappe, "get_hooks", return_value={}, create=True),
				patch.object(vouchers.frappe, "permissions", zero_if_owner_perms, create=True),
			):
				self.assertTrue(vouchers._item_permission_restrictions_active())

			no_read_perms = SimpleNamespace(
				get_role_permissions=lambda doctype, user=None: {"read": 0, "if_owner": {}},
				get_user_permissions=lambda user: {},
			)
			with (
				patch.object(vouchers.frappe, "get_hooks", return_value={}, create=True),
				patch.object(vouchers.frappe, "permissions", no_read_perms, create=True),
			):
				self.assertTrue(vouchers._item_permission_restrictions_active())
		finally:
			vouchers.frappe.session.user = orig_user

	def test_voucher_read_permission_reuses_the_loaded_document_object(self):
		doc = SimpleNamespace(doctype="Sales Invoice", name="SI-0001")
		with patch.object(vouchers.frappe, "has_permission", return_value=True) as has_permission:
			vouchers._check_voucher_read_permission(doc)

		self.assertIs(has_permission.call_args.kwargs["doc"], doc)
		self.assertEqual(has_permission.call_args.kwargs["ptype"], "read")


class TestSearchPayloadAllowlist(unittest.TestCase):
	def test_public_item_row_strips_cost_valuation_purchase_and_supplier_fields(self):
		row = {
			"item_code": "ITEM-001",
			"item_name": "Counter Item",
			"stock_uom": "Nos",
			"barcode": "123456",
			"rate": 12.5,
			"actual_qty": 7,
			"valuation_rate": 999,
			"last_purchase_rate": 888,
			"supplier": "Secret Supplier",
			"supplier_part_no": "SECRET-1",
			"buying_price_list": "Secret Buying",
		}

		result = public_item_row(row)

		self.assertEqual(
			set(result),
			{"item_code", "item_name", "stock_uom", "barcode", "rate", "actual_qty"},
		)
		self.assertNotIn("valuation_rate", result)
		self.assertNotIn("last_purchase_rate", result)
		self.assertNotIn("supplier", result)
		self.assertEqual(result["rate"], 12.5)
		self.assertEqual(result["actual_qty"], 7)


class TestIdempotencyKeys(unittest.TestCase):
	def test_normalize_client_voucher_id_trims_and_preserves_value(self):
		self.assertEqual(normalize_client_voucher_id("  sale-0001  "), "sale-0001")

	def test_normalize_client_voucher_id_rejects_empty_and_overlong_values(self):
		with self.assertRaises(ValueError):
			normalize_client_voucher_id("   ")
		with self.assertRaises(ValueError):
			normalize_client_voucher_id("x" * 141)

	def test_idempotency_key_scopes_sale_and_transfer_namespaces(self):
		self.assertEqual(idempotency_key("sale", "abc"), "sale:abc")
		self.assertEqual(idempotency_key("transfer", "abc"), "transfer:abc")
		self.assertNotEqual(idempotency_key("sale", "abc"), idempotency_key("transfer", "abc"))


class TestReceiptPayloadShape(unittest.TestCase):
	def test_transfer_receipt_totals_only_lines_with_the_same_uom(self):
		doc = SimpleNamespace(
			name="STE-0001",
			company="Khitmee",
			posting_date="2026-11-26",
			from_warehouse="Source",
			to_warehouse="Target",
			items=[
				SimpleNamespace(item_code="A", item_name="Item A", qty=2, uom="Box"),
				SimpleNamespace(item_code="B", item_name="Item B", qty=3, uom="Box"),
			],
		)

		for second_uom, expected_total in (("Box", 5.0), ("Nos", None)):
			with self.subTest(second_uom=second_uom):
				doc.items[1].uom = second_uom
				payload = vouchers._transfer_response(doc, "voucher")["receipt_payload"]
				self.assertEqual(payload["total"], expected_total)
				self.assertEqual([line["qty"] for line in payload["lines"]], [2.0, 3.0])

	def test_receipt_payload_matches_print_companion_contract(self):
		payload = make_receipt_payload(
			printer_type="voucher",
			voucher_no="SINV-0001",
			title="Sales Invoice",
			shop_name="Khitmee",
			date="2026-11-26",
			party="Walk-in Customer",
			lines=[{"name": "Counter Item", "qty": "2", "rate": "12.5", "amount": "25"}],
			total="25",
			footer="Thank you",
		)

		self.assertEqual(
			list(payload),
			[
				"printer_type",
				"voucher_no",
				"title",
				"shop_name",
				"date",
				"party",
				"lines",
				"total",
				"footer",
			],
		)
		self.assertEqual(payload["lines"], [{"name": "Counter Item", "qty": 2.0, "rate": 12.5, "amount": 25.0}])
		self.assertEqual(payload["total"], 25.0)

	def test_receipt_payload_rejects_unknown_printer_type(self):
		with self.assertRaises(ValueError):
			make_receipt_payload(
				printer_type="label",
				voucher_no="V",
				title="T",
				shop_name="S",
				date="",
				party="",
				lines=[],
				total=0,
				footer="",
			)


class ProfitExportDownloadTestCase(unittest.TestCase):
	def setUp(self):
		self.service = profit_export.export_service
		self.user = "owner@example.com"
		self.filters = {"company": "Company", "from_date": "2026-11-01", "to_date": "2026-11-30"}
		now = datetime(2026, 11, 28, 12)
		self.doc = {
			"name": "EXP-TEST",
			"requested_by": self.user,
			"filters_json": json.dumps(self.filters),
			"filters_hash": self.service.compute_filters_hash(self.filters),
			"export_uuid": "11111111-2222-3333-4444-555555555555",
			"permission_fingerprint": "fingerprint",
			"status": "Completed",
			"artifact_published": 1,
			"exported_invoice_sha256": "published-digest",
			"expires_at": now + timedelta(hours=1),
		}
		self.actor = SimpleNamespace(user=self.user)
		self.signing_key = "test-snapshot-signing-key"
		frappe = SimpleNamespace(
			session=self.actor,
			db=SimpleNamespace(get_value=Mock(return_value=1)),
			get_doc=Mock(return_value=self.doc),
			conf={"encryption_key": self.signing_key},
		)
		private_dir = Path(self.enterContext(TemporaryDirectory()))
		csv_path = private_dir / "snapshot.csv"
		self.snapshot = b"invoice,amount\nSI-1,10\n"
		csv_path.write_bytes(self.snapshot)
		self.enterContext(patch.object(profit_export, "frappe", frappe))
		self.enterContext(patch.object(profit_export, "_now", return_value=now))
		self.enterContext(patch.object(self.service, "frappe", frappe))
		self.authorize = self.enterContext(patch.object(self.service, "authorize_profit_request"))
		self.enterContext(
			patch.object(self.service, "compute_permission_fingerprint", return_value="fingerprint")
		)
		self.enterContext(patch.object(self.service, "has_restricted_match_conditions", return_value=True))
		self.enterContext(patch.object(self.service, "get_export_paths", return_value=(None, str(csv_path))))
		digest_result = ("published-digest", ["SI-1"], False)
		self.digest = self.enterContext(
			patch.object(self.service, "compute_exported_invoice_digest", return_value=digest_result)
		)

	def download(self):
		return profit_export.download_export(self.doc["name"])


class TestProfitExportDownload(ProfitExportDownloadTestCase):
	def test_restricted_published_export_checks_scope_before_streaming_snapshot(self):
		with patch.object(
			self.service, "exported_invoice_scope_is_current", return_value=True, create=True
		) as scope:
			response = self.download()

		self.authorize.assert_called_once_with(self.filters, self.user, require_export=True)
		scope.assert_called_once_with(self.doc, self.filters, self.user)
		self.digest.assert_not_called()
		self.assertEqual(response.status_code, 200)
		self.assertEqual(response.get_data(), self.snapshot)

	def test_scope_check_error_fails_closed(self):
		with patch.object(
			self.service, "exported_invoice_scope_is_current", side_effect=OSError, create=True
		):
			self.assertEqual(self.download().status_code, 403)
		self.digest.assert_not_called()

	def test_non_owner_is_rejected_before_scope_check(self):
		self.actor.user = "other@example.com"
		with patch.object(self.service, "exported_invoice_scope_is_current", create=True) as scope:
			self.assertEqual(self.download().status_code, 403)
		self.authorize.assert_not_called()
		scope.assert_not_called()


@unittest.skipUnless(
	hasattr(profit_export.export_service, "exported_invoice_scope_is_current"),
	"ADR 0004 scope helper is supplied by the report_paths integration",
)
class TestProfitExportDownloadScope(ProfitExportDownloadTestCase):
	def write_scope(self):
		_, scope_path = self.service._export_scope_paths(self.doc["export_uuid"])
		self.service._write_export_scope(scope_path, self.doc, self.doc["exported_invoice_sha256"], ["SI-1"])
		return Path(scope_path)

	def test_new_matching_invoice_preserves_downloaded_snapshot(self):
		self.write_scope()
		visible_names = ["SI-1", "SI-POSTED-LATER"]
		self.digest.return_value = ("new-digest", visible_names, False)

		def select_visible(filters, user, *, limit, invoice_names):
			return [name for name in visible_names if name in invoice_names], False

		with patch.object(
			self.service, "select_accessible_invoice_names", side_effect=select_visible
		) as select:
			response = self.download()

		select.assert_called_once_with(self.filters, self.user, limit=1, invoice_names=["SI-1"])
		self.digest.assert_not_called()
		self.assertEqual(response.status_code, 200)
		self.assertEqual(response.get_data(), self.snapshot)

	def test_revoked_captured_invoice_denies_download(self):
		self.write_scope()
		with patch.object(
			self.service, "select_accessible_invoice_names", return_value=([], False)
		) as select:
			self.assertEqual(self.download().status_code, 403)

		select.assert_called_once_with(self.filters, self.user, limit=1, invoice_names=["SI-1"])
		self.digest.assert_not_called()

	def test_tampered_manifest_denies_download_without_digest_fallback(self):
		scope_path = self.write_scope()
		manifest = json.loads(scope_path.read_bytes())
		manifest["scope"]["invoice_names"] = ["SI-OTHER"]
		scope_path.write_text(json.dumps(manifest), encoding="utf-8")

		with patch.object(self.service, "select_accessible_invoice_names") as select:
			self.assertEqual(self.download().status_code, 403)
		select.assert_not_called()
		self.digest.assert_not_called()

	def test_restricted_export_without_manifest_denies_without_legacy_lookup(self):
		with patch.object(
			self.service, "select_accessible_invoice_names", return_value=(["SI-1"], False)
		) as lookup:
			self.assertEqual(self.download().status_code, 403)
		lookup.assert_not_called()
		self.digest.assert_not_called()

	def test_restricted_export_with_signed_v1_manifest_denies_without_legacy_lookup(self):
		# Use the legacy payload and signing domain to reproduce an authentic old artifact.
		invoice_names = ["SI-1"]
		payload = {
			"version": 1,
			"export_log_name": self.doc["name"],
			"export_uuid": self.doc["export_uuid"],
			"requested_by": self.user,
			"filters_hash": self.doc["filters_hash"],
			"permission_fingerprint": self.doc["permission_fingerprint"],
			"exported_invoice_sha256": self.doc["exported_invoice_sha256"],
			"invoice_names": invoice_names,
			"invoice_names_sha256": hashlib.sha256(self.service._scope_json(invoice_names)).hexdigest(),
		}
		message = b"khitmee:profit-export-scope:v1\x00" + self.service._scope_json(payload)
		signature = hmac.new(self.signing_key.encode("utf-8"), message, "sha256").hexdigest()
		_, scope_path = self.service._export_scope_paths(self.doc["export_uuid"])
		Path(scope_path).write_text(json.dumps({"scope": payload, "signature": signature}), encoding="utf-8")

		with patch.object(
			self.service, "select_accessible_invoice_names", return_value=(["SI-1"], False)
		) as lookup:
			self.assertEqual(self.download().status_code, 403)
		lookup.assert_not_called()
		self.digest.assert_not_called()


if __name__ == "__main__":
	unittest.main()
