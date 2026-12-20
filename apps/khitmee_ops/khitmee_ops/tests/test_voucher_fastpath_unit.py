import datetime
import json
import sys
import threading
import types
import unittest
from collections import defaultdict
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

APP_ROOT = Path(__file__).resolve().parents[2]
if str(APP_ROOT) not in sys.path:
	sys.path.insert(0, str(APP_ROOT))


def _ensure_stubs():
	frappe = sys.modules.get("frappe")
	if frappe is None:
		frappe = types.ModuleType("frappe")
		sys.modules["frappe"] = frappe

	defaults = {
		"ValidationError": type("ValidationError", (Exception,), {}),
		"QueryDeadlockError": type("QueryDeadlockError", (Exception,), {}),
		"PermissionError": PermissionError,
		"_": lambda message, *args: message,
		"session": SimpleNamespace(user="counter@example.com"),
		"has_permission": Mock(return_value=True),
		"get_doc": Mock(),
		"get_cached_value": Mock(return_value=None),
		"get_hooks": lambda *args, **kwargs: {},
		"get_list": lambda *args, **kwargs: [],
		"parse_json": json.loads,
		"throw": lambda message, exc=None: (_ for _ in ()).throw((exc or Exception)(message)),
		"log_error": lambda *args, **kwargs: None,
		"cache": None,
		"flags": SimpleNamespace(),
		"form_dict": {},
		"local": SimpleNamespace(site="test-site", response={}),
		"db": SimpleNamespace(
			exists=lambda *args, **kwargs: True,
			get_value=lambda *args, **kwargs: None,
			get_single_value=lambda *args, **kwargs: None,
			is_duplicate_entry=lambda exc: False,
			sql=lambda *args, **kwargs: [],
			rollback=Mock(),
			set_single_value=lambda *args, **kwargs: None,
			after_commit=SimpleNamespace(add=lambda fn: None),
			after_rollback=SimpleNamespace(add=lambda fn: None),
		),
	}
	for attr, val in defaults.items():
		if not hasattr(frappe, attr):
			setattr(frappe, attr, val)

	if not hasattr(frappe, "whitelist"):
		def whitelist(*args, **kwargs):
			if args and callable(args[0]):
				return args[0]
			return lambda fn: fn

		frappe.whitelist = whitelist

	utils = sys.modules.get("frappe.utils")
	if utils is None:
		utils = types.ModuleType("frappe.utils")
		sys.modules["frappe.utils"] = utils

	def _flt(value, precision=None):
		value = float(value or 0)
		return round(value, precision) if precision is not None else value

	def _add_days(date_str, days):
		base = datetime.date.fromisoformat(str(date_str))
		return (base + datetime.timedelta(days=int(days))).isoformat()

	util_defaults = {
		"cint": lambda value: int(value or 0),
		"cstr": lambda value: "" if value is None else str(value),
		"flt": _flt,
		"nowdate": lambda: "2026-11-26",
		"nowtime": lambda: "12:00:00",
		"random_string": lambda length: "x" * length,
		"add_days": _add_days,
	}
	for attr, val in util_defaults.items():
		if not hasattr(utils, attr):
			setattr(utils, attr, val)

	for mod_name in (
		"erpnext",
		"erpnext.accounts",
		"erpnext.accounts.doctype",
		"erpnext.accounts.doctype.accounting_dimension",
		"erpnext.stock",
		"erpnext.stock.doctype",
		"erpnext.stock.doctype.packed_item",
		"erpnext.stock.doctype.stock_reservation_entry",
		"erpnext.stock.doctype.stock_entry",
		"erpnext.stock.utils",
	):
		sys.modules.setdefault(mod_name, types.ModuleType(mod_name))

	stock_ledger = sys.modules.setdefault("erpnext.stock.stock_ledger", types.ModuleType("erpnext.stock.stock_ledger"))
	if not hasattr(stock_ledger, "update_qty_in_future_sle"):
		stock_ledger.update_qty_in_future_sle = lambda args, **kwargs: ("upstream", args.get("item_code"))
	if not hasattr(stock_ledger, "get_combine_datetime"):
		stock_ledger.get_combine_datetime = lambda date, time: datetime.datetime.fromisoformat(
			f"{date} {voucher_fastpath._normalize_posting_time(time)}"
		)
	if not hasattr(stock_ledger, "validate_negative_qty_in_future_sle"):
		stock_ledger.validate_negative_qty_in_future_sle = lambda args, allow_negative_stock=False: None

	stock_entry = sys.modules.setdefault(
		"erpnext.stock.doctype.stock_entry.stock_entry",
		types.ModuleType("erpnext.stock.doctype.stock_entry.stock_entry"),
	)
	if not hasattr(stock_entry, "make_stock_in_entry"):
		stock_entry.make_stock_in_entry = lambda name: {}

	get_item_details = sys.modules.setdefault(
		"erpnext.stock.get_item_details",
		types.ModuleType("erpnext.stock.get_item_details"),
	)
	if not hasattr(get_item_details, "get_conversion_factor"):
		get_item_details.get_conversion_factor = lambda item_code, uom, throw_if_missing=True: {
			"conversion_factor": 1
		}
	if not hasattr(get_item_details, "get_pos_profile"):
		get_item_details.get_pos_profile = lambda company, pos_profile=None, user=None: None

	acc_dim = sys.modules.setdefault(
		"erpnext.accounts.doctype.accounting_dimension.accounting_dimension",
		types.ModuleType("erpnext.accounts.doctype.accounting_dimension.accounting_dimension"),
	)
	if not hasattr(acc_dim, "get_accounting_dimensions"):
		acc_dim.get_accounting_dimensions = lambda as_list=True: []

	packed_item = sys.modules.setdefault(
		"erpnext.stock.doctype.packed_item.packed_item",
		types.ModuleType("erpnext.stock.doctype.packed_item.packed_item"),
	)
	if not hasattr(packed_item, "is_product_bundle"):
		packed_item.is_product_bundle = lambda item_code: False
	if not hasattr(packed_item, "get_product_bundle_items"):
		packed_item.get_product_bundle_items = lambda item_code: []

	sre = sys.modules.setdefault(
		"erpnext.stock.doctype.stock_reservation_entry.stock_reservation_entry",
		types.ModuleType("erpnext.stock.doctype.stock_reservation_entry.stock_reservation_entry"),
	)
	if not hasattr(sre, "get_sre_reserved_qty_for_item_and_warehouse"):
		sre.get_sre_reserved_qty_for_item_and_warehouse = lambda item_code, warehouse=None: 0.0

	return stock_ledger, acc_dim, packed_item, sre, get_item_details


STOCK_LEDGER_MOD, ACC_DIM_MOD, PACKED_ITEM_MOD, SRE_MOD, GET_ITEM_DETAILS_MOD = _ensure_stubs()

from khitmee_ops.api import purchase_reads, voucher_fastpath


class TestPurchaseReads(unittest.TestCase):
	def setUp(self):
		self.db = SimpleNamespace(
			value_cache=defaultdict(dict), transaction_writes=1, db_type="mariadb", _conn=object(),
			sql=Mock(return_value=((1, "REPEATABLE-READ"),)), get_values=Mock(return_value=[]),
			get_table_columns=Mock(return_value=sorted(purchase_reads._CHILD_COLUMNS | {"barcode", "barcode_type", "uom"})),
		)
		self.conf = {"khitmee_purchase_read_cache": 1}
		self.enterContext(patch.object(purchase_reads.frappe, "conf", self.conf, create=True))
		self.enterContext(patch.object(purchase_reads.frappe, "db", self.db))
		self.doc = SimpleNamespace(
			docstatus=1, is_return=False, items=[SimpleNamespace(item_code=str(i)) for i in range(5)],
		)

		class Document:
			def _load_child_table_from_db(self, fieldname, child_doctype):
				return ["native"]

		class Item(purchase_reads.ItemChildrenMixin, Document):
			name = "0"
			flags = SimpleNamespace(for_update=False)

		self.enterContext(patch.dict(sys.modules, {"frappe.model.document": SimpleNamespace(Document=Document)}))
		self.item = Item()

	def test_empty_proof_is_bounded_and_never_covers_another_table_or_item(self):
		load = self.item._load_child_table_from_db
		with purchase_reads._purchase_scope(self.doc):
			self.assertEqual(load("taxes", "Item Tax"), [])
			self.item.name = "4"
			self.assertEqual(load("taxes", "Item Tax"), [])
			self.db.get_values.assert_called_once()
			self.assertEqual(set(self.db.get_values.call_args.args[1]["parent"][1]), set("01234"))
			self.assertEqual(self.db.get_values.call_args.kwargs["limit"], 1)
			self.db.get_values.return_value = [("entry",)]
			self.assertEqual(load("item_defaults", "Item Default"), ["native"])
			self.item.flags.for_update = True
			self.assertEqual(load("taxes", "Item Tax"), ["native"])
			self.item.flags.for_update = False
			self.item.name = "5"
			self.assertEqual(load("taxes", "Item Tax"), ["native"])
		self.item.name = "0"
		self.assertEqual(load("taxes", "Item Tax"), ["native"])

	def test_one_barcode_per_item_uses_a_bounded_query_and_returns_fresh_rows(self):
		self.enterContext(patch.object(purchase_reads.frappe, "_dict", dict, create=True))
		columns = self.db.get_table_columns.return_value
		rows = [dict.fromkeys(columns) | {"parent": code, "barcode": f"SKU-{code}"} for code in "43102"]
		self.db.get_values.return_value = rows
		load = self.item._load_child_table_from_db
		with purchase_reads._purchase_scope(self.doc):
			load("barcodes", "Item Barcode")[0]["barcode"] = "edited"
			self.assertEqual(load("barcodes", "Item Barcode")[0]["barcode"], "SKU-0")
			self.item.name = "4"
			self.assertEqual(load("barcodes", "Item Barcode"), rows[:1])
			self.db.get_values.assert_called_once()
			self.assertEqual(self.db.get_values.call_args.kwargs["limit"], 6)
			self.item.flags.for_update = True
			self.assertEqual(load("barcodes", "Item Barcode"), ["native"])
			self.item.flags.for_update = False
			self.db.transaction_writes += 1
			self.assertEqual(load("barcodes", "Item Barcode"), ["native"])

	def test_child_batch_delegates_partial_duplicate_overflow_and_custom_schemas(self):
		columns = self.db.get_table_columns.return_value
		rows = [dict.fromkeys(columns) | {"parent": code} for code in "01234"]
		load = self.item._load_child_table_from_db
		for result in (rows[:4], rows[:4] + rows[:1], rows + rows[:1], rows[:4] + [{"parent": "4"}]):
			with purchase_reads._purchase_scope(self.doc):
				self.db.get_values.return_value = result
				self.assertEqual(load("barcodes", "Item Barcode"), ["native"])
		with purchase_reads._purchase_scope(self.doc):
			self.db.get_table_columns.return_value = [*columns, "custom_label"]
			self.db.get_values.reset_mock()
			self.assertEqual(load("barcodes", "Item Barcode"), ["native"])
			self.db.get_values.assert_not_called()

	def test_write_rollback_connection_change_and_failure_restore_native_reads(self):
		def load():
			return self.item._load_child_table_from_db("barcodes", "Item Barcode")

		with purchase_reads._purchase_scope(self.doc):
			self.assertEqual(load(), [])
			self.db.transaction_writes += 1
			self.assertEqual(load(), ["native"])
			with purchase_reads._purchase_scope(self.doc):
				self.assertEqual(load(), [])
				self.db.value_cache.clear()
				self.assertEqual(load(), ["native"])
			self.assertEqual(load(), ["native"])
		with self.assertRaises(RuntimeError), purchase_reads._purchase_scope(self.doc):
			self.assertEqual(load(), [])
			self.db._conn = object()
			self.assertEqual(load(), ["native"])
			raise RuntimeError()
		self.assertIsNone(purchase_reads._active_purchase.get())

	def test_requires_enabled_repeatable_read_submission(self):
		self.conf.clear()
		self.assertIsNone(purchase_reads._new_scope(self.doc))
		self.conf["khitmee_purchase_read_cache"] = 1
		self.doc.is_return = True
		self.assertIsNone(purchase_reads._new_scope(self.doc))
		self.doc.is_return = False
		for state in ((1, "READ-COMMITTED"), (0, "REPEATABLE-READ")):
			self.db.sql.return_value = (state,)
			self.assertIsNone(purchase_reads._new_scope(self.doc))

	def test_landed_cost_requires_current_empty_receipt_and_native_controller(self):
		class StockController:
			def set_landed_cost_voucher_amount(self):
				return "native"

		class Receipt(purchase_reads.PurchaseReceiptMixin, StockController):
			name = "PR-001"

		doc = Receipt()
		doc.__dict__.update(vars(self.doc))
		for row in doc.items:
			row.landed_cost_voucher_amount = 7
			row.cost_center = "Stores"
		self.assertEqual(doc.set_landed_cost_voucher_amount(), "native")
		module = SimpleNamespace(StockController=StockController)
		with patch.dict(sys.modules, {"erpnext.controllers.stock_controller": module}), purchase_reads._purchase_scope(doc):
			self.db.sql.reset_mock()
			self.db.sql.return_value = ()
			self.assertIsNone(doc.set_landed_cost_voucher_amount())
			self.db.sql.assert_called_once()
			query, params = self.db.sql.call_args.args
			self.assertIn("receipt_document = %s AND docstatus = 1 LIMIT 1", query)
			self.assertEqual(params, (doc.name,))
			self.assertEqual([(r.landed_cost_voucher_amount, r.cost_center) for r in doc.items], [(None, "Stores")] * 5)
			doc.items[0].landed_cost_voucher_amount = 27
			for result in (((1,),), None):
				self.db.sql.return_value = result
				self.assertEqual(doc.set_landed_cost_voucher_amount(), "native")

			def invalidate(*args):
				self.db.transaction_writes += 1
				return []

			self.db.sql.side_effect = invalidate
			self.assertEqual(doc.set_landed_cost_voucher_amount(), "native")
			self.db.sql.reset_mock()
			self.assertEqual(doc.set_landed_cost_voucher_amount(), "native")
			self.db.sql.assert_not_called()
			self.assertEqual(doc.items[0].landed_cost_voucher_amount, 27)

	def test_receipt_status_only_skips_missing_native_links(self):
		class Updater:
			def _update_children(self, args, update_modified):
				return "native"

			def _update_modified(self, args, update_modified):
				pass

		class Receipt(purchase_reads.PurchaseReceiptMixin, Updater):
			def get_all_children(self):
				return [row]

		row = type("Row", (dict,), {"doctype": "Purchase Receipt Item"})()
		doc = Receipt()
		doc.__dict__.update(vars(self.doc))
		config = dict(source_dt=row.doctype, second_source_dt="Purchase Invoice Item")
		with (
			patch.dict(sys.modules, {"erpnext.controllers.status_updater": SimpleNamespace(StatusUpdater=Updater)}),
			purchase_reads._purchase_scope(doc),
		):
			for join, other in (("purchase_order_item", "po_detail"), ("material_request_item", "material_request_item")):
				config.update(join_field=join, second_join_field=other)
				self.assertIsNone(doc._update_children(config, True))
				for value in ("", "linked"):
					row[join] = value
					self.assertEqual(doc._update_children(config, True), "native")
				row.clear()
				config["second_join_field"] = "custom"
				self.assertEqual(doc._update_children(config, True), "native")


def _sale_doc(items, *, name="SI-0001", is_return=0, docstatus=1, packed_items=None, posting_date="2026-11-28", posting_time="09:05:00"):
	return SimpleNamespace(
		doctype="Sales Invoice",
		name=name,
		update_stock=1,
		is_return=is_return,
		is_debit_note=0,
		is_opening="No",
		docstatus=docstatus,
		posting_date=posting_date,
		posting_time=posting_time,
		set_warehouse="WH-1",
		packed_items=packed_items or [],
		items=[SimpleNamespace(**row) for row in items],
	)


class TestVoucherFastpath(unittest.TestCase):
	def setUp(self):
		self.upstream_calls = []

		def upstream(args, allow_zero_rate=False, allow_negative_stock=False, via_landed_cost_voucher=False, **kwargs):
			self.upstream_calls.append(
				(args.get("item_code"), args.get("warehouse"), via_landed_cost_voucher)
			)
			return "upstream"

		self.upstream = upstream
		STOCK_LEDGER_MOD.update_qty_in_future_sle = upstream

	def tearDown(self):
		STOCK_LEDGER_MOD.update_qty_in_future_sle = self.upstream
		self.assertIsNone(getattr(voucher_fastpath._THREAD_STATE, "context", None))

	def test_find_pairs_uses_union_all_force_index_and_normalized_posting_datetime(self):
		queries = []

		def fake_sql(sql, params=None, **kwargs):
			queries.append((sql, params))
			return [("ITEM-2", "WH-1")]

		with (
			patch.object(voucher_fastpath, "FUTURE_SLE_UNION_BATCH_SIZE", 2),
			patch.object(voucher_fastpath.frappe.db, "sql", side_effect=fake_sql),
		):
			dirty = voucher_fastpath.find_pairs_with_future_sle(
				[("ITEM-1", "WH-1"), ("ITEM-2", "WH-1"), ("ITEM-3", "WH-1")],
				datetime.date(2026, 11, 28),
				"9:05:00",
			)

		self.assertEqual(dirty, {("ITEM-2", "WH-1")})
		self.assertEqual(len(queries), 2)
		self.assertIn("UNION ALL", queries[0][0])
		self.assertIn("FORCE INDEX (`item_code_warehouse_posting_datetime_creation_index`)", queries[0][0])
		self.assertIn("posting_datetime >= %s", queries[0][0])
		self.assertIn("LIMIT 1", queries[0][0])
		self.assertEqual(queries[0][1][4], "2026-11-28 09:05:00")

	def test_proven_empty_pairs_skip_upstream_with_mixed_date_time_types_and_dirty_fallback(self):
		doc = _sale_doc(
			[
				{"item_code": "ITEM-CLEAN", "warehouse": "WH-1"},
				{"item_code": "ITEM-DIRTY", "warehouse": "WH-1"},
			],
			posting_date=datetime.date(2026, 11, 28),
			posting_time="9:05:00",
		)
		locked = [("ITEM-CLEAN", "WH-1"), ("ITEM-DIRTY", "WH-1")]

		with patch.object(
			voucher_fastpath.frappe.db,
			"sql",
			return_value=[("ITEM-DIRTY", "WH-1")],
		) as sql:
			with voucher_fastpath.proven_empty_future_sle_fastpath(doc, locked) as ctx:
				self.assertTrue(ctx.active)
				self.assertEqual(ctx.proven_empty_pairs, frozenset({("ITEM-CLEAN", "WH-1")}))

				# Different Python types (date + timedelta) representing the exact same timestamp must match!
				STOCK_LEDGER_MOD.update_qty_in_future_sle(
					{
						"voucher_type": "Sales Invoice",
						"voucher_no": "SI-0001",
						"item_code": "ITEM-CLEAN",
						"warehouse": "WH-1",
						"posting_date": "2026-11-28",
						"posting_time": datetime.timedelta(hours=9, minutes=5),
					}
				)
				STOCK_LEDGER_MOD.update_qty_in_future_sle(
					{
						"voucher_type": "Sales Invoice",
						"voucher_no": "SI-0001",
						"item_code": "ITEM-DIRTY",
						"warehouse": "WH-1",
						"posting_date": "2026-11-28",
						"posting_time": "09:05:00",
					}
				)

		self.assertEqual(sql.call_count, 1)
		self.assertEqual(ctx.skipped_count, 1)
		self.assertEqual(ctx.fallback_count, 1)
		self.assertEqual(self.upstream_calls, [("ITEM-DIRTY", "WH-1", False)])
		self.assertTrue(getattr(STOCK_LEDGER_MOD.update_qty_in_future_sle, "_khitmee_dispatcher", False))
		self.assertIs(STOCK_LEDGER_MOD.update_qty_in_future_sle._khitmee_original, self.upstream)
		# Calling after exit delegates directly to upstream without skipping
		STOCK_LEDGER_MOD.update_qty_in_future_sle(
			{
				"voucher_type": "Sales Invoice",
				"voucher_no": "SI-0001",
				"item_code": "ITEM-CLEAN",
				"warehouse": "WH-1",
				"posting_date": "2026-11-28",
				"posting_time": "09:05:00",
			}
		)
		self.assertEqual(len(self.upstream_calls), 2)

	def test_ineligible_vouchers_never_activate_fastpath(self):
		cases = [
			_sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}, {"item_code": "ITEM-1", "warehouse": "WH-1"}]),
			_sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}], is_return=1),
			_sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}], docstatus=2),
			_sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1", "batch_no": "BATCH-1"}]),
			_sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}], packed_items=[{"item_code": "SUB-1"}]),
		]
		for doc in cases:
			with patch.object(voucher_fastpath.frappe.db, "sql", side_effect=AssertionError("must not query")):
				with voucher_fastpath.proven_empty_future_sle_fastpath(doc, [("ITEM-1", "WH-1")]) as ctx:
					self.assertFalse(ctx.active)
					self.assertIs(STOCK_LEDGER_MOD.update_qty_in_future_sle, self.upstream)

	def test_unlocked_coordinate_disables_fastpath(self):
		doc = _sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}])
		with patch.object(voucher_fastpath.frappe.db, "sql", side_effect=AssertionError("must not query")):
			with voucher_fastpath.proven_empty_future_sle_fastpath(doc, [("ITEM-OTHER", "WH-1")]) as ctx:
				self.assertFalse(ctx.active)

	def test_exception_and_rollback_always_restore_upstream_and_thread_state(self):
		doc = _sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}])
		with patch.object(voucher_fastpath.frappe.db, "sql", return_value=[]):
			with self.assertRaisesRegex(RuntimeError, "simulated rollback"):
				with voucher_fastpath.proven_empty_future_sle_fastpath(doc, [("ITEM-1", "WH-1")]) as ctx:
					self.assertTrue(ctx.active)
					raise RuntimeError("simulated rollback")

		self.assertIsNone(getattr(voucher_fastpath._THREAD_STATE, "context", None))
		# After rollback/exception, dispatcher delegates straight to upstream
		STOCK_LEDGER_MOD.update_qty_in_future_sle({"item_code": "ITEM-1", "warehouse": "WH-1"})
		self.assertEqual(self.upstream_calls, [("ITEM-1", "WH-1", False)])

	def test_concurrent_threads_are_isolated_and_never_stomp_context(self):
		doc_a = _sale_doc([{"item_code": "ITEM-A", "warehouse": "WH-1"}], name="SI-A")
		doc_b = _sale_doc([{"item_code": "ITEM-B", "warehouse": "WH-2"}], name="SI-B")
		barrier = threading.Barrier(3)
		errors = []
		ctx_results = {}

		def worker_a():
			try:
				with voucher_fastpath.proven_empty_future_sle_fastpath(doc_a, [("ITEM-A", "WH-1")]) as ctx:
					barrier.wait(timeout=3)
					STOCK_LEDGER_MOD.update_qty_in_future_sle(
						{
							"voucher_type": "Sales Invoice",
							"voucher_no": "SI-A",
							"item_code": "ITEM-A",
							"warehouse": "WH-1",
							"posting_date": "2026-11-28",
							"posting_time": "09:05:00",
						}
					)
					ctx_results["a"] = (ctx.skipped_count, ctx.fallback_count)
					barrier.wait(timeout=3)
			except Exception as exc:
				errors.append(exc)

		def worker_b():
			try:
				with voucher_fastpath.proven_empty_future_sle_fastpath(doc_b, [("ITEM-B", "WH-2")]) as ctx:
					barrier.wait(timeout=3)
					STOCK_LEDGER_MOD.update_qty_in_future_sle(
						{
							"voucher_type": "Sales Invoice",
							"voucher_no": "SI-B",
							"item_code": "ITEM-B",
							"warehouse": "WH-2",
							"posting_date": "2026-11-28",
							"posting_time": "09:05:00",
						}
					)
					ctx_results["b"] = (ctx.skipped_count, ctx.fallback_count)
					barrier.wait(timeout=3)
			except Exception as exc:
				errors.append(exc)

		def worker_unwrapped():
			try:
				barrier.wait(timeout=3)
				STOCK_LEDGER_MOD.update_qty_in_future_sle(
					{
						"voucher_type": "Sales Invoice",
						"voucher_no": "SI-A",
						"item_code": "ITEM-A",
						"warehouse": "WH-1",
						"posting_date": "2026-11-28",
						"posting_time": "09:05:00",
					}
				)
				barrier.wait(timeout=3)
			except Exception as exc:
				errors.append(exc)

		with patch.object(voucher_fastpath.frappe.db, "sql", return_value=[]):
			threads = [
				threading.Thread(target=worker_a),
				threading.Thread(target=worker_b),
				threading.Thread(target=worker_unwrapped),
			]
			for t in threads:
				t.start()
			for t in threads:
				t.join(timeout=5)

		self.assertEqual(errors, [])
		self.assertEqual(ctx_results["a"], (1, 0))
		self.assertEqual(ctx_results["b"], (1, 0))
		self.assertEqual(self.upstream_calls, [("ITEM-A", "WH-1", False)])
		self.assertIsNone(getattr(voucher_fastpath._THREAD_STATE, "context", None))
		# Never double-wraps on re-entry
		first_dispatcher = STOCK_LEDGER_MOD.update_qty_in_future_sle
		with patch.object(voucher_fastpath.frappe.db, "sql", return_value=[]):
			with voucher_fastpath.proven_empty_future_sle_fastpath(doc_a, [("ITEM-A", "WH-1")]):
				self.assertIs(STOCK_LEDGER_MOD.update_qty_in_future_sle, first_dispatcher)


class TestVoucherTransactionReadCache(unittest.TestCase):
	def setUp(self):
		self.dim_calls = 0
		self.bundle_calls = []
		self.bundle_item_calls = []
		self.sre_calls = []
		self.pos_calls = 0

		def strict_get_accounting_dimensions(as_list=True):
			self.dim_calls += 1
			return ["shop"] if as_list else [{"fieldname": "shop"}]

		def orig_bundle(item_code):
			self.bundle_calls.append(item_code)
			return item_code == "BUNDLE-EXTRA"

		def orig_bundle_items(item_code):
			self.bundle_item_calls.append(item_code)
			return [{"item_code": "COMPONENT-1"}]

		def orig_sre(item_code, warehouse=None):
			self.sre_calls.append((item_code, warehouse))
			return 5.0

		def orig_pos(company, pos_profile=None, user=None):
			self.pos_calls += 1
			return {"name": "POS-1", "company": company}

		self.orig_dims = strict_get_accounting_dimensions
		self.orig_bundle = orig_bundle
		self.orig_bundle_items = orig_bundle_items
		self.orig_sre = orig_sre
		self.orig_pos = orig_pos

		ACC_DIM_MOD.get_accounting_dimensions = self.orig_dims
		PACKED_ITEM_MOD.is_product_bundle = self.orig_bundle
		PACKED_ITEM_MOD.get_product_bundle_items = self.orig_bundle_items
		SRE_MOD.get_sre_reserved_qty_for_item_and_warehouse = self.orig_sre
		GET_ITEM_DETAILS_MOD.get_pos_profile = self.orig_pos

	def tearDown(self):
		ACC_DIM_MOD.get_accounting_dimensions = self.orig_dims
		PACKED_ITEM_MOD.is_product_bundle = self.orig_bundle
		PACKED_ITEM_MOD.get_product_bundle_items = self.orig_bundle_items
		SRE_MOD.get_sre_reserved_qty_for_item_and_warehouse = self.orig_sre
		GET_ITEM_DETAILS_MOD.get_pos_profile = self.orig_pos
		self.assertIsNone(getattr(voucher_fastpath._READ_CACHE_STATE, "context", None))

	def test_read_cache_deduplicates_queries_and_returns_defensive_copies(self):
		def fake_sql(sql, params=None, **kwargs):
			if "`tabProduct Bundle`" in sql:
				return [("ITEM-BUNDLE",)]
			if "`tabStock Reservation Entry`" in sql:
				return [("ITEM-1", "WH-1", 3.5)]
			return []

		doc = _sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}])
		with patch.object(voucher_fastpath.frappe.db, "sql", side_effect=fake_sql):
			with voucher_fastpath.voucher_transaction_read_cache(
				doc,
				item_codes=["ITEM-1", "ITEM-BUNDLE"],
				locked_pairs=[("ITEM-1", "WH-1"), ("ITEM-BUNDLE", "WH-1")],
			) as ctx:
				# Accounting dimensions: strict ERPNext v16 signature (no `filters` kwarg!)
				dims1 = ACC_DIM_MOD.get_accounting_dimensions()
				dims1.append("mutated")
				dims2 = ACC_DIM_MOD.get_accounting_dimensions()
				dims3 = ACC_DIM_MOD.get_accounting_dimensions(as_list=False)
				self.assertEqual(dims2, ["shop"])
				self.assertEqual(dims3, [{"fieldname": "shop"}])
				self.assertEqual(self.dim_calls, 2)

				# Product bundle: bulk prefetched (0 upstream calls) + fallback for unprefetched item
				self.assertFalse(PACKED_ITEM_MOD.is_product_bundle("ITEM-1"))
				self.assertTrue(PACKED_ITEM_MOD.is_product_bundle("ITEM-BUNDLE"))
				self.assertEqual(self.bundle_calls, [])
				self.assertTrue(PACKED_ITEM_MOD.is_product_bundle("BUNDLE-EXTRA"))
				self.assertEqual(self.bundle_calls, ["BUNDLE-EXTRA"])

				empty_bundle = PACKED_ITEM_MOD.get_product_bundle_items("ITEM-1")
				empty_bundle.append("mutated")
				self.assertEqual(PACKED_ITEM_MOD.get_product_bundle_items(item_code="ITEM-1"), [])
				self.assertEqual(
					PACKED_ITEM_MOD.get_product_bundle_items("ITEM-BUNDLE"), [{"item_code": "COMPONENT-1"}]
				)
				self.assertEqual(self.bundle_item_calls, ["ITEM-BUNDLE"])

				# SRE reserved qty: bulk prefetched (0 upstream calls) + fallback for unlocked pair
				self.assertEqual(SRE_MOD.get_sre_reserved_qty_for_item_and_warehouse("ITEM-1", "WH-1"), 3.5)
				self.assertEqual(SRE_MOD.get_sre_reserved_qty_for_item_and_warehouse("ITEM-BUNDLE", "WH-1"), 0.0)
				self.assertEqual(self.sre_calls, [])
				self.assertEqual(SRE_MOD.get_sre_reserved_qty_for_item_and_warehouse("OTHER", "WH-9"), 5.0)
				self.assertEqual(self.sre_calls, [("OTHER", "WH-9")])

				# POS profile: cached with defensive copy
				p1 = GET_ITEM_DETAILS_MOD.get_pos_profile("Company")
				p1["name"] = "MUTATED"
				p2 = GET_ITEM_DETAILS_MOD.get_pos_profile("Company")
				self.assertEqual(p2["name"], "POS-1")
				self.assertEqual(self.pos_calls, 1)
				self.assertGreater(ctx.hits, 0)

		# After exit, dispatchers delegate directly to original callables (never NoneType crash)
		before_dims = self.dim_calls
		self.assertEqual(ACC_DIM_MOD.get_accounting_dimensions(), ["shop"])
		self.assertEqual(self.dim_calls, before_dims + 1)
		PACKED_ITEM_MOD.get_product_bundle_items("ITEM-1")
		self.assertEqual(self.bundle_item_calls, ["ITEM-BUNDLE", "ITEM-1"])

	def test_lazy_import_during_context_never_poisons_worker_after_exit(self):
		# Simulate a caller module lazily binding get_accounting_dimensions INSIDE the context
		# and then invoking that bound reference AFTER the context exits (F02 regression).
		with patch.object(voucher_fastpath.frappe.db, "sql", return_value=[]):
			with voucher_fastpath.voucher_transaction_read_cache(item_codes=["ITEM-1"]):
				lazily_bound_fn = ACC_DIM_MOD.get_accounting_dimensions
				self.assertEqual(lazily_bound_fn(), ["shop"])
				self.assertEqual(lazily_bound_fn(), ["shop"])
				self.assertEqual(self.dim_calls, 1)

		# After context exits, calling the lazily bound reference must call original cleanly!
		self.assertEqual(lazily_bound_fn(), ["shop"])
		self.assertEqual(lazily_bound_fn(), ["shop"])
		self.assertEqual(self.dim_calls, 3)

	def test_bin_cache_reuses_only_existing_locked_bins_in_fresh_snapshot(self):
		stock_utils = sys.modules["erpnext.stock.utils"]
		upstream = Mock(return_value="upstream-bin")

		def get_or_make_bin(item_code, warehouse):
			return upstream(item_code, warehouse)

		locked_bins = [{"item_code": "ITEM-1", "warehouse": "WH-1", "name": "BIN-1"}]
		with (
			patch.object(stock_utils, "get_or_make_bin", get_or_make_bin, create=True),
			patch.object(STOCK_LEDGER_MOD, "get_or_make_bin", get_or_make_bin, create=True),
		):
			with voucher_fastpath.voucher_transaction_read_cache(locked_bins=locked_bins):
				bin_lookup = STOCK_LEDGER_MOD.get_or_make_bin
				self.assertEqual(bin_lookup("ITEM-1", "WH-1"), "BIN-1")
				upstream.assert_not_called()
				self.assertEqual(bin_lookup("ITEM-1", "OTHER"), "upstream-bin")
			with voucher_fastpath.voucher_transaction_read_cache(locked_bins=locked_bins, fresh_snapshot=False):
				self.assertEqual(bin_lookup("ITEM-1", "WH-1"), "upstream-bin")
			self.assertEqual(bin_lookup("ITEM-1", "WH-1"), "upstream-bin")

	def test_locked_item_links_seed_only_the_exact_native_fields_and_clear_on_exit(self):
		cache = defaultdict(lambda: defaultdict(dict))
		fields = ("name", "has_batch_no", "has_serial_no")
		prior = [{"name": "EXISTING"}]
		cache["Item"]["EXISTING"][fields] = prior
		with (
			patch.object(voucher_fastpath.frappe.db, "value_cache", cache, create=True),
			patch.object(voucher_fastpath.frappe, "_dict", dict, create=True),
			voucher_fastpath.cache_locked_item_links([("A", 0, 1), ("EXISTING", 0, 0)]),
		):
			self.assertEqual(cache["Item"]["A"][fields], [{"name": "A", "has_batch_no": 0, "has_serial_no": 1}])
			self.assertIs(cache["Item"]["EXISTING"][fields], prior)
			self.assertEqual(cache["Item"]["NATIVE-UNCACHED"], {})
		self.assertNotIn(fields, cache["Item"]["A"])
		self.assertIs(cache["Item"]["EXISTING"][fields], prior)

	def test_accounting_checks_are_memoized_without_sharing_mutable_rows(self):
		upstream = Mock(return_value=[{"fieldname": "branch"}])

		def get_checks():
			return upstream()

		with patch.object(ACC_DIM_MOD, "get_checks_for_pl_and_bs_accounts", get_checks, create=True):
			with voucher_fastpath.voucher_transaction_read_cache():
				checks = ACC_DIM_MOD.get_checks_for_pl_and_bs_accounts()
				checks[0]["fieldname"] = "changed"
				self.assertEqual(ACC_DIM_MOD.get_checks_for_pl_and_bs_accounts(), [{"fieldname": "branch"}])
			upstream.assert_called_once_with()

	def test_schema_filter_cache_preserves_order_and_leaves_child_rows_live(self):
		schema = [object(), object()]
		children = [object()]
		upstream = Mock(side_effect=lambda data, filters, limit: list(data[:limit]))
		dispatch = voucher_fastpath._make_schema_filter_dispatcher(upstream)
		ctx = voucher_fastpath.VoucherReadCacheContext(active=True, schema_fields={id(schema): schema})

		with patch.object(voucher_fastpath._READ_CACHE_STATE, "context", ctx, create=True):
			first = dispatch(schema, {"reqd": True})
			first.reverse()
			self.assertEqual(dispatch(schema, {"reqd": True}), schema)
			self.assertEqual(dispatch(schema, {"reqd": 1}, 1), schema[:1])
			self.assertEqual(dispatch(children, {"reqd": True}), children)
			children.append(object())
			self.assertEqual(dispatch(children, {"reqd": True}), children)
		self.assertEqual(upstream.call_count, 4)

	def test_legacy_item_link_seed_is_ephemeral_and_preserves_native_values(self):
		cache = defaultdict(lambda: defaultdict(dict))
		fields = ("name", "image", "grant_commission")
		cache["Item"]["NATIVE"][fields] = []
		db = SimpleNamespace(value_cache=cache, transaction_writes=1)
		with (
			patch.object(voucher_fastpath.frappe, "db", db),
			patch.object(voucher_fastpath.frappe, "_dict", dict, create=True),
		):
			seed = voucher_fastpath.LegacyItemLinkSeed.capture([
				("LOCKED", "/files/item.png", 1),
				("NATIVE", None, 0),
			])
			with seed.reuse():
				self.assertEqual(cache["Item"]["LOCKED"][fields], [
					{"name": "LOCKED", "image": "/files/item.png", "grant_commission": 1},
				])
				self.assertEqual(cache["Item"]["NATIVE"][fields], [])
			self.assertNotIn(fields, cache["Item"]["LOCKED"])
			self.assertIn(fields, cache["Item"]["NATIVE"])

	def test_legacy_item_link_seed_falls_back_after_a_same_transaction_edit(self):
		cache = defaultdict(lambda: defaultdict(dict))
		db = SimpleNamespace(value_cache=cache, transaction_writes=1)
		with patch.object(voucher_fastpath.frappe, "db", db):
			seed = voucher_fastpath.LegacyItemLinkSeed.capture([("ITEM", "old.png", 0)])
			db.transaction_writes += 1  # A raw UPDATE need not clear the Frappe bucket.
			with seed.reuse():
				self.assertFalse(cache["Item"])

	def test_legacy_item_link_seed_discards_rolled_back_attempt(self):
		cache = defaultdict(lambda: defaultdict(dict))
		db = SimpleNamespace(value_cache=cache, transaction_writes=1)
		with (
			patch.object(voucher_fastpath.frappe, "db", db),
			patch.object(voucher_fastpath.frappe, "_dict", dict, create=True),
		):
			aborted = voucher_fastpath.LegacyItemLinkSeed.capture([("ITEM", "old.png", 0)])
			cache.clear()
			# Retry reaches the same write count on the same connection.
			successor = voucher_fastpath.LegacyItemLinkSeed.capture([("ITEM", "new.png", 1)])
			with aborted.reuse():
				self.assertFalse(cache["Item"])
			with successor.reuse():
				fields = ("name", "image", "grant_commission")
				self.assertEqual(cache["Item"]["ITEM"][fields][0]["image"], "new.png")

	def test_counter_status_updates_skip_only_null_source_links(self):
		calls = Mock()

		class StockStatusUpdater:
			def _update_children(self, args, update_modified):
				calls(args, update_modified)

			def _update_modified(self, args, update_modified):
				pass

		class Invoice(voucher_fastpath.CounterSalesInvoiceStatusMixin, StockStatusUpdater):
			docstatus = 1
			is_return = False

			def get_all_children(self):
				return self.children

		class CustomInvoice(Invoice):
			def _update_modified(self, args, update_modified):
				pass

		invoice = Invoice()
		args = {
			"source_dt": "Sales Invoice Item",
			"second_source_dt": "Delivery Note Item",
			"join_field": "so_detail",
			"second_join_field": "so_detail",
		}
		row = type("ItemRow", (dict,), {"doctype": "Sales Invoice Item"})()
		invoice.children = [row, SimpleNamespace(doctype="Sales Invoice Payment")]
		context = voucher_fastpath.VoucherReadCacheContext(active=True, document=invoice)
		with (
			patch.dict(sys.modules, {"erpnext.controllers.status_updater": SimpleNamespace(StatusUpdater=StockStatusUpdater)}),
			patch.object(voucher_fastpath._READ_CACHE_STATE, "context", context, create=True),
		):
			invoice._update_children(args, True)
			calls.assert_not_called()
			for reference in ("SO-ITEM-1", ""):
				row["so_detail"] = reference
				invoice._update_children(args, True)
			row.clear()
			invoice.docstatus = 2
			invoice._update_children(args, True)
			invoice.docstatus = 1
			invoice.is_return = True
			invoice._update_children(args, True)
			context.document = custom = CustomInvoice()
			custom.children = [row]
			custom._update_children(args, True)
		invoice._update_children(args, True)
		self.assertEqual(calls.call_count, 6)

	def test_read_cache_thread_isolation_and_exception_cleanup(self):
		barrier = threading.Barrier(2)
		errors = []
		unwrapped_dims_count = []

		def cached_worker():
			try:
				with self.assertRaisesRegex(RuntimeError, "boom"):
					with voucher_fastpath.voucher_transaction_read_cache(
						item_codes=["ITEM-1"], locked_pairs=[("ITEM-1", "WH-1")]
					):
						ACC_DIM_MOD.get_accounting_dimensions()
						ACC_DIM_MOD.get_accounting_dimensions()
						barrier.wait(timeout=3)
						barrier.wait(timeout=3)
						raise RuntimeError("boom")
			except Exception as exc:
				errors.append(exc)

		def unwrapped_worker():
			try:
				barrier.wait(timeout=3)
				before = self.dim_calls
				ACC_DIM_MOD.get_accounting_dimensions()
				unwrapped_dims_count.append(self.dim_calls - before)
				barrier.wait(timeout=3)
				# Also call concurrently while cached_worker exits/raises
				self.assertEqual(ACC_DIM_MOD.get_accounting_dimensions(), ["shop"])
			except Exception as exc:
				errors.append(exc)

		with patch.object(voucher_fastpath.frappe.db, "sql", return_value=[]):
			t1 = threading.Thread(target=cached_worker)
			t2 = threading.Thread(target=unwrapped_worker)
			t1.start()
			t2.start()
			t1.join(timeout=5)
			t2.join(timeout=5)

		self.assertEqual(errors, [])
		self.assertEqual(unwrapped_dims_count, [1])
		self.assertIsNone(getattr(voucher_fastpath._READ_CACHE_STATE, "context", None))



	def test_future_sle_dispatcher_forwards_exact_erpnext_v16_kwargs_without_allow_zero_rate(self):
		calls = []

		def strict_v16_update(args, allow_negative_stock=False, via_landed_cost_voucher=False):
			calls.append((args.get("item_code"), allow_negative_stock, via_landed_cost_voucher))
			return "strict-v16-ok"

		STOCK_LEDGER_MOD.update_qty_in_future_sle = strict_v16_update
		doc = _sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}])
		with patch.object(voucher_fastpath, "find_pairs_with_future_sle", return_value=set()):
			with voucher_fastpath.proven_empty_future_sle_fastpath(doc, [("ITEM-1", "WH-1")]):
				result = STOCK_LEDGER_MOD.update_qty_in_future_sle(
					{"item_code": "ITEM-OTHER", "warehouse": "WH-1", "voucher_type": "Sales Invoice"},
					allow_negative_stock=True,
				)
		self.assertEqual(result, "strict-v16-ok")
		self.assertEqual(calls, [("ITEM-OTHER", True, False)])


	def test_future_sle_fastpath_falls_back_when_allow_negative_stock(self):
		calls = []
		orig_fn = STOCK_LEDGER_MOD.update_qty_in_future_sle

		def track_update(args, allow_negative_stock=False, via_landed_cost_voucher=False):
			calls.append((args.get("item_code"), allow_negative_stock, via_landed_cost_voucher))
			return None

		STOCK_LEDGER_MOD.update_qty_in_future_sle = track_update
		try:
			doc = _sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}])
			with patch.object(voucher_fastpath, "find_pairs_with_future_sle", return_value=set()):
				with voucher_fastpath.proven_empty_future_sle_fastpath(doc, [("ITEM-1", "WH-1")]):
					STOCK_LEDGER_MOD.update_qty_in_future_sle(
						{
							"item_code": "ITEM-1",
							"warehouse": "WH-1",
							"voucher_type": "Sales Invoice",
							"voucher_no": "SI-0001",
							"posting_date": "2026-11-28",
							"posting_time": doc.posting_time,
						},
						allow_negative_stock=True,
					)
			self.assertEqual(calls, [("ITEM-1", True, False)])
		finally:
			STOCK_LEDGER_MOD.update_qty_in_future_sle = orig_fn

	def test_latest_outgoing_sle_uses_stock_reservation_validation(self):
		doc = _sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}])
		args = {
			"item_code": "ITEM-1",
			"warehouse": "WH-1",
			"voucher_type": doc.doctype,
			"voucher_no": doc.name,
			"posting_date": doc.posting_date,
			"posting_time": doc.posting_time,
			"actual_qty": -2,
			"reserved_stock": 4,
		}
		item_allows_negative, global_allows_negative = True, False
		balance_after_sale = 3
		error = voucher_fastpath.frappe.ValidationError

		def validate(sle, allow_negative_stock):
			self.assertIs(sle, args)
			self.assertEqual(sle["posting_datetime"], datetime.datetime(2026, 11, 28, 9, 5))
			if (
				item_allows_negative
				and not (global_allows_negative or allow_negative_stock)
				and sle["actual_qty"] < 0
				and balance_after_sale < sle["reserved_stock"]
			):
				raise error("Reserved Stock: 1.0 units of ITEM-1 needed in WH-1")

		update = Mock()
		with (
			patch.object(STOCK_LEDGER_MOD, "update_qty_in_future_sle", lambda *args, **kw: update(*args, **kw)),
			patch.object(STOCK_LEDGER_MOD, "validate_negative_qty_in_future_sle", side_effect=validate) as validator,
			patch.object(voucher_fastpath, "find_pairs_with_future_sle", return_value=set()),
			voucher_fastpath.proven_empty_future_sle_fastpath(doc, [("ITEM-1", "WH-1")]) as ctx,
			self.assertRaisesRegex(error, r"Reserved Stock: 1\.0 units of ITEM-1 needed in WH-1"),
		):
			STOCK_LEDGER_MOD.update_qty_in_future_sle(args, False)

		validator.assert_called_once_with(args, False)
		self.assertEqual(ctx.skipped_count, 1)
		update.assert_not_called()

	def test_sre_prefetch_subtracts_transferred_and_consumed_and_skips_stale_snapshot(self):
		captured_sql = []

		def fake_sql(sql, params=None, **kwargs):
			captured_sql.append(sql)
			return [("ITEM-1", "WH-1", 2.0)]

		doc = _sale_doc([{"item_code": "ITEM-1", "warehouse": "WH-1"}])
		with patch.object(voucher_fastpath.frappe.db, "sql", side_effect=fake_sql):
			with voucher_fastpath.voucher_transaction_read_cache(
				doc, locked_pairs=[("ITEM-1", "WH-1")], fresh_snapshot=False
			) as ctx:
				self.assertEqual(ctx.prefetched_sre_pairs, frozenset())
			self.assertEqual(captured_sql, [])

			with voucher_fastpath.voucher_transaction_read_cache(
				doc, locked_pairs=[("ITEM-1", "WH-1")], fresh_snapshot=True
			) as ctx:
				self.assertEqual(ctx.sre_reserved_qty, {("ITEM-1", "WH-1"): 2.0})
			self.assertEqual(len(captured_sql), 1)
			self.assertIn("reserved_qty - delivered_qty - transferred_qty - consumed_qty", captured_sql[0])


if __name__ == "__main__":
	unittest.main()
