"""Thread-safe, lock-guarded fast paths for counter vouchers.

1. `proven_empty_future_sle_fastpath`:
   ERPNext's `update_qty_in_future_sle` checks `tabStock Ledger Entry` once per item
   row (200x per counter sale, 400x per 200-item transfer). When a counter sale or
   direct/dispatch transfer already holds deterministic `tabItem` + `tabBin` locks
   for every `(item_code, warehouse)` coordinate, has distinct non-tracked items, and
   chunked `UNION ALL` index-backed queries prove ZERO non-cancelled SLE rows exist
   at or after `posting_datetime` for those locked coordinates, those coordinates
   provably have no future SLEs to repost.

2. `voucher_transaction_read_cache`:
   Strictly thread-local, single-transaction read-only metadata cache around
   `doc.insert()` eliminating repeated identical lookups inside one voucher:
   - `get_accounting_dimensions` (155x-600x -> 1x)
   - `get_checks_for_pl_and_bs_accounts` (one lookup for all GL validations)
   - `is_product_bundle` (50x-200x -> 1 bulk query)
   - Empty `get_product_bundle_items` lookups reuse the same bulk result
   - `get_sre_reserved_qty_for_item_and_warehouse` (100x-400x -> 1 bulk query)
   - `get_pos_profile` (50x-200x -> 1x)
   - `get_or_make_bin` reuses the name of an already locked Bin

Architecture guarantee (F02):
   Every wrapped callable binds its captured `original` directly inside a closure
   marked with `_khitmee_dispatcher = True` and is installed idempotently ONCE
   under a lock. We NEVER clear global original references or uninstall wrappers
   while other threads or lazily-imported caller modules may hold a reference.
   When a thread has no active `threading.local()` context, the closure simply
   delegates directly to `original(*args, **kwargs)`, making `NoneType` crashes,
   `RecursionError`, and lazy-import worker poisoning architecturally impossible.
"""

from collections import defaultdict
from contextlib import contextmanager
import copy
from dataclasses import dataclass, field
import datetime
import importlib
from itertools import islice
import sys
import threading

import frappe
from frappe.utils import cint

from khitmee_ops.api.native_serial_flags import prepare_serial_flags
from khitmee_ops.api.stock_locks import LEGACY_ITEM_LINK_FIELDS, stock_lock_protocol

FUTURE_SLE_UNION_BATCH_SIZE = 50
READ_CACHE_BATCH_SIZE = 500

_DISPATCH_LOCK = threading.Lock()
_THREAD_STATE = threading.local()

_READ_CACHE_LOCK = threading.Lock()
_READ_CACHE_STATE = threading.local()

_ACCOUNTING_DIM_MODULE = "erpnext.accounts.doctype.accounting_dimension.accounting_dimension"
_ACCOUNTING_DIM_CALLERS = (
	_ACCOUNTING_DIM_MODULE,
	"erpnext.accounts.general_ledger",
	"erpnext.controllers.accounts_controller",
	"erpnext.accounts.doctype.sales_invoice.sales_invoice",
	"erpnext.stock.doctype.stock_entry.stock_entry",
	"erpnext.controllers.stock_controller",
)
_ACCOUNTING_CHECK_CALLERS = (
	_ACCOUNTING_DIM_MODULE,
	"erpnext.accounts.general_ledger",
	"erpnext.accounts.doctype.gl_entry.gl_entry",
	"erpnext.accounts.doctype.payment_ledger_entry.payment_ledger_entry",
)
_STOCK_UTILS_MODULE = "erpnext.stock.utils"

_PRODUCT_BUNDLE_MODULE = "erpnext.stock.doctype.packed_item.packed_item"
_PRODUCT_BUNDLE_CALLERS = (
	_PRODUCT_BUNDLE_MODULE,
	"erpnext.stock.get_item_details",
	"erpnext.controllers.selling_controller",
	"erpnext.accounts.doctype.sales_invoice.sales_invoice",
)

_SRE_MODULE = "erpnext.stock.doctype.stock_reservation_entry.stock_reservation_entry"
_SRE_CALLERS = (
	_SRE_MODULE,
	"erpnext.stock.utils",
	"erpnext.stock.stock_ledger",
	"erpnext.stock.doctype.stock_entry.stock_entry",
)

_POS_PROFILE_MODULE = "erpnext.stock.get_item_details"
_POS_PROFILE_CALLERS = (
	_POS_PROFILE_MODULE,
	"erpnext.accounts.doctype.sales_invoice.sales_invoice",
)


def batched(iterable, size):
	iterator = iter(iterable)
	while chunk := tuple(islice(iterator, size)):
		yield chunk


def _normalize_posting_date(value):
	if value is None:
		return ""
	if isinstance(value, datetime.datetime):
		return value.date().strftime("%Y-%m-%d")
	if isinstance(value, datetime.date):
		return value.strftime("%Y-%m-%d")
	text = str(value).strip()
	if not text:
		return ""
	return text[:10] if len(text) >= 10 and text[4:5] == "-" and text[7:8] == "-" else text


def _normalize_posting_time(value):
	if value is None:
		return ""
	if isinstance(value, datetime.timedelta):
		total_us = round(value.total_seconds() * 1_000_000)
		if total_us < 0:
			total_us = 0
		total_s, us = divmod(total_us, 1_000_000)
		hours, rem = divmod(total_s, 3600)
		minutes, seconds = divmod(rem, 60)
		base = f"{hours:02d}:{minutes:02d}:{seconds:02d}"
		return f"{base}.{us:06d}" if us else base
	if isinstance(value, datetime.time):
		base = value.strftime("%H:%M:%S")
		return f"{base}.{value.microsecond:06d}" if value.microsecond else base
	text = str(value).strip()
	if not text:
		return ""
	if "." in text:
		hms, frac = text.split(".", 1)
	else:
		hms, frac = text, ""
	parts = hms.split(":")
	if len(parts) == 2:
		parts.append("00")
	if len(parts) == 3 and all(p.isdigit() for p in parts):
		normalized = f"{int(parts[0]):02d}:{int(parts[1]):02d}:{int(parts[2]):02d}"
		if frac and frac.isdigit():
			frac_trimmed = frac.rstrip("0")
			if frac_trimmed:
				return f"{normalized}.{frac_trimmed.ljust(6, '0')[:6]}"
		return normalized
	return text


def _posting_datetime_str(posting_date, posting_time):
	norm_date = _normalize_posting_date(posting_date)
	norm_time = _normalize_posting_time(posting_time)
	if not norm_date or not norm_time:
		return ""
	return f"{norm_date} {norm_time}"


@dataclass
class FutureSleFastpathContext:
	active: bool
	voucher_type: str = ""
	posting_date: str = ""
	posting_time: str = ""
	doc: object = None
	proven_empty_pairs: frozenset = field(default_factory=frozenset)
	skipped_pairs: set = field(default_factory=set)
	skipped_count: int = 0
	fallback_count: int = 0


@dataclass
class VoucherReadCacheContext:
	active: bool
	document: object = None
	legacy_item_links: object = None
	legacy_serial_lock: object = None
	serial_flags: object = None
	reads: dict = field(default_factory=dict)
	locked_bin_names: dict = field(default_factory=dict)
	schema_fields: dict = field(default_factory=dict)
	schema_matches: dict = field(default_factory=dict)
	prefetched_items: frozenset = field(default_factory=frozenset)
	product_bundles: frozenset = field(default_factory=frozenset)
	extra_product_bundles: dict = field(default_factory=dict)
	prefetched_sre_pairs: frozenset = field(default_factory=frozenset)
	sre_reserved_qty: dict = field(default_factory=dict)
	hits: int = 0
	misses: int = 0


class CounterSalesInvoiceStatusMixin:
	"""Narrow extensions to the native Sales Invoice controller."""

	def is_serial_batch_item(self, *args, **kwargs):
		native = super().is_serial_batch_item
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if (
			len(args) == 1 and not kwargs and ctx is not None and ctx.document is self
			and ctx.legacy_serial_lock and ctx.serial_flags is not False
		):
			caller = sys._getframe(1).f_code
			if caller.co_name == "make_bundle_using_old_serial_batch_fields":
				if ctx.serial_flags is None:
					ctx.serial_flags = False
					if (
						getattr(frappe, "conf", {}).get("khitmee_native_serial_flags") == 1
						and self.flags.in_insert and self.flags.khitmee_stock_prelocked
						and self.docstatus == 1 and self.update_stock and not self.is_return
						and stock_lock_protocol() == "legacy"
					):
						ctx.serial_flags = prepare_serial_flags(
							self, ctx.legacy_serial_lock, ctx.locked_bin_names, native, caller,
						) or False
				if ctx.serial_flags:
					ctx.serial_flags.seed_if_untracked(args[0], caller)
		return native(*args, **kwargs)

	def _validate_links(self):
		validate_links = super()._validate_links
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if ctx is None or ctx.document is not self or ctx.legacy_item_links is None:
			return validate_links()

		from frappe.model.document import Document

		seed = ctx.legacy_item_links
		ctx.legacy_item_links = None
		if getattr(validate_links, "__func__", None) is not Document._validate_links:
			return validate_links()
		with seed.reuse():
			return validate_links()

	def _update_children(self, args, update_modified):
		update_children = super()._update_children
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		join_field = args.get("join_field")
		if (
			ctx is not None
			and ctx.document is self
			and self.docstatus == 1
			and not self.is_return
			and args.get("source_dt") == "Sales Invoice Item"
			and args.get("second_source_dt") == "Delivery Note Item"
			and join_field in ("so_detail", "pick_list_item")
			and args.get("second_join_field") == join_field
		):
			from erpnext.controllers.status_updater import StatusUpdater

			# The stock method queries WHERE link = NULL, then skips its
			# aggregate and write when the source link is absent. Keep the
			# parent percentage and blanket-order work in native update_qty.
			if (
				getattr(update_children, "__func__", None) is StatusUpdater._update_children
				and getattr(self._update_modified, "__func__", None) is StatusUpdater._update_modified
				and all(
					row.get(join_field) is None
					for row in self.get_all_children()
					if row.doctype == args["source_dt"]
				)
			):
				return
		return update_children(args, update_modified)


def _field(obj, name, default=None):
	if hasattr(obj, "get"):
		return obj.get(name, default)
	return getattr(obj, name, default)


def _is_tracked_item_row(row):
	return bool(
		_field(row, "serial_no")
		or _field(row, "batch_no")
		or _field(row, "serial_and_batch_bundle")
		or cint(_field(row, "use_serial_batch_fields", 0))
		or cint(_field(row, "has_serial_no", 0))
		or cint(_field(row, "has_batch_no", 0))
	)


def _extract_eligible_pairs(doc, locked_pairs):
	"""Validate all preconditions and return required `(item_code, warehouse)` pairs, or None."""
	if doc is None or not locked_pairs:
		return None

	doctype = str(_field(doc, "doctype", "") or "")
	if doctype == "Sales Invoice":
		if not cint(_field(doc, "update_stock", 0)):
			return None
	elif doctype == "Stock Entry":
		if str(_field(doc, "purpose", "") or "") != "Material Transfer":
			return None
	else:
		return None

	if (
		cint(_field(doc, "is_return", 0))
		or cint(_field(doc, "is_debit_note", 0))
		or cint(_field(doc, "docstatus", 0)) == 2
		or str(_field(doc, "is_opening", "") or "") == "Yes"
		or bool(_field(doc, "packed_items"))
	):
		return None

	posting_date = _normalize_posting_date(_field(doc, "posting_date", ""))
	posting_time = _normalize_posting_time(_field(doc, "posting_time", ""))
	if not posting_date or not posting_time:
		return None

	items = _field(doc, "items") or []
	if not items:
		return None

	locked_set = {
		(str(item_code or "").strip(), str(warehouse or "").strip())
		for item_code, warehouse in locked_pairs
	}

	seen_item_codes = set()
	required_pairs = set()
	default_wh = str(_field(doc, "set_warehouse", "") or "").strip()
	default_from = str(_field(doc, "from_warehouse", "") or "").strip()
	default_to = str(_field(doc, "to_warehouse", "") or "").strip()

	for row in items:
		if _is_tracked_item_row(row):
			return None
		item_code = str(_field(row, "item_code", "") or "").strip()
		if not item_code or item_code in seen_item_codes:
			return None
		seen_item_codes.add(item_code)

		if doctype == "Sales Invoice":
			warehouse = str(_field(row, "warehouse", "") or default_wh).strip()
			if not warehouse:
				return None
			pair = (item_code, warehouse)
			if pair not in locked_set:
				return None
			required_pairs.add(pair)
		else:
			s_wh = str(_field(row, "s_warehouse", "") or default_from).strip()
			t_wh = str(_field(row, "t_warehouse", "") or default_to).strip()
			if not s_wh or not t_wh or s_wh == t_wh:
				return None
			for wh in (s_wh, t_wh):
				pair = (item_code, wh)
				if pair not in locked_set:
					return None
				required_pairs.add(pair)

	return required_pairs


def find_pairs_with_future_sle(pairs, posting_date, posting_time):
	"""Return the subset of `(item_code, warehouse)` pairs with any SLE at or after `posting_datetime`.

	Uses chunked parenthesized `UNION ALL` branches with `FORCE INDEX` on
	`item_code_warehouse_posting_datetime_creation_index` + `LIMIT 1` per pair so
	MariaDB performs O(1) index probes instead of a full table scan.
	"""
	ordered = sorted(set(pairs or ()))
	if not ordered:
		return set()

	posting_dt = _posting_datetime_str(posting_date, posting_time)
	if not posting_dt:
		return set(ordered)

	branch_sql = (
		"(SELECT %s AS item_code, %s AS warehouse "
		"FROM `tabStock Ledger Entry` "
		"FORCE INDEX (`item_code_warehouse_posting_datetime_creation_index`) "
		"WHERE item_code = %s AND warehouse = %s AND posting_datetime >= %s AND is_cancelled = 0 "
		"LIMIT 1)"
	)

	dirty = set()
	for chunk in batched(ordered, FUTURE_SLE_UNION_BATCH_SIZE):
		sql = "\nUNION ALL\n".join([branch_sql] * len(chunk))
		params = []
		for item_code, warehouse in chunk:
			params.extend([item_code, warehouse, item_code, warehouse, posting_dt])
		rows = frappe.db.sql(sql, tuple(params))
		for row in rows or ():
			if hasattr(row, "get"):
				dirty.add((str(row.get("item_code") or ""), str(row.get("warehouse") or "")))
			else:
				dirty.add((str(row[0] or ""), str(row[1] or "")))
	return dirty


def _should_skip_future_sle_update(ctx, args, allow_negative_stock=False, via_landed_cost_voucher=False):
	if ctx is None or not ctx.active or via_landed_cost_voucher or allow_negative_stock or not args:
		return False
	if cint(_field(args, "is_cancelled", 0)):
		return False
	if _is_tracked_item_row(args):
		return False
	if str(_field(args, "voucher_type", "") or "") != ctx.voucher_type:
		return False

	doc_name = getattr(ctx.doc, "name", None) if ctx.doc is not None else None
	voucher_no = _field(args, "voucher_no")
	if doc_name and voucher_no and str(voucher_no) != str(doc_name):
		return False

	if (
		_normalize_posting_date(_field(args, "posting_date", "")) != ctx.posting_date
		or _normalize_posting_time(_field(args, "posting_time", "")) != ctx.posting_time
	):
		return False

	pair = (
		str(_field(args, "item_code", "") or "").strip(),
		str(_field(args, "warehouse", "") or "").strip(),
	)
	if pair not in ctx.proven_empty_pairs or pair in ctx.skipped_pairs:
		return False

	ctx.skipped_pairs.add(pair)
	ctx.skipped_count += 1
	return True


def _make_future_sle_dispatcher(original, stock_ledger):
	def _dispatch_update_qty_in_future_sle(*call_args, **call_kwargs):
		ctx = getattr(_THREAD_STATE, "context", None)
		sle_args = call_args[0] if call_args else call_kwargs.get("args")
		allow_neg = bool(call_kwargs.get("allow_negative_stock", False))
		if len(call_args) >= 2 and bool(call_args[1]):
			allow_neg = True
		via_lcv = bool(call_kwargs.get("via_landed_cost_voucher", False))
		if len(call_args) >= 3 and bool(call_args[2]):
			via_lcv = True
		if _should_skip_future_sle_update(
			ctx,
			sle_args,
			allow_negative_stock=allow_neg,
			via_landed_cost_voucher=via_lcv,
		):
			# ERPNext also validates reservations against the current balance,
			# even when its future-row UPDATE would affect zero rows.
			sle_args["posting_datetime"] = stock_ledger.get_combine_datetime(
				sle_args["posting_date"], sle_args["posting_time"]
			)
			return stock_ledger.validate_negative_qty_in_future_sle(sle_args, allow_neg)

		if ctx is not None and ctx.active:
			ctx.fallback_count += 1

		return original(*call_args, **call_kwargs)

	_dispatch_update_qty_in_future_sle._khitmee_dispatcher = True
	_dispatch_update_qty_in_future_sle._khitmee_original = original
	return _dispatch_update_qty_in_future_sle


def _try_import(module_name):
	if module_name in sys.modules:
		return sys.modules[module_name]
	try:
		return importlib.import_module(module_name)
	except ImportError:
		return None


def _ensure_future_sle_dispatcher_installed(stock_ledger_module):
	with _DISPATCH_LOCK:
		current = getattr(stock_ledger_module, "update_qty_in_future_sle", None)
		if current is None or getattr(current, "_khitmee_dispatcher", False):
			return
		stock_ledger_module.update_qty_in_future_sle = _make_future_sle_dispatcher(current, stock_ledger_module)


@contextmanager
def proven_empty_future_sle_fastpath(doc, locked_pairs, *, enabled=True):
	"""Thread-local context manager enabling proven-empty future-SLE skip for one locked voucher."""
	if not enabled:
		yield FutureSleFastpathContext(active=False)
		return

	required_pairs = _extract_eligible_pairs(doc, locked_pairs)
	if not required_pairs:
		yield FutureSleFastpathContext(active=False)
		return

	stock_ledger_module = _try_import("erpnext.stock.stock_ledger")
	if stock_ledger_module is None or not all(
		callable(getattr(stock_ledger_module, name, None))
		for name in ("update_qty_in_future_sle", "get_combine_datetime", "validate_negative_qty_in_future_sle")
	):
		yield FutureSleFastpathContext(active=False)
		return

	posting_date = _normalize_posting_date(_field(doc, "posting_date", ""))
	posting_time = _normalize_posting_time(_field(doc, "posting_time", ""))
	dirty_pairs = find_pairs_with_future_sle(required_pairs, posting_date, posting_time)
	proven_empty = frozenset(required_pairs - dirty_pairs)
	if not proven_empty:
		yield FutureSleFastpathContext(active=False)
		return

	ctx = FutureSleFastpathContext(
		active=True,
		voucher_type=str(_field(doc, "doctype", "") or ""),
		posting_date=posting_date,
		posting_time=posting_time,
		doc=doc,
		proven_empty_pairs=proven_empty,
	)

	_ensure_future_sle_dispatcher_installed(stock_ledger_module)
	prev_ctx = getattr(_THREAD_STATE, "context", None)
	_THREAD_STATE.context = ctx
	try:
		yield ctx
	finally:
		_THREAD_STATE.context = prev_ctx


# ---------------------------------------------------------------------------
# Thread-local single-transaction read-metadata cache
# ---------------------------------------------------------------------------


def _freeze_key_part(value):
	if isinstance(value, dict):
		return tuple((k, _freeze_key_part(v)) for k, v in sorted(value.items()))
	if isinstance(value, list | tuple):
		return tuple(_freeze_key_part(v) for v in value)
	if isinstance(value, set | frozenset):
		return tuple(sorted(_freeze_key_part(v) for v in value))
	return value


def _safe_cache_key(args, kwargs):
	try:
		key = (_freeze_key_part(args), _freeze_key_part(kwargs))
		hash(key)
		return key
	except TypeError:
		return None


def _prefetch_product_bundles(item_codes):
	ordered = sorted({str(code or "").strip() for code in (item_codes or ()) if str(code or "").strip()})
	if not ordered:
		return frozenset(), frozenset()
	bundles = set()
	try:
		for chunk in batched(ordered, READ_CACHE_BATCH_SIZE):
			requested_codes = " UNION ALL ".join(["SELECT %s AS item_code"] * len(chunk))
			rows = frappe.db.sql(
				f"""
				SELECT requested.item_code
				FROM ({requested_codes}) AS requested
				JOIN `tabProduct Bundle` AS bundle
					ON bundle.new_item_code = requested.item_code AND bundle.disabled = 0
				""",
				tuple(chunk),
			)
			for row in rows or ():
				code = row.get("item_code") if hasattr(row, "get") else row[0]
				if code:
					bundles.add(str(code))
	except Exception:
		return frozenset(), frozenset()
	return frozenset(ordered), frozenset(bundles)


def _prefetch_sre_reserved_qty(locked_pairs):
	ordered = sorted(
		{
			(str(item_code or "").strip(), str(warehouse or "").strip())
			for item_code, warehouse in (locked_pairs or ())
			if str(item_code or "").strip() and str(warehouse or "").strip()
		}
	)
	if not ordered:
		return frozenset(), {}
	reserved = {}
	try:
		for chunk in batched(ordered, READ_CACHE_BATCH_SIZE):
			placeholders = ", ".join(["(%s, %s)"] * len(chunk))
			params = []
			for item_code, warehouse in chunk:
				params.append(item_code)
				params.append(warehouse)
			rows = frappe.db.sql(
				f"""
				SELECT item_code, warehouse, SUM(reserved_qty - delivered_qty) AS reserved_qty
				FROM `tabStock Reservation Entry`
				WHERE docstatus = 1
					AND status NOT IN ('Delivered', 'Cancelled')
					AND (item_code, warehouse) IN ({placeholders})
				GROUP BY item_code, warehouse
				""",
				tuple(params),
			)
			for row in rows or ():
				if hasattr(row, "get"):
					pair = (str(row.get("item_code") or ""), str(row.get("warehouse") or ""))
					qty = float(row.get("reserved_qty") or 0.0)
				else:
					pair = (str(row[0] or ""), str(row[1] or ""))
					qty = float(row[2] or 0.0)
				reserved[pair] = qty
	except Exception:
		return frozenset(), {}
	return frozenset(ordered), reserved


def _make_read_dispatcher(original):
	def _dispatch_read(*args, **kwargs):
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if ctx is None or not ctx.active:
			return original(*args, **kwargs)

		key = _safe_cache_key(args, kwargs)
		if key is None:
			ctx.misses += 1
			return original(*args, **kwargs)
		key = (original, key)
		if key in ctx.reads:
			ctx.hits += 1
			return copy.deepcopy(ctx.reads[key])

		ctx.misses += 1
		result = original(*args, **kwargs)
		ctx.reads[key] = copy.deepcopy(result)
		return result

	_dispatch_read._khitmee_dispatcher = True
	_dispatch_read._khitmee_original = original
	return _dispatch_read


def _make_product_bundle_dispatcher(original):
	def _dispatch_is_product_bundle(*args, **kwargs):
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if ctx is None or not ctx.active:
			return original(*args, **kwargs)

		if len(args) == 1 and not kwargs:
			item_code = args[0]
		elif not args and set(kwargs) == {"item_code"}:
			item_code = kwargs["item_code"]
		else:
			ctx.misses += 1
			return original(*args, **kwargs)

		if not item_code:
			return original(*args, **kwargs)

		code = str(item_code).strip()
		if code in ctx.prefetched_items:
			ctx.hits += 1
			return code in ctx.product_bundles
		if code in ctx.extra_product_bundles:
			ctx.hits += 1
			return ctx.extra_product_bundles[code]

		ctx.misses += 1
		result = bool(original(*args, **kwargs))
		ctx.extra_product_bundles[code] = result
		return result

	_dispatch_is_product_bundle._khitmee_dispatcher = True
	_dispatch_is_product_bundle._khitmee_original = original
	return _dispatch_is_product_bundle


def _make_bundle_items_dispatcher(original):
	def _dispatch_get_product_bundle_items(item_code):
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if ctx is not None and ctx.active and isinstance(item_code, str):
			# Both upstream lookups filter enabled bundles by new_item_code.
			# Only a proven absence determines the component lookup result.
			if item_code in ctx.prefetched_items and item_code not in ctx.product_bundles:
				ctx.hits += 1
				return []
			ctx.misses += 1
		return original(item_code)

	_dispatch_get_product_bundle_items._khitmee_dispatcher = True
	_dispatch_get_product_bundle_items._khitmee_original = original
	return _dispatch_get_product_bundle_items


def _make_sre_reserved_qty_dispatcher(original):
	def _dispatch_get_sre_reserved_qty(*args, **kwargs):
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if ctx is None or not ctx.active:
			return original(*args, **kwargs)

		if len(args) == 2 and not kwargs:
			item_code, warehouse = args[0], args[1]
		elif len(args) == 1 and set(kwargs) == {"warehouse"}:
			item_code, warehouse = args[0], kwargs["warehouse"]
		elif not args and set(kwargs) == {"item_code", "warehouse"}:
			item_code, warehouse = kwargs["item_code"], kwargs["warehouse"]
		else:
			ctx.misses += 1
			return original(*args, **kwargs)

		if not item_code or not warehouse:
			return original(*args, **kwargs)

		pair = (str(item_code).strip(), str(warehouse).strip())
		if pair in ctx.prefetched_sre_pairs:
			ctx.hits += 1
			return float(ctx.sre_reserved_qty.get(pair, 0.0))

		ctx.misses += 1
		return original(*args, **kwargs)

	_dispatch_get_sre_reserved_qty._khitmee_dispatcher = True
	_dispatch_get_sre_reserved_qty._khitmee_original = original
	return _dispatch_get_sre_reserved_qty


def _make_get_or_make_bin_dispatcher(original):
	def _dispatch_get_or_make_bin(item_code, warehouse):
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if ctx is not None and ctx.active and isinstance(item_code, str) and isinstance(warehouse, str):
			if name := ctx.locked_bin_names.get((item_code, warehouse)):
				ctx.hits += 1
				return name
			ctx.misses += 1
		return original(item_code, warehouse)

	_dispatch_get_or_make_bin._khitmee_dispatcher = True
	_dispatch_get_or_make_bin._khitmee_original = original
	return _dispatch_get_or_make_bin


def _schema_filter_value(value):
	kind = type(value)
	if kind in (list, tuple):
		return kind, tuple(_schema_filter_value(part) for part in value)
	if kind in (str, int, bool, type(None)):
		return kind, value
	raise TypeError


def _make_schema_filter_dispatcher(original):
	def _dispatch_schema_filter(data, filters, limit=None):
		ctx = getattr(_READ_CACHE_STATE, "context", None)
		if ctx is None or id(data) not in ctx.schema_fields or type(filters) is not dict:
			return original(data, filters, limit)
		try:
			key = (
				id(data),
				tuple((field, _schema_filter_value(value)) for field, value in filters.items()),
				_schema_filter_value(limit),
			)
		except TypeError:
			return original(data, filters, limit)
		if key not in ctx.schema_matches:
			# Keep Frappe's operators, ordering and limit semantics.
			ctx.schema_matches[key] = tuple(original(data, filters, limit))
		return list(ctx.schema_matches[key])

	_dispatch_schema_filter._khitmee_dispatcher = True
	return _dispatch_schema_filter


def _prepare_schema_filter_cache():
	from frappe.model import document

	with _READ_CACHE_LOCK:
		if not getattr(document._filter, "_khitmee_dispatcher", False):
			document._filter = _make_schema_filter_dispatcher(document._filter)

	schemas = ("Sales Invoice Item", "Stock Ledger Entry", "GL Entry", "Payment Ledger Entry")
	fields = (frappe.get_meta(doctype).fields for doctype in schemas)
	return {id(rows): rows for rows in fields}


@contextmanager
def _cache_item_link_projection(items, rows, fields):
	created = []
	try:
		for row in rows:
			values = items[row[0]]
			if fields not in values:
				result = [frappe._dict(zip(fields, row, strict=True))]
				values[fields] = result
				created.append((values, result))
		yield
	finally:
		for values, result in created:
			if values.get(fields) is result:
				del values[fields]


@contextmanager
def cache_locked_item_links(item_link_rows):
	"""Seed ADR 0003's existing positive, transaction-local SLE Link cache."""
	cache = getattr(frappe.db, "value_cache", None)
	if not item_link_rows or not isinstance(cache, defaultdict):
		yield
		return
	with _cache_item_link_projection(cache["Item"], item_link_rows, ("name", "has_batch_no", "has_serial_no")):
		yield


@dataclass(frozen=True)
class LegacyItemLinkSeed:
	db: object
	items: object
	writes: int
	rows: tuple

	@classmethod
	def capture(cls, rows):
		db = frappe.db
		cache = getattr(db, "value_cache", None)
		writes = getattr(db, "transaction_writes", None)
		if rows and isinstance(cache, defaultdict) and isinstance(writes, int) and writes > 0:
			return cls(db, cache["Item"], writes, tuple(rows))
		return None

	@contextmanager
	def reuse(self):
		db = frappe.db
		# The locked read precedes the first snapshot read. Any subsequent
		# write, even one from raw SQL, may have changed Item visibility.
		# Native document edits and rollback (including savepoints) also
		# detach this bucket. Never re-seed on a later validation pass.
		if (
			db is not self.db
			or db.transaction_writes != self.writes
			or db.value_cache.get("Item") is not self.items
		):
			yield
			return
		with _cache_item_link_projection(self.items, self.rows, LEGACY_ITEM_LINK_FIELDS):
			yield


_READ_CACHE_TARGETS = (
	(
		"get_accounting_dimensions",
		_ACCOUNTING_DIM_MODULE,
		_ACCOUNTING_DIM_CALLERS,
		_make_read_dispatcher,
	),
	(
		"get_checks_for_pl_and_bs_accounts",
		_ACCOUNTING_DIM_MODULE,
		_ACCOUNTING_CHECK_CALLERS,
		_make_read_dispatcher,
	),
	(
		"get_or_make_bin",
		_STOCK_UTILS_MODULE,
		(_STOCK_UTILS_MODULE, "erpnext.stock.stock_ledger"),
		_make_get_or_make_bin_dispatcher,
	),
	(
		"is_product_bundle",
		_PRODUCT_BUNDLE_MODULE,
		_PRODUCT_BUNDLE_CALLERS,
		_make_product_bundle_dispatcher,
	),
	(
		"get_product_bundle_items",
		_PRODUCT_BUNDLE_MODULE,
		(_PRODUCT_BUNDLE_MODULE,),
		_make_bundle_items_dispatcher,
	),
	(
		"get_sre_reserved_qty_for_item_and_warehouse",
		_SRE_MODULE,
		_SRE_CALLERS,
		_make_sre_reserved_qty_dispatcher,
	),
	(
		"get_pos_profile",
		_POS_PROFILE_MODULE,
		_POS_PROFILE_CALLERS,
		_make_read_dispatcher,
	),
)


def _ensure_read_cache_dispatchers_installed():
	with _READ_CACHE_LOCK:
		for attr_name, canonical_mod_name, caller_mod_names, factory in _READ_CACHE_TARGETS:
			canonical_mod = _try_import(canonical_mod_name)
			if canonical_mod is None or not hasattr(canonical_mod, attr_name):
				continue
			current = getattr(canonical_mod, attr_name)
			if getattr(current, "_khitmee_dispatcher", False):
				dispatcher = current
				original = getattr(current, "_khitmee_original", None)
			else:
				original = current
				dispatcher = factory(original)
				setattr(canonical_mod, attr_name, dispatcher)

			for mod_name in caller_mod_names:
				if mod_name == canonical_mod_name:
					continue
				mod = sys.modules.get(mod_name)
				if mod is not None and getattr(mod, attr_name, None) is original:
					setattr(mod, attr_name, dispatcher)


@contextmanager
def voucher_transaction_read_cache(
	doc=None, *, item_codes=None, locked_pairs=None, locked_bins=(), enabled=True, fresh_snapshot=True,
	legacy_item_links=None, legacy_serial_lock=None,
):
	"""Thread-local single-transaction read-metadata cache around voucher `doc.insert()`."""
	if not enabled:
		yield VoucherReadCacheContext(active=False)
		return

	doctype = str(_field(doc, "doctype", "") or "") if doc is not None else ""
	prefetched_items, product_bundles = (
		_prefetch_product_bundles(item_codes)
		if (fresh_snapshot and item_codes and doctype != "Stock Entry")
		else (frozenset(), frozenset())
	)
	prefetched_sre_pairs, sre_reserved_qty = (
		_prefetch_sre_reserved_qty(locked_pairs) if locked_pairs else (frozenset(), {})
	)

	ctx = VoucherReadCacheContext(
		active=True,
		document=doc,
		legacy_item_links=legacy_item_links,
		legacy_serial_lock=legacy_serial_lock if fresh_snapshot else None,
		schema_fields=(
			_prepare_schema_filter_cache()
			if doctype == "Sales Invoice" and fresh_snapshot and callable(getattr(frappe, "get_meta", None))
			else {}
		),
		# ERPNext enforces a unique (item_code, warehouse) Bin and this
		# transaction owns each prefetched row lock until commit.
		locked_bin_names={
			(row["item_code"], row["warehouse"]): row["name"] for row in locked_bins
		} if fresh_snapshot else {},
		prefetched_items=prefetched_items,
		product_bundles=product_bundles,
		prefetched_sre_pairs=prefetched_sre_pairs,
		sre_reserved_qty=sre_reserved_qty,
	)

	_ensure_read_cache_dispatchers_installed()
	prev_ctx = getattr(_READ_CACHE_STATE, "context", None)
	_READ_CACHE_STATE.context = ctx
	try:
		yield ctx
	finally:
		_READ_CACHE_STATE.context = prev_ctx
