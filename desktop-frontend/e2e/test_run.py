"""Exercise the shared scenario runner without ERPNext, Edge or the desktop."""

from contextlib import contextmanager
from http.cookiejar import Cookie, CookieJar
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import json
import unittest
from unittest.mock import Mock, patch

from bench import Bench, Credentials, rate_limit_delay
from drivers import ActionError, SetupError
from drivers import canonical_route
from drivers.native import Mcp, NativeDriver, connect_mcp, launch_environment
from drivers.web import WebDriver, desk_route, desk_route_parts, storage_state_from_cookies, visible_marker
from run import (LIVE_SCENARIO_DIRS, ROOT, SCENARIO_DIRS, check_native_viewport, check_step,
                 execute, run_batch, run_target, scenario_archetype, write_matrix)
from scenario import ScenarioError, interpolate, load_scenarios, parse_step


CONTEXT = {
    "document": "E2E-000000000001", "run": "offline",
    "original": "original", "comment": "e2e-offline",
}


class FakeDesk:
    def __init__(self):
        self.path = None
        self.events = []
        self.closed = False

    def open_route(self, route):
        self.path = route
        self.events.append("open")

    def route(self):
        return self.path

    def title(self):
        return self.path.rsplit("/", 1)[-1]

    def click_sidebar(self, label):
        self.events.append(label)
        self.path = "/app/" + label.lower()

    def screenshot(self, path):
        Path(path).write_bytes(b"screenshot")

    def close(self):
        self.closed = True


class FakeControlDesk(FakeDesk):
    def __init__(self):
        super().__init__()
        self.menu_open = False

    def focus_field(self, field):
        self.events.append(("focus", field))
        self.menu_open = True

    def rpc_calls(self):
        return [{
            "method": "POST", "path": "/api/method/frappe.desk.reportview.get",
            "query": {}, "form": {"doctype": "string", "fields": "array"},
        }]

    def dialog_fields(self):
        return [{"title": "Filter", "fields": [["customer", "Link"]]}]

    def dom_snapshot(self):
        return {"buttons": 2, "menu_items": int(self.menu_open)}


class FakeBench:
    def __init__(self):
        self.rows = {}
        self.events = []

    @contextmanager
    def fixture(self, document, original, comment):
        self.rows[document] = original
        self.events.append("created")
        try:
            yield
        finally:
            del self.rows[document]
            self.events.append("deleted")

    def check(self, name, check):
        self.events.append((name, check))
        return self.rows.get(name)


class ScenarioTests(unittest.TestCase):
    def test_item_cleanup_refuses_names_outside_fixture_patterns(self):
        bench = Mock(spec=Bench)
        bench.get.side_effect = lambda doctype, name: {"item_name": name}

        with self.assertRaisesRegex(RuntimeError, "does not match the disposable fixture"):
            Bench.cleanup(bench, "e2e-parity-unrelated", "comment")

        bench.delete.assert_not_called()

    def test_all_owner_scenarios_load(self):
        scenarios = load_scenarios(ROOT / "scenarios")
        self.assertEqual(set(scenarios), {
            "sidebar_switch", "form_save", "form_tag", "form_comment",
            "form_assign", "list_open_back", "form_header_visual",
            "form_connections", "form_grid", "form_header_actions",
            "form_quick_entry", "form_select_link", "form_lifecycle", "form_grid_totals",
            "calendar_event", "kanban_move_card", "print_format", "workspace_navigation",
        })
        self.assertEqual(interpolate(scenarios["sidebar_switch"]["steps"][0], CONTEXT), {
            "action": "open_route", "route": "/app/item/E2E-000000000001",
        })

    def test_owner_and_crawler_scenarios_load_together(self):
        scenarios = load_scenarios(SCENARIO_DIRS)
        self.assertEqual(len(scenarios), 95)
        self.assertIn("form_save", scenarios)
        self.assertIn("oracle_app_account_view_dashboard", scenarios)
        self.assertIn("oracle_app_query_report_accounts_20payable", scenarios)

    def test_live_matrix_adds_navigation_for_view_types_without_tapes(self):
        recorded = load_scenarios(SCENARIO_DIRS)
        live = load_scenarios(LIVE_SCENARIO_DIRS)
        self.assertEqual(
            {scenario_archetype(name, live[name]) for name in live.keys() - recorded.keys()},
            {"calendar", "form", "kanban", "print", "workspace"},
        )

    def test_open_list_row_can_select_a_generic_fixture_by_name(self):
        self.assertEqual(parse_step({"action": "open_list_row", "name": "{fixtures.customer}"}, 1), {
            "action": "open_list_row", "name": "{fixtures.customer}",
        })
        with self.assertRaises(ScenarioError):
            parse_step({"action": "open_list_row"}, 1)

    def test_coverage_declarations_are_validated(self):
        with TemporaryDirectory() as temporary:
            path = Path(temporary) / "coverage_case.json"
            path.write_text(json.dumps({
                "schema": 1, "name": "coverage_case",
                "coverage": [{"archetype": "calendar", "control": "button", "action": "next"}],
                "steps": ["open_route /app/item"],
            }), encoding="utf-8")
            self.assertEqual(load_scenarios(temporary)["coverage_case"]["coverage"][0]["control"], "button")
            path.write_text(json.dumps({
                "schema": 1, "name": "coverage_case",
                "coverage": [{"archetype": "calendar", "control": "button/menu", "action": "next"}],
                "steps": ["open_route /app/item"],
            }), encoding="utf-8")
            with self.assertRaises(ScenarioError):
                load_scenarios(temporary)

    def test_extended_control_vocabulary_validates(self):
        self.assertEqual(parse_step("focus_field customer", 1), {"action": "focus_field", "field": "customer"})
        self.assertEqual(parse_step("add_filter customer Acme Corporation", 1), {
            "action": "add_filter", "field": "customer", "value": "Acme Corporation",
        })
        self.assertEqual(parse_step("set_page_size 100", 1), {"action": "set_page_size", "size": 100})
        self.assertEqual(parse_step("expand_grid_row items 0", 1), {
            "action": "expand_grid_row", "field": "items", "index": 0,
        })
        for step in (
            {"assert": "rpc_shape"},
            {"assert": "dom_delta"},
            {"assert": "dialog_fields"},
        ):
            with self.subTest(step=step), self.assertRaises(ScenarioError):
                parse_step(step, 1)

    def test_missing_ssim_margin_fails_validation(self):
        with self.assertRaises(ScenarioError):
            parse_step({"assert": "ssim_vs_web", "region": "form_header"}, 1)

    def test_action_label_preserves_the_action_verb(self):
        self.assertEqual(parse_step("click_action Remove assignment", 1), {
            "action": "click_action", "action_name": "Remove assignment",
        })

    def test_desk_stock_route_normalizes_to_shared_item_path(self):
        self.assertEqual(
            desk_route("http://localhost/desk/stock/item/E2E-000000000001#details"),
            "/app/item/E2E-000000000001",
        )
        self.assertEqual(desk_route("http://localhost/login?redirect_to=/desk/item"), "/login")

    def test_module_prefixed_desk_routes_normalize_to_shared_vocabulary(self):
        self.assertEqual(
            canonical_route("/desk/selling/account/view/dashboard"),
            "/app/account/view/dashboard",
        )
        self.assertEqual(
            canonical_route("/app/setup/query-report/Accounts%20Payable"),
            "/app/query-report/Accounts Payable",
        )
        self.assertEqual(canonical_route("/app/selling"), "/app/selling")
        self.assertEqual(canonical_route("/desk/build/todo/view/kanban/example"), "/app/todo/view/kanban/example")
        self.assertEqual(canonical_route("/desk/build"), "/app/build")
        self.assertEqual(
            canonical_route("/desk/selling/journal-entry/view/list"),
            "/app/journal-entry",
        )

    def test_native_launch_environment_covers_crawler_route_shapes(self):
        self.assertEqual(launch_environment("/desk/selling/gl-entry/view/dashboard"), {
            "screen": "dashboard", "doctype": "GL Entry", "document": "", "report": "",
        })
        self.assertEqual(launch_environment("/app/setup/query-report/Accounts%20Payable"), {
            "screen": "report", "doctype": "", "document": "", "report": "Accounts Payable",
        })
        self.assertEqual(launch_environment("/desk/selling/account/view/report")["screen"], "frappe-report")
        self.assertEqual(launch_environment("/desk/selling/warehouse/view/tree")["screen"], "frappe-tree")
        self.assertEqual(launch_environment("/app/item"), {
            "screen": "frappe-list", "doctype": "Item", "document": "", "report": "",
        })

    def test_native_launch_keeps_system_page_and_kanban_board_paths(self):
        for page in ("desktop", "modules", "user-profile"):
            with self.subTest(page=page):
                launch = launch_environment(f"/desk/{page}")
                self.assertEqual(launch["route"], f"/app/{page}")
                self.assertEqual(launch["doctype"], "")
        route = "/app/issue/view/kanban/Issue Status"
        self.assertEqual(launch_environment("/desk/support/issue/view/kanban/Issue%20Status")["route"], route)

    def test_native_launch_encodes_named_board_in_the_process_arguments(self):
        with TemporaryDirectory() as directory:
            executable = Path(directory) / "test.exe"
            executable.touch()
            native = NativeDriver(Credentials("http://bench.invalid", "user", "test"), executable, CONTEXT)
            with (patch("drivers.native.subprocess.Popen") as start, patch("drivers.native.connect_mcp"),
                  patch.object(native, "wait_for_authenticated_window", return_value="window"),
                  patch.object(native, "resize")):
                native.launch(launch_environment("/app/issue/view/kanban/Issue%20Status"))
            self.addCleanup(native.scratch.cleanup)
            self.assertEqual(start.call_args.args, ([str(executable), "/app/issue/view/kanban/Issue%20Status"],))
            self.assertNotIn("KHITMEE_INITIAL_SCREEN", start.call_args.kwargs["env"])


class RunnerTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.scenarios = load_scenarios(ROOT / "scenarios")

    def test_sidebar_uses_target_observations(self):
        desk = FakeDesk()
        result = execute(desk, None, self.scenarios["sidebar_switch"], CONTEXT,
                         "web", self.directory, {}, timeout=0)
        self.assertEqual(result["status"], "PASS")
        self.assertEqual(desk.events, ["open", "Selling"])

    def test_live_tag_uses_same_prefixed_identifier_for_actions_and_readback(self):
        desk = Mock(spec=WebDriver)
        context = dict(CONTEXT, tag="e2e-parity-000000000001")
        desk.route.return_value = f"/app/item/{context['document']}"
        desk.title.return_value = context["document"]
        bench = Mock()
        bench.check.side_effect = [False, True, False]

        result = execute(desk, bench, self.scenarios["form_tag"], context, "web", self.directory, {}, timeout=0)

        self.assertEqual(result["status"], "PASS")
        desk.add_tag.assert_called_once_with(tag=context["tag"])
        self.assertEqual([call.args[1]["tag"] for call in bench.check.call_args_list], [context["tag"]] * 3)
        self.assertEqual(self.scenarios["form_tag"]["steps"][4]["tag"], "e2e-test")

    def test_wrong_native_viewport_blocks_and_preserves_evidence(self):
        from PIL import Image

        screenshot = self.directory / "native.png"
        Image.new("RGB", (1920, 1009)).save(screenshot)
        row = {"status": "FAIL", "screenshot": str(screenshot)}
        result = {"status": "FAIL", "steps": [row]}

        check_native_viewport(result, (1366, 768))

        self.assertEqual(result["status"], "BLOCKED")
        self.assertIn("(1920, 1009)", result["viewport_error"])
        self.assertTrue(Path(row["screenshot"]).is_file())

    def test_view_settings_setup_failure_does_not_abort_the_matrix(self):
        bench = Mock()
        bench.view_settings.side_effect = RuntimeError("Oracle settings unavailable")
        names = ("coverage_list_controls", "other")
        args = SimpleNamespace(credentials=None, url="http://bench.invalid", headed=False)
        with (patch("run.Credentials.load"), patch("run.Bench", return_value=bench),
              patch("run.storage_state_from_bench"), patch("run.WebSession") as web,
              patch("run.run_target", return_value={"status": "PASS", "steps": []}) as target):
            web.return_value.browser.version = "test"
            reports, _, status = run_batch(args, dict.fromkeys(names, {}), names, ("web",),
                                           "offline", self.directory / "batch")
        self.assertEqual(reports[names[0]]["web"]["status"], "BLOCKED")
        self.assertEqual(reports[names[0]]["web"]["setup_error"], "Oracle settings unavailable")
        self.assertEqual(reports[names[1]]["web"]["status"], "PASS")
        self.assertEqual(status, 2)
        target.assert_called_once()

    def test_crawler_route_scenario_replays_with_fake_driver(self):
        scenarios = load_scenarios(SCENARIO_DIRS)
        desk = FakeDesk()
        result = execute(desk, None, scenarios["oracle_app_account_view_dashboard"], CONTEXT,
                         "web", self.directory, {}, timeout=0)
        self.assertEqual(result["status"], "PASS")
        self.assertEqual(desk.path, "/desk/selling/account/view/dashboard")

    def test_extended_assertions_use_fake_driver_observations(self):
        desk = FakeControlDesk()
        scenario = {"steps": [
            {"action": "focus_field", "field": "customer"},
            {"assert": "rpc_shape", "check": {
                "method": "POST", "path": "/api/method/frappe.desk.reportview.get",
                "form": {"doctype": "string"},
            }},
            {"assert": "dialog_fields", "value": [{"title": "Filter", "fields": [["customer", "Link"]]}]},
            {"assert": "dom_delta", "check": {"menu_items": 1}},
        ]}
        result = execute(desk, None, scenario, CONTEXT, "web", self.directory, {}, timeout=0)
        self.assertEqual(result["status"], "PASS")
        self.assertEqual(desk.events, [("focus", "customer")])
        self.assertEqual(result["steps"][0]["dom_delta"], {"menu_items": 1})

    def test_wrong_route_fails_with_evidence_and_skips_dependent_actions(self):
        desk = FakeDesk()
        with patch.object(desk, "route", return_value="/app/item"):
            result = execute(desk, None, self.scenarios["sidebar_switch"], CONTEXT,
                             "native", self.directory, {}, timeout=0)
        failure = result["steps"][1]
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(desk.events, ["open"])
        self.assertEqual(failure["actual"], "/app/item")
        self.assertEqual(failure["expected"], "/app/item/E2E-000000000001")
        self.assertTrue(Path(failure["screenshot"]).is_file())
        self.assertEqual(result["steps"][3]["status"], "SKIP")

    def test_second_flow_runs_when_first_action_errors(self):
        desk = FakeDesk()
        steps = [parse_step(step, i) for i, step in enumerate([
            "open_route /app/item/{document}", "click_sidebar Selling",
            "route_is /app/selling", "open_route /app/item/{document}",
            "route_is /app/item/{document}",
        ])]
        with patch.object(desk, "click_sidebar", side_effect=ActionError("Button unavailable")):
            result = execute(desk, None, {"steps": steps}, CONTEXT,
                             "native", self.directory, {}, timeout=0)
        self.assertEqual(desk.events, ["open", "open"])
        self.assertEqual([row["status"] for row in result["steps"]],
                         ["PASS", "FAIL", "SKIP", "PASS", "PASS"])

    def test_missing_native_executable_blocks_the_journey(self):
        native = NativeDriver(None, self.directory / "missing.exe", CONTEXT)
        result = execute(native, None, self.scenarios["sidebar_switch"], CONTEXT,
                         "native", self.directory, {}, timeout=0)
        self.assertEqual(result["status"], "BLOCKED")
        self.assertIn("Native executable not found", result["steps"][0]["actual"])
        self.assertEqual(result["steps"][1]["status"], "SKIP")

    def test_unlaunchable_native_executable_blocks_setup_not_behavior(self):
        executable = self.directory / "unlaunchable.exe"
        executable.write_bytes(b"not a Windows executable")
        native = NativeDriver(Credentials("http://bench.invalid", "user", "password"), executable, CONTEXT)
        with patch("drivers.native.subprocess.Popen", side_effect=OSError("bad executable image")):
            result = execute(native, None, self.scenarios["sidebar_switch"], CONTEXT,
                             "native", self.directory, {}, timeout=0)
        self.assertEqual(result["status"], "BLOCKED")
        self.assertEqual(result["steps"][0]["error_type"], "SetupError")
        self.assertIn("bad executable image", result["steps"][0]["actual"])
        self.assertEqual(result["steps"][1]["status"], "SKIP")

    def test_server_assertion_uses_readback_and_cleanup_runs_on_failure(self):
        bench, desk = FakeBench(), FakeDesk()
        desk.service_pending_requests = lambda: bench.events.append("request dispatched")
        scenario = {"name": "save", "steps": [{
            "assert": "server_state", "check": {"kind": "description"}, "value": "{original}",
        }, {"action": "click_action", "action_name": "Save"}]}
        result = run_target(lambda context: desk, bench, scenario, CONTEXT,
                            "native", self.directory, {})
        self.assertEqual(result["status"], "FAIL")
        self.assertEqual(result["steps"][0]["status"], "PASS")
        self.assertEqual(bench.events, ["created", "request dispatched",
                                       (CONTEXT["document"], {"kind": "description"}), "deleted"])
        self.assertTrue(desk.closed)
        self.assertEqual(bench.rows, {})

    def test_native_visual_requires_web_calibration(self):
        scenario = {"steps": [self.scenarios["form_header_visual"]["steps"][-1]]}
        result = execute(FakeDesk(), None, scenario, CONTEXT, "native", self.directory, {}, timeout=0)
        self.assertEqual(result["status"], "BLOCKED")
        self.assertIn("web header baseline unavailable", result["steps"][0]["actual"])

    def test_form_breadcrumb_requires_an_exact_visible_segment(self):
        desk = FakeDesk()
        step = {"assert": "breadcrumb_contains", "value": "Item"}
        for crumbs, expected in [(["Home", "Item"], True), (["Item Group"], False)]:
            with self.subTest(crumbs=crumbs), patch.object(desk, "breadcrumb", return_value=crumbs, create=True):
                self.assertEqual(check_step(desk, None, CONTEXT, step, timeout=0),
                                 (expected, "breadcrumb contains Item", crumbs))

    def test_native_visual_fails_below_web_calibration(self):
        scenario = {"steps": [self.scenarios["form_header_visual"]["steps"][-1]]}
        capture = {"screenshot": "/fake/complete.png"}
        with patch("run.capture_header", return_value=capture), patch("run.compare") as compare:
            compare.side_effect = [{"meanSsim": 0.998}, {"meanSsim": 0.81, "passed": False}]
            reference = {}
            oracle = execute(FakeDesk(), None, scenario, CONTEXT, "web", self.directory,
                             reference, timeout=0)
            native = execute(FakeDesk(), None, scenario, CONTEXT, "native", self.directory,
                             reference, timeout=0)
        self.assertEqual(oracle["status"], "PASS")
        self.assertEqual(native["status"], "FAIL")
        self.assertAlmostEqual(compare.call_args.args[-1], 0.968)
        self.assertEqual(native["steps"][0]["actual"], 0.81)


class MatrixTests(unittest.TestCase):
    def test_archetype_comes_from_canonical_open_route(self):
        scenario = {"steps": [{"action": "open_route", "route": "/desk/selling/account/view/dashboard"}]}
        self.assertEqual(scenario_archetype("oracle_case", scenario), "dashboard")
        query = {"steps": [{"action": "open_route", "route": "/app/query-report/Stock Balance"}]}
        self.assertEqual(scenario_archetype("oracle_query", query), "query-report")
        workspace = {"steps": [{"action": "open_route", "route": "/app/selling"}]}
        self.assertEqual(scenario_archetype("oracle_workspace", workspace), "workspace")

    def test_matrix_relative_keeps_cross_drive_artifacts_absolute(self):
        from run import matrix_relative
        with patch("run.os.path.relpath", side_effect=ValueError("path is on mount 'C:', start on mount 'D:'")):
            self.assertEqual(matrix_relative("C:/artifacts/native.png", Path("D:/matrix")), "C:/artifacts/native.png")
        self.assertEqual(matrix_relative("", Path("D:/matrix")), "")

    def test_write_matrix_records_status_reason_screenshot_and_archetype_counts(self):
        scenario = {"steps": [{"action": "open_route", "route": "/app/item"}]}
        reports = {
            "matrix_case": {
                "scenario_data": scenario,
                "web": {"status": "PASS", "steps": []},
                "native": {
                    "status": "FAIL",
                    "steps": [{
                        "index": 1, "status": "FAIL", "step": {"assert": "route_is", "route": "/app/item"},
                        "actual": "/app/home", "screenshot": "C:/artifacts/native.png",
                    }],
                },
            }
        }
        retest = {"scenario": "matrix_case", "targets": ["native"], "run": "retest"}
        metadata = {"run": "offline", "targets": ("web", "native"), "retests": [retest]}
        with TemporaryDirectory() as temporary:
            matrix_directory = Path(temporary) / "matrix"
            payload = write_matrix(reports, metadata, matrix_directory)
            written = json.loads((matrix_directory / "latest.json").read_text(encoding="utf-8"))
            markdown = (matrix_directory / "latest.md").read_text(encoding="utf-8")
        row = payload["rows"][0]
        self.assertEqual((row["archetype"], row["control_action"]), ("list", "route/open_route"))
        self.assertEqual((row["web"]["status"], row["native"]["status"]), ("PASS", "FAIL"))
        self.assertIn("step 1 route_is", row["native"]["failure_reason"])
        self.assertTrue(row["native"]["screenshot"].endswith("native.png"))
        self.assertEqual(payload["summary"]["total"], 1)
        self.assertEqual(payload["summary"]["archetypes"]["list"]["native_pass"], 0)
        self.assertEqual(payload["retests"], [retest])
        self.assertEqual(written, payload)
        self.assertIn("`matrix_case` (native), run `retest`", markdown)
        self.assertIn("| list | route/open_route | matrix_case | PASS | FAIL |", markdown)

    def test_write_matrix_expands_declared_coverage_entries(self):
        scenario = {
            "steps": [{"action": "open_route", "route": "/app/item/view/calendar"}],
            "coverage": [
                {"archetype": "calendar", "control": "button", "action": "next"},
                {"archetype": "calendar", "control": "button", "action": "previous"},
            ],
        }
        reports = {
            "matrix_case": {
                "scenario_data": scenario,
                "web": {"status": "PASS", "steps": []},
                "native": {"status": "PASS", "steps": []},
            }
        }
        with TemporaryDirectory() as temporary:
            payload = write_matrix(reports, {"run": "offline", "targets": ("web", "native")}, Path(temporary))
        self.assertEqual([row["control_action"] for row in payload["rows"]], ["button/next", "button/previous"])
        self.assertEqual(payload["summary"]["total"], 2)
        self.assertEqual(payload["summary"]["archetypes"]["calendar"]["both_pass"], 2)
        self.assertEqual(payload["summary"]["scenarios"]["total"], 1)
        self.assertEqual(payload["summary"]["scenarios"]["both_pass"], 1)


class DriverTests(unittest.TestCase):
    def test_close_error_waits_for_the_kanban_fixture_to_load(self):
        native = NativeDriver(None, None, {"kanban_open_card": "fixture-card"})
        close = {"accessibleLabel": "Close Error", "handle": "dismiss"}
        calls = Mock()
        calls.tree.side_effect = [[close], []]
        with patch.object(native, "find", calls.find), patch.object(native, "tree", calls.tree), patch.object(
            native, "click", calls.click
        ):
            native.click_control("Close Error")
        self.assertEqual([entry[0] for entry in calls.mock_calls], ["find", "tree", "click", "tree"])
        calls.find.assert_called_once_with("fixture\\-card", "Button", timeout=25)
        calls.click.assert_called_once_with(close)

    def test_delivery_note_link_reuses_the_existing_mandatory_row(self):
        native = NativeDriver(None, None, CONTEXT)
        title = "Delivery Note Item"
        for has_row in (False, True):
            with (
                self.subTest(has_row=has_row),
                patch.object(native, "route", return_value="/app/delivery-note/new"),
                patch.object(native, "named_controls", return_value=[{"accessibleRole": "Button"}] if has_row else []),
                patch.object(native, "named_action"), patch.object(native, "click_current"),
                patch.object(native, "input") as search, patch.object(native, "click_form_control") as click,
            ):
                native.grid_action("items", title, "link", field="item_code", value=CONTEXT["document"])
                observed = [call.args for call in click.call_args_list]
                expected = [("Edit Item Code row 1", "Button")]
                if not has_row:
                    expected.insert(0, (f"{title} Add Row", "Button"))
                self.assertEqual(observed, expected)
                search.assert_called_once_with("Search Item", CONTEXT["document"])

    def test_web_open_routes_translate_shared_vocabulary_to_frappe_router(self):
        self.assertEqual(desk_route_parts("/desk/selling/account/view/tree"), ["List", "Account", "Tree"])
        self.assertEqual(desk_route_parts("/desk/selling/stock-ledger-entry"),
                         ["List", "Stock Ledger Entry", "List"])
        self.assertEqual(desk_route_parts("/app/item/E2E-1"), ["Form", "Item", "E2E-1"])
        self.assertEqual(desk_route_parts("/desk/selling/query-report/Accounts%20Payable"),
                         ["query-report", "Accounts Payable"])
        self.assertEqual(desk_route_parts("/desk/desktop"), ["desktop"])
        self.assertEqual(visible_marker(".tree, .tree-node"), ".tree:visible, .tree-node:visible")

    def test_web_open_route_boots_app_and_uses_client_side_router(self):
        class Response:
            ok = True
            status = 200

        class VisibleLocator:
            def __init__(self, page, selector):
                self.page = page
                self.selector = selector

            @property
            def first(self):
                return self

            def wait_for(self, timeout):
                self.page.visible_waits.append((self.selector, timeout))

        class Page:
            def __init__(self):
                self.url = "about:blank"
                self.ready = False
                self.gotos = []
                self.router_calls = []
                self.visible_waits = []

            def evaluate(self, script, argument=None):
                if script.startswith("Boolean(window.frappe"):
                    return self.ready
                if "set_route" in script:
                    self.router_calls.append(argument)
                return None

            def goto(self, route, wait_until, timeout):
                self.gotos.append((route, wait_until, timeout))
                return Response()

            def wait_for_function(self, script, timeout):
                self.ready = True

            def locator(self, selector):
                return VisibleLocator(self, selector)

        driver = WebDriver.__new__(WebDriver)
        driver.playwright_error = RuntimeError
        driver.timeout_error = TimeoutError
        driver.page = Page()
        with patch.object(driver, "wait_for_shared_route") as wait:
            driver.open_route("/desk/selling/account/view/tree")
        self.assertEqual(driver.page.gotos, [("/app", "domcontentloaded", 20000)])
        self.assertEqual(driver.page.router_calls, [["List", "Account", "Tree"]])
        wait.assert_called_once_with("/app/account/view/tree")
        self.assertEqual(driver.page.visible_waits, [(".tree:visible, .tree-node:visible", 20000)])

    def test_web_route_wait_uses_browser_events_and_canonical_paths(self):
        driver = WebDriver.__new__(WebDriver)
        driver.page = Mock()
        driver.wait_for_shared_route("/app/account/view/tree", timeout=3)
        wait = driver.page.wait_for_url.call_args
        self.assertEqual(wait.kwargs, {"wait_until": "commit", "timeout": 3000})
        matches, = wait.args
        self.assertTrue(matches("http://bench.invalid/desk/selling/account/view/tree"))
        self.assertFalse(matches("http://bench.invalid/desk/selling/account/view/report"))

    def test_web_navigation_retries_browser_resource_pressure(self):
        driver = WebDriver.__new__(WebDriver)
        driver.playwright_error = RuntimeError
        driver.timeout_error = TimeoutError
        driver.page = Mock()
        driver.page.goto.side_effect = [RuntimeError("net::ERR_INSUFFICIENT_RESOURCES"), None]
        with patch("drivers.web.time.sleep") as sleep:
            driver.navigate("/app")
        self.assertEqual(driver.page.goto.call_count, 2)
        sleep.assert_called_once_with(0.35)

    def test_web_navigation_classifies_server_errors_as_blocked(self):
        driver = WebDriver.__new__(WebDriver)
        driver.page = Mock()
        driver.page.goto.return_value = SimpleNamespace(ok=False, status=500)
        with self.assertRaisesRegex(SetupError, "HTTP 500"):
            driver.navigate("/app")

    def test_web_boot_reloads_when_the_router_fails_to_initialize(self):
        driver = WebDriver.__new__(WebDriver)
        driver.playwright_error = RuntimeError
        driver.timeout_error = TimeoutError
        driver.page = Mock()
        driver.page.evaluate.return_value = False
        driver.page.wait_for_function.side_effect = [TimeoutError(), None]
        with patch.object(driver, "navigate") as navigate:
            driver.boot_desk()
        self.assertEqual(navigate.call_count, 2)
        self.assertEqual(driver.page.wait_for_function.call_count, 2)

    def test_login_backoff_honors_retry_after_and_uses_bounded_exponential_delays(self):
        error = SimpleNamespace(headers={"Retry-After": "6"})
        self.assertEqual(rate_limit_delay(error, 0, login=True), 6.0)
        error = SimpleNamespace(headers={})
        self.assertEqual([rate_limit_delay(error, attempt, login=True) for attempt in range(4)], [1.0, 2.0, 4.0, 8.0])
        self.assertEqual(rate_limit_delay(error, 8, login=True), 15.0)

    def test_bench_cookie_jar_converts_to_playwright_storage_state(self):
        jar = CookieJar()
        jar.set_cookie(Cookie(
            0, "sid", "test-session", None, False, "127.0.0.1", False, False,
            "/", True, False, None, True, None, None,
            {"HttpOnly": True, "SameSite": "Lax"}, False,
        ))
        state = storage_state_from_cookies("http://127.0.0.1:18087", jar)
        self.assertEqual(state["origins"], [])
        self.assertEqual(len(state["cookies"]), 1)
        cookie = state["cookies"][0]
        self.assertEqual((cookie["name"], cookie["domain"], cookie["path"]), ("sid", "127.0.0.1", "/"))
        self.assertTrue(cookie["httpOnly"])
        self.assertEqual(cookie["sameSite"], "Lax")
        self.assertEqual(cookie["expires"], -1)

    def test_web_driver_reuses_storage_state_without_a_second_login(self):
        class Page:
            def set_default_timeout(self, timeout):
                self.timeout = timeout

            def on(self, event, handler):
                pass

            def route(self, pattern, handler):
                pass

            def is_closed(self):
                return False

            def unroute_all(self, behavior=None):
                pass

        class Context:
            def __init__(self):
                self.request = Mock()
                self.page = Page()

            def new_page(self):
                return self.page

            def close(self):
                pass

        context = Context()
        browser = Mock()
        browser.new_context.return_value = context
        storage_state = {"cookies": [{"name": "sid", "value": "test-session"}], "origins": []}
        driver = WebDriver(
            Credentials("http://127.0.0.1:18087", "user", "password"), CONTEXT, (1366, 768),
            browser=browser, storage_state=storage_state,
        )
        self.assertIs(browser.new_context.call_args.kwargs["storage_state"], storage_state)
        context.request.post.assert_not_called()
        driver.close()

    def test_native_comment_submits_once_and_waits_for_draft_to_clear(self):
        native = NativeDriver.__new__(NativeDriver)
        calls = Mock()
        native.input = calls.input
        native.press = calls.press
        native.named_controls = calls.named_controls
        native.named_controls.side_effect = [
            [{"accessibleRole": "TextInput", "accessibleValue": "Review complete"}],
            [{"accessibleRole": "TextInput", "accessibleValue": ""}],
        ]

        native.add_comment("Review complete")

        self.assertEqual(calls.mock_calls, [
            unittest.mock.call.input("Add comment", "Review complete", body=True),
            unittest.mock.call.press("Enter"),
            unittest.mock.call.named_controls("Add comment"),
            unittest.mock.call.named_controls("Add comment"),
        ])

    def test_native_kanban_move_scrolls_clipped_card_and_drops_in_open_lane_space(self):
        native = NativeDriver.__new__(NativeDriver)
        native.context = dict(CONTEXT, kanban_open_card="TODO-OPEN")
        native.mcp = Mock()
        source_lane = {"handle": "open-lane", "accessibleRole": "GroupBox", "accessibleLabel": "Open",
                       "absolutePosition": {"x": 360, "y": 100}, "size": {"width": 320, "height": 500}}
        lane = {"handle": "lane", "accessibleRole": "GroupBox", "accessibleLabel": "Closed",
                "absolutePosition": {"x": 700, "y": 100}, "size": {"width": 320, "height": 500}}
        board = {"handle": "board", "accessibleRole": "GroupBox", "accessibleLabel": "Board",
                 "absolutePosition": {"x": 0, "y": 0}, "size": {"width": 1900, "height": 900}}
        hidden = {"handle": "card0", "accessibleRole": "Button", "accessibleLabel": native.context["kanban_open_card"],
                  "absolutePosition": {"x": 380, "y": 700}, "size": {"width": 296, "height": 80}}
        shown = dict(hidden, handle="card1", absolutePosition={"x": 380, "y": 180})
        moved = dict(shown, absolutePosition={"x": 720, "y": 180})
        scrolled = []
        cards = []

        def call(name, **arguments):
            if name == "scroll_element":
                scrolled.append(arguments["elementHandle"])
            elif name == "drag_element":
                cards.append(moved)

        def find(pattern, role):
            if role == "GroupBox":
                return lane
            # Only scrolling the card's own lane can reveal it.
            return shown if "open-lane" in scrolled else hidden

        native.mcp.call.side_effect = call
        with patch.object(native, "find", side_effect=find), patch.object(
            native, "tree", side_effect=lambda: [board, source_lane, lane, *cards]
        ):
            native.move_kanban_card(native.context["kanban_open_card"], "Closed")
        self.assertEqual(scrolled, ["open-lane"])
        native.mcp.call.assert_any_call("scroll_element", elementHandle="open-lane", deltaY=-236.0)
        native.mcp.call.assert_any_call(
            "drag_element", elementHandle="card1", target={"x": 724.0, "y": 284.0}
        )

    def test_native_rate_limited_login_blocks_setup(self):
        native = NativeDriver(None, None, CONTEXT)
        elements = [
            {"accessibleRole": "Button", "accessibleLabel": "Login"},
            {"accessibleRole": "Text", "accessibleLabel": "HTTP 429 Too Many Requests"},
        ]
        with patch.object(native, "tree", return_value=elements):
            with self.assertRaisesRegex(SetupError, "sign-in returned HTTP 429"):
                native.desk_ready()

    def test_native_form_route_uses_document_code_when_breadcrumb_stops_at_doctype(self):
        native = NativeDriver.__new__(NativeDriver)
        tree = [
            {"accessibleLabel": "Back to list", "accessibleRole": "Button", "typeNamesAndIds": []},
            {"accessibleLabel": "Item Code", "accessibleValue": "E2E-123", "typeNamesAndIds": []},
        ]
        with patch.object(native, "tree", return_value=tree), patch.object(
            native, "shell_breadcrumb", return_value=["Home", "Item"]
        ):
            self.assertEqual(native.route(), "/app/item/E2E-123")

    def test_native_form_distinguishes_document_name_from_rendered_title(self):
        native = NativeDriver(None, None, CONTEXT)
        tree = [
            {"accessibleLabel": "Back to list", "accessibleRole": "Button"},
            {"accessibleLabel": "Sales Order", "typeNamesAndIds": [{"id": "AppShell::doctype-breadcrumb"}]},
            {"accessibleLabel": "e2e-123 - e2e-123-00001", "accessibleValue": "e2e-123-00001",
             "typeNamesAndIds": [{"id": "FrappeFormView::document-title"}]},
        ]
        with patch.object(native, "tree", return_value=tree):
            self.assertEqual(native.route(), "/app/sales-order/e2e-123-00001")
            self.assertEqual(native.title(), "e2e-123 - e2e-123-00001")
            self.assertEqual(native.breadcrumb(), ["Sales Order"])

    def test_native_report_uses_heading_when_there_are_no_breadcrumbs(self):
        native = NativeDriver(None, None, CONTEXT)
        tree = [{"accessibleLabel": "Report: Item", "accessibleValue": "/app/item/view/report",
                 "typeNamesAndIds": [{"id": "FrappeReportPanel::report-heading"}]}]
        with patch.object(native, "tree", return_value=tree):
            self.assertEqual(native.route(), "/app/item/view/report")
            self.assertEqual(native.title(), "Report: Item")
            self.assertEqual(native.breadcrumb(), [])

    def test_native_report_builder_waits_for_loaded_report(self):
        native = NativeDriver(None, None, CONTEXT)
        native.builder_heading = "Report: Item"
        tree = [
            {"accessibleLabel": "Back", "accessibleRole": "Button"},
            {"accessibleLabel": "Report: Item"},
        ]
        with patch.object(native, "tree", return_value=tree + [{"accessibleLabel": "Running report..."}]):
            self.assertFalse(native.desk_ready())
        with patch.object(native, "tree", return_value=tree):
            self.assertTrue(native.desk_ready())

    def test_native_open_route_retries_rate_limited_sign_in_with_backoff(self):
        native = NativeDriver(None, None, CONTEXT)
        ready = Mock(side_effect=[SetupError("Native Desk sign-in returned HTTP 429"), True])
        with patch.object(native, "launch") as launch, patch.object(native, "desk_ready", ready), patch(
            "drivers.native.time.sleep"
        ) as sleep:
            native.open_route("/app/item")
        self.assertEqual(launch.call_count, 2)
        sleep.assert_called_once_with(1.0)

    def test_mcp_wait_retries_the_handshake_with_fresh_connections(self):
        process, refused, slow, ready = Mock(), Mock(), Mock(), Mock()
        process.poll.return_value = None
        refused.initialize.side_effect = ConnectionRefusedError()
        slow.initialize.side_effect = TimeoutError()
        with patch("drivers.native.Mcp", side_effect=[refused, slow, ready]) as connect, patch(
            "drivers.native.time.sleep"
        ) as sleep:
            self.assertIs(connect_mcp(49321, process, timeout=1), ready)
        self.assertEqual(connect.call_count, 3)
        refused.close.assert_called_once_with()
        slow.close.assert_called_once_with()
        ready.close.assert_not_called()
        self.assertEqual([call.args[0] for call in sleep.call_args_list], [0.05, 0.1])

    def test_mcp_drag_uses_the_interaction_timeout(self):
        mcp = Mcp(49321)
        mcp.connection = Mock()
        mcp.connection.getresponse.side_effect = TimeoutError()

        with self.assertRaisesRegex(TimeoutError, "drag_element timed out"):
            mcp.call("drag_element", elementHandle="drag", target={"x": 600, "y": 650})

        self.assertEqual(mcp.connection.timeout, 12)

    def test_native_authenticated_window_accepts_user_and_rejects_guest_or_login(self):
        native = NativeDriver(Credentials("http://bench.invalid", "Administrator", "password"), None, CONTEXT)
        authenticated = [
            {"accessibleRole": "Button", "accessibleLabel": "Back"},
            {"accessibleRole": "Text", "accessibleLabel": "Administrator"},
        ]
        guest = [{"accessibleRole": "Text", "accessibleLabel": "Guest"}]
        login = [{"accessibleRole": "Button", "accessibleLabel": "Login"}]
        with patch.object(native, "window_tree", return_value=authenticated):
            self.assertTrue(native.window_authenticated("window"))
        for tree in (guest, login):
            with self.subTest(tree=tree), patch.object(native, "window_tree", return_value=tree):
                self.assertFalse(native.window_authenticated("window"))

    def test_native_authenticated_window_can_use_workspace_sidebar_evidence(self):
        native = NativeDriver(Credentials("http://bench.invalid", "erp-user", "password"), None, CONTEXT)
        tree = [
            {"accessibleRole": "Button", "accessibleLabel": "Back"},
            {"accessibleRole": "Button", "accessibleLabel": "Selling"},
        ]
        with patch.object(native, "window_tree", return_value=tree):
            self.assertTrue(native.window_authenticated("window"))

    def test_native_authenticated_window_uses_desk_flag_without_back_or_known_sidebar(self):
        # Frappe 16 module sidebars (e.g. Build) and the print view expose neither a known
        # workspace label nor a Back button; the signed-in Desk flag must still count.
        native = NativeDriver(Credentials("http://bench.invalid", "erp-user", "password"), None, CONTEXT)
        native.mcp = Mock()
        tree = [{"accessibleRole": "Text", "accessibleLabel": "ToDo Calendar"},
                {"accessibleRole": "Button", "accessibleLabel": "Build"}]
        for flag in (True, False):
            with self.subTest(flag=flag), patch.object(native, "window_tree", return_value=tree):
                native.mcp.data.side_effect = [
                    {"rootElementHandle": "root"},
                    {"testableProperties": [{"name": "test-desk-sidebar-loaded", "value": flag}]},
                ]
                self.assertIs(native.window_authenticated("window"), flag)

    def test_native_reads_shell_when_list_exhausts_tree_budget(self):
        native = NativeDriver(Credentials("http://bench.invalid", "erp-user", "password"), None, CONTEXT)
        native.mcp = Mock()
        native.mcp.data.side_effect = [
            {"rootElementHandle": "root"},
            {"elements": [{"handle": "row", "accessibleLabel": "STE-00001"}], "truncated": True},
            {"elementHandles": ["shell"]},
            {},
            {"elements": [{"handle": "account", "accessibleLabel": "erp-user"}]},
        ]

        self.assertTrue(native.window_authenticated("window"))
        native.mcp.data.assert_any_call("get_element_tree", elementHandle="shell", maxElements=1000)

    def test_native_waits_past_unauthenticated_windows(self):
        native = NativeDriver.__new__(NativeDriver)
        native.credentials = Credentials("http://bench.invalid", "erp-user", "password")
        native.process = Mock()
        native.process.poll.return_value = None
        native.mcp = Mock()
        native.mcp.data.return_value = {"windowHandles": ["splash", "desk"]}
        with patch.object(native, "window_authenticated", side_effect=lambda window: window == "desk"):
            self.assertEqual(native.wait_for_authenticated_window(timeout=1), "desk")

    def test_native_failed_launch_retries_once_then_blocks_setup(self):
        native = NativeDriver.__new__(NativeDriver)
        native.context = CONTEXT
        native.process = None
        with patch.object(
            native, "launch", side_effect=SetupError("Native Slint MCP port did not open")
        ) as launch, patch.object(native, "close") as close, patch("drivers.native.time.sleep") as sleep:
            with self.assertRaisesRegex(SetupError, "Slint MCP port"):
                native.open_route("/app/item")
        self.assertEqual(launch.call_count, 2)
        close.assert_called_once_with()
        sleep.assert_called_once_with(1.0)

    def test_native_doctype_report_route_uses_report_view_suffix(self):
        native = NativeDriver.__new__(NativeDriver)
        tree = [{"typeNamesAndIds": ["FrappeReportView"]}]
        with patch.object(native, "tree", return_value=tree), patch.object(
            native, "shell_breadcrumb", return_value=["Home", "Account"]
        ):
            self.assertEqual(native.route(), "/app/account/view/report")

    def test_native_query_report_route_strips_home_reports_breadcrumb(self):
        native = NativeDriver.__new__(NativeDriver)
        tree = [{"typeNamesAndIds": ["FrappeReportView"]}]
        with patch.object(native, "tree", return_value=tree), patch.object(
            native, "shell_breadcrumb", return_value=["Home", "Reports", "Accounts Payable"]
        ):
            self.assertEqual(native.route(), "/app/query-report/Accounts Payable")

    def test_native_breadcrumb_reads_combined_and_split_workspace_labels(self):
        def element(label, role, x, y=0, height=48, types=()):
            position = {"x": x} if y == 0 else {"x": x, "y": y}
            return {"accessibleLabel": label, "accessibleRole": role,
                    "absolutePosition": position, "size": {"height": height},
                    "typeNamesAndIds": types}

        back = element("Back", "Button", 268, y=9, height=30)
        for tree in (
            [back, element("Stock / Item / E2E-123", "Text", 340)],
            [back, element("Item / E2E-123", "Text", 392),
             element("Stock /", "Button", 340, types=["WorkspaceBreadcrumb"])],
        ):
            with self.subTest(tree=tree):
                self.assertEqual(NativeDriver.shell_breadcrumb(tree), ["Stock", "Item", "E2E-123"])

    def test_edge_route_failure_aborts_without_logging_request_headers(self):
        driver = WebDriver.__new__(WebDriver)
        driver.playwright_error = RuntimeError
        with patch.object(driver, "page", create=True) as page:
            page.is_closed.return_value = False
            route = Mock()
            route.request.url = "http://127.0.0.1:18086/api/method/frappe.desk.form.save.savedocs"
            route.fetch.side_effect = RuntimeError("private test header")
            driver.retry_busy_request(route)
            route.fetch.assert_called_once_with(timeout=45000, max_redirects=0)
            route.abort.assert_called_once_with()
