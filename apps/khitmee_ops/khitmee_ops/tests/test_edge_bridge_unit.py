"""Unit tests for the opt-in khitmee-edge parity dispatch bridge."""

from __future__ import annotations

import http.server
import json
import os
import threading
import unittest
from types import SimpleNamespace
from typing import ClassVar
from unittest import mock

from khitmee_ops.api import edge_bridge


class _FakeFrappe:
	class PermissionError(Exception):
		pass

	class ValidationError(Exception):
		pass

	def __init__(
		self,
		*,
		user="Administrator",
		site="bench-loadtest.localhost",
		sid="abc123",
		csrf="tok",
		tx_writes=0,
		req_headers=None,
	):
		self.session = SimpleNamespace(user=user, sid=sid, data={"csrf_token": csrf})
		self.local = SimpleNamespace(site=site, response={})
		self.site = site
		self.db = SimpleNamespace(transaction_writes=tx_writes)
		self.request = SimpleNamespace(headers=dict(req_headers or {}), cookies={"sid": sid} if sid else {})

	def throw(self, message, exc=None):
		raise (exc or self.ValidationError)(message)


class _StubEdgeHandler(http.server.BaseHTTPRequestHandler):
	routes: ClassVar[dict] = {}

	def log_message(self, format, *args):
		return None

	def _serve(self):
		length = int(self.headers.get("Content-Length") or 0)
		raw = self.rfile.read(length) if length else b""
		path = self.path.split("?", 1)[0]
		handler = self.routes.get((self.command, path))
		if handler is None:
			self.send_response(404)
			self.end_headers()
			return
		status, resp_headers, payload = handler(self.path, dict(self.headers), raw)
		body = json.dumps(payload).encode("utf-8")
		self.send_response(status)
		self.send_header("Content-Type", "application/json")
		for k, v in (resp_headers or {}).items():
			self.send_header(k, v)
		self.end_headers()
		self.wfile.write(body)

	def do_GET(self):
		self._serve()

	def do_POST(self):
		self._serve()


class TestEdgeBridge(unittest.TestCase):
	@classmethod
	def setUpClass(cls):
		cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _StubEdgeHandler)
		cls.port = cls.server.server_address[1]
		cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
		cls.thread.start()

	@classmethod
	def tearDownClass(cls):
		cls.server.shutdown()
		cls.server.server_close()

	def setUp(self):
		_StubEdgeHandler.routes = {}

	def test_disabled_by_default(self):
		with mock.patch.dict(os.environ, {}, clear=True):
			self.assertIsNone(edge_bridge.edge_base_url())
			self.assertFalse(edge_bridge.edge_enabled_for("search"))
			self.assertFalse(edge_bridge.edge_enabled_for("gp"))
			self.assertFalse(edge_bridge.edge_enabled_for("voucher"))

	def test_refuses_protected_live_stack(self):
		for bad in ("http://khitmee.localhost:8080", "http://127.0.0.1:18085", "http://sub.khitmee.localhost"):
			with mock.patch.dict(os.environ, {"KHITMEE_EDGE_URL": bad}, clear=True), self.assertRaises(ValueError):
				edge_bridge.edge_base_url()

	def test_skips_read_dispatch_on_dirty_transaction_or_reentrant_header(self):
		dirty = _FakeFrappe(tx_writes=1)
		reentrant = _FakeFrappe(req_headers={"X-Khitmee-Parity-Bridge": "1"})
		with mock.patch.dict(os.environ, {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}"}, clear=True):
			self.assertIsNone(
				edge_bridge.dispatch_search_items(dirty, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)
			self.assertIsNone(
				edge_bridge.dispatch_search_items(reentrant, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)

	def test_search_items_dispatch_fallback_and_strict_mode(self):
		seen = {}

		def handle_search(path, headers, _raw):
			seen["path"] = path
			seen["headers"] = {k.lower(): v for k, v in headers.items()}
			return 200, {"X-Khitmee-Edge-Handler": "rust"}, {"message": {"items": [{"item_code": "KM-00001"}]}}

		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = handle_search
		fake = _FakeFrappe()
		with mock.patch.dict(os.environ, {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}"}, clear=True):
			res = edge_bridge.dispatch_search_items(fake, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
		self.assertEqual(res, {"items": [{"item_code": "KM-00001"}]})
		self.assertEqual(seen["headers"]["x-frappe-site-name"], "bench-loadtest.localhost")
		self.assertEqual(seen["headers"]["cookie"], "sid=abc123")

		# X-Khitmee-Edge-Handler: fallback returns None in non-strict mode, raises RuntimeError in strict mode
		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = lambda *_: (
			200,
			{"X-Khitmee-Edge-Handler": "fallback", "X-Khitmee-Edge-Fallback-Reason": "restricted_user"},
			{"message": {"items": []}},
		)
		with mock.patch.dict(os.environ, {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}"}, clear=True):
			self.assertIsNone(
				edge_bridge.dispatch_search_items(fake, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)
		strict_env = {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}", "KHITMEE_EDGE_STRICT": "1"}
		with mock.patch.dict(os.environ, strict_env, clear=True), self.assertRaises(RuntimeError):
			edge_bridge.dispatch_search_items(fake, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")

	def test_sidecar_no_sid_routes_via_internal_parity_with_token(self):
		captured = {}

		def handle_internal(_path, headers, raw):
			captured["token"] = {k.lower(): v for k, v in headers.items()}.get("x-khitmee-parity-token")
			captured["body"] = json.loads(raw.decode("utf-8"))
			return 200, {}, {"handled": True, "result": {"items": [{"item_code": "KM-00002"}]}}

		_StubEdgeHandler.routes[("POST", "/internal/parity/search_items")] = handle_internal
		sidecar_fake = _FakeFrappe(user="Administrator", sid=None)
		env = {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}", "KHITMEE_PARITY_TOKEN": "secret-tok"}
		with mock.patch.dict(os.environ, env, clear=True):
			res = edge_bridge.dispatch_search_items(
				sidecar_fake, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling"
			)
		self.assertEqual(res, {"items": [{"item_code": "KM-00002"}]})
		self.assertEqual(captured["token"], "secret-tok")
		self.assertEqual(captured["body"]["user"], "Administrator")
		self.assertEqual(captured["body"]["payload"]["q"], "KM")

		# Internal parity fallback raises in strict mode
		_StubEdgeHandler.routes[("POST", "/internal/parity/search_items")] = lambda *_: (
			200,
			{},
			{"handled": False, "fallback_reason": "dirty_day"},
		)
		with (
			mock.patch.dict(os.environ, {**env, "KHITMEE_EDGE_STRICT": "1"}, clear=True),
			self.assertRaises(RuntimeError),
		):
			edge_bridge.dispatch_search_items(
				sidecar_fake, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling"
			)

	def test_fast_gross_profit_dispatch(self):
		_StubEdgeHandler.routes[("POST", "/api/method/frappe.desk.query_report.run")] = lambda _p, _h, _r: (
			200,
			{"X-Khitmee-Edge-Handler": "rust"},
			{"message": {"columns": [{"fieldname": "warehouse"}], "result": [{"warehouse": "Shop 1 - KMD"}]}},
		)
		fake = _FakeFrappe()
		with mock.patch.dict(os.environ, {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}"}, clear=True):
			cols, rows = edge_bridge.dispatch_fast_gross_profit(fake, {"company": "Khit Me Distribution"})
		self.assertEqual(cols, [{"fieldname": "warehouse"}])
		self.assertEqual(rows, [{"warehouse": "Shop 1 - KMD"}])

	def test_voucher_dispatch_always_disabled_and_opt_in_rejected(self):
		with mock.patch.dict(os.environ, {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}"}, clear=True):
			self.assertFalse(edge_bridge.edge_enabled_for("voucher"))
			edge_bridge.reject_external_voucher_dispatch()

		env = {
			"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}",
			"KHITMEE_EDGE_SECTIONS": "voucher",
			"KHITMEE_EDGE_VOUCHER_DISPATCH": "1",
		}
		with mock.patch.dict(os.environ, env, clear=True):
			self.assertFalse(edge_bridge.edge_enabled_for("voucher"))
		with mock.patch.dict(os.environ, env, clear=True), self.assertRaisesRegex(RuntimeError, "Frappe transaction"):
			edge_bridge.reject_external_voucher_dispatch()

	def test_search_pilot_requires_admin_http_cookie_and_canonical_args(self):
		def handle_ok(_path, _headers, _raw):
			return 200, {"X-Khitmee-Edge-Handler": "rust"}, {"message": {"items": []}}

		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = handle_ok
		env = {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}", "KHITMEE_EDGE_SEARCH_PILOT": "1"}

		with mock.patch.dict(os.environ, env, clear=True):
			cashier = _FakeFrappe(user="cashier@example.com")
			self.assertIsNone(
				edge_bridge.dispatch_search_items(cashier, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)

		with mock.patch.dict(os.environ, env, clear=True):
			no_cookie = _FakeFrappe()
			no_cookie.request.cookies = {}
			self.assertIsNone(
				edge_bridge.dispatch_search_items(no_cookie, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)
			mismatched = _FakeFrappe()
			mismatched.request.cookies = {"sid": "different-sid"}
			self.assertIsNone(
				edge_bridge.dispatch_search_items(mismatched, q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)

		with mock.patch.dict(os.environ, env, clear=True):
			for bad_kwargs in (
				{"q": None},
				{"q": 42},
				{"q": "KM", "customer": " KM-CUST-0001"},
				{"q": "KM", "uom": "Nos "},
				{"q": "KM", "warehouse": " Shop 1 - KMD"},
			):
				kwargs = {"warehouse": "Shop 1 - KMD", "price_list": "Standard Selling", **bad_kwargs}
				self.assertIsNone(
					edge_bridge.dispatch_search_items(_FakeFrappe(), **kwargs),
					bad_kwargs,
				)

	def test_search_pilot_admin_native_success_and_shape_validation(self):
		item = {
			"item_code": "KM-00001",
			"item_name": "Red Hammer",
			"stock_uom": "Nos",
			"barcode": "111",
			"rate": 6250.0,
			"actual_qty": 3,
		}
		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = lambda *_: (
			200,
			{"X-Khitmee-Edge-Handler": "rust"},
			{"message": {"items": [item]}},
		)
		env = {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}", "KHITMEE_EDGE_SEARCH_PILOT": "1"}
		with mock.patch.dict(os.environ, env, clear=True):
			res = edge_bridge.dispatch_search_items(
				_FakeFrappe(), q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling"
			)
		self.assertEqual(res, {"items": [item]})

		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = lambda *_: (
			200,
			{},
			{"message": {"items": [item]}},
		)
		with mock.patch.dict(os.environ, env, clear=True):
			self.assertIsNone(
				edge_bridge.dispatch_search_items(_FakeFrappe(), q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)

		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = lambda *_: (
			500,
			{"X-Khitmee-Edge-Handler": "rust"},
			{"exception": "boom"},
		)
		with mock.patch.dict(os.environ, env, clear=True):
			self.assertIsNone(
				edge_bridge.dispatch_search_items(_FakeFrappe(), q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)

		def rust_payload(payload):
			return lambda *_: (200, {"X-Khitmee-Edge-Handler": "rust"}, {"message": payload})

		bad_payloads = [
			{"items": [{**item, "valuation_rate": 1}]},
			{"items": [{k: v for k, v in item.items() if k != "barcode"}]},
			{"items": [], "extra": 1},
			{"items": [{**item, "item_code": 5}]},
			{"items": [{**item, "rate": True}]},
			{"items": [{**item, "actual_qty": float("nan")}]},
			{"items": [{**item, "barcode": 7}]},
		]
		for payload in bad_payloads:
			_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = rust_payload(payload)
			with mock.patch.dict(os.environ, env, clear=True):
				self.assertIsNone(
					edge_bridge.dispatch_search_items(_FakeFrappe(), q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling"),
					payload,
				)

		nullable = {**item, "barcode": None}
		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = rust_payload({"items": [nullable]})
		with mock.patch.dict(os.environ, env, clear=True):
			res = edge_bridge.dispatch_search_items(
				_FakeFrappe(), q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling"
			)
		self.assertEqual(res, {"items": [nullable]})

		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = lambda *_: (
			503,
			{"X-Khitmee-Edge-Handler": "fallback"},
			{},
		)
		with mock.patch.dict(os.environ, env, clear=True):
			self.assertIsNone(
				edge_bridge.dispatch_search_items(_FakeFrappe(), q="KM", warehouse="Shop 1 - KMD", price_list="Standard Selling")
			)

		_StubEdgeHandler.routes[("GET", "/api/method/khitmee_ops.api.search.search_items")] = lambda *_: (
			200,
			{"X-Khitmee-Edge-Handler": "rust"},
			{"message": {"items": [{"item_code": "KM-00001"}]}},
		)
		with mock.patch.dict(os.environ, {"KHITMEE_EDGE_URL": f"http://127.0.0.1:{self.port}"}, clear=True):
			res = edge_bridge.dispatch_search_items(
				_FakeFrappe(user="cashier@example.com"), q=None, warehouse="Shop 1 - KMD", price_list="Standard Selling"
			)
		self.assertEqual(res, {"items": [{"item_code": "KM-00001"}]})


if __name__ == "__main__":
	unittest.main()
