import re
import sys
import threading
import time
from array import array
from bisect import bisect_right
from functools import lru_cache
from itertools import islice

import frappe
from frappe import _, utils
from frappe.utils import cint

try:
	from erpnext.stock.doctype.item.item_search import fold_text, get_item_search_candidates
except ImportError:  # pragma: no cover - offline unit tests exercise the pure-Python fallback
	get_item_search_candidates = None

	def fold_text(text):
		return str(text or "").casefold()

from khitmee_ops.api import edge_bridge
from khitmee_ops.api.payloads import public_item_row

# Strict allowlist of public searchable Item fields. Supplier, valuation, purchase-rate
# and any other sensitive fields configured in Item.search_fields can never influence
# or leak into counter search results.
PUBLIC_SEARCHABLE_ITEM_FIELDS = ("name", "item_code", "item_name", "item_group", "brand")
PREFIX_SEARCHABLE_ITEM_FIELDS = ("name", "item_name", "item_group", "brand")
CUSTOMER_PAGE_LENGTH = 50
ITEM_SEARCH_VERSION_KEY = "khitmee_ops:item_search_version"
_ITEM_CATALOG_CACHE = {}
_ITEM_CATALOG_LOCK = threading.Lock()
_BLOCK_ROWS = 32
_TRIGRAM_BUCKETS = 4096
_TRIGRAM = re.compile("...", re.DOTALL)
_SEPARATOR_CANDIDATES = ("\x1f", "\x1e", "\x1d", "\x1c", "\ufdd0", "\ufdd1")


def _require_counter_user():
	if frappe.session.user == "Guest":
		frappe.throw(_("Please log in to use the counter."), frappe.PermissionError)
	frappe.has_permission("Item", ptype="read", throw=True)


def _validate_warehouse(warehouse):
	if not warehouse:
		frappe.throw(_("Warehouse is required"))
	if not frappe.get_cached_value("Warehouse", warehouse, "name"):
		frappe.throw(_("Warehouse {0} does not exist").format(warehouse))
	frappe.has_permission("Warehouse", ptype="read", doc=warehouse, throw=True)
	return warehouse


def _validate_price_list(price_list):
	if not price_list:
		frappe.throw(_("Price List is required"))
	row = frappe.get_cached_value("Price List", price_list, ["selling", "enabled"], as_dict=True)
	if not row or not row.selling or not row.enabled:
		frappe.throw(_("Price List {0} is not an enabled selling price list").format(price_list))
	frappe.has_permission("Price List", ptype="read", doc=price_list, throw=True)
	return price_list


def _escape_like(value):
	"""Escape a value for a MariaDB LIKE pattern using '!' as the escape character."""
	return str(value or "").replace("!", "!!").replace("%", "!%").replace("_", "!_")


def _cache_client():
	cache = getattr(frappe, "cache", None)
	if callable(cache) and not hasattr(cache, "get_value"):
		return cache()
	return cache


def _cache_get_value(cache, key):
	if hasattr(cache, "get_value"):
		return cache.get_value(key)
	if hasattr(cache, "get"):
		return cache.get(key)
	return None


def _cache_set_value(cache, key, value):
	if hasattr(cache, "set_value"):
		cache.set_value(key, value)
	elif hasattr(cache, "set"):
		cache.set(key, value)


def _raw_cache_key(cache, key):
	try:
		return cache.make_key(key) if cache is not None and hasattr(cache, "make_key") else key
	except Exception:
		return key


def _decode_cache_value(value):
	if isinstance(value, bytes):
		return value.decode()
	return value


def _raw_cache_get(cache, key):
	if cache is None or not hasattr(cache, "get"):
		return None
	try:
		return _decode_cache_value(cache.get(_raw_cache_key(cache, key)))
	except Exception:
		return None


def _seed_raw_item_search_version(cache):
	"""Seed a missing raw Redis version with a non-reusable timestamp value."""
	raw_key = _raw_cache_key(cache, ITEM_SEARCH_VERSION_KEY)
	seed = time.time_ns()
	try:
		cache.set(raw_key, seed, nx=True)
	except TypeError:
		if cache.get(raw_key) is None:
			cache.set(raw_key, seed)
	return raw_key, seed


def _bump_item_search_version():
	cache = _cache_client()

	if cache is not None and all(hasattr(cache, attr) for attr in ("get", "set", "incr")):
		try:
			raw_key, _seed = _seed_raw_item_search_version(cache)
			cache.incr(raw_key)
			return
		except Exception:
			try:
				raw_key = _raw_cache_key(cache, ITEM_SEARCH_VERSION_KEY)
				cache.set(raw_key, time.time_ns())
				return
			except Exception:
				pass

	try:
		current = _cache_get_value(cache, ITEM_SEARCH_VERSION_KEY) or "1"
		next_version = cint(current) + 1
	except Exception:
		next_version = 2
	_cache_set_value(cache, ITEM_SEARCH_VERSION_KEY, str(next_version))


def _bump_item_search_version_safely():
	try:
		_bump_item_search_version()
	except Exception:
		pass


def invalidate_item_search_cache(doc=None, method=None, *args, **kwargs):
	"""Defer the shared catalog version bump until the Item write commits."""
	after_commit = getattr(getattr(frappe, "db", None), "after_commit", None)
	if hasattr(after_commit, "add"):
		after_commit.add(_bump_item_search_version_safely)
	else:
		_bump_item_search_version_safely()


def _item_search_version():
	cache = _cache_client()
	if cache is not None and all(hasattr(cache, attr) for attr in ("get", "set")):
		raw_version = _raw_cache_get(cache, ITEM_SEARCH_VERSION_KEY)
		if raw_version is not None:
			return str(raw_version)
		try:
			_raw_key, seed = _seed_raw_item_search_version(cache)
			return str(_raw_cache_get(cache, ITEM_SEARCH_VERSION_KEY) or seed)
		except Exception:
			pass
	else:
		raw_version = _raw_cache_get(cache, ITEM_SEARCH_VERSION_KEY)
		if raw_version is not None:
			return str(raw_version)
	return str(_cache_get_value(cache, ITEM_SEARCH_VERSION_KEY) or "1")


def _current_site():
	local = getattr(frappe, "local", None)
	return getattr(local, "site", None) or getattr(frappe, "site", "") or ""


def _fold_search_text(value):
	text = str(value or "")
	if text.isascii():
		return text.casefold()
	try:
		return str(fold_text(text)).casefold()
	except Exception:
		return text.casefold()


def _load_item_catalog_rows():
	item_rows = frappe.db.sql(
		"""
		SELECT
			item.name,
			item.item_code,
			item.item_name,
			item.stock_uom,
			item.item_group,
			item.brand
		FROM `tabItem` AS item
		WHERE item.disabled = 0 AND item.has_variants = 0
		ORDER BY item.name
		""",
		as_dict=False,
	)
	barcode_rows = frappe.db.sql(
		"""
		SELECT barcode.parent, barcode.barcode
		FROM `tabItem Barcode` AS barcode
		INNER JOIN `tabItem` AS item ON item.name = barcode.parent
		WHERE barcode.parentfield = 'barcodes'
			AND item.disabled = 0 AND item.has_variants = 0
		ORDER BY barcode.parent, barcode.barcode
		""",
		as_dict=True,
	)
	barcodes_by_item = {}
	for barcode_row in barcode_rows:
		parent = str(barcode_row.get("parent") or "")
		barcode = str(barcode_row.get("barcode") or "")
		if parent and barcode:
			barcodes_by_item.setdefault(parent, []).append(barcode)

	rows = []
	for source_row in item_rows:
		values = tuple(source_row or ())
		values = values + (None,) * (6 - len(values))
		name = str(values[0] or values[1] or "")
		barcodes = barcodes_by_item.get(name, [])
		rows.append((
			*values[:6],
			barcodes[0] if barcodes else "",
			" ".join(barcodes),
			tuple(barcodes),
		))
	return rows


def _catalog_row_values(source_row):
	if hasattr(source_row, "get"):
		return tuple(source_row.get(fieldname) for fieldname in (
			"name", "item_code", "item_name", "stock_uom", "item_group", "brand", "barcode", "barcode_text"
		)) + (source_row.get("barcodes"),)
	values = tuple(source_row or ())
	if len(values) < 9:
		values = values + (None,) * (9 - len(values))
	return values[:9]


def _build_item_catalog(rows):
	fold_cache = {}

	def fold_field(value):
		text = str(value or "")
		if text not in fold_cache:
			folded = _fold_search_text(text)
			if folded == text:
				folded = sys.intern(text)
			fold_cache[text] = folded
		return fold_cache[text]

	item_tuples = []
	prepared = []
	exact_barcode_map = {}
	for source_row in rows or []:
		name_value, item_code, item_name, stock_uom, item_group, brand, barcode, barcode_text, barcode_values = _catalog_row_values(source_row)
		name = str(name_value or item_code or "")
		if not name:
			continue

		item_code = str(item_code or name)
		item_name = str(item_name or "")
		stock_uom = str(stock_uom or "")
		item_group = str(item_group or "")
		brand = str(brand or "")
		barcode = str(barcode or "")
		barcode_text = str(barcode_text or "")

		barcodes = [str(value or "") for value in (barcode_values or ()) if str(value or "")]
		if barcode and barcode not in barcodes:
			barcodes.insert(0, barcode)
		if not barcode and barcodes:
			barcode = barcodes[0]
		for barcode_value in barcodes:
			folded_barcode = fold_field(barcode_value)
			if folded_barcode and folded_barcode not in exact_barcode_map:
				exact_barcode_map[folded_barcode] = name

		f_name = fold_field(name)
		f_item_code = fold_field(item_code)
		f_item_name = fold_field(item_name)
		f_item_group = fold_field(item_group)
		f_brand = fold_field(brand)
		f_barcode_text = fold_field(barcode_text)
		prefix_folded = (f_name, f_item_name, f_item_group, f_brand)
		search_folded = (f_name, f_item_code, f_item_name, f_item_group, f_brand, f_barcode_text)

		item_tuples.append((name, item_name, stock_uom, barcode))
		prepared.append((name, prefix_folded, search_folded))

	sep = None
	for candidate in _SEPARATOR_CANDIDATES:
		if not any(
			candidate in folded
			for _name, _prefix_folded, search_folded in prepared
			for folded in search_folded
		):
			sep = candidate
			break

	names = [item[0] for item in item_tuples]
	catalog = {
		"names": names,
		"index_by_name": {name: index for index, name in enumerate(names)},
		"item_tuples": item_tuples,
		"exact_barcode_map": exact_barcode_map,
		"sep": sep,
		"search_blob": None,
		"search_starts": array("q"),
		"prefix_blob": None,
		"prefix_starts": array("q"),
		"fallback_entries": [],
	}

	if sep is None:
		catalog["fallback_entries"] = prepared
		return _with_rank_cache(catalog)

	search_parts = []
	prefix_parts = []
	search_starts = array("q")
	prefix_starts = array("q")
	search_offset = 0
	prefix_offset = 0
	for _name, prefix_folded, search_folded in prepared:
		search_segment = sep + sep.join(search_folded)
		search_starts.append(search_offset)
		search_parts.append(search_segment)
		search_offset += len(search_segment)

		prefix_segment = sep + sep.join(prefix_folded)
		prefix_starts.append(prefix_offset)
		prefix_parts.append(prefix_segment)
		prefix_offset += len(prefix_segment)

	search_parts.append(sep)
	prefix_parts.append(sep)
	catalog["search_blob"] = "".join(search_parts)
	catalog["search_starts"] = search_starts
	catalog["prefix_blob"] = "".join(prefix_parts)
	catalog["prefix_starts"] = prefix_starts
	catalog["blocks"] = _trigram_blocks(prepared, sep)
	return _with_rank_cache(catalog)


def _trigram_blocks(prepared, sep):
	if len(prepared) < _BLOCK_ROWS * 8:
		return None
	blocks = [0] * _TRIGRAM_BUCKETS
	for first in range(0, len(prepared), _BLOCK_ROWS):
		fields = set()
		for _name, _prefix_fields, search_fields in prepared[first:first + _BLOCK_ROWS]:
			fields.update(search_fields)
		blob = sep + sep.join(fields)
		bit = 1 << (first // _BLOCK_ROWS)
		grams = set()
		for offset in range(3):
			grams.update(_TRIGRAM.findall(blob, offset))
		for gram in grams:
			blocks[hash(gram) % _TRIGRAM_BUCKETS] |= bit
	return blocks


def _matching_blocks(blocks, needle, count):
	if not blocks or len(needle) < 3:
		return None
	mask = -1
	for offset in range(min(len(needle) - 2, 32)):
		mask &= blocks[hash(needle[offset:offset + 3]) % _TRIGRAM_BUCKETS]
		if not mask:
			return 0
	return None if mask.bit_count() * _BLOCK_ROWS * 4 >= count else mask


def _with_rank_cache(catalog):
	rank_view = catalog.copy()

	@lru_cache(maxsize=128)
	def rank(term, limit):
		return tuple(_rank_snapshot(rank_view, term, limit))

	catalog["rank"] = rank
	return catalog


def _search_ranges(starts, end, mask):
	if mask is None:
		yield 0, end
		return
	while mask:
		first = ((mask & -mask).bit_length() - 1) * _BLOCK_ROWS
		mask &= mask - 1
		stop = first + _BLOCK_ROWS
		yield starts[first], starts[stop] if stop < len(starts) else end


def _iter_hits(catalog, tier, needle):
	blob = catalog[tier + "_blob"]
	starts = catalog[tier + "_starts"]
	mask = _matching_blocks(catalog["blocks"], needle, len(starts))
	for pos, end in _search_ranges(starts, len(blob), mask):
		while (hit := blob.find(needle, pos, end)) >= 0:
			i = bisect_right(starts, hit) - 1
			yield i
			pos = starts[i + 1] if i + 1 < len(starts) else end


def _get_item_catalog():
	site = _current_site()
	version = _item_search_version()
	key = (site, version)
	catalog = _ITEM_CATALOG_CACHE.get(key)
	if catalog is not None:
		return catalog

	with _ITEM_CATALOG_LOCK:
		catalog = _ITEM_CATALOG_CACHE.get(key)
		if catalog is None:
			catalog = _build_item_catalog(_load_item_catalog_rows())
			_ITEM_CATALOG_CACHE[key] = catalog
			for old_key in list(_ITEM_CATALOG_CACHE):
				if old_key[0] == site and old_key != key:
					_ITEM_CATALOG_CACHE.pop(old_key, None)
	return catalog


def _catalog_item_matches_term(catalog, item_code, folded_term):
	needle = str(folded_term or "")
	if not needle:
		return False
	index = catalog["index_by_name"].get(item_code)
	if index is None:
		return False

	if catalog.get("sep") is not None:
		if catalog["sep"] in needle:
			return False
		starts = catalog["search_starts"]
		blob = catalog["search_blob"]
		end = starts[index + 1] if index + 1 < len(starts) else len(blob)
		return blob.find(needle, starts[index], end) >= 0

	entry = catalog["fallback_entries"][index]
	return any(needle in value for value in entry[2])


def _catalog_item_metadata(catalog, item_codes):
	rows = []
	row_type = getattr(frappe, "_dict", dict)
	for item_code in item_codes:
		index = catalog["index_by_name"].get(item_code)
		if index is None:
			continue
		name, item_name, stock_uom, barcode = catalog["item_tuples"][index]
		rows.append(
			row_type(
				{
					"item_code": name,
					"item_name": item_name,
					"stock_uom": stock_uom,
					"barcode": barcode,
				}
			)
		)
	return rows


def _cached_user_permissions(user):
	permissions_mod = getattr(frappe, "permissions", None)
	get_user_permissions = getattr(permissions_mod, "get_user_permissions", None)
	if not callable(get_user_permissions):
		defaults_mod = getattr(frappe, "defaults", None)
		get_user_permissions = getattr(defaults_mod, "get_user_permissions", None)
	if not callable(get_user_permissions):
		return None
	try:
		perms = get_user_permissions(user)
	except Exception:
		return None
	return perms if isinstance(perms, dict) else None


_ITEM_LINK_PERMISSION_DOCTYPES = (
	"Item",
	"Item Group",
	"Brand",
	"UOM",
	"Country",
	"Asset Category",
	"Quality Inspection Template",
	"Customs Tariff Number",
	"Tax Withholding Category",
	"Manufacturer",
)


def _user_has_restricted_item_permissions(user):
	if not user or user == "Administrator":
		return False
	cached_perms = _cached_user_permissions(user)
	if cached_perms is not None:
		if any(cached_perms.get(doctype) for doctype in _ITEM_LINK_PERMISSION_DOCTYPES):
			return True
		for entries in cached_perms.values():
			for entry in entries or ():
				if isinstance(entry, dict) and (entry.get("applicable_for") or "") == "Item":
					return True
		return False
	return bool(
		frappe.db.sql(
			"""
			SELECT 1
			FROM `tabUser Permission`
			WHERE `user` = %s
				AND (`allow` IN ('Item', 'Item Group', 'Brand', 'UOM', 'Country', 'Asset Category', 'Quality Inspection Template', 'Customs Tariff Number', 'Tax Withholding Category', 'Manufacturer')
					OR `applicable_for` = 'Item')
			LIMIT 1
			""",
			(user,),
		)
	)


def _item_permission_restrictions_active():
	user = getattr(frappe.session, "user", None)
	if user == "Administrator":
		return False
	if not user:
		return True
	get_hook = getattr(frappe, "get_hook", None) or frappe.get_hooks
	for hook_name in ("permission_query_conditions", "has_permission"):
		try:
			hooks = get_hook(hook_name, {}) or {}
		except TypeError:
			hooks = get_hook(hook_name) or {}
		if isinstance(hooks, dict) and hooks.get("Item"):
			return True
	permissions_mod = getattr(frappe, "permissions", None)
	get_role_permissions = getattr(permissions_mod, "get_role_permissions", None)
	if callable(get_role_permissions):
		try:
			role_perms = get_role_permissions("Item", user=user)
		except Exception:
			return True
		if not isinstance(role_perms, dict) or not role_perms.get("read"):
			return True
		if_owner = role_perms.get("if_owner")
		if isinstance(if_owner, dict):
			if "read" in if_owner or any(if_owner.values()):
				return True
		elif if_owner:
			return True
	return _user_has_restricted_item_permissions(user)


def _permitted_catalog_item_codes(item_codes):
	if not item_codes:
		return []
	if not _item_permission_restrictions_active():
		return list(item_codes)
	return _permitted_item_codes(item_codes)


def _exact_barcode_item(term):
	rows = frappe.db.sql(
		"""
		SELECT item.name AS item_code
		FROM `tabItem Barcode` AS barcode
		INNER JOIN `tabItem` AS item ON item.name = barcode.parent
		WHERE barcode.barcode = %s
			AND barcode.parentfield = 'barcodes'
			AND item.disabled = 0
			AND item.has_variants = 0
		ORDER BY item.name
		LIMIT 1
		""",
		(term,),
		as_dict=True,
	)
	return rows[0].item_code if rows else None


def _prefix_item_codes(term, limit):
	escaped = _escape_like(term)
	return frappe.db.sql(
		"""
		SELECT name AS item_code
		FROM `tabItem`
		WHERE disabled = 0
			AND has_variants = 0
			AND (
				name LIKE %s ESCAPE '!'
				OR item_name LIKE %s ESCAPE '!'
				OR item_group LIKE %s ESCAPE '!'
				OR brand LIKE %s ESCAPE '!'
			)
		ORDER BY name
		LIMIT %s
		""",
		(f"{escaped}%", f"{escaped}%", f"{escaped}%", f"{escaped}%", cint(limit)),
		as_dict=True,
	)


def _substring_item_codes(term, limit):
	"""Bounded permission-aware substring fallback over the approved public fields.

	Used only when the ERPNext FTS index is unavailable (returns None), never when it
	returns a genuine empty result.
	"""
	like = f"%{term}%"
	return frappe.get_list(
		"Item",
		filters={"disabled": 0, "has_variants": 0},
		or_filters=[
			{"name": ("like", like)},
			{"item_name": ("like", like)},
			{"item_group": ("like", like)},
			{"brand": ("like", like)},
		],
		pluck="name",
		order_by="name",
		limit_page_length=cint(limit),
	)


def _item_matches_term(row, term):
	needle = (term or "").casefold()
	if needle in (row.get("barcode_text") or "").casefold():
		return True

	for fieldname in PUBLIC_SEARCHABLE_ITEM_FIELDS:
		if needle in str(row.get(f"search_{fieldname}") or row.get(fieldname) or "").casefold():
			return True
	return False


def _fetch_item_metadata(item_codes):
	if not item_codes:
		return []

	placeholders = ", ".join(["%s"] * len(item_codes))
	extra_fields = [
		fieldname
		for fieldname in PUBLIC_SEARCHABLE_ITEM_FIELDS
		if fieldname not in {"name", "item_code", "item_name", "stock_uom"}
	]
	extra_selects = "".join(f", item.`{fieldname}` AS `search_{fieldname}`" for fieldname in extra_fields)
	return frappe.db.sql(
		f"""
		SELECT
			item.name AS item_code,
			item.item_name,
			item.stock_uom,
			COALESCE(barcode.barcode, '') AS barcode,
			COALESCE(barcode.barcode_text, '') AS barcode_text
			{extra_selects}
		FROM `tabItem` AS item
		LEFT JOIN (
			SELECT
				parent,
				MIN(barcode) AS barcode,
				GROUP_CONCAT(barcode ORDER BY barcode SEPARATOR ' ') AS barcode_text
			FROM `tabItem Barcode`
			WHERE parent IN ({placeholders}) AND parentfield = 'barcodes'
			GROUP BY parent
		) AS barcode ON barcode.parent = item.name
		WHERE item.name IN ({placeholders}) AND item.disabled = 0 AND item.has_variants = 0
		""",
		[*item_codes, *item_codes],
		as_dict=True,
	)


def _permitted_item_codes(item_codes):
	"""Intersect candidate item codes with the items the session user may actually read."""
	if not item_codes:
		return []
	permitted = set(
		frappe.get_list(
			"Item",
			filters={"name": ["in", item_codes], "disabled": 0},
			pluck="name",
			limit_page_length=len(item_codes),
		)
	)
	return [item_code for item_code in item_codes if item_code in permitted]


def _packing_price_rows(candidates):
	rows = []
	for row in candidates:
		rows.append(row)
		if not (row.packing_unit or 0):
			break
	return rows


def _search_include_rates(value):
	if isinstance(value, str):
		return value.strip().lower() not in {"0", "false", "no", "off"}
	return bool(value)


def _fetch_quantities(rows, warehouse):
	item_codes = [row.item_code for row in rows]
	if not item_codes:
		return {}
	placeholders = ", ".join(["%s"] * len(item_codes))
	bin_rows = frappe.db.sql(
		f"""
		SELECT item_code, actual_qty
		FROM `tabBin`
		WHERE warehouse = %s AND item_code IN ({placeholders})
		""",
		[warehouse, *item_codes],
		as_dict=True,
	)
	return {row.item_code: row.actual_qty for row in bin_rows}


def batched(values, size=500):
	items = list(values or [])
	for start in range(0, len(items), max(1, int(size))):
		yield items[start : start + max(1, int(size))]


def _fetch_uom_conversion_factors(item_codes):
	if not item_codes:
		return {}
	factors = {}
	for item_code_chunk in batched(item_codes, 500):
		placeholders = ", ".join(["%s"] * len(item_code_chunk))
		rows = frappe.db.sql(
			f"""
			SELECT parent, uom, conversion_factor
			FROM `tabUOM Conversion Detail`
			WHERE parent IN ({placeholders})
			""",
			item_code_chunk,
			as_dict=True,
		)
		factors.update({(row.parent, row.uom): row.conversion_factor for row in rows})
	return factors


def _fetch_rates_and_quantities(rows, warehouse, price_list, customer=None, uom=None):
	item_codes = [row.item_code for row in rows]
	if not item_codes:
		return rows

	placeholders = ", ".join(["%s"] * len(item_codes))
	posting_date = utils.nowdate()
	combined_rows = frappe.db.sql(
		f"""
		SELECT
			'price' AS row_kind,
			item_code,
			price_list_rate,
			COALESCE(uom, '') AS uom,
			COALESCE(customer, '') AS customer,
			NULL AS actual_qty,
			valid_from,
			packing_unit
		FROM `tabItem Price`
		WHERE price_list = %s
			AND selling = 1
			AND item_code IN ({placeholders})
			AND (valid_from IS NULL OR valid_from <= %s)
			AND (valid_upto IS NULL OR valid_upto >= %s)
			AND (batch_no IS NULL OR batch_no = '')
			AND (
				(COALESCE(customer, '') = '' AND COALESCE(supplier, '') = '')
				OR customer = NULLIF(%s, '')
			)
		UNION ALL
		SELECT
			'bin' AS row_kind,
			item_code,
			NULL AS price_list_rate,
			NULL AS uom,
			NULL AS customer,
			actual_qty,
			NULL AS valid_from,
			NULL AS packing_unit
		FROM `tabBin`
		WHERE warehouse = %s AND item_code IN ({placeholders})
		ORDER BY customer DESC, valid_from DESC, uom DESC, packing_unit DESC
		""",
		[price_list, *item_codes, posting_date, posting_date, customer or "", warehouse, *item_codes],
		as_dict=True,
	)
	price_candidates = {}
	quantities = {}
	for entry in combined_rows:
		if entry.row_kind == "bin":
			quantities[entry.item_code] = entry.actual_qty
		else:
			price_candidates.setdefault(entry.item_code, []).append(entry)

	priced_rows = []
	needs_conversion = False
	for row in rows:
		candidates = price_candidates.get(row.item_code) or []
		requested_uom = row.get("uom") or uom or row.stock_uom
		initial_candidates = [
			price for price in candidates if not (price.uom or "") or (price.uom or "") == requested_uom
		]
		price_rows = _packing_price_rows(initial_candidates)
		if not initial_candidates and requested_uom != row.stock_uom:
			stock_candidates = [
				price for price in candidates if not (price.uom or "") or (price.uom or "") == row.stock_uom
			]
			price_rows = _packing_price_rows(stock_candidates)
		scaled_rows = [
			bool(requested_uom != row.stock_uom and (not (price.uom or "") or (price.uom or "") == row.stock_uom))
			for price in price_rows
		]
		needs_conversion = needs_conversion or any(scaled_rows)
		priced_rows.append((row, requested_uom, price_rows, scaled_rows))

	price_not_uom_dependent = bool(
		needs_conversion and frappe.get_cached_value("Price List", price_list, "price_not_uom_dependent")
	)
	conversion_factors = (
		_fetch_uom_conversion_factors(item_codes) if needs_conversion and not price_not_uom_dependent else {}
	)
	for row, requested_uom, price_rows, scaled_rows in priced_rows:
		rates = []
		for price, scale_stock_rate in zip(price_rows, scaled_rows):
			rate = price.price_list_rate
			if scale_stock_rate and not price_not_uom_dependent:
				factor = conversion_factors.get((row.item_code, requested_uom), 1)
				try:
					rate = rate * factor
				except TypeError:
					rate = float(rate) * float(factor)
			rates.append({"packing_unit": price.packing_unit or 0, "rate": rate})
		row.rate = next((price["rate"] for price in rates if 1 % (price["packing_unit"] or 1) == 0), 0)
		if rates and rates[0]["packing_unit"]:
			row.packing_rates = rates
		row.actual_qty = quantities.get(row.item_code) or 0

	return rows


def _fts_item_candidates(term):
	"""Return FTS candidates, or None when the index is unavailable.

	None (unavailable / too-short / too-broad term) is deliberately distinct from a
	genuine empty list so the caller can fall back without masking real zero-hits.
	"""
	try:
		return get_item_search_candidates(term, list(PUBLIC_SEARCHABLE_ITEM_FIELDS))
	except Exception:
		frappe.log_error("Khitmee item search index lookup failed")
		return None


def _ranked_item_codes(term, limit, catalog=None, folded_term=None):
	catalog = catalog if catalog is not None else _get_item_catalog()
	folded_term = _fold_search_text(term) if folded_term is None else folded_term
	if folded_term and len(folded_term) <= 128 and 1 <= limit <= 25 and "rank" in catalog:
		return list(catalog["rank"](folded_term, limit))
	return _rank_snapshot(catalog, folded_term, limit)


def _rank_snapshot(catalog, folded_term, limit):
	cap = max(limit * 4, limit)
	if not folded_term:
		return catalog["names"][:cap]

	ordered = []
	seen = set()

	def add(item_code):
		if item_code and item_code not in seen and len(ordered) < cap:
			seen.add(item_code)
			ordered.append(item_code)

	add(catalog["exact_barcode_map"].get(folded_term))

	if catalog.get("sep") is not None:
		sep = catalog["sep"]
		if sep in folded_term:
			return ordered[:cap]

		prefix_matches = 0
		for index in _iter_hits(catalog, "prefix", sep + folded_term):
			if prefix_matches >= limit:
				break
			item_code = catalog["names"][index]
			if item_code not in seen:
				prefix_matches += 1
			add(item_code)

		for index in _iter_hits(catalog, "search", folded_term):
			if len(ordered) >= cap:
				break
			add(catalog["names"][index])
		return ordered[:cap]

	prefix_matches = 0
	for name, prefix_folded, _search_folded in catalog["fallback_entries"]:
		if prefix_matches >= limit:
			break
		if any(value.startswith(folded_term) for value in prefix_folded):
			if name not in seen:
				prefix_matches += 1
			add(name)

	for name, _prefix_folded, search_folded in catalog["fallback_entries"]:
		if len(ordered) >= cap:
			break
		if any(folded_term in value for value in search_folded):
			add(name)

	return ordered[:cap]


@frappe.whitelist()
def search_items(
	q,
	warehouse,
	price_list=None,
	limit=15,
	customer=None,
	uom=None,
	include_rates=True,
	include_packing_rates=None,
	match_barcode_uom=False,
):
	"""Counter-safe item search.

	The response is intentionally limited to public selling fields. Cost, valuation,
	purchase-rate and supplier fields are never selected or returned.
	With include_packing_rates=1, quantity-dependent items include eligible prices in
	priority order. A packing unit of zero applies to any quantity.
	"""
	_require_counter_user()
	include_rates = _search_include_rates(include_rates)
	include_packing_rates = include_rates and include_packing_rates in (1, "1")
	match_barcode_uom = bool(cint(match_barcode_uom))
	if not include_packing_rates and not match_barcode_uom and edge_bridge.edge_enabled_for("search"):
		edge_payload = edge_bridge.dispatch_search_items(
			frappe,
			q=q,
			warehouse=warehouse,
			price_list=price_list,
			limit=limit,
			customer=customer,
			uom=uom,
			include_rates=include_rates,
		)
		if edge_payload is not None:
			return edge_payload
	_validate_warehouse(warehouse)

	term = str(q or "").strip()
	if include_rates:
		_validate_price_list(price_list)
		customer_name = str(customer or "").strip()
		if customer_name:
			frappe.has_permission("Customer", ptype="read", doc=customer_name, throw=True)
	folded_term = _fold_search_text(term)
	if not folded_term:
		return {"items": []}

	limit = min(max(cint(limit) or 15, 1), 25)
	catalog = _get_item_catalog()
	candidate_codes = _permitted_catalog_item_codes(
		_ranked_item_codes(term, limit, catalog=catalog, folded_term=folded_term)
	)
	visible = (
		code
		for code in candidate_codes
		if _catalog_item_matches_term(catalog, code, folded_term)
	)
	metadata = _catalog_item_metadata(catalog, islice(visible, limit))
	if match_barcode_uom and metadata and metadata[0].item_code == catalog["exact_barcode_map"].get(folded_term):
		row = metadata[0]
		barcode = frappe.db.get_value(
			"Item Barcode", {"parent": row.item_code, "parentfield": "barcodes", "barcode": term},
			["barcode", "uom"], as_dict=True,
		)
		if barcode:
			row.barcode = barcode.barcode
			row.uom = barcode.uom or row.stock_uom
	if include_rates:
		_fetch_rates_and_quantities(metadata, warehouse, price_list, customer=customer, uom=uom)
	else:
		quantities = _fetch_quantities(metadata, warehouse)
		for row in metadata:
			row.rate = 0
			row.actual_qty = quantities.get(row.item_code) or 0

	items = [public_item_row(row) for row in metadata]
	if include_packing_rates:
		for item, row in zip(items, metadata):
			if row.get("packing_rates"):
				item["packing_rates"] = row.packing_rates
	return {"items": items}


def _customer_page(query=None, start=0, page_length=CUSTOMER_PAGE_LENGTH):
	start = max(cint(start) or 0, 0)
	page_length = min(max(cint(page_length) or CUSTOMER_PAGE_LENGTH, 1), 100)
	customer_filters = {"disabled": 0}
	if query:
		customer_filters["customer_name"] = ("like", f"%{query}%")

	rows = frappe.get_list(
		"Customer",
		filters=customer_filters,
		fields=["name", "customer_name", "customer_group", "territory", "default_currency"],
		order_by="customer_name",
		start=start,
		limit_page_length=page_length + 1,
	)
	has_more = len(rows) > page_length
	return rows[:page_length], start + len(rows[:page_length]), has_more


@frappe.whitelist()
def search_customers(query=None, start=0, page_length=CUSTOMER_PAGE_LENGTH):
	"""Live permission-aware customer search/pagination for the Sales Counter."""
	_require_counter_user()
	frappe.has_permission("Customer", ptype="read", throw=True)
	customers, next_start, has_more = _customer_page(query, start, page_length)
	return {"customers": customers, "next_start": next_start, "has_more": has_more}


def _format_precision(number_format):
	number_format = number_format or "#,###.##"
	decimals = number_format.split(".", 1)[1] if "." in number_format else ""
	return len(decimals.rstrip("#0")) or len(decimals) or 0


def _counter_field_precision(field, currency):
	try:
		from frappe.model.meta import get_field_precision
	except (ImportError, AttributeError):
		get_field_precision = None
	if get_field_precision:
		return cint(get_field_precision(field, currency=currency))

	explicit = cint(getattr(field, "precision", 0) or 0)
	if explicit:
		return explicit
	default_precision = cint(frappe.db.get_default("currency_precision")) if hasattr(frappe.db, "get_default") else 0
	if default_precision:
		return default_precision
	number_format = None
	use_currency_format = frappe.get_system_settings("use_number_format_from_currency") if hasattr(frappe, "get_system_settings") else 0
	if currency and use_currency_format:
		number_format = frappe.db.get_value("Currency", currency, "number_format", cache=True)
	if not number_format and hasattr(frappe.db, "get_default"):
		number_format = frappe.db.get_default("number_format")
	return _format_precision(number_format)


def _counter_currency_terms(currency, invoice_meta=None, item_meta=None, currency_fractions=None):
	invoice_meta = invoice_meta or frappe.get_meta("Sales Invoice")
	item_meta = item_meta or frappe.get_meta("Sales Invoice Item")
	fraction = (
		currency_fractions[currency]
		if currency_fractions is not None and currency in currency_fractions
		else frappe.get_cached_value("Currency", currency, "smallest_currency_fraction_value")
	)
	return {
		"rate_precision": _counter_field_precision(item_meta.get_field("rate"), currency),
		"amount_precision": _counter_field_precision(item_meta.get_field("amount"), currency),
		"total_precision": _counter_field_precision(invoice_meta.get_field("grand_total"), currency),
		"rounded_total_precision": _counter_field_precision(invoice_meta.get_field("rounded_total"), currency),
		"smallest_currency_fraction_value": fraction or None,
	}


def _sale_terms(warehouses, customers):
	company_currencies = {}
	for company in dict.fromkeys(row.get("company") for row in warehouses if row.get("company")):
		currency = frappe.get_cached_value("Company", company, "default_currency")
		if currency:
			company_currencies[company] = currency

	default_currency = frappe.db.get_single_value("Global Defaults", "default_currency") or ""
	currency_names = {
		row.get("default_currency") for row in customers if row.get("default_currency")
	}
	currency_names.update(company_currencies.values())
	if default_currency:
		currency_names.add(default_currency)
	currency_fractions = {}
	if hasattr(frappe, "get_all"):
		currency_rows = frappe.get_all(
			"Currency",
			filters={"enabled": 1},
			fields=["name", "smallest_currency_fraction_value"],
		) or []
		currency_names.update(row.get("name") for row in currency_rows if row.get("name"))
		currency_fractions = {
			row["name"]: row.get("smallest_currency_fraction_value")
			for row in currency_rows
			if row.get("name")
		}

	rounding_method = ""
	if hasattr(frappe, "get_system_settings"):
		rounding_method = frappe.get_system_settings("rounding_method") or ""
	if not rounding_method:
		rounding_method = frappe.db.get_single_value("System Settings", "rounding_method") or "Banker's Rounding (legacy)"

	invoice_meta = frappe.get_meta("Sales Invoice")
	item_meta = frappe.get_meta("Sales Invoice Item")

	return {
		"rounding_method": rounding_method,
		"rounded_total_enabled": not bool(
			cint(frappe.db.get_single_value("Global Defaults", "disable_rounded_total"))
		),
		"default_currency": default_currency,
		"company_currencies": company_currencies,
		"currencies": {
			currency: _counter_currency_terms(currency, invoice_meta, item_meta, currency_fractions)
			for currency in sorted(currency_names)
		},
	}


@frappe.whitelist()
def get_counter_context(mode="sales", customer_query=None, customer_start=0):
	_require_counter_user()

	warehouses = frappe.get_list(
		"Warehouse",
		filters={"disabled": 0, "is_group": 0},
		fields=["name", "warehouse_name", "company"],
		order_by="warehouse_name",
		limit_page_length=500,
	)

	context = {
		"mode": mode,
		"warehouses": warehouses,
		"default_warehouse": frappe.defaults.get_user_default("Warehouse") or "",
		"default_company": frappe.defaults.get_user_default("Company") or "",
		"print_endpoint": frappe.conf.get("khitmee_print_endpoint") or "http://127.0.0.1:18421/print",
		"print_token": frappe.conf.get("khitmee_print_token") or "",
		"shop_name": frappe.defaults.get_user_default("Company") or frappe.local.site,
	}

	if mode == "transfer":
		# Stock User cannot read Customer or Mode of Payment; never query them here.
		return context

	from khitmee_ops.api import sale_posting

	frappe.has_permission("Customer", ptype="read", throw=True)
	customers, next_start, has_more = _customer_page(customer_query, customer_start)
	modes_of_payment = frappe.get_list(
		"Mode of Payment",
		filters={"enabled": 1},
		fields=["name", "type"],
		order_by="name",
		limit_page_length=100,
	)
	default_price_list = frappe.db.get_single_value("Selling Settings", "selling_price_list")
	if not default_price_list:
		default_price_list = frappe.db.get_value("Price List", {"selling": 1, "enabled": 1}, "name")

	context.update(
		{
			"cashier_user": frappe.session.user,
			"background_sales_enabled": sale_posting.enabled(),
			"default_price_list": default_price_list or "",
			"sale_terms": _sale_terms(warehouses, customers),
			"customers": customers,
			"customers_next_start": next_start,
			"customers_have_more": has_more,
			"modes_of_payment": modes_of_payment,
		}
	)
	return context
