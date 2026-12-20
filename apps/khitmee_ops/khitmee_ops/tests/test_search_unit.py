import random
import sqlite3
import sys
import threading
import time
import types
import unittest
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

APP_ROOT = Path(__file__).resolve().parents[2]
if str(APP_ROOT) not in sys.path:
	sys.path.insert(0, str(APP_ROOT))


class AttrDict(dict):
	__getattr__ = dict.get
	__setattr__ = dict.__setitem__


def install_frappe_stub():
	frappe = sys.modules.get("frappe") or types.ModuleType("frappe")
	frappe.PermissionError = PermissionError
	frappe._ = lambda message, *args: message
	frappe.session = SimpleNamespace(user="counter@example.com")
	frappe.has_permission = lambda *args, **kwargs: True
	frappe.throw = lambda message, exc=None: (_ for _ in ()).throw((exc or Exception)(message))
	frappe.get_cached_value = lambda *args, **kwargs: None
	frappe.get_hooks = lambda *args, **kwargs: {}
	frappe.get_list = lambda *args, **kwargs: []
	frappe.log_error = lambda *args, **kwargs: None
	frappe._dict = AttrDict
	frappe.db = SimpleNamespace(sql=lambda *args, **kwargs: [], get_single_value=lambda *args: None, get_value=lambda *args: None)
	frappe.local = SimpleNamespace(site="test-site")

	def whitelist(*args, **kwargs):
		if args and callable(args[0]):
			return args[0]
		return lambda fn: fn

	frappe.whitelist = whitelist
	frappe.cache = lambda: None

	utils = sys.modules.get("frappe.utils") or types.ModuleType("frappe.utils")
	utils.cint = lambda value: int(value or 0)

	sys.modules["frappe"] = frappe
	sys.modules["frappe.utils"] = utils


install_frappe_stub()

from khitmee_ops.api import search


def setUpModule():
	unittest.enterModuleContext(patch.object(search.utils, "nowdate", return_value="2026-12-01", create=True))


class FakeCache:
	def __init__(self):
		self.values = {search.ITEM_SEARCH_VERSION_KEY: "1"}
		self.incr_calls = 0

	def get_value(self, key):
		return self.values.get(key)

	def set_value(self, key, value):
		self.values[key] = str(value)

	def incr(self, key):
		self.incr_calls += 1
		self.values[key] = str(int(self.values.get(key) or "0") + 1)


class RawRedisCache(FakeCache):
	def __init__(self):
		super().__init__()
		self.raw_values = {}

	def make_key(self, key):
		return f"db|{key}".encode()

	def get(self, key):
		return self.raw_values.get(key)

	def set(self, key, value, nx=False):
		if nx and key in self.raw_values:
			return False
		self.raw_values[key] = str(value).encode()
		return True

	def incr(self, key):
		next_value = int((self.raw_values.get(key) or b"0").decode()) + 1
		self.raw_values[key] = str(next_value).encode()
		return next_value


def catalog_rows():
	return [
		{
			"name": "A-PREFIX",
			"item_code": "A-PREFIX",
			"item_name": "Red Hammer",
			"stock_uom": "Nos",
			"item_group": "Tools",
			"brand": "Brand",
			"barcode": "111",
			"barcode_text": "111",
		},
		{
			"name": "B-SUBSTRING",
			"item_code": "B-SUBSTRING",
			"item_name": "Large Red Nail",
			"stock_uom": "Nos",
			"item_group": "Tools",
			"brand": "Brand",
			"barcode": "222",
			"barcode_text": "222",
		},
		{
			"name": "C-EXACT",
			"item_code": "C-EXACT",
			"item_name": "Other",
			"stock_uom": "Nos",
			"item_group": "Tools",
			"brand": "Brand",
			"barcode": "red",
			"barcode_text": "red",
		},
	]


class TestItemCatalogCache(unittest.TestCase):
	def setUp(self):
		search._ITEM_CATALOG_CACHE.clear()
		self.cache = FakeCache()
		search.frappe.cache = lambda: self.cache
		search.frappe.local.site = "test-site"

	def test_catalog_query_loads_enabled_nonvariants_in_name_order_with_aggregated_barcodes(self):
		queries = []
		search.frappe.db.sql = lambda sql, params=None, **kwargs: queries.append(sql) or []

		search._load_item_catalog_rows()

		self.assertEqual(len(queries), 2)
		self.assertIn("ORDER BY item.name", queries[0])
		self.assertNotIn("GROUP_CONCAT", queries[0])
		self.assertIn("parentfield = 'barcodes'", queries[1])
		self.assertIn("item.disabled = 0 AND item.has_variants = 0", queries[0])
		self.assertIn("SELECT barcode.parent, barcode.barcode", queries[1])
		self.assertIn("ORDER BY barcode.parent, barcode.barcode", queries[1])

	def test_catalog_loader_preserves_barcodes_containing_spaces(self):
		def fake_sql(sql, params=None, **kwargs):
			if "SELECT barcode.parent, barcode.barcode" in sql:
				return [AttrDict(parent="PEN", barcode="BOX 222")]
			return [("PEN", "PEN", "Pen", "Piece", "Stationery", "")]

		with patch.object(search.frappe.db, "sql", side_effect=fake_sql):
			rows = search._load_item_catalog_rows()

		self.assertEqual(rows[0][6], "BOX 222")
		self.assertEqual(rows[0][8], ("BOX 222",))
		catalog = search._build_item_catalog(rows)
		self.assertEqual(catalog["exact_barcode_map"]["box 222"], "PEN")

	def test_ranking_is_exact_barcode_then_prefix_then_substring(self):
		catalog = search._build_item_catalog(catalog_rows())
		with patch.object(search, "_get_item_catalog", return_value=catalog):
			self.assertEqual(search._ranked_item_codes("red", 10), ["C-EXACT", "A-PREFIX", "B-SUBSTRING"])

	def test_barcode_containing_a_space_does_not_steal_another_items_exact_match(self):
		rows = [
			{
				"name": "A-PAD", "item_code": "A-PAD", "item_name": "Pad", "stock_uom": "Nos",
				"item_group": "Tools", "brand": "Brand", "barcode": "111 222",
				"barcode_text": "111 222", "barcodes": ["111 222"],
			},
			{
				"name": "Z-PEN", "item_code": "Z-PEN", "item_name": "Pen", "stock_uom": "Nos",
				"item_group": "Tools", "brand": "Brand", "barcode": "222",
				"barcode_text": "222", "barcodes": ["222"],
			},
		]

		catalog = search._build_item_catalog(rows)

		self.assertEqual(search._ranked_item_codes("222", 10, catalog=catalog)[0], "Z-PEN")
		self.assertEqual(search._ranked_item_codes("111 222", 10, catalog=catalog), ["A-PAD"])

	def test_like_wildcards_are_literal_in_memory_matching(self):
		rows = [
			{"name": "A", "item_code": "A", "item_name": "10% discount", "stock_uom": "Nos", "item_group": "G", "brand": "B", "barcode": "", "barcode_text": ""},
			{"name": "B", "item_code": "B", "item_name": "plain", "stock_uom": "Nos", "item_group": "G", "brand": "B", "barcode": "", "barcode_text": ""},
			{"name": "C", "item_code": "C", "item_name": "under_score", "stock_uom": "Nos", "item_group": "G", "brand": "B", "barcode": "", "barcode_text": ""},
		]
		catalog = search._build_item_catalog(rows)
		with patch.object(search, "_get_item_catalog", return_value=catalog):
			self.assertEqual(search._ranked_item_codes("%", 10), ["A"])
			self.assertEqual(search._ranked_item_codes("_", 10), ["C"])

	def test_version_invalidation_evicts_old_site_catalog_and_reloads(self):
		loads = []
		versions = []

		def load_rows():
			loads.append(1)
			return catalog_rows()

		def version():
			value = self.cache.get_value(search.ITEM_SEARCH_VERSION_KEY)
			versions.append(value)
			return value

		with (
			patch.object(search, "_load_item_catalog_rows", side_effect=load_rows),
			patch.object(search, "_item_search_version", side_effect=version),
		):
			first = search._get_item_catalog()
			search.invalidate_item_search_cache()
			second = search._get_item_catalog()

		self.assertIsNot(first, second)
		self.assertEqual(len(loads), 2)
		self.assertEqual(self.cache.values[search.ITEM_SEARCH_VERSION_KEY], "2")
		self.assertEqual(list(search._ITEM_CATALOG_CACHE), [("test-site", "2")])

	def test_atomic_raw_redis_incr_uses_prefixed_unpickled_version_key(self):
		raw_cache = RawRedisCache()
		search.frappe.cache = lambda: raw_cache

		with patch.object(search.time, "time_ns", return_value=1_000):
			search.invalidate_item_search_cache()

		raw_key = raw_cache.make_key(search.ITEM_SEARCH_VERSION_KEY)
		self.assertEqual(raw_cache.raw_values[raw_key], b"1001")
		self.assertEqual(search._item_search_version(), "1001")
		self.assertEqual(raw_cache.values[search.ITEM_SEARCH_VERSION_KEY], "1")

	def test_invalidate_accepts_after_rename_positional_arguments(self):
		raw_cache = RawRedisCache()
		search.frappe.cache = lambda: raw_cache

		with patch.object(search.time, "time_ns", return_value=2_000):
			search.invalidate_item_search_cache(AttrDict(name="ITEM-2"), "after_rename", "ITEM-1", "ITEM-2", False)

		raw_key = raw_cache.make_key(search.ITEM_SEARCH_VERSION_KEY)
		self.assertEqual(raw_cache.raw_values[raw_key], b"2001")

	def test_restricted_user_falls_back_to_permission_filtered_item_list(self):
		with (
			patch.object(search, "_item_permission_restrictions_active", return_value=True),
			patch.object(search, "_permitted_item_codes", return_value=["A"]) as permitted,
		):
			self.assertEqual(search._permitted_catalog_item_codes(["A", "B"]), ["A"])
		permitted.assert_called_once_with(["A", "B"])

	def test_unrestricted_user_skips_extra_permission_query(self):
		with (
			patch.object(search, "_item_permission_restrictions_active", return_value=False),
			patch.object(search, "_permitted_item_codes", side_effect=AssertionError("must not query")) ,
		):
			self.assertEqual(search._permitted_catalog_item_codes(["A", "B"]), ["A", "B"])

	def test_permission_hooks_and_user_permissions_activate_restricted_fallback(self):
		search.frappe.session.user = "restricted@example.com"
		search.frappe.get_hooks = lambda *args, **kwargs: {"Item": ["hook"]}
		self.assertTrue(search._item_permission_restrictions_active())

		search.frappe.get_hooks = lambda *args, **kwargs: {}
		search.frappe.db.sql = lambda *args, **kwargs: [(1,)]
		self.assertTrue(search._item_permission_restrictions_active())

		search.frappe.db.sql = lambda *args, **kwargs: []
		self.assertFalse(search._item_permission_restrictions_active())

	def test_search_items_uses_ranked_catalog_order_limit_and_public_row_shape(self):
		row = catalog_rows()[0] | {"valuation_rate": 100, "last_purchase_rate": 90, "supplier": "Secret"}
		catalog = search._build_item_catalog([row, *catalog_rows()[1:]])
		rate_calls = []

		def fetch_rates(rows, warehouse, price_list, customer=None, uom=None):
			rate_calls.append((list(rows), warehouse, price_list, customer, uom))
			for item in rows:
				item.rate = 12.5
				item.actual_qty = 3
			return rows

		with (
			patch.object(search, "_get_item_catalog", return_value=catalog),
			patch.object(search, "_require_counter_user", return_value=None),
			patch.object(search, "_validate_warehouse", return_value="W"),
			patch.object(search, "_validate_price_list", return_value="PL"),
			patch.object(search, "_item_permission_restrictions_active", return_value=False),
			patch.object(search, "_fetch_rates_and_quantities", side_effect=fetch_rates),
		):
			result = search.search_items("red", "W", "PL", limit=2)

		self.assertEqual([row["item_code"] for row in result["items"]], ["C-EXACT", "A-PREFIX"])
		self.assertEqual(
			set(result["items"][0]),
			{"item_code", "item_name", "stock_uom", "barcode", "rate", "actual_qty"},
		)
		self.assertNotIn("valuation_rate", result["items"][0])
		self.assertEqual(rate_calls[0][1:], ("W", "PL", None, None))
		self.assertEqual(result["items"][0]["rate"], 12.5)

	def test_sales_barcode_search_prices_and_returns_the_matched_uom(self):
		catalog = search._build_item_catalog([
			("PEN", "PEN", "Pen", "Piece", "Stationery", "", "111", "111 222 333", ("111", "222", "333")),
		])
		assigned_units = {"111": "Piece", "222": "Box", "333": None}
		prices = [
			AttrDict(row_kind="price", item_code="PEN", price_list_rate=450, uom="Piece", customer="VIP"),
			AttrDict(row_kind="price", item_code="PEN", price_list_rate=500, uom="Piece", customer=""),
			AttrDict(row_kind="price", item_code="PEN", price_list_rate=4500, uom="Box", customer=""),
		]

		def lookup_barcode(doctype, filters, fields, *, as_dict):
			self.assertEqual(doctype, "Item Barcode")
			self.assertEqual(filters["parent"], "PEN")
			self.assertEqual(filters["parentfield"], "barcodes")
			self.assertEqual(fields, ["barcode", "uom"])
			self.assertTrue(as_dict)
			barcode = filters["barcode"]
			return AttrDict(barcode=barcode, uom=assigned_units[barcode])

		with (
			patch.object(search, "_get_item_catalog", return_value=catalog),
			patch.object(search, "_validate_warehouse"),
			patch.object(search, "_validate_price_list"),
			patch.object(search, "_item_permission_restrictions_active", return_value=False),
			patch.object(search.frappe.db, "get_value", side_effect=lookup_barcode, create=True) as get_barcode,
			patch.object(search.frappe.db, "sql", return_value=prices[1:]) as fetch_prices,
		):
			for barcode, unit, rate in (("222", "Box", 4500), ("111", "Piece", 500), ("333", "Piece", 500)):
				with self.subTest(barcode=barcode):
					item, = search.search_items(barcode, "W", "PL", match_barcode_uom="1")["items"]
					self.assertEqual((item["barcode"], item["stock_uom"], item["uom"], item["rate"]),
						(barcode, "Piece", unit, rate))

			fetch_prices.return_value = prices
			item, = search.search_items("222", "W", "PL", customer="VIP", match_barcode_uom="1")["items"]
			self.assertEqual(item["rate"], 4500)

			get_barcode.reset_mock()
			item, = search.search_items("22", "W", "PL", match_barcode_uom="1")["items"]
			self.assertNotIn("uom", item)
			get_barcode.assert_not_called()

	def test_spaced_barcode_search_returns_the_matched_box_uom(self):
		catalog = search._build_item_catalog([
			("PEN", "PEN", "Pen", "Piece", "Stationery", "", "BOX 222", "BOX 222", ("BOX 222",)),
		])

		with (
			patch.object(search, "_get_item_catalog", return_value=catalog),
			patch.object(search, "_validate_warehouse"),
			patch.object(search, "_validate_price_list"),
			patch.object(search, "_item_permission_restrictions_active", return_value=False),
			patch.object(search.frappe.db, "get_value", return_value=AttrDict(barcode="BOX 222", uom="Box"), create=True),
			patch.object(search.frappe.db, "sql", return_value=[
				AttrDict(row_kind="price", item_code="PEN", price_list_rate=4500, uom="Box", customer=""),
			]),
		):
			item, = search.search_items("BOX 222", "W", "PL", match_barcode_uom="1")["items"]

		self.assertEqual((item["barcode"], item["uom"], item["rate"]), ("BOX 222", "Box", 4500))

	def test_missing_price_list_is_rejected_for_default_sales_search(self):
		with (
			patch.object(search, "_require_counter_user", return_value=None),
			patch.object(search, "_validate_warehouse", return_value="W"),
			patch.object(search, "_validate_price_list", side_effect=Exception("invalid price list")) as validate_price_list,
		):
			with self.assertRaisesRegex(Exception, "invalid price list"):
				search.search_items("red", "W", None)
		validate_price_list.assert_called_once_with(None)

	def test_explicit_no_rate_transfer_search_skips_price_list_and_rate_query(self):
		catalog = search._build_item_catalog(catalog_rows())
		with (
			patch.object(search, "_get_item_catalog", return_value=catalog),
			patch.object(search, "_require_counter_user", return_value=None),
			patch.object(search, "_validate_warehouse", return_value="W"),
			patch.object(search, "_validate_price_list", side_effect=AssertionError("must not validate price list")),
			patch.object(search, "_item_permission_restrictions_active", return_value=False),
			patch.object(search, "_fetch_rates_and_quantities", side_effect=AssertionError("must not query item prices")),
			patch.object(search, "_fetch_quantities", return_value={"C-EXACT": 7, "A-PREFIX": 2}),
		):
			result = search.search_items("red", "W", None, limit=2, include_rates="false")

		self.assertEqual([row["item_code"] for row in result["items"]], ["C-EXACT", "A-PREFIX"])
		self.assertEqual(result["items"][0]["rate"], 0)
		self.assertEqual(result["items"][0]["actual_qty"], 7)

	def test_sales_search_quotes_eligible_item_prices(self):
		fixtures = [("INK", "444", "Bob", 600), ("CLIP", "555", "Ann", 125), ("BAG", "666", "Bob", 800)]
		catalog = search._build_item_catalog([
			{
				"name": code, "item_code": code, "item_name": code, "stock_uom": "Piece",
				"barcode": barcode, "barcode_text": barcode,
			}
			for code, barcode, _, _ in fixtures
		])
		with closing(sqlite3.connect(":memory:")) as db:
			db.row_factory = sqlite3.Row
			db.executescript("""
				CREATE TABLE `tabItem Price` (
					item_code TEXT, price_list_rate NUMERIC, uom TEXT, customer TEXT, supplier TEXT,
					valid_from TEXT, valid_upto TEXT, packing_unit INTEGER, modified TEXT,
					price_list TEXT DEFAULT 'PL', selling INTEGER DEFAULT 1, batch_no TEXT
				);
				CREATE TABLE `tabBin` (item_code TEXT, actual_qty NUMERIC, warehouse TEXT);
				INSERT INTO `tabItem Price`
					(item_code, price_list_rate, uom, customer, supplier, valid_from, valid_upto, packing_unit, modified)
				VALUES
					('INK', 600, 'Piece', NULL, NULL, NULL, NULL, 0, '2026-01-01'),
					('INK', 5000, 'Box', 'Bob', NULL, NULL, NULL, 0, '2026-01-02'),
					('CLIP', 100, 'Piece', '', NULL, '2026-01-01', NULL, 0, '2026-10-01'),
					('CLIP', 125, 'Piece', NULL, NULL, '2026-06-01', NULL, 0, '2026-06-01'),
					('CLIP', 140, 'Piece', 'Ann', NULL, '2026-12-02', NULL, 0, '2026-10-01'),
					('CLIP', 150, 'Piece', 'Ann', NULL, '2026-11-01', '2026-11-30', 0, '2026-11-01'),
					('BAG', 900, 'Piece', NULL, NULL, NULL, NULL, NULL, '2026-01-01'),
					('BAG', 800, 'Piece', 'Bob', NULL, NULL, NULL, 0, '2026-01-03'),
					('BAG', 750, 'Piece', 'Bob', NULL, NULL, NULL, 10, '2026-01-02'),
					('BAG', 700, 'Piece', 'Ann', NULL, '2026-11-01', NULL, 10, '2026-11-01');
			""")

			def sqlite_query(query, params, *, as_dict):
				self.assertTrue(as_dict)
				return [AttrDict(row) for row in db.execute(query.replace("%s", "?"), params)]

			with (
				patch.object(search, "_get_item_catalog", return_value=catalog),
				patch.object(search, "_validate_warehouse", return_value="W"),
				patch.object(search, "_validate_price_list", return_value="PL"),
				patch.object(search, "_item_permission_restrictions_active", return_value=False),
				patch.object(search.utils, "nowdate", return_value="2026-12-01", create=True),
				patch.object(search.edge_bridge, "edge_enabled_for", return_value=True),
				patch.object(search.edge_bridge, "dispatch_search_items", side_effect=AssertionError("packing rates require Frappe")),
				patch.object(search.frappe.db, "sql", side_effect=sqlite_query),
			):
				for code, barcode, customer, expected_rate in fixtures:
					with self.subTest(item=code):
						[item] = search.search_items(barcode, "W", "PL", customer=customer, include_packing_rates="1")["items"]
						self.assertEqual((item["item_code"], item["rate"]), (code, expected_rate))
						if code == "BAG":
							self.assertEqual(item["packing_rates"], [
								{"packing_unit": 10, "rate": 750}, {"packing_unit": 0, "rate": 800},
							])
						else:
							self.assertNotIn("packing_rates", item)


def legacy_ranked_item_codes(rows, term, limit):
	"""Independent Pass-2 ranking oracle used by the flat-index differential tests."""
	entries = []
	exact_barcode_map = {}
	for source_row in rows or []:
		if hasattr(source_row, "get"):
			row = dict(source_row)
		else:
			row = dict(zip(
				("name", "item_code", "item_name", "stock_uom", "item_group", "brand", "barcode", "barcode_text", "barcodes"),
				source_row,
			))
		name = str(row.get("name") or row.get("item_code") or "")
		if not name:
			continue
		row["name"] = name
		barcode_text = str(row.get("barcode_text") or "")
		barcodes = [str(value or "") for value in (row.get("barcodes") or ()) if str(value or "")]
		if row.get("barcode") and row.get("barcode") not in barcodes:
			barcodes.insert(0, row.get("barcode"))
		for barcode in barcodes:
			folded_barcode = search._fold_search_text(barcode)
			if folded_barcode and folded_barcode not in exact_barcode_map:
				exact_barcode_map[folded_barcode] = name
		entries.append(
			{
				"name": name,
				"prefix_folded": tuple(search._fold_search_text(row.get(fieldname)) for fieldname in search.PREFIX_SEARCHABLE_ITEM_FIELDS),
				"search_folded": tuple(search._fold_search_text(row.get(fieldname)) for fieldname in search.PUBLIC_SEARCHABLE_ITEM_FIELDS),
				"barcode_text_folded": search._fold_search_text(barcode_text),
			}
		)

	folded_term = search._fold_search_text(term)
	cap = max(limit * 4, limit)
	if not folded_term:
		return [entry["name"] for entry in entries][:cap]
	ordered = []
	seen = set()

	def add(item_code):
		if item_code and item_code not in seen and len(ordered) < cap:
			seen.add(item_code)
			ordered.append(item_code)

	add(exact_barcode_map.get(folded_term))
	prefix_matches = 0
	for entry in entries:
		if prefix_matches >= limit:
			break
		if any(value.startswith(folded_term) for value in entry["prefix_folded"]):
			if entry["name"] not in seen:
				prefix_matches += 1
			add(entry["name"])
	for entry in entries:
		if len(ordered) >= cap:
			break
		if folded_term in entry["barcode_text_folded"] or any(
			folded_term in value for value in entry["search_folded"]
		):
			add(entry["name"])
	return ordered[:cap]


class TestPass3SearchOptimizations(unittest.TestCase):
	def setUp(self):
		search._ITEM_CATALOG_CACHE.clear()
		self.cache = FakeCache()
		search.frappe.cache = lambda: self.cache
		search.frappe.local.site = "test-site"

	def test_catalog_query_requests_tuple_rows(self):
		kwargs_seen = []
		search.frappe.db.sql = lambda sql, params=None, **kwargs: kwargs_seen.append(kwargs) or []

		search._load_item_catalog_rows()

		self.assertIn("as_dict", kwargs_seen[0])
		self.assertFalse(kwargs_seen[0]["as_dict"])

	def test_build_accepts_tuple_and_dict_rows_and_keeps_compact_public_shape(self):
		tuple_row = ("T-1", "T-CODE", "Tuple Item", "Nos", "Tools", "Brand", "123", "123 456")
		catalog = search._build_item_catalog([tuple_row, catalog_rows()[0]])

		self.assertNotIn("entries", catalog)
		self.assertNotIn("rows_by_name", catalog)
		self.assertEqual(catalog["item_tuples"][0], ("T-1", "Tuple Item", "Nos", "123"))
		self.assertEqual(catalog["index_by_name"]["T-1"], 0)
		self.assertNotIn("456", catalog["exact_barcode_map"])
		self.assertEqual(catalog["exact_barcode_map"]["123"], "T-1")
		self.assertEqual(catalog["names"], ["T-1", "A-PREFIX"])

	def test_flat_blob_ranking_matches_legacy_loop_on_differential_fuzz_corpus(self):
		rng = random.Random(20261127)
		alphabet = ["a", "b", "red", " hammer", "%", "_", "é", "ß", "𝄞", "\x1f", "\x1e", ""]
		for case in range(18):
			rows = []
			size = 513 if case % 6 == 0 else rng.randrange(1, 12)
			for index in range(size):
				def value():
					return rng.choice(alphabet) + (str(index) if rng.random() < 0.35 else "")

				rows.append(
					{
						"name": f"I{index}" + value(),
						"item_code": f"C{index}" + value(),
						"item_name": value(),
						"stock_uom": "Nos",
						"item_group": value(),
						"brand": value(),
						"barcode": value(),
						"barcode_text": value(),
					}
				)
			catalog = search._build_item_catalog(rows)
			for term in ("red", "é", "%", "\x1f", "a", rng.choice(alphabet)):
				for limit in (1, 2, 7, 25):
					self.assertEqual(
						search._ranked_item_codes(term, limit, catalog=catalog),
						legacy_ranked_item_codes(rows, term, limit),
						f"case={case} term={term!r} limit={limit}",
					)

	def test_indexed_ranking_preserves_tiers_across_blocks_and_partial_tail(self):
		rows = [
			{"name": f"KM-{idx:05}", "item_name": "လက်ဖက် Tea", "item_group": "Food"}
			for idx in range(1025)
		]
		rows[31]["item_name"] = "Green လက်ဖက်\nStraße"
		rows[32]["brand"] = "Straße"
		rows[64]["item_code"] = "A" * 40 + "X"
		rows[96]["item_code"] = "A" * 40 + "Y"
		rows[1024].update(barcode="STRASSE", barcode_text="STRASSE BOX 222")
		catalog = search._build_item_catalog(rows)
		self.assertIsNotNone(catalog["blocks"])
		for term in ("straße", "က်\nStr", "box 222", "KM-01024", "လက်ဖက်", "unknown", "00", "A" * 40 + "Y"):
			for limit in (1, 15):
				self.assertEqual(
					search._ranked_item_codes(term, limit, catalog=catalog),
					legacy_ranked_item_codes(rows, term, limit),
				)

	def test_all_separator_chars_use_fallback_loop_with_legacy_parity(self):
		all_separators = "".join(("\x1f", "\x1e", "\x1d", "\x1c", "\ufdd0", "\ufdd1"))
		rows = [
			{
				"name": "SEP-ITEM",
				"item_code": "SEP-ITEM",
				"item_name": f"contains {all_separators} every separator",
				"stock_uom": "Nos",
				"item_group": "G",
				"brand": "B",
				"barcode": "",
				"barcode_text": "",
			}
		]
		catalog = search._build_item_catalog(rows)

		self.assertIsNone(catalog["sep"])
		for term in ("\x1f", "separator", "every"):
			self.assertEqual(
				search._ranked_item_codes(term, 10, catalog=catalog),
				legacy_ranked_item_codes(rows, term, 10),
			)

	def test_separator_in_term_has_no_blob_matches_when_separator_is_unused(self):
		catalog = search._build_item_catalog(catalog_rows())

		self.assertIsNotNone(catalog["sep"])
		self.assertEqual(search._ranked_item_codes("red" + catalog["sep"], 10, catalog=catalog), [])

	def test_empty_term_direct_ranker_returns_ordered_names_up_to_cap(self):
		catalog = search._build_item_catalog(catalog_rows())

		self.assertEqual(search._ranked_item_codes("", 1, catalog=catalog), catalog["names"][:4])

	def test_ascii_fold_fast_path_never_calls_erpnext_fold_text(self):
		with patch.object(search, "fold_text", side_effect=AssertionError("ASCII must not fold")):
			self.assertEqual(search._fold_search_text("ASCII Mixer"), "ascii mixer")

	def test_unicode_fold_idempotence_over_deterministic_non_ascii_corpus(self):
		codepoints = list(range(0x80, 0x180)) + list(range(0x300, 0x380)) + list(range(0x1F300, 0x1F380, 7))
		corpus = [chr(codepoint) for codepoint in codepoints] + ["ß", "İstanbul", "é𝄞\ufdd0"]
		for text in corpus:
			folded = search._fold_search_text(text)
			self.assertEqual(search._fold_search_text(folded), folded)

	def test_catalog_build_folds_each_distinct_raw_string_once(self):
		calls = []
		real_fold = search._fold_search_text

		def counting_fold(value):
			calls.append(str(value or ""))
			return real_fold(value)

		rows = [dict(row) for row in catalog_rows()[:2]]
		with patch.object(search, "_fold_search_text", side_effect=counting_fold):
			search._build_item_catalog(rows)

		self.assertEqual(calls.count("Tools"), 1)
		self.assertEqual(calls.count("Brand"), 1)
		self.assertEqual(calls.count("Nos"), 0)  # stock_uom is not a searchable folded field

	def test_thread_safe_catalog_build_race_loads_once(self):
		load_calls = []

		def load_rows():
			with load_calls_lock:
				load_calls.append(1)
			time.sleep(0.02)
			return catalog_rows()

		load_calls_lock = threading.Lock()
		errors = []
		results = []

		def worker():
			try:
				results.append(search._get_item_catalog())
			except Exception as exc:
				errors.append(exc)

		with (
			patch.object(search, "_load_item_catalog_rows", side_effect=load_rows),
			patch.object(search, "_item_search_version", return_value="1"),
		):
			threads = [threading.Thread(target=worker) for _ in range(6)]
			for thread in threads:
				thread.start()
			for thread in threads:
				thread.join(timeout=3)

		self.assertFalse(errors)
		self.assertEqual(len(load_calls), 1)
		self.assertTrue(all(result is results[0] for result in results))

	def test_after_commit_defers_version_bump_until_commit_callback(self):
		raw_cache = RawRedisCache()
		search.frappe.cache = lambda: raw_cache
		callbacks = []
		after_commit = SimpleNamespace(add=callbacks.append)
		raw_key = raw_cache.make_key(search.ITEM_SEARCH_VERSION_KEY)

		with (
			patch.object(search.frappe.db, "after_commit", after_commit, create=True),
			patch.object(search.time, "time_ns", return_value=5_000),
		):
			search.invalidate_item_search_cache()
			self.assertNotIn(raw_key, raw_cache.raw_values)
			self.assertEqual(len(callbacks), 1)
			callbacks[0]()

		self.assertEqual(raw_cache.raw_values[raw_key], b"5001")

	def test_after_commit_version_bump_exception_is_swallowed(self):
		with patch.object(search, "_bump_item_search_version", side_effect=RuntimeError("cache down")):
			search._bump_item_search_version_safely()

	def test_missing_raw_redis_version_is_seeded_with_time_ns_not_reusable_one(self):
		raw_cache = RawRedisCache()
		search.frappe.cache = lambda: raw_cache
		search._ITEM_CATALOG_CACHE[("test-site", "1")] = object()
		raw_key = raw_cache.make_key(search.ITEM_SEARCH_VERSION_KEY)

		with patch.object(search.time, "time_ns", return_value=9_000):
			version = search._item_search_version()

		self.assertEqual(version, "9000")
		self.assertEqual(raw_cache.raw_values[raw_key], b"9000")
		self.assertNotEqual(version, "1")

	def test_search_items_folds_non_ascii_term_exactly_once(self):
		rows = catalog_rows()
		rows[0]["item_name"] = "Éclair Hammer"
		catalog = search._build_item_catalog(rows)
		fold_calls = []
		real_fold_text = search.fold_text

		def counting_fold_text(text):
			fold_calls.append(text)
			return real_fold_text(text)

		def fetch_rates(rows, warehouse, price_list, customer=None, uom=None):
			for item in rows:
				item.rate = 1
				item.actual_qty = 1
			return rows

		with (
			patch.object(search, "fold_text", side_effect=counting_fold_text),
			patch.object(search, "_get_item_catalog", return_value=catalog),
			patch.object(search, "_require_counter_user", return_value=None),
			patch.object(search, "_validate_warehouse", return_value="W"),
			patch.object(search, "_validate_price_list", return_value="PL"),
			patch.object(search, "_item_permission_restrictions_active", return_value=False),
			patch.object(search, "_fetch_rates_and_quantities", side_effect=fetch_rates),
		):
			result = search.search_items("éclair", "W", "PL", limit=5)

		self.assertEqual(len(result["items"]), 1)
		self.assertEqual(len(fold_calls), 1)

	def test_empty_search_term_still_validates_price_list_before_empty_result(self):
		with (
			patch.object(search, "_require_counter_user", return_value=None),
			patch.object(search, "_validate_warehouse", return_value="W"),
			patch.object(search, "_validate_price_list", side_effect=Exception("invalid price list")),
		):
			with self.assertRaisesRegex(Exception, "invalid price list"):
				search.search_items("", "W", "PL")

	def test_cached_user_permissions_avoid_db_roundtrip_when_available(self):
		search.frappe.session.user = "cashier@example.com"
		search.frappe.get_hooks = lambda *args, **kwargs: {}
		permissions_mod = SimpleNamespace(get_user_permissions=lambda user: {"Warehouse": [{"doc": "WH-1"}]})
		with (
			patch.object(search.frappe, "permissions", permissions_mod, create=True),
			patch.object(search.frappe.db, "sql", side_effect=AssertionError("must not query DB")),
		):
			self.assertFalse(search._item_permission_restrictions_active())

		restricted_mod = SimpleNamespace(get_user_permissions=lambda user: {"Item Group": [{"doc": "Tools"}]})
		with (
			patch.object(search.frappe, "permissions", restricted_mod, create=True),
			patch.object(search.frappe.db, "sql", side_effect=AssertionError("must not query DB")),
		):
			self.assertTrue(search._item_permission_restrictions_active())

		uom_mod = SimpleNamespace(get_user_permissions=lambda user: {"UOM": [{"doc": "Nos"}]})
		with (
			patch.object(search.frappe, "permissions", uom_mod, create=True),
			patch.object(search.frappe.db, "sql", side_effect=AssertionError("must not query DB")),
		):
			self.assertTrue(search._item_permission_restrictions_active())

		applicable_mod = SimpleNamespace(
			get_user_permissions=lambda user: {"Warehouse": [{"doc": "WH-1", "applicable_for": "Item"}]}
		)
		with (
			patch.object(search.frappe, "permissions", applicable_mod, create=True),
			patch.object(search.frappe.db, "sql", side_effect=AssertionError("must not query DB")),
		):
			self.assertTrue(search._item_permission_restrictions_active())

		owner_mod = SimpleNamespace(
			get_role_permissions=lambda doctype, user=None: {"read": 1, "if_owner": {"read": 1}},
			get_user_permissions=lambda user: {},
		)
		with (
			patch.object(search.frappe, "permissions", owner_mod, create=True),
			patch.object(search.frappe.db, "sql", side_effect=AssertionError("must not query DB")),
		):
			self.assertTrue(search._item_permission_restrictions_active())

	def test_fetch_rates_and_quantities_uses_single_combined_sql_roundtrip(self):
		queries = []
		rows = [
			AttrDict(item_code="ITEM-1", stock_uom="Nos"),
			AttrDict(item_code="ITEM-2", stock_uom="Nos"),
		]

		def fake_sql(sql, params=None, **kwargs):
			queries.append((sql, params))
			return [
				AttrDict(row_kind="price", item_code="ITEM-1", price_list_rate=25.0, uom="Nos", customer=""),
				AttrDict(row_kind="bin", item_code="ITEM-1", actual_qty=12),
				AttrDict(row_kind="bin", item_code="ITEM-2", actual_qty=4),
			]

		with (
			patch.object(search.frappe.db, "sql", side_effect=fake_sql),
			patch.object(search.utils, "nowdate", return_value="2026-12-01", create=True),
		):
			result = search._fetch_rates_and_quantities(rows, "WH-1", "Standard Selling")

		self.assertEqual(len(queries), 1)
		self.assertIn("UNION ALL", queries[0][0])
		self.assertEqual(result[0].rate, 25.0)
		self.assertEqual(result[0].actual_qty, 12)
		self.assertEqual(result[1].rate, 0)
		self.assertEqual(result[1].actual_qty, 4)

	def test_stock_uom_price_fallback_scales_alternate_uom_quote(self):
		rows = [AttrDict(item_code="PEN", stock_uom="Piece", uom="Box")]

		def fake_sql(sql, params=None, **kwargs):
			if "tabUOM Conversion Detail" in sql:
				return [AttrDict(parent="PEN", uom="Box", conversion_factor=10)]
			return [
				AttrDict(row_kind="price", item_code="PEN", price_list_rate=500, uom="Piece", customer=""),
				AttrDict(row_kind="bin", item_code="PEN", actual_qty=20),
			]

		with (
			patch.object(search.frappe.db, "sql", side_effect=fake_sql),
			patch.object(search.frappe, "get_cached_value", return_value=0),
		):
			result = search._fetch_rates_and_quantities(rows, "WH-1", "Standard Selling")

		self.assertEqual(result[0].rate, 5000)
		self.assertEqual(result[0].actual_qty, 20)

	def test_price_not_uom_dependent_list_disables_stock_rate_scaling(self):
		rows = [AttrDict(item_code="PEN", stock_uom="Piece", uom="Box")]

		def fake_sql(sql, params=None, **kwargs):
			if "tabUOM Conversion Detail" in sql:
				raise AssertionError("conversion factors are not needed for UOM-independent prices")
			return [AttrDict(row_kind="price", item_code="PEN", price_list_rate=500, uom="Piece", customer="")]

		with (
			patch.object(search.frappe.db, "sql", side_effect=fake_sql),
			patch.object(search.frappe, "get_cached_value", return_value=1),
		):
			result = search._fetch_rates_and_quantities(rows, "WH-1", "Standard Selling")

		self.assertEqual(result[0].rate, 500)

	def test_exact_alternate_uom_price_wins_over_customer_stock_uom_price(self):
		rows = [AttrDict(item_code="PEN", stock_uom="Piece", uom="Box")]
		queries = []

		def fake_sql(sql, params=None, **kwargs):
			queries.append(sql)
			return [
				AttrDict(row_kind="price", item_code="PEN", price_list_rate=500, uom="Piece", customer="Bob"),
				AttrDict(row_kind="price", item_code="PEN", price_list_rate=4500, uom="Box", customer=""),
			]

		with patch.object(search.frappe.db, "sql", side_effect=fake_sql):
			result = search._fetch_rates_and_quantities(rows, "WH-1", "Standard Selling", customer="Bob")

		self.assertEqual(result[0].rate, 4500)
		self.assertEqual(len(queries), 1)

class TestRankCache(unittest.TestCase):
	def setUp(self):
		search._ITEM_CATALOG_CACHE.clear()

	def tearDown(self):
		search.frappe.session.user = "counter@example.com"

	def _run_search(self, catalog, user, permitted_codes, rate, qty):
		def permitted(item_codes):
			return [code for code in item_codes if code in permitted_codes]

		def fetch_rates(rows, warehouse, price_list, customer=None, uom=None):
			for item in rows:
				item.rate = rate
				item.actual_qty = qty
			return rows

		search.frappe.session.user = user
		with (
			patch.object(search, "_get_item_catalog", return_value=catalog),
			patch.object(search, "_require_counter_user", return_value=None),
			patch.object(search, "_validate_warehouse", return_value="W"),
			patch.object(search, "_validate_price_list", return_value="PL"),
			patch.object(search, "_item_permission_restrictions_active", return_value=True),
			patch.object(search, "_permitted_item_codes", side_effect=permitted),
			patch.object(search, "_fetch_rates_and_quantities", side_effect=fetch_rates),
		):
			return search.search_items("red", "W", "PL", limit=2)

	def test_shared_rank_cache_serves_distinct_restricted_actors_with_live_per_request_values(self):
		catalog = search._build_item_catalog(catalog_rows())
		catalog["rank"]("red", 2)

		first = self._run_search(catalog, "actor-one@example.com", {"A-PREFIX"}, 11.0, 5)
		hits_after_first = catalog["rank"].cache_info().hits
		second = self._run_search(catalog, "actor-two@example.com", {"B-SUBSTRING"}, 22.0, 9)

		self.assertGreaterEqual(catalog["rank"].cache_info().hits, hits_after_first)
		self.assertGreater(hits_after_first, 0)
		self.assertEqual([row["item_code"] for row in first["items"]], ["A-PREFIX"])
		self.assertEqual([row["item_code"] for row in second["items"]], ["B-SUBSTRING"])
		self.assertEqual((first["items"][0]["rate"], first["items"][0]["actual_qty"]), (11.0, 5))
		self.assertEqual((second["items"][0]["rate"], second["items"][0]["actual_qty"]), (22.0, 9))

	def test_rank_cache_is_scoped_to_snapshot_and_renamed_item_reranks(self):
		catalog_v1 = search._build_item_catalog(catalog_rows())
		renamed_rows = [dict(row) for row in catalog_rows()]
		renamed_rows[0]["item_name"] = "Small Hammer"
		catalog_v2 = search._build_item_catalog(renamed_rows)

		self.assertIsNot(catalog_v1["rank"], catalog_v2["rank"])

		first = self._run_search(catalog_v1, "actor-one@example.com", {"A-PREFIX", "B-SUBSTRING", "C-EXACT"}, 1.0, 1)
		second = self._run_search(catalog_v2, "actor-one@example.com", {"A-PREFIX", "B-SUBSTRING", "C-EXACT"}, 1.0, 1)

		self.assertIn("A-PREFIX", [row["item_code"] for row in first["items"]])
		self.assertNotIn("A-PREFIX", [row["item_code"] for row in second["items"]])
		self.assertEqual([row["item_code"] for row in second["items"]], ["C-EXACT", "B-SUBSTRING"])




class TestCounterContextTerms(unittest.TestCase):
	def test_sales_context_exposes_erpnext_rounding_policy_and_currency_precision(self):
		lists = {
			"Warehouse": [AttrDict(name="Shop 1 - CF", warehouse_name="Shop 1", company="Counter Fixture")],
			"Customer": [AttrDict(name="CUST-1", customer_name="Cash Customer", customer_group="Retail", territory="All", default_currency="MMK")],
			"Mode of Payment": [AttrDict(name="Cash", type="Cash")],
		}

		def fake_get_list(doctype, **kwargs):
			return list(lists.get(doctype, []))

		def single_value(doctype, fieldname):
			return {
				("Selling Settings", "selling_price_list"): "Standard Selling",
				("System Settings", "rounding_method"): "Banker's Rounding (legacy)",
				("Global Defaults", "disable_rounded_total"): 0,
				("Global Defaults", "default_currency"): "USD",
			}.get((doctype, fieldname))

		def db_value(doctype, name, fieldname=None, cache=False):
			if doctype == "Company" and name == "Counter Fixture" and fieldname == "default_currency":
				return "MMK"
			return None

		def cached_value(doctype, name, fieldname=None, as_dict=False):
			if doctype == "Company" and name == "Counter Fixture" and fieldname == "default_currency":
				return "MMK"
			if doctype == "Currency" and name == "MMK" and fieldname == "smallest_currency_fraction_value":
				return 0.5
			return None

		class FakeMeta:
			def get_field(self, fieldname):
				return AttrDict(fieldname=fieldname, fieldtype="Currency", precision="")

		with (
			patch.object(search.frappe, "session", SimpleNamespace(user="counter@example.com"), create=True),
			patch.object(search.frappe, "local", SimpleNamespace(site="test-site"), create=True),
			patch.object(search.frappe, "has_permission", lambda *args, **kwargs: True, create=True),
			patch.object(search.frappe, "defaults", SimpleNamespace(get_user_default=lambda *args, **kwargs: None), create=True),
			patch.object(search.frappe, "conf", SimpleNamespace(get=lambda key=None, default=None, *args, **kwargs: default), create=True),
			patch.object(search.frappe, "get_list", side_effect=fake_get_list, create=True),
			patch.object(search.frappe.db, "get_single_value", side_effect=single_value, create=True),
			patch.object(search.frappe.db, "get_value", side_effect=db_value, create=True),
			patch.object(search.frappe.db, "get_default", side_effect=lambda key: 3 if key == "currency_precision" else None, create=True),
			patch.object(search.frappe, "get_cached_value", side_effect=cached_value, create=True),
			patch.object(
				search.frappe,
				"get_all",
				side_effect=lambda doctype, **kwargs: [
					AttrDict(name="KWD", smallest_currency_fraction_value=None),
					AttrDict(name="MMK", smallest_currency_fraction_value=0.5),
				] if doctype == "Currency" else [],
				create=True,
			),
			patch.object(search.frappe, "get_meta", side_effect=lambda doctype: FakeMeta(), create=True),
		):
			context = search.get_counter_context(mode="sales")

		self.assertEqual(context["sale_terms"]["rounding_method"], "Banker's Rounding (legacy)")
		self.assertTrue(context["sale_terms"]["rounded_total_enabled"])
		self.assertEqual(context["sale_terms"]["default_currency"], "USD")
		self.assertEqual(context["sale_terms"]["company_currencies"], {"Counter Fixture": "MMK"})
		self.assertEqual(
			context["sale_terms"]["currencies"]["MMK"],
			{
				"rate_precision": 3,
				"amount_precision": 3,
				"total_precision": 3,
				"rounded_total_precision": 3,
				"smallest_currency_fraction_value": 0.5,
			},
		)
		self.assertEqual(context["sale_terms"]["currencies"]["KWD"]["rate_precision"], 3)
		self.assertEqual(context["customers"][0]["default_currency"], "MMK")


if __name__ == "__main__":
	unittest.main()
