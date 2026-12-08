from contextlib import ExitStack, contextmanager, redirect_stderr, redirect_stdout
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO, StringIO
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
from tempfile import TemporaryDirectory
from textwrap import dedent
from threading import Thread
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import ci_artifact
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from impact import APP, plan_impact, select_scenarios
from record import LONG_ORACLE_REQUEST_MS, Traffic, optimized_png, prepare_fixture, retry_busy_request
from ratchet import FORMAT, QUARANTINE_PATH, check_identity, compare, main as ratchet_main, read_evidence
from replay import INVOCATION_ERROR, SCENARIO_DIRS, load_scenarios, main as replay_main
from drivers.native import Mcp
from replay import request_diff, run_repeated, scenario_archetype
from native_extra import NativeExtraRecorder, substitute_fixture
from replay_server import Replay, serve
from tape import Store, canonical_json, digest, live_read, match_key, read_request, request_key, response_body


JSON = "application/json"
FORM = "application/x-www-form-urlencoded"


class NormalizationTests(unittest.TestCase):
    def test_form_json_and_query_are_equivalent(self):
        path = "/api/method/frappe.desk.reportview.get"
        values = {"limit": 20, "filters": [["Item", "disabled", "=", 0]]}
        query = urlencode({"limit": 20, "filters": json.dumps(values["filters"]), "_": "17000000000"})
        body = canonical_json(values)
        expected = request_key("POST", path, body, JSON)
        self.assertEqual(expected, request_key("post", path + "?" + query))
        self.assertEqual(expected, request_key("POST", path, query.rsplit("&", 1)[0].encode(), FORM))
        self.assertEqual(expected, request_key("GET", path + "?" + query))
        self.assertNotEqual(expected, request_key("POST", path, canonical_json({
            **values, "filters": [["Item", "disabled", "=", "0"]],
        }), JSON))

    def test_path_arguments_and_duplicates_remain_distinct(self):
        self.assertEqual(request_key("GET", "/api/resource/Sales Invoice"),
                         request_key("GET", "http://example.local/api/resource/Sales%20Invoice"))
        self.assertNotEqual(request_key("GET", "/api/resource/x%2Fy"), request_key("GET", "/api/resource/x/y"))
        self.assertEqual(request_key("GET", "/a?tag=a&tag=b")["args"], {"tag": ["a", "b"]})
        self.assertNotEqual(request_key("GET", "/a?tag=a&tag=b"), request_key("GET", "/a?tag=b&tag=a"))

    def test_volatile_arguments_do_not_change_request_identity(self):
        first = canonical_json({
            "doc": {"modified": "2026-12-02 10:00:00.123", "creation": "2026-12-02 09:00:00"},
            "csrf_token": "first", "client_voucher_id": "db6c5a48-8f38-4d69-a392-dd32a8f86f7d",
            "posting_date": "2026-12-02",
        })
        second = canonical_json({
            "doc": {"modified": "2026-12-02 10:00:01.456", "creation": "2026-12-02 09:00:01"},
            "csrf_token": "second", "client_voucher_id": "7f78ec37-7d8c-462d-a1bb-d9905df35d3f",
            "posting_date": "2026-12-02",
        })
        key = request_key("POST", "/api/method/save?_=17000000000.9", first, JSON)
        self.assertEqual(key, request_key("POST", "/api/method/save?_=other", second, JSON))
        self.assertNotIn("csrf_token", key["args"])
        self.assertEqual(key["args"]["doc"]["modified"], "[timestamp]")
        changed = json.loads(second)
        changed["posting_date"] = "2026-12-03"
        self.assertNotEqual(key, request_key("POST", "/api/method/save", canonical_json(changed), JSON))
        self.assertNotEqual(
            request_key("POST", "/api/method/rename", canonical_json({"name": "E2E-fixed"}), JSON),
            request_key("POST", "/api/method/rename", canonical_json({"name": "E2E-other"}), JSON),
        )

    def test_read_method_transport_is_normalized_but_writes_are_not(self):
        args = urlencode({"doctype": "Item", "name": "E2E-1"}).encode()
        read = "/api/method/frappe.desk.form.load.getdoc"
        self.assertEqual(
            request_key("GET", "http://oracle" + read, args, "application/x-www-form-urlencoded"),
            request_key("POST", "http://oracle" + read, args, "application/x-www-form-urlencoded"),
        )
        write = "/api/method/frappe.desk.form.save.savedocs"
        self.assertNotEqual(
            request_key("GET", "http://oracle" + write, args, "application/x-www-form-urlencoded")["method"],
            request_key("POST", "http://oracle" + write, args, "application/x-www-form-urlencoded")["method"],
        )

    def test_secrets_removed_from_request_and_response(self):
        key = request_key("POST", "/api/method/login?sid=secret", b'{"pwd":"secret","usr":"a"}', JSON)
        self.assertEqual(key["args"], {"pwd": "[redacted]", "usr": "a"})
        confidential = b'{"message":{"csrf_token":"secret","value":"literal-token","API Secret":"x"}}'
        result = json.loads(response_body(confidential, JSON, ("literal-token",)))
        self.assertEqual(set(result["message"].values()), {"[redacted]"})
        self.assertEqual(response_body(b'frappe.csrf_token = "private";', "text/html"),
                         b'frappe.csrf_token = "[redacted]";')

    def test_metadata_defaults_preserve_explicit_parent_lookup(self):
        path = "/api/method/frappe.desk.form.load.getdoctype?doctype=Item"
        self.assertEqual(match_key(request_key("GET", path)), match_key(request_key("GET", path + "&with_parent=0")))
        self.assertNotEqual(match_key(request_key("GET", path)), match_key(request_key("GET", path + "&with_parent=1")))

    def test_fixture_normalization_preserves_business_values(self):
        first = match_key(request_key("GET", "/api/resource/Item/E2E-123456abcdef"))
        second = match_key(request_key("GET", "/api/resource/Item/E2E-123456fedcba"))
        self.assertEqual(first, second)
        self.assertNotEqual(first, match_key(request_key("GET", "/api/resource/Item/E2E-fixed")))
        self.assertNotEqual(first, match_key(request_key("GET", "/api/resource/Item/E2E-123456fedcba"),
                                             "123456abcdef"))

    def test_live_fill_requires_an_explicit_read_even_for_get(self):
        for path in ("/api/method/frappe.client.delete", "/api/method/custom.get_and_delete"):
            for method in ("GET", "POST"):
                self.assertFalse(live_read(method, request_key(method, path)))
        path = "/api/method/frappe.desk.form.load.getdoctype"
        self.assertTrue(live_read("POST", request_key("POST", path)))

    def test_sideband_calculations_are_reads(self):
        for rpc in (
            "erpnext.selling.doctype.customer.customer_overview.get_customer_companies",
            "erpnext.stock.dashboard.item_dashboard.get_data",
            "erpnext.stock.dashboard_chart_source.stock_value_by_item_group.stock_value_by_item_group.get",
            "erpnext.controllers.taxes_and_totals.get_rounding_tax_settings",
            "erpnext.stock.get_item_details.apply_price_list",
            "frappe.printing.page.print.print.get_print_styles",
            "frappe.desk.search.get_link_title",
            "frappe.client.validate_link_and_fetch",
            "frappe.email.get_contact_list",
            "frappe.utils.print_format.download_pdf",
            "frappe.desk.form.linked_with.get_linked_docs_to_delete",
            "frappe.desk.form.linked_with.get_submitted_linked_docs",
            "erpnext.controllers.accounts_controller.get_default_taxes_and_charges",
            "erpnext.setup.doctype.company.company.get_default_company_address",
            "erpnext.stock.get_item_details.get_item_tax_template",
            "khitmee_ops.api.transaction_preview.recalculate",
        ):
            key = request_key("POST", "/api/method/" + rpc)
            self.assertTrue(read_request(key), rpc)
            self.assertTrue(live_read("POST", key), rpc)


class FixturePreparationTests(unittest.TestCase):
    class FakeBench:
        item_defaults = {"item_group": "Default Group", "stock_uom": "Nos"}

        def __init__(self, events):
            self.events = events

        def rows(self, doctype, filters, fields=("name",), limit=100):
            self.events.append(("rows", doctype, filters, limit))
            return [{"name": "Products"}] if doctype == "Item Group" else []

        @contextmanager
        def fixture(self, name, description, comment, stock=False):
            self.events.append(("enter-item", name, stock))
            try:
                yield
            finally:
                self.events.append(("exit-item", name, stock))

        @contextmanager
        def customer_fixture(self, token):
            self.events.append(("enter-customer", token))
            try:
                yield "Disposable Customer"
            finally:
                self.events.append(("exit-customer", token))

        @contextmanager
        def sales_order_fixture(self, token, item, customer, *, tax_rate=None):
            self.events.append(("enter-order", token, item, customer, tax_rate))
            try:
                yield token + "-0001"
            finally:
                self.events.append(("exit-order", token))

    def prepare(self, name):
        events = []
        context = {"document": "E2E-abcdef123456", "original": "original", "comment": "comment"}
        with ExitStack() as cleanup:
            prepare_fixture(self.FakeBench(events), cleanup, {"name": name}, context)
        return context, events

    def test_select_link_uses_stock_fixture_and_alternate_group(self):
        context, events = self.prepare("form_select_link")
        self.assertEqual(context["item_group"], "Products")
        self.assertIn(("enter-item", "E2E-abcdef123456", True), events)
        self.assertIn(("rows", "Item Group", [["is_group", "=", 0], ["name", "!=", "Default Group"]], 1), events)

    def test_order_fixture_surrounds_customer_and_item_in_cleanup_order(self):
        context, events = self.prepare("form_grid_totals")
        token = "e2e-abcdef123456"
        self.assertEqual((context["customer"], context["order"]), ("Disposable Customer", token + "-0001"))
        self.assertEqual(context["fixtures"], {"customer": "Disposable Customer", "order": token + "-0001"})
        self.assertEqual([event[0] for event in events], [
            "enter-item", "enter-customer", "enter-order", "exit-order", "exit-customer", "exit-item",
        ])
        self.assertIn(("enter-order", token, "E2E-abcdef123456", "Disposable Customer", 10), events)

    def test_quick_entry_reuses_fixture_uom(self):
        context, _events = self.prepare("form_quick_entry")
        self.assertEqual(context["stock_uom"], "Nos")


class RecordingSupportTests(unittest.TestCase):
    def test_account_tree_can_leave_a_read_pending_but_waits_for_a_write(self):
        with TemporaryDirectory() as scratch:
            page = SimpleNamespace(on=lambda *_: None)
            traffic = Traffic(page, "http://desk.example", Store(scratch), (), account_tree=True)

            class RequestEvent:
                method = "POST"
                post_data_buffer = None
                headers = {}

                def __init__(self, rpc):
                    self.url = "http://desk.example/api/method/" + rpc

            read = RequestEvent("frappe.desk.form.load.getdoc")
            write = RequestEvent("frappe.client.delete")
            traffic.start(read)
            traffic.start(write)
            self.assertTrue(traffic.background(read, allow_tree_reads=True))
            self.assertFalse(traffic.background(write, allow_tree_reads=True))
            self.assertTrue(traffic.drain()[0]["pending"])
            self.assertIn(write, traffic.pending)

    def test_oracle_method_fetch_allows_long_tree_aggregation(self):
        class Response:
            status = 200
            headers = {}

            def dispose(self):
                pass

        class Route:
            def __init__(self):
                self.timeouts = []
                self.fulfilled = False

            def fetch(self, timeout, max_redirects):
                self.timeouts.append(timeout)
                return Response()

            def fulfill(self, response):
                self.fulfilled = True

            def abort(self):
                raise AssertionError("successful response should not abort")

        driver = SimpleNamespace(playwright_error=Exception, page=SimpleNamespace(is_closed=lambda: False))
        route = Route()
        retry_busy_request(driver, route)
        self.assertEqual(route.timeouts, [LONG_ORACLE_REQUEST_MS])
        self.assertGreaterEqual(route.timeouts[0], 110000)
        self.assertTrue(route.fulfilled)

    def test_oracle_method_retry_honors_retry_after(self):
        class Response:
            def __init__(self, status):
                self.status = status
                self.headers = {"retry-after": "0.01"} if status == 429 else {}

            def dispose(self):
                pass

        class Route:
            def __init__(self):
                self.responses = [Response(429), Response(200)]

            def fetch(self, timeout, max_redirects):
                return self.responses.pop(0)

            def fulfill(self, response):
                self.fulfilled = True

            def abort(self):
                raise AssertionError("successful retry should not abort")

        driver = SimpleNamespace(playwright_error=Exception, page=SimpleNamespace(is_closed=lambda: False))
        with patch("record.time.sleep") as sleep:
            retry_busy_request(driver, Route())
        sleep.assert_called_once_with(0.01)

    def test_png_optimizer_is_lossless_and_never_expands(self):
        try:
            from PIL import Image
        except ImportError:
            self.skipTest("Pillow is not installed")
        source = BytesIO()
        Image.new("RGB", (128, 128), (240, 240, 240)).save(source, format="PNG", compress_level=1)
        original = source.getvalue()
        optimized = optimized_png(original)
        self.assertLessEqual(len(optimized), len(original))
        with Image.open(BytesIO(optimized)) as image:
            self.assertEqual((image.size, image.getpixel((64, 64))), ((128, 128), (240, 240, 240)))


class McpTransportTests(unittest.TestCase):
    def test_initialize_and_tools_share_a_connection(self):
        calls = []

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_POST(self):
                request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                calls.append((self.client_address, request["method"], self.headers.get("Mcp-Session-Id")))
                body = canonical_json({"result": {"content": [{"type": "text", "text": "{}"}]}})
                if "id" not in request:
                    body = b""
                self.send_response(200 if body else 202)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Mcp-Session-Id", "test-session")
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_args):
                pass

        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
            thread.start()
            mcp = Mcp(server.server_address[1])
            try:
                mcp.initialize()
                self.assertEqual(mcp.data("list_windows"), {})
            finally:
                mcp.close()
                server.shutdown()
                thread.join()

        self.assertEqual(len({address for address, _, _ in calls}), 1)
        self.assertEqual([(method, session) for _, method, session in calls], [
            ("initialize", None), ("notifications/initialized", "test-session"), ("tools/call", "test-session"),
        ])


class ReplayTests(unittest.TestCase):
    def test_nonempty_output_is_an_invocation_error(self):
        scratch = Path(self.enterContext(TemporaryDirectory()))
        executable = scratch / "native.exe"
        executable.touch()
        out = scratch / "results"
        out.mkdir()
        report = out / "report.json"
        report.write_bytes(b"stale report")
        args = ["replay", "--corpus", str(scratch / "corpus"), "--out", str(out),
                "--native-exe", str(executable)]

        with (patch("sys.argv", args), patch("replay.run_matrix") as run,
              redirect_stderr(StringIO()) as errors, self.assertRaises(SystemExit) as failure):
            replay_main()
        self.assertEqual(failure.exception.code, INVOCATION_ERROR)
        self.assertNotEqual(failure.exception.code, 2)
        self.assertIn("--out must be a fresh directory", errors.getvalue())
        self.assertEqual(report.read_bytes(), b"stale report")
        run.assert_not_called()

    def setUp(self):
        scratch = self.enterContext(TemporaryDirectory())
        self.store = Store(Path(scratch))

    def response(self, message=None, **payload):
        return {"status": 200, "headers": {"content-type": JSON},
                "body": self.store.put("http", canonical_json(payload or {"message": message}))}

    def test_native_client_reads_and_writes_sequence(self):
        read, write = "/api/resource/Item/X", "/api/method/frappe.desk.form.save.savedocs"
        data = canonical_json({"doc": {"name": "X", "description": "new"}})
        read_key, write_key = request_key("GET", read), request_key("POST", write, data, JSON)
        replay = Replay(self.store, {"bootstrap": [], "steps": [
            {"traffic": [{"request": read_key, "response": self.response("old")}]},
            {"traffic": [{"request": write_key, "response": self.response("saved")},
                         {"request": read_key, "response": self.response("new")}]},
        ]})
        url = self.enterContext(serve(replay))

        def call(path, data=None):
            with urlopen(Request(url + path, data, {"Content-Type": JSON}), timeout=2) as result:
                return json.load(result)["message"]

        replay.begin(0)
        self.assertEqual(call(read), "old")
        replay.begin(1)
        self.assertEqual(call(write, data), "saved")
        self.assertEqual(call(read), "new")
        self.assertTrue(request_diff([write_key, read_key], replay.requests(1))["passed"])
        with self.assertRaises(HTTPError) as error:
            call(write, data)
        self.assertEqual(error.exception.code, 404)
        error.exception.close()
        self.assertFalse(request_diff([write_key, read_key], replay.requests(1))["passed"])
        self.assertEqual(replay.requests(1)[-1]["match"], "unmatched")

    def test_independent_reads_can_be_reordered(self):
        first, second = request_key("GET", "/api/a"), request_key("GET", "/api/b")
        actual = [{"request": key, "match": "step"} for key in (second, first)]
        diff = request_diff([first, second], actual)
        self.assertTrue(diff["passed"])
        self.assertEqual((diff["missing"], diff["extra"], diff["unmatched"]), ([], [], []))

    def test_identical_resource_get_sees_the_matched_save(self):
        read = request_key("GET", "/api/resource/Item/X")
        write = request_key("POST", "/api/method/frappe.desk.form.save.savedocs")
        draft = {"doctype": "Item", "name": "X", "description": "draft"}
        saved = {**draft, "description": "saved"}
        replay = Replay(self.store, {"bootstrap": [], "steps": [
            {"traffic": [{"request": read, "response": self.response(data=draft)}]},
            {"traffic": [{"request": write, "response": self.response(docs=[saved])}]},
            {"traffic": []},
        ]})
        replay.begin(0)
        self.assertEqual(json.loads(replay.dispatch(read)[2])["data"], draft)
        self.assertEqual(replay.dispatch(write)[0], 404)
        self.assertEqual(json.loads(replay.dispatch(read)[2])["data"], draft)
        replay.begin(1)
        self.assertEqual(replay.dispatch(write)[0], 200)
        self.assertEqual(json.loads(replay.dispatch(read)[2])["data"], saved)
        replay.begin(2)
        self.assertEqual(json.loads(replay.dispatch(read)[2])["data"], saved)
        self.assertEqual(replay.requests(2)[-1]["match"], "write_readback")

    def test_hybrid_read_is_cached_and_cannot_satisfy_a_write(self):
        read = request_key("POST", "/api/method/frappe.client.get_list")
        write = request_key("POST", "/api/method/frappe.client.delete")
        recorder = unittest.mock.Mock(return_value=self.response("extra"))
        tape = {"bootstrap": [], "steps": [{"traffic": [{"request": write, "response": self.response("saved")}]}]}
        replay = Replay(self.store, tape, recorder)
        replay.begin(0)
        wire = ("POST", read["path"], b"", JSON)
        self.assertEqual(replay.dispatch(read, wire)[0], 200)
        self.assertEqual(replay.dispatch(read, wire)[0], 200)
        recorder.assert_called_once_with(read, *wire)
        diff = request_diff([write], replay.requests())
        self.assertFalse(diff["passed"])
        self.assertEqual(diff["missing"], [write])
        self.assertEqual(diff["native_extra_reads"], 2)
        self.assertEqual(replay.dispatch(write)[0], 200)
        self.assertEqual(replay.dispatch(write, ("POST", write["path"], b"", JSON))[0], 404)
        recorder.assert_called_once()

    def make_error_recorder(self, status, body):
        recorder = object.__new__(NativeExtraRecorder)
        recorder.store = self.store
        recorder.secrets = ("session-material",)
        recorder.bench = SimpleNamespace(url="http://oracle", csrf="session-material")

        class Session:
            def open(self, request, timeout):
                raise HTTPError(request.full_url, status, "error", {"Content-Type": JSON}, BytesIO(body))

        recorder.session = Session()
        return recorder

    def test_native_extra_records_a_stable_permission_response(self):
        key = request_key("POST", "/api/method/frappe.defaults.get_user_default",
                          canonical_json({"key": "Company"}), JSON)
        recorder = self.make_error_recorder(403, b'{"exc_type":"PermissionError","secret":"session-material"}')
        result = recorder.fetch(key, "POST", key["path"], canonical_json({"key": "Company"}), JSON, None)
        self.assertEqual(result["status"], 403)
        self.assertEqual(result["headers"], {"content-type": JSON})
        self.assertEqual(json.loads(self.store.read("http", result["body"])),
                         {"exc_type": "PermissionError", "secret": "[redacted]"})

    def test_native_extra_does_not_preserve_a_transient_server_error(self):
        key = request_key("POST", "/api/method/frappe.defaults.get_user_default",
                          canonical_json({"key": "Company"}), JSON)
        recorder = self.make_error_recorder(500, b'{"exc_type":"InternalError"}')
        self.assertIsNone(recorder.fetch(key, "POST", key["path"], canonical_json({"key": "Company"}), JSON, None))

    def test_native_extra_substitutes_nested_fixture_names_longest_first(self):
        fixture = (
            ("E2E-aaaaaaaaaaaa", "E2E-bbbbbbbbbbbb"),
            ("e2e-aaaaaaaaaaaa", "e2e-bbbbbbbbbbbb"),
            ("e2e-aaaaaaaaaaaa-00001", "e2e-bbbbbbbbbbbb-00001"),
        )
        target = "/api/resource/Sales%20Order/e2e-aaaaaaaaaaaa-00001"
        self.assertEqual(substitute_fixture(target, fixture),
                         "/api/resource/Sales%20Order/e2e-bbbbbbbbbbbb-00001")
        body = b'{"name":"e2e-bbbbbbbbbbbb-00001","customer":"e2e-bbbbbbbbbbbb"}'
        self.assertEqual(substitute_fixture(body, fixture, reverse=True),
                         b'{"name":"e2e-aaaaaaaaaaaa-00001","customer":"e2e-aaaaaaaaaaaa"}')

    def test_a_web_read_can_arrive_later_on_native_without_looking_ahead(self):
        read = request_key("POST", "/api/method/frappe.desk.form.load.getdoc")
        replay = Replay(self.store, {"bootstrap": [], "steps": [
            {"traffic": []},
            {"traffic": [{"request": read, "response": self.response("doc")}]},
            {"traffic": []},
        ]})
        replay.begin(0)
        self.assertEqual(replay.dispatch(read)[0], 404)
        replay.begin(1)
        replay.begin(2)
        self.assertEqual(replay.dispatch(read)[0], 200)

    def test_comment_readback_comes_from_a_matched_web_write(self):
        add = request_key("POST", "/api/method/frappe.desk.form.utils.add_comment")
        read = request_key("GET", "/api/resource/Comment/generated")
        comment = {"name": "generated", "content": "Replay evidence"}
        replay = Replay(self.store, {"bootstrap": [], "steps": [
            {"traffic": [{"request": add, "response": self.response(comment)}]},
        ]})
        replay.begin(0)
        self.assertEqual(replay.dispatch(read)[0], 404)
        self.assertEqual(replay.dispatch(add)[0], 200)
        self.assertEqual(json.loads(replay.dispatch(read)[2]), {"data": comment})
        self.assertEqual(replay.requests()[-1]["match"], "write_readback")

    def test_form_resource_reads_follow_the_recorded_document_and_cancel(self):
        read = request_key("GET", "/api/resource/Sales%20Order/ORDER-1")
        getdoc = request_key("POST", "/api/method/frappe.desk.form.load.getdoc")
        cancel = request_key("POST", "/api/method/frappe.desk.form.save.cancel")
        submitted = {"doctype": "Sales Order", "name": "ORDER-1", "docstatus": 1}
        cancelled = {**submitted, "docstatus": 2}
        replay = Replay(self.store, {"bootstrap": [], "steps": [
            {"traffic": [{"request": getdoc, "response": self.response(docs=[submitted])}]},
            {"traffic": [{"request": cancel, "response": self.response(docs=[cancelled])}]},
        ]})
        replay.begin(0)
        self.assertEqual(json.loads(replay.dispatch(read)[2]), {"data": submitted})
        replay.begin(1)
        self.assertEqual(json.loads(replay.dispatch(read)[2]), {"data": submitted})
        self.assertEqual(replay.dispatch(cancel)[0], 200)
        self.assertEqual(json.loads(replay.dispatch(read)[2]), {"data": cancelled})

    def test_transaction_sync_stamp_is_projected_without_relaxing_pricing_match(self):
        document = {"doctype": "Sales Order", "name": "ORDER-1",
                    "modified": "2026-12-02 22:00:09.265123", "items": []}
        stamp = "2026-12-02T16:30:12.383Z"
        expected = {**document, "__last_sync_on": stamp}
        getdoc = request_key("POST", "/api/method/frappe.desk.form.load.getdoc")
        read = request_key("GET", "/api/resource/Sales%20Order/ORDER-1")
        path = "/api/method/erpnext.stock.get_item_details.apply_price_list"

        def pricing(doc, quantity):
            return request_key("POST", path, canonical_json({
                "doc": doc, "ctx": {"items": [{"qty": quantity}]},
            }), JSON)

        replay = Replay(self.store, {"bootstrap": [], "steps": [
            {"traffic": [{"request": getdoc, "response": self.response(docs=[document])}]},
            {"traffic": [{"request": pricing(expected, 3), "response": self.response([])}]},
        ]})
        replay.begin(0)
        loaded = json.loads(replay.dispatch(read)[2])["data"]
        self.assertEqual(loaded, expected)
        self.assertEqual(json.loads(replay.dispatch(getdoc)[2])["docs"], [expected])
        replay.begin(1)
        self.assertEqual(replay.dispatch(pricing(document, 3))[0], 404)
        self.assertEqual(replay.dispatch(pricing(loaded, 4))[0], 404)
        self.assertEqual(replay.dispatch(pricing(loaded, 3))[0], 200)
        self.assertEqual(replay.transaction_document({**document, "modified": "revision-2"}),
                         {**document, "modified": "revision-2"})

    def test_savedocs_normalizes_the_wire_formats_without_masking_an_edit(self):
        path = "/api/method/frappe.desk.form.save.savedocs"
        web = {"description": '<div class="ql-editor read-mode"><p>Expected\t</p></div>',
               "weight_per_unit": "0", "__onload": {"from_web": True}}
        native = {"description": "Expected", "weight_per_unit": 0.0, "image": None}
        def key(doc):
            return match_key(request_key("POST", path, canonical_json({"doc": doc}), JSON))
        self.assertEqual(key(web), key(native))
        self.assertNotEqual(key(web), key({**native, "description": "Changed"}))

    def test_content_addressed_objects_reject_corruption(self):
        identifier = self.store.put("png", b"test fixture")
        self.assertEqual(self.store.put("png", b"test fixture"), identifier)
        self.store.path("png", identifier).write_bytes(b"corrupt")
        with self.assertRaises(ValueError):
            self.store.read("png", identifier)

    def test_recorder_preserves_response_and_omits_authentication_headers(self):
        page = SimpleNamespace(on=lambda *_: None)
        traffic = Traffic(page, "http://desk.example", self.store, ("session-material",))
        response = SimpleNamespace(
            status=200, headers={"content-type": JSON, "set-cookie": "sid=session-material"},
            body=lambda: b'{"message":"ok","csrf_token":"session-material"}',
        )

        class RequestEvent:
            method = "GET"
            url = "https://asset.example/api/example"
            post_data_buffer = None
            headers = {"authorization": "session-material"}

            def response(self):
                return response

        event = RequestEvent()
        traffic.start(event)
        response.request = event
        traffic.response(response)
        traffic.finish(event)
        row, = traffic.drain()
        self.assertTrue(row["external"])
        self.assertEqual(row["request"]["path"], "/api/example")
        self.assertEqual(row["response"]["headers"], {"content-type": JSON})
        self.assertEqual(json.loads(self.store.read("http", row["response"]["body"])),
                         {"csrf_token": "[redacted]", "message": "ok"})


class CorpusArtifactTests(unittest.TestCase):
    def test_committed_corpus_manifest_digest_needs_no_variables(self):
        with TemporaryDirectory() as scratch:
            root = Path(scratch)
            source = root / "committed"
            source.mkdir()
            oracle = {"erpnext": "16.60.0", "frappe": "16.60.2", "site": "a" * 64}
            Store(source).write_manifest(oracle, {}, {})
            out = root / "out"
            with (patch.object(ci_artifact, "COMMITTED_CORPUS", source),
                  patch.object(ci_artifact, "oracle_variable", return_value=None)):
                self.assertTrue(ci_artifact.copy_committed_corpus(out))
                self.assertTrue((out / "manifest.json").is_file())
                self.assertTrue(ci_artifact.corpus_digest_current("example/repo", out))

    def test_exported_corpus_comes_from_exact_base_revision(self):
        with TemporaryDirectory() as scratch:
            root = Path(scratch)
            repo = root / "repo"
            repo.mkdir()

            def git(*args):
                return subprocess.run(
                    ["git", *args], cwd=repo, check=True,
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                ).stdout.strip()

            git("init")
            source = repo / ci_artifact.COMMITTED_CORPUS_PATH
            (source / "tapes").mkdir(parents=True)
            oracle = {"erpnext": "16.60.0", "frappe": "16.60.2", "site": "a" * 64}
            Store(source).write_manifest(oracle, {}, {})
            (source / "tapes" / ("b" * 64 + ".json")).write_text("{}", encoding="utf-8")
            git("add", ".")
            git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-m", "base")
            base = git("rev-parse", "HEAD")
            Store(source).write_manifest({**oracle, "site": "c" * 64}, {}, {})
            git("add", ".")
            git("-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-m", "head")

            out = root / "out"
            self.assertTrue(ci_artifact.export_committed_corpus(base, out, repo))
            self.assertEqual(Store(out).manifest()["oracle"], oracle)
            self.assertTrue((out / "tapes" / ("b" * 64 + ".json")).is_file())

    def test_freshness_uses_committed_corpus_if_no_successful_run_exists(self):
        with TemporaryDirectory() as scratch:
            out = Path(scratch) / "out"
            with (patch.object(ci_artifact, "workflow_runs", return_value=[]) as runs,
                  patch.object(ci_artifact, "copy_committed_corpus", return_value=True) as copy):
                self.assertTrue(ci_artifact.freshness("example/repo", out, "main"))
            runs.assert_called_once_with(
                "example/repo", "desktop-oracle-tape-freshness.yml", branch="main",
                status="success", per_page=30,
            )
            copy.assert_called_once_with(out)

    def test_freshness_restores_only_default_branch_recordings(self):
        run = {"id": 7, "event": "schedule", "head_branch": "main", "conclusion": "success",
               "head_repository": {"full_name": "example/repo"}}
        with TemporaryDirectory() as scratch:
            out = Path(scratch) / "out"
            with (patch.object(ci_artifact, "workflow_runs", return_value=[{**run, "id": 6, "event": "pull_request"}, run]),
                  patch.object(ci_artifact, "download", return_value=True) as download,
                  patch.object(ci_artifact, "copy_committed_corpus") as copy):
                self.assertTrue(ci_artifact.freshness("example/repo", out, "main"))
            download.assert_called_once_with("example/repo", 7, "synthetic-oracle-tapes", out)
            copy.assert_not_called()

    def test_exact_baseline_must_match_the_corpus_oracle(self):
        with TemporaryDirectory() as scratch:
            root = Path(scratch)
            corpus = root / "corpus"
            corpus.mkdir()
            oracle = {"erpnext": "16.60.0", "frappe": "16.60.2", "site": "a" * 64}
            Store(corpus).write_manifest(oracle, {}, {})
            run = {
                "id": 7, "head_sha": "base-sha", "head_branch": "feat/desktop-polish",
                "event": "push", "head_repository": {"full_name": "example/repo"},
            }

            def check(site):
                def write_baseline(repo, run_id, artifact, out):
                    out.mkdir(parents=True, exist_ok=True)
                    (out / "baseline.json").write_text(json.dumps({
                        "format": FORMAT, "revision": "base-sha",
                        "oracle": {**oracle, "site": site},
                        "corpus_digest": digest(canonical_json(Store(corpus).manifest())),
                        "scenarios": {},
                    }), encoding="utf-8")
                    return True

                out = root / ("baseline-" + site[:1])
                with (patch.object(ci_artifact, "workflow_runs", return_value=[run]),
                      patch.object(ci_artifact, "download", side_effect=write_baseline)):
                    return ci_artifact.baseline(
                        "example/repo", out, "feat/desktop-polish", "base-sha", corpus,
                    )

            self.assertTrue(check("a" * 64))
            self.assertFalse(check("b" * 64))

    def test_corrupt_manifest_oracle_digest_is_rejected(self):
        with TemporaryDirectory() as scratch:
            out = Path(scratch)
            oracle = {"erpnext": "16.60.0", "frappe": "16.60.2", "site": "a" * 64}
            (out / "manifest.json").write_text(json.dumps({
                "schema": 1, "oracle": oracle, "oracle_key": "0" * 64, "scenarios": {}, "failures": {},
            }), encoding="utf-8")
            errors = StringIO()
            with patch.object(ci_artifact, "oracle_variable", return_value=None), redirect_stderr(errors):
                self.assertFalse(ci_artifact.corpus_digest_current("example/repo", out))
            self.assertIn("re-record tapes", errors.getvalue())

    def test_manifest_missing_oracle_metadata_is_rejected(self):
        with TemporaryDirectory() as scratch:
            out = Path(scratch)
            oracle = {"erpnext": "16.60.0"}
            (out / "manifest.json").write_text(json.dumps({
                "schema": 1, "oracle": oracle, "oracle_key": digest(canonical_json(oracle)),
                "scenarios": {}, "failures": {},
            }), encoding="utf-8")
            errors = StringIO()
            with patch.object(ci_artifact, "oracle_variable", return_value=None), redirect_stderr(errors):
                self.assertFalse(ci_artifact.corpus_digest_current("example/repo", out))
            self.assertIn("missing digest metadata", errors.getvalue())
            self.assertIn("Re-record tapes", errors.getvalue())

    def test_manifest_invalid_site_digest_is_rejected(self):
        with TemporaryDirectory() as scratch:
            out = Path(scratch)
            oracle = {"erpnext": "16.60.0", "frappe": "16.60.2", "site": "not-a-sha256"}
            (out / "manifest.json").write_text(json.dumps({
                "schema": 1, "oracle": oracle, "oracle_key": digest(canonical_json(oracle)),
                "scenarios": {}, "failures": {},
            }), encoding="utf-8")
            errors = StringIO()
            with patch.object(ci_artifact, "oracle_variable", return_value=None), redirect_stderr(errors):
                self.assertFalse(ci_artifact.corpus_digest_current("example/repo", out))
            self.assertIn("invalid site digest", errors.getvalue())
            self.assertIn("re-record tapes", errors.getvalue())

    def test_stale_digest_fails_with_re_record_message(self):
        with TemporaryDirectory() as scratch:
            out = Path(scratch)
            Store(out).write_manifest({"erpnext": "16.60.0", "frappe": "16.60.2", "site": "b" * 64}, {}, {})
            env = {
                "KHITMEE_ORACLE_ERPNEXT_VERSION": "16.60.0",
                "KHITMEE_ORACLE_FRAPPE_VERSION": "16.60.2",
                "KHITMEE_ORACLE_SITE_SHA256": "a" * 64,
            }
            errors = StringIO()
            with patch.dict("os.environ", env), redirect_stderr(errors):
                self.assertFalse(ci_artifact.corpus_digest_current("example/repo", out))
            self.assertIn("re-record tapes", errors.getvalue())

    def test_pull_request_desktop_artifact_accepts_exact_head_when_api_omits_prs(self):
        run = {
            "id": 7, "head_sha": "head-sha", "event": "pull_request",
            "conclusion": "success", "status": "completed", "pull_requests": [],
        }

        def write_desktop(repo, run_id, artifact, out):
            out.mkdir(parents=True, exist_ok=True)
            (out / "khitmee-desktop.exe").write_bytes(b"exe")
            return True

        with TemporaryDirectory() as scratch:
            out = Path(scratch) / "desktop"
            with (patch.object(ci_artifact, "workflow_runs", return_value=[run]),
                  patch.object(ci_artifact, "download", side_effect=write_desktop)):
                self.assertTrue(ci_artifact.desktop(
                    "example/repo", out, "head-sha", "base-sha", "139", 0,
                ))


class RepeatTests(unittest.TestCase):
    def test_repeat_reports_mixed_and_consistently_failing_scenarios(self):
        scratch = Path(self.enterContext(TemporaryDirectory()))
        directories = []

        def run(*, out):
            directories.append(out)
            mixed = "PASS" if out.name == "run-01" else "FAIL"
            return {"counts": {"PASS": 1 + (mixed == "PASS"), "FAIL": int(mixed == "FAIL"), "BLOCKED": 1},
                    "scenarios": {"stable": {"status": "PASS"}, "mixed": {"status": mixed},
                                  "unavailable": {"status": "BLOCKED"}}}

        with redirect_stdout(StringIO()) as output:
            self.assertEqual(run_repeated(run, scratch, 2), 2)
        summary = read_evidence(scratch / "repeat-summary.json")
        self.assertEqual(directories, [scratch / "run-01", scratch / "run-02"])
        self.assertEqual(summary["below_100_percent"], {"mixed": {"PASS": 1, "FAIL": 1},
                                                        "unavailable": {"BLOCKED": 2}})
        self.assertEqual(summary["counts"], {"PASS": 3, "FAIL": 1, "BLOCKED": 2})
        self.assertIn("mixed (1/2 PASS, 1 FAIL, 0 BLOCKED)", output.getvalue())


class RatchetTests(unittest.TestCase):
    def test_only_regressions_and_new_write_occurrences_fail(self):
        request = {"method": "POST", "path": "/api/method/save", "args": {"value": "x"}}
        def result(status, *writes):
            return {"status": status, "unmatched_writes": writes}

        base = {"scenarios": {"fixed": result("FAIL"), "broken": result("PASS"),
                              "known": result("FAIL", request), "old": result("FAIL", request)}}
        head = {"scenarios": {"fixed": result("PASS"), "broken": result("BLOCKED"),
                              "known": result("FAIL", request, request), "old": result("FAIL", request),
                              "new": result("FAIL")}}
        selection = {"expected": list(base["scenarios"]), "added": ["new"], "removals": {}}
        regressions, improvements = compare(base, head, selection)
        self.assertEqual(regressions, ["broken: PASS → BLOCKED",
                                       "known: 1 new unmatched POST /api/method/save"])
        self.assertEqual(improvements, ["fixed: FAIL → PASS"])

    def setUp(self):
        self.sale = {"name": "sale", "steps": [{"action": "open_route", "route": "/app/sales-invoice"}]}
        self.other = {"name": "other", "steps": []}
        self.inventory = {"sale": self.sale, "other": self.other}
        self.result = {"status": "PASS", "unmatched_writes": []}
        self.base = {"format": FORMAT, "revision": "base", "oracle": {"site": "site"},
                     "corpus_digest": "corpus", "scenarios": {"sale": self.result, "other": self.result}}

    def selection(self, head, paths=(), approvals=None):
        return plan_impact("base", self.inventory, head, paths, scenario_archetype, approvals or {})

    def test_deleted_scenario_fails_even_if_not_reported(self):
        selection = self.selection({"other": self.other}, ["desktop-frontend/e2e/scenarios/sale.json"])
        self.assertEqual(selection["expected"], ["sale"])
        for status in ("PASS", "FAIL"):
            self.base["scenarios"]["sale"] = {**self.result, "status": status}
            regressions, _ = compare(self.base, {"scenarios": {}}, selection)
            self.assertEqual(regressions, ["sale: missing candidate result (deleted or not replayed)"])

    def test_quarantine_preserves_missing_evidence_blocked_and_unmatched_writes(self):
        selection = self.selection(self.inventory, ["desktop-frontend/e2e/scenarios/sale.json"])
        active = {"sale"}
        write = {"method": "POST", "path": "/api/method/save", "args": {}}
        failure = {"status": "FAIL", "unmatched_writes": []}
        self.assertEqual(compare(self.base, {"scenarios": {"sale": failure}}, selection, active), ([], []))
        _, improvements = compare({"scenarios": {"sale": failure}},
                                  {"scenarios": {"sale": self.result}}, selection, active)
        self.assertEqual(improvements, [])
        for candidate, regression in (
            ({}, "sale: missing candidate result (deleted or not replayed)"),
            ({"sale": {**failure, "status": "BLOCKED"}}, "sale: PASS → BLOCKED"),
            ({"sale": {**failure, "unmatched_writes": [write]}}, "sale: 1 new unmatched POST /api/method/save"),
        ):
            self.assertEqual(compare(self.base, {"scenarios": candidate}, selection, active)[0], [regression])

    def test_ratchet_reports_quarantine_and_enforces_expiry_from_base(self):
        selection = self.selection(self.inventory, ["desktop-frontend/e2e/scenarios/sale.json"])
        scratch = Path(self.enterContext(TemporaryDirectory()))
        report, baseline, plan = (scratch / name for name in ("report.json", "baseline.json", "plan.json"))
        report.write_bytes(canonical_json({**self.base, "scenarios": {"sale": {"status": "FAIL"}}}))
        baseline.write_bytes(canonical_json(self.base))
        plan.write_bytes(canonical_json(selection))
        args = ["ratchet", "--report", str(report), "--revision", "head", "--baseline", str(baseline),
                "--base-revision", "base", "--selection", str(plan)]
        for expires, code, prefix in (("2099-01-01", 0, "Quarantined"),
                                      ("2000-01-01", 1, "Expired quarantine")):
            with self.subTest(expires=expires):
                record = {"sale": {"owner": "@owner", "reason": "Known flake", "expires": expires}}
                with (patch("sys.argv", args), redirect_stdout(StringIO()) as output,
                      patch("ratchet.subprocess.check_output",
                            side_effect=[QUARANTINE_PATH.encode(), canonical_json(record)]) as git):
                    self.assertEqual(ratchet_main(), code)
                git.assert_called_with(["git", "show", f"base:{QUARANTINE_PATH}"])
                self.assertIn(f"{prefix}: sale: PASS → FAIL, owner @owner, expiry {expires} UTC", output.getvalue())

    def test_rename_requires_evidence_for_the_original_id(self):
        selection = self.selection({"other": self.other, "renamed": {**self.sale, "name": "renamed"}})
        self.assertEqual(selection["expected"], ["sale"])
        self.assertEqual(selection["added"], ["renamed"])
        regressions, _ = compare(self.base, {"scenarios": {"renamed": self.result}}, selection)
        self.assertEqual(regressions, ["sale: missing candidate result (deleted or not replayed)"])

    def test_empty_inventory_cannot_produce_a_no_impact_plan(self):
        with self.assertRaisesRegex(ValueError, "inventories must both be nonempty"):
            self.selection({})

    def test_desktop_and_tooling_changes_require_all_base_selected_results(self):
        selection = self.selection(self.inventory, [APP + "src/main.rs", "desktop-frontend/oracle/tapes/impact.py"])
        self.assertFalse(selection["no_impact"])
        self.assertEqual(selection["expected"], ["other", "sale"])
        for outcomes, missing in (({}, ("other", "sale")), ({"sale": self.result}, ("other",))):
            with self.subTest(outcomes=outcomes):
                self.assertEqual(compare(self.base, {"scenarios": outcomes}, selection)[0], [
                    f"{name}: missing candidate result (deleted or not replayed)" for name in missing
                ])

    def test_removal_requires_a_reason_bound_to_the_base_definition(self):
        head = {"other": self.other}
        record = {"scenario_hash": digest(canonical_json(self.sale)), "reason": "Legacy route retired"}
        selection = self.selection(head, approvals={"sale": record})
        self.assertEqual(selection["removals"], {"sale": "Legacy route retired"})
        self.assertEqual(compare(self.base, {"scenarios": {}}, selection), ([], []))
        self.assertFalse(self.selection(head, approvals={"sale": {**record, "scenario_hash": "old"}})["removals"])

    def test_verified_no_impact_still_checks_baseline_identity(self):
        selection = self.selection(self.inventory, ["docs/architecture.md"])
        self.assertIs(selection["no_impact"], True)
        scratch = Path(self.enterContext(TemporaryDirectory()))
        report, baseline, plan = (scratch / name for name in ("report.json", "baseline.json", "plan.json"))
        report.write_bytes(canonical_json({**self.base, "scenarios": {}}))
        baseline.write_bytes(canonical_json(self.base))
        plan.write_bytes(canonical_json(selection))
        args = ["ratchet", "--report", str(report), "--revision", "head", "--baseline", str(baseline),
                "--base-revision", "base", "--selection", str(plan)]
        with patch("sys.argv", args), patch("ratchet.base_quarantine", return_value={}):
            self.assertEqual(ratchet_main(), 0)
            baseline.write_bytes(canonical_json({**self.base, "revision": "wrong"}))
            with self.assertRaises(SystemExit), redirect_stderr(StringIO()) as errors:
                ratchet_main()
            self.assertIn("Baseline revision", errors.getvalue())
        with self.assertRaisesRegex(ValueError, "corpus differs"):
            check_identity(self.base, {**self.base, "corpus_digest": "different"}, "base")

    def test_duplicate_result_ids_are_rejected(self):
        report = Path(self.enterContext(TemporaryDirectory())) / "report.json"
        report.write_text('{"scenarios":{"sale":{},"sale":{}}}', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Duplicate evidence key: sale"):
            read_evidence(report)


class ImpactTests(unittest.TestCase):
    def test_impact_selection(self):
        scenarios = load_scenarios(SCENARIO_DIRS)

        def selected(*paths):
            return select_scenarios(scenarios, paths, scenario_archetype)

        self.assertEqual(selected("docs/architecture.md"), [])
        self.assertEqual(selected("desktop-frontend/e2e/scenarios/form_save.json"), ["form_save"])
        form = selected(APP + "ui/frappe_form.slint")
        self.assertIn("form_save", form)
        self.assertIn("list_open_back", form)
        self.assertNotIn("oracle_app_item_view_dashboard", form)
        self.assertEqual(selected(APP + "ui/shell.slint"), list(scenarios))
        self.assertEqual(selected("desktop-frontend/e2e/scenarios/removed.json"), list(scenarios))

    def test_replay_tooling_changes_select_every_scenario(self):
        scenarios = load_scenarios(SCENARIO_DIRS)
        for path in (
            ".github/workflows/support/isolated-tape-replay.py",
            ".github/workflows/support/helpers/new_helper.py",
            "desktop-frontend/oracle/tapes/build_ci.ps1",
            "desktop-frontend/oracle/tapes/replay.py",
            "desktop-frontend/e2e/drivers/native.py",
        ):
            with self.subTest(path=path):
                selection = plan_impact("base", scenarios, scenarios, [path], scenario_archetype, {})
                self.assertEqual(selection["expected"], sorted(scenarios))
                self.assertFalse(selection["no_impact"])


class ReplayWorkflowTests(unittest.TestCase):
    POWERSHELL_BLOCK = r"((?:^ {10}[^\n]*\n|^\n(?= {10}))+)"

    def setUp(self):
        root = Path(__file__).resolve().parents[3]
        self.workflow = (root / ".github/workflows/desktop-oracle-tapes.yml").read_text(encoding="utf-8")
        spec = importlib.util.spec_from_file_location("isolated_replay", root / ".github/workflows/support/isolated-tape-replay.py")
        self.isolation = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.isolation)

    def test_pull_request_verdict_uses_frozen_inputs_and_base_executable_tools(self):
        build, remainder = self.workflow.split("\n  replay:\n")
        replay, verdict = remainder.split("\n  replay-verdict:\n")
        freeze_inputs = replay.index("name: Freeze the verdict inputs before running candidate code")
        self.assertIn("name: Build the dev fallback", build)
        self.assertNotIn("name: Build the dev fallback", replay)
        self.assertIn("needs: candidate-build", replay)
        self.assertIn("artifact-ids: ${{ needs.candidate-build.outputs.executable-id }}", replay)
        self.assertLess(freeze_inputs, replay.index("name: Replay selected Desk scenarios"))
        self.assertIn("git -C $env:GITHUB_WORKSPACE worktree add --detach $source $env:PR_BASE", replay)
        self.assertIn("$source = Join-Path $env:RUNNER_TEMP 'tape-base-source'", replay)
        self.assertIn("working-directory: ${{ env.TAPE_SOURCE }}/desktop-frontend", replay)
        self.assertIn("$env:CARGO_HOME = Join-Path $env:RUNNER_TEMP 'oracle-integration-cargo'", replay)
        self.assertIn("import impact", replay)
        self.assertIn('"$env:TAPE_TOOLS/replay.py" --corpus corpus --out $out', replay)
        self.assertIn("path: ${{ steps.replay-selected.outputs.report-path }}", replay)
        self.assertIn("candidate-report-sha256: ${{ steps.replay-selected.outputs.report-sha256 }}", replay)
        self.assertIn("ready_for_review", self.workflow)
        self.assertNotIn("pull_request_target:", self.workflow)
        self.assertNotIn(": write", self.workflow)
        self.assertNotIn("secrets.", self.workflow)
        self.assertIn("ref: ${{ github.event.pull_request.base.sha }}", verdict)
        self.assertIn("artifact-ids: ${{ env.VERDICT_INPUTS_ID }}", verdict)
        self.assertIn("CANDIDATE_REPORT_SHA256: ${{ needs.replay.outputs.candidate-report-sha256 }}", verdict)
        self.assertIn("desktop-frontend/oracle/tapes/ratchet.py --report candidate-report/report.json", verdict)
        self.assertIn("--selection verdict-inputs/tape-selection.json", verdict)

    def run_workflow_step(self, name, cwd, env, setup=""):
        block = re.search(rf"^      - name: {re.escape(name)}\n.*?^        run: \|\n"
                          + self.POWERSHELL_BLOCK, self.workflow, re.MULTILINE | re.DOTALL)
        script = cwd / "workflow-step.ps1"
        script.write_text("$ErrorActionPreference = 'Stop'\n" + dedent(setup) + dedent(block[1]), encoding="utf-8")
        with patch.dict("os.environ", env):
            return subprocess.run(["pwsh", "-NoProfile", "-File", str(script)], cwd=cwd,
                                  capture_output=True, text=True)

    @unittest.skipUnless(shutil.which("pwsh"), "PowerShell is required to run Windows workflow steps")
    def test_selected_replay_only_seals_a_report_from_its_fresh_directory(self):
        scratch = Path(self.enterContext(TemporaryDirectory()))
        workspace = scratch / "checkout"
        planted = workspace / "tape-results" / "report.json"
        planted.parent.mkdir(parents=True)
        planted.write_bytes(b"stale report")
        runner_temp = scratch / "runner temp"
        base = runner_temp / "tape-base-source"
        base.mkdir(parents=True)
        outputs = scratch / "step-outputs"
        wrapper_path = Path(".github/workflows/support/isolated-tape-replay.py")
        candidate_wrapper = workspace / wrapper_path
        candidate_wrapper.parent.mkdir(parents=True)
        candidate_wrapper.write_text(
            "from pathlib import Path\nPath(__file__).with_suffix('.ran').touch()\n", encoding="utf-8"
        )
        wrapper = base / wrapper_path
        wrapper.parent.mkdir(parents=True)
        executable = base / "tape-build/khitmee-desktop.exe"
        executable.parent.mkdir()
        executable.touch()
        wrapper.write_text(dedent("""\
            import os
            from pathlib import Path
            import sys

            worktree, tools, exe, out = map(Path, sys.argv[1:5])
            assert sys.flags.isolated
            assert worktree.resolve() == Path.cwd()
            assert tools == worktree / 'desktop-frontend/oracle/tapes'
            assert Path(__file__).is_relative_to(worktree)
            assert not Path.cwd().is_relative_to(Path(os.environ['GITHUB_WORKSPACE']))
            assert exe.name == 'khitmee-desktop.exe' and exe.is_file()
            assert exe.parent.name.startswith('oracle-tape-')
            assert not exe.resolve().is_relative_to(Path.cwd())
            assert os.environ['TAPE_ISOLATION_ACCOUNT'].startswith('Tape')
            assert os.environ['TAPE_ISOLATION_PASSWORD']
            assert out.parent.resolve() == Path(os.environ['RUNNER_TEMP']).resolve()
            assert [p.name for p in out.iterdir()] == ['acl-probe']
            (out / 'acl-probe').unlink()
            if os.environ['WRITE_REPORT']:
                (out / 'report.json').write_bytes(b'fresh blocked report')
            sys.exit(int(os.environ['REPLAY_STATUS']))
            """), encoding="utf-8")
        env = {"RUNNER_TEMP": str(runner_temp), "GITHUB_OUTPUT": str(outputs), "PR_BASE": "base",
               "TAPE_SOURCE": str(base), "TAPE_TOOLS": str(base / "desktop-frontend/oracle/tapes"),
               "SystemDrive": str(scratch), "GITHUB_WORKSPACE": str(workspace),
               "RUNNER_TOOL_CACHE": str(scratch)}
        setup = """
            function Write-Output { param([string]$Message) }
            function New-LocalUser { @{ SID = @{ Value = 'S-1-5-21-1' } } }
            function Remove-LocalUser {}
            function Get-LocalGroup { 'Users' }
            function Get-LocalGroupMember { @{ SID = @{ Value = 'S-1-5-21-1' } } }
            function Add-LocalGroupMember {}
            function icacls.exe { $global:LASTEXITCODE = 0 }
            """
        for code, write_report, expected_return in ((2, "", 1), (3, "yes", 3), (2, "yes", 0)):
            with self.subTest(code=code, write_report=write_report):
                outputs.write_bytes(b"")
                result = self.run_workflow_step("Replay selected Desk scenarios", base,
                                                {**env, "REPLAY_STATUS": str(code), "WRITE_REPORT": write_report}, setup)
                self.assertEqual(result.returncode, expected_return, result.stdout + result.stderr)
                recorded = dict(line.split("=", 1) for line in outputs.read_text().splitlines())
                self.assertEqual(Path(recorded["evidence-path"]).parent.resolve(), runner_temp.resolve())
                if expected_return:
                    self.assertNotIn("report-path", recorded)
                    self.assertNotIn("report-sha256", recorded)
                else:
                    self.assertIn(f"Running trusted isolation wrapper from PR base base at {wrapper}", result.stdout)
                    report = Path(recorded["report-path"])
                    self.assertEqual(report.parent, Path(recorded["evidence-path"]))
                    self.assertEqual(recorded["report-sha256"].lower(), digest(report.read_bytes()))
        self.assertEqual(len(list(runner_temp.glob("oracle-tape-replay-*"))), 3)
        self.assertEqual(planted.read_bytes(), b"stale report")
        self.assertFalse(candidate_wrapper.with_suffix(".ran").exists())

    @unittest.skipUnless(shutil.which("pwsh"), "PowerShell is required to run Windows workflow steps")
    def test_checkout_fails_closed_when_only_the_candidate_has_a_wrapper(self):
        scratch = Path(self.enterContext(TemporaryDirectory()))
        workspace = scratch / "checkout"
        runner_temp = scratch / "runner temp"
        runner_temp.mkdir()
        wrapper = workspace / ".github/workflows/support/isolated-tape-replay.py"
        wrapper.parent.mkdir(parents=True)
        wrapper.touch()
        env_file = scratch / "step-env"
        result = self.run_workflow_step(
            "Check out the exact PR base tooling", runner_temp,
            {"RUNNER_TEMP": str(runner_temp), "GITHUB_WORKSPACE": str(workspace),
             "PR_BASE": "base", "GITHUB_ENV": str(env_file)},
            """
            function git {
              New-Item -Type Directory -Path $args[5] | Out-Null
              $global:LASTEXITCODE = 0
            }
            """,
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("The PR base lacks the trusted isolation wrapper.", result.stderr)
        self.assertFalse(env_file.exists())

    @unittest.skipUnless(shutil.which("pwsh"), "PowerShell is required to run Windows workflow steps")
    def test_wrapper_only_diff_selects_all_with_the_previous_base_selector(self):
        scratch = Path(self.enterContext(TemporaryDirectory()))
        workspace = scratch / "checkout"
        workspace.mkdir()
        desktop = workspace / "desktop-frontend"
        repo_desktop = Path(__file__).resolve().parents[2]
        tools = desktop / "oracle/tapes"
        tools.mkdir(parents=True)
        shutil.copyfile(repo_desktop / "oracle/tapes/tape.py", tools / "tape.py")
        selector = (repo_desktop / "oracle/tapes/impact.py").read_text(encoding="utf-8")
        (tools / "impact.py").write_text(
            selector.replace('    ".github/workflows/support/*": {ALL},\n', ""), encoding="utf-8"
        )
        for directory in ("e2e", "oracle/crawler/scenarios"):
            shutil.copytree(repo_desktop / directory, desktop / directory, ignore=shutil.ignore_patterns("__pycache__"))
        wrapper = workspace / ".github/workflows/support/isolated-tape-replay.py"
        wrapper.parent.mkdir(parents=True)
        wrapper.write_text("# base wrapper\n", encoding="utf-8")

        def git(*args):
            return subprocess.check_output(
                ["git", "-C", str(workspace), "-c", "user.email=tape@example.invalid",
                 "-c", "user.name=Tape Test", "-c", "commit.gpgsign=false", *args],
                text=True, stderr=subprocess.PIPE,
            ).strip()

        git("init")
        git("add", ".")
        git("commit", "-m", "Base")
        base = git("rev-parse", "HEAD")
        wrapper.write_text("# candidate wrapper\n", encoding="utf-8")
        git("commit", "-am", "Change only the wrapper")
        trusted = scratch / "trusted base"
        git("worktree", "add", "--detach", str(trusted), base)
        result = self.run_workflow_step(
            "Freeze the replay selection from the base revision", trusted,
            {"PR_BASE": base, "GITHUB_SHA": git("rev-parse", "HEAD"),
             "TAPE_TOOLS": str(trusted / "desktop-frontend/oracle/tapes")},
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        selection = json.loads((trusted / "tape-selection.json").read_text(encoding="utf-8"))
        self.assertEqual(selection["expected"], sorted(load_scenarios(SCENARIO_DIRS)))
        self.assertFalse(selection["no_impact"])

    def test_isolated_replay_preserves_the_transaction_clock(self):
        self.assertIn("KHITMEE_TAPE_TRANSACTION_CLOCK", self.isolation.Launcher.replay_environment)

    def test_isolated_launcher_forwards_replay_settings_without_runner_environment(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        executable = root / "khitmee-desktop.exe"
        with patch.dict("os.environ", {"SystemRoot": "C:/Windows", "ProgramFiles": "C:/Program Files"}):
            launcher = self.isolation.Launcher(root, "TapeUser", "test-sid", "test-credential", executable)
        seed = root / "desktop-state.json"
        seed.write_bytes(b"viewport")
        with (patch.object(self.isolation, "IsolatedProcess") as process,
              patch.object(self.isolation.subprocess, "run") as acl):
            launcher.popen([str(executable), "/app"],
                           env={"SLINT_MCP_PORT": "1234", "GITHUB_OUTPUT": "runner-only", "KHITMEE_STATE_DIR": str(root)},
                           cwd=root, stdout=None, stderr=None)
        argv, env, scratch, account, _ = process.call_args.args
        self.assertEqual(argv, [str(executable), "/app"])
        self.assertEqual(account, "TapeUser")
        self.assertEqual(launcher.launched, 1)
        self.assertEqual(env["SLINT_MCP_PORT"], "1234")
        self.assertNotIn("GITHUB_OUTPUT", env)
        self.assertEqual(Path(env["KHITMEE_STATE_DIR"]), scratch)
        self.assertEqual((scratch / seed.name).read_bytes(), b"viewport")
        self.assertIn("*test-sid:(OI)(CI)(M)", acl.call_args.args[0])

    def permission_probe_fixture(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        executable = root / "khitmee-desktop.exe"
        executable.touch()
        protected = []
        for name in ("tape selection.json", "replay.py", "acl-probe", executable.name):
            path = root / name
            path.write_bytes(name.encode())
            protected.append(path)
        with patch.dict("os.environ", {"SystemRoot": "C:/Windows", "ProgramFiles": "C:/Program Files"}):
            launcher = self.isolation.Launcher(root, "TapeUser", "test-sid", "test-credential", executable)
        return root, launcher, protected

    def test_isolated_permission_probe_uses_cmd_builtins_without_runner_environment(self):
        root, launcher, protected = self.permission_probe_fixture()
        with (patch.object(self.isolation, "IsolatedProcess") as process,
              patch.object(self.isolation.subprocess, "run") as acl):
            probe = process.return_value
            probe.wait.return_value = 0
            probe.poll.return_value = 0
            with redirect_stdout(StringIO()):
                launcher.verify_permissions(protected)
        argv, env, scratch, account, password = process.call_args.args
        self.assertEqual(argv, [str(launcher.system_root / "System32/cmd.exe"), "/d", "/e:on", "/v:off", "/c",
                                str(root / "verify-permissions.cmd")])
        self.assertEqual((account, password), ("TapeUser", "test-credential"))
        self.assertEqual(Path(env["KHITMEE_STATE_DIR"]), scratch)
        self.assertNotIn("GITHUB_OUTPUT", env)
        self.assertNotIn("GITHUB_WORKSPACE", env)
        for index, path in enumerate(protected):
            self.assertEqual(env[f"TAPE_PROTECTED_{index}"], str(path.resolve()))
        self.assertIn("*test-sid:(OI)(CI)(M)", acl.call_args.args[0])
        probe.wait.assert_called_once_with(timeout=30)
        script = (root / "verify-permissions.cmd").read_bytes().decode("ascii")
        self.assertTrue(script.startswith("@echo off\r\n"))
        self.assertIn('>"%KHITMEE_STATE_DIR%\\probe.txt" echo probe || exit /b 1', script)
        for index in range(len(protected)):
            self.assertIn(f"if not defined TAPE_PROTECTED_{index} exit /b 1", script)
            self.assertIn(f'>>"%TAPE_PROTECTED_{index}%" type nul && exit /b 1', script)
        self.assertTrue(script.endswith("exit /b 0\r\n"))
        self.assertNotIn("powershell", script.lower())
        self.assertNotIn("icacls", script.lower())
        self.assertNotIn(str(protected[0]), script)

    @unittest.skipUnless(os.name == "nt", "cmd.exe probe behavior requires Windows")
    def test_cmd_permission_probe_batch_write_checks(self):
        root, launcher, protected = self.permission_probe_fixture()
        with (patch.object(self.isolation, "IsolatedProcess") as process,
              patch.object(self.isolation.subprocess, "run")):
            probe = process.return_value
            probe.wait.return_value = 0
            probe.poll.return_value = 0
            with redirect_stdout(StringIO()):
                launcher.verify_permissions(protected)
        argv, env, scratch, _, _ = process.call_args.args
        original = [path.read_bytes() for path in protected]
        writable = subprocess.run(argv, env=env, cwd=scratch, capture_output=True)
        self.assertEqual(writable.returncode, 1, writable.stdout + writable.stderr)
        self.assertTrue((scratch / "probe.txt").read_bytes().startswith(b"probe"))
        self.assertEqual([path.read_bytes() for path in protected], original)
        denied_env = {**env, **{f"TAPE_PROTECTED_{index}": str(root) for index in range(len(protected))}}
        denied = subprocess.run(argv, env=denied_env, cwd=scratch, capture_output=True)
        self.assertEqual(denied.returncode, 0, denied.stdout + denied.stderr)
        self.assertEqual([path.read_bytes() for path in protected], original)

    def test_isolated_permission_probe_rejects_failure(self):
        _, launcher, protected = self.permission_probe_fixture()
        with (patch.object(self.isolation, "IsolatedProcess") as process,
              patch.object(self.isolation.subprocess, "run")):
            probe = process.return_value
            probe.wait.return_value = 1
            probe.poll.return_value = 1
            with self.assertRaisesRegex(RuntimeError, "permission probe failed"):
                launcher.verify_permissions(protected)

    def test_isolated_permission_probe_requires_real_targets(self):
        root, launcher, protected = self.permission_probe_fixture()
        with (patch.object(self.isolation, "IsolatedProcess") as process,
              patch.object(self.isolation.subprocess, "run")):
            for targets in ([], [root / "missing"], [root]):
                with self.subTest(targets=targets), self.assertRaisesRegex(RuntimeError, "permission probe"):
                    launcher.verify_permissions(targets)
        process.assert_not_called()
        self.assertEqual([path.read_bytes() for path in protected],
                         [name.encode() for name in ("tape selection.json", "replay.py", "acl-probe", "khitmee-desktop.exe")])

    def test_isolated_replay_rejects_a_tooling_tree_change(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        driver = root / "replay.py"
        driver.write_bytes(b"base driver")
        self.assertEqual(self.isolation.run_checked(root, lambda: 2), 2)
        for changed in (driver, root / "unexpected.py"):
            with self.subTest(changed=changed.name), self.assertRaisesRegex(RuntimeError, "worktree changed"):
                self.isolation.run_checked(root, lambda: changed.write_bytes(b"modified"))

    @unittest.skipUnless(shutil.which("pwsh"), "PowerShell is required to run Windows workflow steps")
    def test_verdict_only_runs_the_base_ratchet_with_a_matching_report_hash(self):
        scratch = Path(self.enterContext(TemporaryDirectory()))
        report = scratch / "candidate-report" / "report.json"
        report.parent.mkdir()
        report.write_bytes(b"fresh report")
        ratchet = scratch / "desktop-frontend/oracle/tapes/ratchet.py"
        ratchet.parent.mkdir(parents=True)
        ratchet.write_text("print('ratchet invoked')\n", encoding="utf-8")
        match = digest(report.read_bytes())
        for hash_value, expected_return in (("", 1), (digest(b"stale report"), 1), (match, 0)):
            with self.subTest(hash_value=hash_value):
                result = self.run_workflow_step("Compare the candidate report with the frozen base selection",
                                                scratch, {"CANDIDATE_REPORT_SHA256": hash_value, "PR_HEAD": "head",
                                                          "PR_BASE": "base"})
                self.assertEqual(result.returncode, expected_return, result.stdout + result.stderr)
                self.assertEqual("ratchet invoked" in result.stdout, expected_return == 0)

    @unittest.skipUnless(shutil.which("pwsh"), "PowerShell is required to parse Windows workflow steps")
    def test_powershell_steps_parse(self):
        run_blocks = re.findall(r"^        run: \|\n" + self.POWERSHELL_BLOCK, self.workflow, re.MULTILINE)
        self.assertEqual(len(run_blocks), self.workflow.count("        run: |\n"))
        script = Path(self.enterContext(TemporaryDirectory())) / "workflow-steps.ps1"
        script.write_text("\n\n".join(dedent(block) for block in run_blocks), encoding="utf-8")
        command = """
          $parseErrors = $null
          $null = [System.Management.Automation.Language.Parser]::ParseFile($env:TAPE_STEP_TEST, [ref]$null, [ref]$parseErrors)
          if ($parseErrors) { $parseErrors | Out-String; exit 1 }
        """
        with patch.dict("os.environ", {"TAPE_STEP_TEST": str(script)}):
            result = subprocess.run(["pwsh", "-NoProfile", "-Command", command], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
