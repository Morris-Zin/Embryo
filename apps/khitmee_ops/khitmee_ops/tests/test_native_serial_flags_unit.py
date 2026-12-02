import sys
from collections import defaultdict
from dataclasses import replace
from functools import wraps
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

from test_voucher_fastpath_unit import voucher_fastpath

from khitmee_ops.api import native_serial_flags as flags
from khitmee_ops.api import stock_locks

frappe = voucher_fastpath.frappe


def __generate_request_cache_key(args, kwargs):
	return (args, frozenset(kwargs.items())) if kwargs else args


def request_cache(func):
	@wraps(func)
	def wrapper(*args, **kwargs):
		key = __generate_request_cache_key(args, kwargs)
		memo = frappe.local.request_cache[func]
		try:
			return memo[key]
		except TypeError:
			return func(*args, **kwargs)
		except KeyError:
			value = func(*args, **kwargs)
			memo[key] = value
			return value
	return wrapper


class NativeController:
	def make_bundle_using_old_serial_batch_fields(self):
		results = []
		for row in self.items:
			if row["item_code"]:
				results.append(self.is_serial_batch_item(row["item_code"]))
		return results

	@request_cache
	def is_serial_batch_item(self, item_code):
		if not frappe.local.db.exists("Item", item_code):
			raise LookupError(item_code)
		item = frappe.local.db.get_value("Item", item_code)
		return bool(item.has_serial_no or item.has_batch_no)


class FakeDB:
	db_type = "mariadb"

	def __init__(self):
		self.values = {"A": ("A", 0, 0), "B": ("B", 0, 0)}
		self.value_cache = defaultdict(dict)
		self.transaction_writes = 5
		self.batch_reads = 0
		self.native_reads = []
		self.transaction = ((1, 0),)
		self.thread_id = 100
		self.autocommit = False
		self._conn = SimpleNamespace(thread_id=lambda: self.thread_id, get_autocommit=lambda: self.autocommit)

	def sql(self, query, args=None):
		if args is None:
			return self.transaction
		self.batch_reads += 1
		return tuple(self.values[code] for code in args[0] if code in self.values)

	def execute_query(self):
		pass

	def get_values(self):
		pass

	def exists(self, doctype, item_code):
		self.native_reads.append(("exists", item_code))
		return item_code == doctype or item_code in self.values

	def get_value(self, doctype, item_code):
		self.native_reads.append(("flags", item_code))
		if item_code == doctype:
			return None
		_, serial, batch = self.values[item_code]
		return SimpleNamespace(has_serial_no=serial, has_batch_no=batch)


class CounterSale(voucher_fastpath.CounterSalesInvoiceStatusMixin, NativeController):
	docstatus = 1
	update_stock = 1
	is_return = 0
	set_warehouse = "Shop"
	packed_items = ()

	def __init__(self):
		self.flags = SimpleNamespace(in_insert=True, khitmee_stock_prelocked=True)
		self.items = [{"item_code": code, "warehouse": self.set_warehouse} for code in ("A", "B")]

	def get(self, field):
		return getattr(self, field, None)


class NativeSerialFlagsTests(TestCase):
	def setUp(self):
		self.doc = CounterSale()
		self.db = FakeDB()
		self.cache = defaultdict(dict)
		self.actor = SimpleNamespace(user="sales@example.test")
		self.local = SimpleNamespace(db=self.db, request_cache=self.cache)
		self.conf = {"khitmee_native_serial_flags": 1}
		self.apps = ["frappe", "erpnext", "khitmee_ops"]
		self.ctx = voucher_fastpath.VoucherReadCacheContext(
			active=True, document=self.doc, locked_bin_names={(code, "Shop"): f"BIN-{code}" for code in ("A", "B")},
		)
		self.addCleanup(patch.stopall)
		patch.multiple(frappe, local=self.local, session=self.actor, conf=self.conf,
			flags=SimpleNamespace(in_safe_exec=False, in_render_safe_exec=False),
			get_installed_apps=lambda: self.apps, create=True).start()
		patch.dict(sys.modules, {"erpnext.controllers.stock_controller": SimpleNamespace(StockController=NativeController)}).start()
		self.held = {"registered": True}
		patch.object(stock_locks._TXN_LOCK_STATE, "held", self.held, create=True).start()
		self.ctx.legacy_serial_lock = self.lock_receipt("A", "B")
		patch.object(voucher_fastpath._READ_CACHE_STATE, "context", self.ctx, create=True).start()
		self.caller = NativeController.make_bundle_using_old_serial_batch_fields.__code__
		self.native = super(voucher_fastpath.CounterSalesInvoiceStatusMixin, self.doc).is_serial_batch_item
		self.checker = self.native.__wrapped__
		self.exact_pins = {
			flags._BUNDLE_LOOP_SOURCE: self.caller,
			flags._CHECKER_SOURCE: self.checker.__code__,
			flags._MEMO_WRAPPER_SOURCE: self.native.__func__.__code__,
			flags._MEMO_KEY_SOURCE: self.native.__func__.__globals__["__generate_request_cache_key"].__code__,
			**{digest: getattr(FakeDB, name).__code__ for name, digest in flags._DB_SOURCES.items()},
		}
		patch.object(flags, "_pinned", side_effect=lambda code, digest: code is self.exact_pins.get(digest)).start()

	def prepare(self):
		return flags.prepare_serial_flags(self.doc, self.ctx.legacy_serial_lock, self.ctx.locked_bin_names, self.native, self.caller)

	def lock_receipt(self, *codes):
		return replace(stock_locks._legacy_item_lock_scope(self.held), names=frozenset(codes))

	def test_batch_seeds_only_the_current_key_then_native_memo_owns_it(self):
		state = self.prepare()
		self.assertIsNotNone(state)
		self.assertTrue(state.seed_if_untracked("A", self.caller))
		self.assertEqual(self.cache[self.checker], {(self.doc, "A"): False})
		self.assertIs(self.native("A"), False)
		self.assertTrue(state.seed_if_untracked("B", self.caller))
		self.assertIs(self.native("B"), False)
		self.assertEqual(self.db.batch_reads, 1)
		self.assertEqual(self.db.native_reads, [])

	def test_supported_virtual_path_reaches_native_memo_with_one_batch(self):
		self.assertEqual(self.doc.make_bundle_using_old_serial_batch_fields(), [False, False])
		self.assertEqual(self.db.batch_reads, 1)
		self.assertEqual(self.db.native_reads, [])
		self.assertEqual(len(self.cache[self.checker]), 2)

	def test_tracked_missing_alias_and_ambiguous_values_keep_native_checks(self):
		for row, result in ((('B', 1, 0), True), (('B', 0, 1), True), (('b', 0, 0), False),
						(('B', '0', 0), True), (('B', None, 0), False), (None, LookupError)):
			with self.subTest(row=row):
				self.cache.clear()
				self.db.native_reads.clear()
				self.db.values.pop("B", None)
				if row is not None:
					self.db.values["B"] = row
				state = self.prepare()
				self.assertFalse(state.seed_if_untracked("A", self.caller))
				self.assertIs(self.native("A"), False)
				self.assertFalse(state.seed_if_untracked("B", self.caller))
				if result is LookupError:
					with self.assertRaisesRegex(LookupError, "B"):
						self.native("B")
				else:
					self.assertIs(self.native("B"), result)
				self.assertEqual(self.db.native_reads[:3], [("exists", "A"), ("flags", "A"), ("exists", "B")])

	def test_guard_disables_on_transaction_or_request_boundary(self):
		def overwrite_item():
			self.db.transaction_writes += 1

		def rollback_to_savepoint():
			self.db.value_cache.clear()

		def replace_request_memo_bucket():
			self.cache[self.checker] = {}

		for change in (overwrite_item, rollback_to_savepoint, replace_request_memo_bucket,
					   lambda: setattr(self.actor, "user", "other@example.test"),
					   lambda: setattr(self.local, "db", FakeDB()),
					   lambda: setattr(self.db, "thread_id", 101),
					   lambda: setattr(self.db, "autocommit", True),
					   lambda: setattr(self.db, "get_value", lambda *args: None)):
			with self.subTest(change=change.__name__), patch.dict(vars(self.actor)), patch.dict(vars(self.local)), patch.dict(vars(self.db)):
				self.cache.clear()
				self.ctx.legacy_serial_lock = self.lock_receipt("A", "B")
				state = self.prepare()
				self.assertTrue(state.seed_if_untracked("A", self.caller))
				change()
				self.assertFalse(state.seed_if_untracked("B", self.caller))
				self.assertNotIn((self.doc, "B"), self.cache[self.checker])

	def test_preexisting_native_memo_and_wrong_caller_are_untouched(self):
		self.cache[self.checker][(self.doc, "A")] = True
		self.assertIsNone(self.prepare())
		self.assertIs(self.native("A"), True)
		self.cache.clear()
		self.assertIsNone(flags.prepare_serial_flags(
			self.doc, self.ctx.legacy_serial_lock, self.ctx.locked_bin_names, self.native, self.prepare.__code__,
		))
		state = self.prepare()
		self.assertFalse(state.seed_if_untracked("A", self.prepare.__code__))
		self.assertFalse(state.seed_if_untracked("outside", self.caller))
		self.assertEqual(self.db.batch_reads, 0)

	def test_ineligible_scope_falls_back_before_any_batch(self):
		cases = (
			(self.ctx, {"legacy_serial_lock": None}),
			(self.ctx, {"locked_bin_names": {("B", "Shop"): "BIN-B"}}),
			(self.ctx, {"document": CounterSale()}),
			(self.doc.flags, {"in_insert": False}),
			(self.doc, {"is_return": 1}),
			(self.doc, {"packed_items": [1]}),
			(self.doc, {"items": [{"item_code": "A", "warehouse": "Shop"}] * 2}),
			(self.actor, {"user": "Administrator"}),
			(self.db, {"transaction": ((0, 0),)}),
			(self.db, {"transaction_writes": 0}),
			(frappe, {"get_installed_apps": lambda: [*self.apps, "other"]}),
			(frappe, {"conf": {"khitmee_native_serial_flags": 1, "server_script_enabled": 1}}),
			(frappe, {"conf": {"khitmee_native_serial_flags": 1, "khitmee_stock_lock_protocol": "adr0003"}}),
			(frappe, {"conf": {}}),
		)
		for obj, change in cases:
			with self.subTest(change=change), patch.multiple(obj, **change):
				self.cache.clear()
				self.ctx.serial_flags = None
				self.assertEqual(self.doc.make_bundle_using_old_serial_batch_fields(), [False, False])
				self.assertEqual(self.db.batch_reads, 0)
				self.assertIsNot(self.ctx.serial_flags, True)

	def test_receipt_requires_actual_item_rows_separately_from_bins(self):
		self.ctx.legacy_serial_lock = self.lock_receipt("A")
		self.assertIsNone(self.prepare())
		self.assertEqual(self.doc.make_bundle_using_old_serial_batch_fields(), [False, False])
		self.assertEqual(self.db.batch_reads, 0)
		self.assertEqual(len(self.db.native_reads), 4)

	def test_legacy_locker_receipts_only_physical_rows_and_expires_on_commit(self):
		queries, on_commit, on_rollback = [], [], []
		items = (("A",),)
		bins = (("BIN-A", "A", "Shop"), ("BIN-B", "B", "Shop"))

		def locked_rows(query, args):
			self.assertIn("FOR UPDATE", query)
			queries.append(args)
			return items if "FROM `tabItem`" in query else bins

		held = {"registered": False, "items": set(), "pairs": set()}
		pairs = [("B", "Shop"), ("A", "Shop")]
		with (
			patch.object(stock_locks._TXN_LOCK_STATE, "held", held),
			patch.object(frappe, "db", self.db),
			patch.multiple(self.db, sql=locked_rows, after_commit=SimpleNamespace(add=on_commit.append),
				after_rollback=SimpleNamespace(add=on_rollback.append), create=True),
		):
			original = stock_locks.lock_stock_coordinates(pairs, capture_serial_lock=True)
			reentrant = stock_locks.lock_stock_coordinates(pairs, capture_serial_lock=True)
			receipt = original["legacy_serial_lock"]
			self.assertEqual(receipt.names, {"A"})
			self.assertTrue(receipt.current())
			self.assertNotIn("legacy_serial_lock", reentrant)
			self.assertEqual(queries, [("A", "B"), ("A", "Shop", "B", "Shop")])
			self.assertEqual(on_commit, on_rollback)
			on_commit[0]()
			self.assertFalse(receipt.current())

	def test_reconnect_during_legacy_lock_collection_never_stamps_old_rows(self):
		def locked_rows(query, args):
			if "FROM `tabItem`" in query:
				return (("A",),)
			self.db.thread_id += 1
			return (("BIN-A", "A", "Shop"),)

		held = {"registered": False, "items": set(), "pairs": set()}
		callbacks = SimpleNamespace(add=lambda fn: None)
		with (
			patch.object(stock_locks._TXN_LOCK_STATE, "held", held),
			patch.object(frappe, "db", self.db),
			patch.multiple(self.db, sql=locked_rows, after_commit=callbacks, after_rollback=callbacks, create=True),
		):
			result = stock_locks.lock_stock_coordinates([("A", "Shop")], capture_serial_lock=True)
		self.assertEqual(result["items"], ["A"])
		self.assertEqual(result["bins"][0]["name"], "BIN-A")
		self.assertNotIn("legacy_serial_lock", result)

	def test_doctype_name_is_not_an_ordinary_native_filter(self):
		self.doc.items[1]["item_code"] = "Item"
		self.db.values["Item"] = ("Item", 0, 0)
		self.ctx.locked_bin_names[("Item", "Shop")] = "BIN-Item"
		self.ctx.legacy_serial_lock = self.lock_receipt("A", "Item")
		self.assertIsNone(self.prepare())
		with self.assertRaises(AttributeError):
			self.doc.make_bundle_using_old_serial_batch_fields()
		self.assertEqual(self.db.batch_reads, 0)

	def test_positional_and_keyword_calls_keep_distinct_native_memo_keys(self):
		self.conf.clear()
		self.assertIs(self.doc.is_serial_batch_item("A"), False)
		self.db.values["A"] = ("A", 1, 0)
		self.assertIs(self.doc.is_serial_batch_item(item_code="A"), True)
		self.assertIs(self.doc.is_serial_batch_item("A"), False)
		self.assertEqual(len(self.cache[self.checker]), 2)
