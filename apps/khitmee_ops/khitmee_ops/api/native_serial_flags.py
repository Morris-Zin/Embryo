"""Batch the ordinary-sale serial flag reads behind native class extension points."""

from collections import defaultdict
from functools import lru_cache
from hashlib import sha256
from inspect import getclosurevars, getsource, unwrap

import frappe


_BUNDLE_LOOP_SOURCE = "62c4a9b884fbe415f39d81858924cec720f3e57c610b674e9befb9272a9026be"
_CHECKER_SOURCE = "f788400a34cddf0a038db0a882f744b78dae8bcf092a6f0d164c2d03809e3afb"
_MEMO_WRAPPER_SOURCE = "69e49f61466795759af0dc8b272ed58d4684564df7fd08f24342e8aa851cb0e5"
_MEMO_KEY_SOURCE = "bfe7d0348d5227d09bcaab3e2b16eb7583862a8d33c8b1b4a8165869d8c0baea"
_DB_SOURCES = {
	"sql": "9f48f07c0c91f7db1a5e44f2c7e48b33aeb3cf88bca0458d13d9e3cc8a683d30",
	"execute_query": "9d4ce9adaf11e73dd5cf0023960afa87a4f8c1ea1dd20a84607748b0c6e28288",
	"get_value": "45eb555bd8a87acaf33633a333e8f3f587db1bdd4adc762ea68693bcab9d3137",
	"get_values": "2bdee2fa961bd67375e8a8b1f0c48dc41a402607486a3688ad69df437754933a",
	"exists": "a3c1edcc4fb6d9e1d61e2a8e035dc9699a09bd8d805bc77ea2e978f5a5663f30",
}
_ALLOWED_APPS = {"frappe", "erpnext", "khitmee_ops"}
_TRACKED_ROW_FIELDS = (
	"rm_item_code", "serial_no", "batch_no", "serial_and_batch_bundle", "use_serial_batch_fields",
	"rejected_serial_no", "rejected_serial_and_batch_bundle", "has_serial_no", "has_batch_no",
)


@lru_cache(maxsize=32)
def _pinned(code, expected):
	try:
		return sha256(getsource(code).encode()).hexdigest() == expected
	except (OSError, TypeError):
		return False


def _method_code(method):
	return getattr(getattr(method, "__func__", None), "__code__", None)


class SerialFlags:
	def __init__(self, lock, actor, doc, codes, loop_code, native_checker, request_cache):
		self.lock = lock
		db = self.db = lock.db
		self.actor = actor
		self.doc = doc
		self.codes = codes
		self.code_set = frozenset(codes)
		self.loop_code = loop_code
		self.native_checker = native_checker
		self.request_cache = request_cache
		self.memo = request_cache[native_checker]
		self.db_methods = {name: getattr(db, name) for name in _DB_SOURCES}
		self.writes = db.transaction_writes
		self.ordinary = None

	def _valid(self):
		return (
			self.lock.current()
			and frappe.session.user == self.actor
			and self.db.transaction_writes == self.writes
			and getattr(frappe.local, "request_cache", None) is self.request_cache
			and self.request_cache.get(self.native_checker) is self.memo
			and all(getattr(self.db, name, None) == method for name, method in self.db_methods.items())
			and not frappe.flags.in_safe_exec
			and not frappe.flags.in_render_safe_exec
		)

	def seed_if_untracked(self, code, caller):
		if caller is not self.loop_code or type(code) is not str or code not in self.code_set or not self._valid():
			return False
		key = (self.doc, code)
		try:
			if key in self.memo:
				return False
		except TypeError:
			return False
		if self.ordinary is None:
			# Positive Item row locks fence the fields for later ordinary rows.
			# Read at the first native check, preserving its consistent read
			# view. The exact native loop performs no writes for these rows.
			rows = self.db_methods["sql"](
				"SELECT name, has_serial_no, has_batch_no FROM `tabItem` WHERE name IN %s", (self.codes,),
			)
			found = {
				name for name, serial, batch in rows
				if type(serial) is int and serial == 0 and type(batch) is int and batch == 0
			}
			self.ordinary = len(rows) == len(self.codes) and found == self.code_set
		if not self.ordinary or not self._valid():
			return False
		# Materialize only the key the native wrapper is about to observe.
		# Its subsequent request-local memo semantics remain intact.
		self.memo[key] = False
		return True


def prepare_serial_flags(doc, lock, locked_bins, native, caller):
	from erpnext.controllers.stock_controller import StockController

	loop = StockController.make_bundle_using_old_serial_batch_fields
	wrapper = StockController.is_serial_batch_item
	if (
		caller is not getattr(loop, "__code__", None)
		or getattr(native, "__func__", None) is not wrapper
		or not _pinned(caller, _BUNDLE_LOOP_SOURCE)
		or not _pinned(_method_code(native), _MEMO_WRAPPER_SOURCE)
	):
		return None
	try:
		checker = unwrap(wrapper)
	except ValueError:
		return None
	make_key = wrapper.__globals__.get("__generate_request_cache_key")
	db = getattr(frappe.local, "db", None)
	request_cache = getattr(frappe.local, "request_cache", None)
	actor = frappe.session.user
	warehouse = doc.get("set_warehouse")
	items = doc.get("items") or ()
	coordinates = tuple((row.get("item_code"), row.get("warehouse")) for row in items)
	if not (
		_pinned(getattr(checker, "__code__", None), _CHECKER_SOURCE)
		and _pinned(getattr(make_key, "__code__", None), _MEMO_KEY_SOURCE)
		and getclosurevars(wrapper).nonlocals.get("func") is checker
		and wrapper.__globals__.get("frappe") is frappe and checker.__globals__.get("frappe") is frappe
		and db is lock.db and lock.current()
		and all(_pinned(_method_code(getattr(db, name, None)), digest) for name, digest in _DB_SOURCES.items())
		and type(db.transaction_writes) is int and db.transaction_writes > 0
		and type(request_cache) is defaultdict and request_cache.default_factory is dict
		and not request_cache.get(checker)
		and type(actor) is str and actor not in ("", "Guest", "Administrator")
		and not frappe.flags.in_safe_exec and not frappe.flags.in_render_safe_exec
		and not frappe.conf.get("server_script_enabled") and set(frappe.get_installed_apps()) == _ALLOWED_APPS
		and type(warehouse) is str and warehouse and not doc.get("packed_items")
		and 2 <= len(coordinates) <= 200
		# Frappe treats filters equal to the DocType name as a singleton.
		and all(type(item) is str and item and item != "Item" and item in lock.names
				and location == warehouse and (item, location) in locked_bins for item, location in coordinates)
		and not any(row.get(field) for row in items for field in _TRACKED_ROW_FIELDS)
	):
		return None
	codes = tuple(item for item, _ in coordinates)
	if len(set(codes)) != len(codes) or db.sql("SELECT @@in_transaction, @@autocommit") != ((1, 0),):
		return None
	return SerialFlags(lock, actor, doc, codes, caller, checker, request_cache)
