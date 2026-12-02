"""Offline tests for safety, capture, and deterministic artifacts."""

import importlib.util
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from artifacts import Corpus, entry_name
from behavior import action_name, delta, identity, route_example, safe_action
from crawl import action_candidates, probe, reached, runner_route
from discovery import Target, plan
from disposable import EDIT, PREFIX, SAVE_RPC, permits_kanban_save, permits_save
from transport import Desk, Pacer, request_allowed, request_arguments


ROOT = Path(__file__).resolve().parent
SCENARIO = importlib.util.spec_from_file_location(
    "runner_scenario", ROOT.parents[1] / "e2e" / "scenario.py",
)
runner = importlib.util.module_from_spec(SCENARIO)
SCENARIO.loader.exec_module(runner)


def element(**changes):
    return {"id": "7", "kind": "field", "disabled": False, "label": "",
            "dataLabel": "", "field": "customer", "type": "Link", "href": "",
            "modal": False, "role": "input", "expandable": False, **changes}


class FakePage:
    def __init__(self):
        self.actions = []
        self.keyboard = self

    def locator(self, selector):
        self.actions.append(selector)
        return self

    def focus(self, timeout):
        self.actions.append("focus")

    def click(self, timeout):
        self.actions.append("click")

    def press(self, keys):
        self.actions.append(keys)


class SafetyTests(unittest.TestCase):
    def test_save_capability_binds_one_document_and_one_edit(self):
        name = PREFIX + "1" * 32
        doc = {"name": name, "doctype": "UOM", "uom_name": name, "enabled": 0,
               "docstatus": 0, "description": EDIT}
        body = {"action": "Save", "doc": doc}
        self.assertTrue(permits_save(name, {}, "POST", SAVE_RPC, {}, body))
        for changes in ({"name": PREFIX + "2" * 32}, {"doctype": "Item"}, {"enabled": 1},
                        {"__newname": "real UOM"}, {"__islocal": 1}, {"docstatus": 1}):
            self.assertFalse(permits_save(name, {}, "POST", SAVE_RPC, {},
                                          {**body, "doc": {**doc, **changes}}))
        for action in ("Submit", "Cancel", "Update", "Delete"):
            self.assertFalse(permits_save(name, {}, "POST", SAVE_RPC, {}, {**body, "action": action}))

    def test_kanban_save_capability_is_limited_to_owned_child_columns(self):
        name = PREFIX + "grid-" + "1" * 32
        row = {"name": "row123", "doctype": "Kanban Board Column", "parent": name,
               "parentfield": "columns", "parenttype": "Kanban Board", "docstatus": 0,
               "idx": 1, "column_name": "Open", "status": "Active", "indicator": "Gray"}
        baseline = {"name": name, "doctype": "Kanban Board", "kanban_board_name": name,
                    "reference_doctype": "ToDo", "field_name": "status", "docstatus": 0,
                    "private": 0, "use_kanban_v2": 1, "columns": [row]}
        doc = {key: value for key, value in baseline.items() if key != "columns"}
        doc["columns"] = [{**row, "column_name": "Open Edited"},
                          {**row, "name": "newrow1", "idx": 2, "column_name": "e2e-crawler-row"}]
        body = {"action": "Save", "doc": doc}
        self.assertTrue(permits_kanban_save(name, baseline, "POST", SAVE_RPC, {}, body))
        new_row = {**row, "name": "newrow2", "idx": 2, "column_name": "e2e-crawler-row", "order": ""}
        self.assertTrue(permits_kanban_save(name, baseline, "POST", SAVE_RPC, {},
                                            {**body, "doc": {**doc, "columns": [row, new_row]}}))
        for column in ("", "status'); DROP TABLE", "Unexpected"):
            changed = {**doc, "columns": [{**row, "column_name": column}]}
            self.assertFalse(permits_kanban_save(name, baseline, "POST", SAVE_RPC, {},
                                                 {**body, "doc": changed}), column)
        for changes in ({"reference_doctype": "Item"}, {"field_name": "priority"},
                        {"owner": "attacker"}, {"docstatus": 1}):
            self.assertFalse(permits_kanban_save(name, baseline, "POST", SAVE_RPC, {},
                                                 {**body, "doc": {**doc, **changes}}))
        changed_row = {**row, "order": "1); malicious"}
        self.assertFalse(permits_kanban_save(name, baseline, "POST", SAVE_RPC, {},
                                             {**body, "doc": {**doc, "columns": [changed_row]}}))

    def test_deny_list_applies_even_to_elements_with_safe_roles(self):
        for label in ("Submit", "Cancel", "Save", "Delete", "Amend", "Email", "Send",
                      "Assign to Me", "Download PDF", "Edit", "Archive"):
            with self.subTest(label=label):
                self.assertIsNone(safe_action(element(label=label, kind="menu")))
        self.assertIsNone(safe_action(element(kind="menu", dataLabel="Delete")))
        self.assertIsNone(safe_action(element(kind="menu", href="/app/%64elete")))
        self.assertIsNone(safe_action(element(type="Password")))
        self.assertIsNone(safe_action(element(kind="sidebar", href="https://elsewhere.invalid/app/selling")))
        self.assertIsNone(safe_action(element(kind="menu-item", label="Yes", modal=True)))

    def test_browser_firewall_rejects_mutations_and_command_overrides(self):
        read = "/api/method/frappe.desk.reportview.get"
        self.assertTrue(request_allowed("POST", read, {}, {"doctype": "Item"}, "xhr"))
        for method, path, query, body in (
            ("GET", "/api/method/frappe.client.delete", {}, {}),
            ("POST", "/api/method/frappe.desk.form.save.savedocs", {}, {}),
            ("POST", "/api/resource/Item", {}, {}),
            ("DELETE", "/api/resource/Item/e2e-crawler-lookalike", {}, {}),
            ("GET", "/app/item", {"cmd": "frappe.client.delete"}, {}),
            ("POST", read, {}, {"cmd": "frappe.client.delete"}),
            ("POST", read, {"cmd": "frappe.desk.reportview.get"}, {"cmd": ["frappe.desk.reportview.get"]}),
            ("POST", read, {}, {"_method": "DELETE"}),
            ("POST", read, {}, None),
        ):
            self.assertFalse(request_allowed(method, path, query, body, "xhr"), (method, path))

    def test_form_and_json_arguments_never_emit_values(self):
        for body, content_type in (
            ("filters=%7B%22customer%22%3A%22secret%22%7D&start=1&flag=true&text=Alice",
             "application/x-www-form-urlencoded"),
            ('{"filters":{"customer":"secret"},"start":1,"flag":true,"text":"Alice"}', "application/json"),
        ):
            query, form = request_arguments(
                "https://private.invalid/api/resource/Item/private-document?name=private", body, content_type,
            )
            info = Desk.describe("GET", "/api/resource/Item/private-document", query, form, 200)
            self.assertEqual(info, {"method": "GET", "path": "/api/resource/{doctype}/{document}",
                                    "query": {"name": "string"}, "status": 200,
                                    "form": {"filters": "object", "start": "integer",
                                             "flag": "boolean", "text": "string"}})
        self.assertIsNone(identity(element(label="private customer name"))["label"])
        self.assertEqual(route_example(["Form", "Item", "private name"], set()), "/app/item/{document}")
        self.assertEqual(route_example(["print", "Item", "private name"], set()), "/app/print/item/{document}")

    def test_query_reports_need_a_bounded_range_on_the_shared_bench(self):
        report = "/api/method/frappe.desk.query_report.run"
        self.assertFalse(request_allowed("GET", report, {"filters": {}}, {}, "xhr"))
        self.assertFalse(request_allowed("GET", report, {"filters": {
            "from_date": "2026-01-01", "to_date": "2026-12-01",
        }}, {}, "xhr"))
        self.assertTrue(request_allowed("GET", report, {"filters": {
            "from_date": "2026-12-01", "to_date": "2026-12-02",
        }}, {}, "xhr"))

    def test_rate_limit_retries_with_backoff(self):
        class Response:
            def __init__(self, status, retry=""):
                self.status = status
                self.headers = {"retry-after": retry}
                self.disposed = False

            def dispose(self):
                self.disposed = True

        busy = Response(429, "3")
        success = Response(200)
        replies = iter([busy, success])
        delays = []
        self.assertIs(Pacer(interval=0).run(lambda: next(replies), wait=delays.append), success)
        self.assertIn(3, delays)
        self.assertTrue(busy.disposed)


class PageTests(unittest.TestCase):
    def test_grid_expansion_is_a_read_only_button_probe(self):
        row = element(kind="grid-action", label="Expand row", type="Table",
                      field="items", expandable=True, role="button")
        page = FakePage()
        self.assertEqual(safe_action(row), "click")
        self.assertEqual(action_name(identity(row), "click"), "expand_row")
        probe(page, row, "click")
        self.assertEqual(page.actions, ['[data-crawler-id="7"]', "click"])
        self.assertIsNone(safe_action({**row, "label": "Delete"}))

    def test_probes_use_current_inventory_and_only_allowed_shortcuts(self):
        page = FakePage()
        state = {"elements": [element(), element(kind="menu", label="Menu"), element(label="Save")],
                 "shortcuts": [{"keys": "escape"}, {"keys": "ctrl+s"}]}
        for choice, action in action_candidates(state):
            probe(page, choice, action)
        self.assertEqual(page.actions, ['[data-crawler-id="7"]', "focus",
                                        '[data-crawler-id="7"]', "click", "Escape"])

    def test_route_and_visible_archetype_are_both_required(self):
        target = Target("Item", "report", "/app/item/view/report", ("List", "Item", "Report"))
        state = {"route": ["List", "Item", "List"], "markers": {"report": True}}
        self.assertFalse(reached(target, state))
        state["route"][-1] = "Report"
        self.assertTrue(reached(target, state))
        state["markers"]["report"] = False
        self.assertFalse(reached(target, state))

    def test_new_document_quick_entry_is_checked_against_the_requested_type(self):
        target = Target("Item", "form", "/app/item/new", ("Form", "Item", "@new"))
        state = {"route": ["List", "Item", "List"], "formType": "", "formNew": False,
                 "quickEntryType": "Item", "dialogFields": [{}]}
        self.assertTrue(reached(target, state))
        state["quickEntryType"] = "Customer"
        self.assertFalse(reached(target, state))

    def test_item_scenario_uses_the_native_driver_route_alias(self):
        state = {"route": ["List", "Item", "List"], "path": "/desk/stock/item"}
        self.assertEqual(runner_route(state, {"/app/item"}), ("/app/item", "/app/item"))

    def test_dialog_delta_keeps_structure_but_drops_field_values_and_messages(self):
        before = {"counts": {"dialogs": 0}, "dialogFields": [], "indicators": ["Draft"]}
        after = {"counts": {"dialogs": 1}, "alerts": ["Private customer"], "indicators": ["Not Saved"],
                 "dialogFields": [{"title": "Private document", "fields": [["customer", "Link"]]}]}
        self.assertEqual(delta(before, after), {
            "dom": {"dialogs": 1}, "dialogs_opened": [{"title": "{dialog}", "fields": [["customer", "Link"]]}],
            "alerts": ["{message}"], "indicators_before": ["Draft"], "indicators_after": ["Not Saved"],
        })

    def test_dialog_and_alert_delta_preserves_standard_texts(self):
        before = {"counts": {"dialogs": 0}, "dialogFields": [], "indicators": []}
        after = {"counts": {"dialogs": 1}, "alerts": ["Saved"], "indicators": [],
                 "dialogFields": [{"title": "Confirm", "body": "Are you sure you want to delete all 1 rows?",
                                    "buttons": ["Cancel", "Yes"], "fields": []}]}
        result = delta(before, after)
        self.assertEqual(result["alerts"], ["Saved"])
        after["dialogFields"][0]["title"] = "Edit private-document-001"
        self.assertEqual(delta(before, after)["dialogs_opened"][0]["title"], "{dialog}")
        after["dialogFields"][0]["title"] = "Confirm"
        self.assertEqual(result["dialogs_opened"], [{
            "title": "Confirm", "fields": [], "body": "Are you sure you want to delete all 1 rows?",
            "buttons": ["Cancel", "Yes"],
        }])

    def test_kanban_card_open_is_a_safe_read_only_probe(self):
        card = element(kind="kanban-card", label="private card title", role="link")
        self.assertEqual(safe_action(card), "click")
        self.assertEqual(action_name(identity(card), "click"), "open_card")
        self.assertIsNone(identity(card)["label"])


class ArtifactTests(unittest.TestCase):
    def test_frappe_and_dom_control_names_have_distinct_buckets(self):
        self.assertNotEqual(entry_name("Button", "click"), entry_name("button", "click"))

    def test_dedup_uses_archetype_control_action_and_is_order_independent(self):
        item = Target("Item", "form", "/app/item/new", ("Form", "Item", "@new"))
        customer = Target("Customer", "form", "/app/customer/{latest}", ("Form", "Customer", "private"), False)
        results = []
        for pair in ((item, customer), (customer, item)):
            corpus = Corpus()
            for target in pair:
                corpus.record(target, "Link", "focus", {"calls": [], "feedback": {}})
            with TemporaryDirectory() as tmp:
                root = Path(tmp)
                corpus.write(root)
                paths = list(root.glob("corpus/*/*.json"))
                self.assertEqual(len(paths), 1)
                results.append(paths[0].read_bytes())
        self.assertEqual(results[0], results[1])
        entry = json.loads(results[0])
        self.assertEqual(entry["observed_count"], 2)
        self.assertEqual(entry["example_doctypes"], ["Customer", "Item"])
        self.assertEqual(len(entry["observations"]), 1)

    def test_scenario_uses_runner_vocabulary_and_drops_private_routes(self):
        corpus = Corpus()
        item = Target("Item", "list", "/app/item", ("List", "Item", "List"))
        corpus.add_scenario(item, "/app/selling/item", source="/desk/selling/item")
        corpus.add_scenario(item, "/app/selling", {"kind": "sidebar", "label": "Selling"})
        corpus.add_scenario(item, "/app/item/{document}")
        recent = Target("Item", "form", "/app/item/{latest}", ("Form", "Item", "private"), False)
        corpus.add_scenario(recent, "/app/item")
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus.write(root)
            scenarios = runner.load_scenarios(root / "scenarios")
        self.assertCountEqual(scenarios, ["oracle_app_item", "oracle_app_item_sidebar_selling"])
        self.assertEqual(scenarios["oracle_app_item"]["steps"], [
            {"action": "open_route", "route": "/app/item"}, {"assert": "route_is", "route": "/app/item"},
        ])
        self.assertEqual(scenarios["oracle_app_item_sidebar_selling"]["steps"][1],
                         {"action": "click_sidebar", "label": "Selling"})

    def test_resume_keeps_prior_evidence_and_accepts_new_routes(self):
        item = Target("Item", "list", "/app/item", ("List", "Item", "List"))
        customer = Target("Customer", "list", "/app/customer", ("List", "Customer", "List"))
        corpus = Corpus()
        corpus.visit(item, "observed")
        corpus.shortcuts["list"].add("escape")
        corpus.record(item, "list-row", "open_row", {
            "calls": [], "result_route": "/app/item/{document}", "route_changed": True,
        })
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus.write(root)
            resumed = Corpus.read(root)
            resumed.visit(customer, "observed")
            resumed.record(customer, "list-row", "open_row", {
                "calls": [], "result_route": "/app/customer/{document}", "route_changed": True,
            })
            resumed.write(root)
            row = json.loads((root / "corpus/list/list-row__open_row.json").read_text(encoding="utf-8"))
            self.assertEqual(row["observed_count"], 2)
            self.assertEqual(len(row["observations"]), 2)
            self.assertEqual(resumed.visits["list"], {"/app/item": "observed", "/app/customer": "observed"})
            self.assertEqual(resumed.shortcuts["list"], {"escape"})

    def test_discovery_ranks_by_count_and_attempts_every_list_archetype(self):
        class Site:
            def get_json(self, path, params):
                if path == "/api/method/frappe.client.get_count":
                    return {"message": {"Sales Invoice": 1000, "Item": 20, "GL Entry": 2000}.get(params["doctype"], 0)}
                if path.startswith("/api/resource/Workspace/"):
                    return {"data": {"links": [{"link_type": "Report", "link_to": "Accounts Receivable"}]}}
                return {}

            def rows(self, doctype, **params):
                if doctype == "DocType":
                    return [{"name": "Sales Invoice"}, {"name": "Item"}, {"name": "GL Entry"}]
                if doctype == "Workspace":
                    return [{"name": "Selling"}]
                if doctype == "Report":
                    return [{"name": "Accounts Receivable", "ref_doctype": "Sales Invoice"}]
                if doctype == "Print Format":
                    return [{"name": "Sales Invoice Classic", "doc_type": "Sales Invoice"}]
                return [{"name": "private"}]

        sample, targets = plan(Site(), sample_size=3, related_limit=0)
        self.assertEqual(sample[:3], ["GL Entry", "Sales Invoice", "Item"])
        self.assertCountEqual(
            [target.archetype for target in targets if target.doctype == "Item"],
            ["list", "form", "form", "report", "tree", "kanban", "calendar", "dashboard", "print"],
        )
        self.assertIn(("query-report", "Accounts Receivable"),
                      {(target.archetype, target.desk[-1]) for target in targets})
        self.assertIn("/app/print-format/{print-format-1}", {target.route for target in targets})
        self.assertFalse(any("private" in target.route for target in targets))
