"""Use the live E2E scenarios and crawler DOM inspection to record Oracle Tapes."""

import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
from io import BytesIO
import json
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
import time
from urllib.parse import urlsplit

from tape import SCHEMA, Store, canonical_json, digest, read_request, redact, request_key, response_body

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "e2e"))

from run import (Bench, Credentials, LIVE_SCENARIO_DIRS, PACKAGE, SCENARIO_DIRS, VIEWPORT, WebSession,
                 check_step, dom_delta, scenario_archetype, scenario_needs_fixture,
                 storage_state_from_bench)
from drivers import canonical_route
from scenario import interpolate, load_scenarios
from visual import capture_region, compare

INSPECT = ROOT / "oracle" / "crawler" / "inspect.js"
LOGIN = "/api/method/login"
SESSION_USER = "/api/method/frappe.auth.get_logged_user"
FEEDBACK = {"Not Saved", "Saved", "Assigned", "Comment added", "Tag added"}
SAFE_HEADERS = {"content-type", "location", "content-language"}
DESK_PAGES = {"/app/desktop", "/app/modules", "/app/user-profile"}
ACCOUNT_BALANCES = "/api/method/erpnext.accounts.utils.get_account_balances_coa"
SESSION_WIZARD_READS = {
    "/api/method/frappe.core.doctype.session_default_settings.session_default_settings.get_session_default_values",
    "/api/method/frappe.desk.doctype.notification_log.notification_log.get_notification_logs",
    "/api/method/frappe.desk.page.setup_wizard.setup_wizard.load_user_details",
    "/api/method/frappe.desk.page.setup_wizard.setup_wizard.load_languages",
}
LONG_ORACLE_REQUEST_MS = 295000
NETWORK_SETTLE_TIMEOUT = 300


def retry_busy_request(driver, route):
    for attempt in range(8):
        try:
            response = route.fetch(timeout=LONG_ORACLE_REQUEST_MS, max_redirects=0)
        except driver.playwright_error:
            if not driver.page.is_closed():
                route.abort()
            return
        if response.status != 429 or attempt == 7:
            try:
                driver.route_bodies[route.request] = response.body()
            except Exception:
                pass
            try:
                route.fulfill(response=response)
            except driver.playwright_error as error:
                if "already handled" not in str(error) and not driver.page.is_closed():
                    try:
                        route.abort()
                    except driver.playwright_error:
                        pass
            return
        retry_after = response.headers.get("retry-after")
        try:
            delay = min(float(retry_after), 20.0) if retry_after else min(0.25 * (2 ** attempt), 4.0)
        except ValueError:
            delay = min(0.25 * (2 ** attempt), 4.0)
        response.dispose()
        time.sleep(delay)


def optimized_png(data):
    try:
        from PIL import Image

        with Image.open(BytesIO(data)) as image:
            image.load()
            output = BytesIO()
            image.save(output, format="PNG", optimize=True, compress_level=9)
    except Exception:
        return data
    compressed = output.getvalue()
    return compressed if len(compressed) < len(data) else data


class RecordingBench(Bench):
    """Keep the actual login and user lookup as separately marked bootstrap traffic."""

    def __init__(self, credentials):
        self.bootstrap = []
        super().__init__(credentials)
        self.request("GET", SESSION_USER)

    def request(self, method, path, **kwargs):
        result = super().request(method, path, **kwargs)
        if path in {LOGIN, SESSION_USER, "/app"}:
            arguments = kwargs.get("form", {})
            self.bootstrap.append((
                request_key(method, path, canonical_json(arguments) if arguments else b"", "application/json"),
                result,
            ))
        return result


class Traffic:
    def __init__(self, page, url, store, secrets, *, account_tree=False, driver=None):
        self.page = page
        self.driver = driver
        parsed = urlsplit(url)
        self.origin = (parsed.scheme, parsed.hostname, parsed.port)
        self.store = store
        self.secrets = secrets
        self.rows = []
        self.pending = {}
        self.responses = {}
        self.errors = []
        self.account_tree = account_tree
        self.last_change = time.monotonic()
        page.on("request", self.start)
        page.on("response", self.response)
        page.on("requestfinished", self.finish)
        page.on("requestfailed", self.fail)

    def start(self, request):
        parsed = urlsplit(request.url)
        if parsed.scheme not in {"http", "https"} or parsed.path.startswith("/assets/"):
            return
        row = {"request": request_key(request.method, request.url, request.post_data_buffer or b"",
                                      request.headers.get("content-type", ""), self.secrets)}
        if (parsed.scheme, parsed.hostname, parsed.port) != self.origin:
            row["external"] = True
            row["host"] = parsed.hostname
        self.rows.append(row)
        self.pending[request] = row
        if not self.background_key(row["request"]):
            self.last_change = time.monotonic()

    def response(self, response):
        request = response.request
        if request in self.pending:
            self.responses[request] = response

    def finish(self, request):
        row = self.pending.pop(request, None)
        if row is None:
            return
        row["response_capture"] = self.responses.pop(request, None)
        row["request_capture"] = request
        if not self.background_key(row["request"]):
            self.last_change = time.monotonic()

    def fail(self, request):
        row = self.pending.pop(request, None)
        self.responses.pop(request, None)
        if row is not None:
            row["failure"] = "browser request failed"
            if not self.background_key(row["request"]):
                self.last_change = time.monotonic()

    def settle(self, timeout=25):
        deadline = time.monotonic() + timeout
        while any(not self.background(request) for request in self.pending) or (
            time.monotonic() - self.last_change < 0.18
        ):
            if time.monotonic() >= deadline:
                if self.account_tree and all(self.background(request, allow_tree_reads=True)
                                             for request in self.pending):
                    return
                paths = ", ".join(row["request"]["path"] for row in self.pending.values())
                raise RuntimeError(f"Desk network did not settle: {paths}")
            self.page.wait_for_timeout(50)

    def background_key(self, key, allow_tree_reads=False):
        path = key["path"]
        return (path.startswith("/socket.io/") or path == ACCOUNT_BALANCES or path in SESSION_WIZARD_READS
                or allow_tree_reads and read_request(key))

    def background(self, request, allow_tree_reads=False):
        return self.background_key(self.pending[request]["request"], allow_tree_reads)

    def drain(self):
        rows, self.rows = self.rows, []
        for request, row in list(self.pending.items()):
            if self.background(request, allow_tree_reads=self.account_tree):
                row["pending"] = True
                del self.pending[request]
                self.responses.pop(request, None)
        for row in rows:
            capture = row.pop("response_capture", None)
            request_object = row.pop("request_capture", None)
            if capture is None:
                continue
            if row["request"]["path"].startswith("/socket.io/"):
                row["background"] = True
                continue
            media = ""
            tree_read = self.account_tree and (read_request(row["request"])
                                               or row["request"]["path"] in SESSION_WIZARD_READS)
            if capture.status == 429:
                if tree_read:
                    row["failure"] = "tree read was rate limited"
                else:
                    self.errors.append("Desk recording exhausted HTTP 429 retries")
                continue
            try:
                response = capture
                headers = redact(
                    {key: value for key, value in response.headers.items() if key in SAFE_HEADERS}, self.secrets,
                )
                media = headers.get("content-type", "")
                if self.account_tree and media.startswith("text/html"):
                    row["navigation"] = "HTML captured in bootstrap"
                    continue
                try:
                    body = b"" if 300 <= response.status < 400 or response.status == 204 else response.body()
                except Exception:
                    body = (self.driver.route_bodies.pop(request_object, None)
                            if self.driver is not None else None)
                    if body is None:
                        raise
                else:
                    if self.driver is not None:
                        self.driver.route_bodies.pop(request_object, None)
                row["response"] = {
                    "status": response.status, "headers": headers,
                    "body": self.store.put("http", response_body(body, media, self.secrets)),
                }
            except Exception as error:
                if tree_read:
                    row["failure"] = "browser response body unavailable"
                    continue
                if row["request"]["method"] == "GET" and media.startswith("text/html"):
                    # Chromium can evict an earlier navigation body after a
                    # redirect. Boot HTML is captured separately by Bench.
                    row["failure"] = "browser navigation body unavailable"
                    continue
                self.errors.append(f"Could not capture HTTP response at {row['request']['path']} "
                                   f"({type(error).__name__}: {str(error).splitlines()[0] if str(error) else 'no detail'})")
        if self.errors:
            raise RuntimeError(self.errors[0])
        return rows


def feedback_names(scenario, context):
    return sorted(FEEDBACK | {interpolate(step, context)["value"] for step in scenario["steps"]
                              if step.get("assert") == "feedback_shown"})


def snapshot(driver, feedback):
    crawler = driver.page.evaluate("window.__deskCrawlerInspect()")
    values = driver.page.evaluate("""() => [...document.querySelectorAll(
        '.list-row-container a[data-name], .dt-row .dt-cell__content, .form-layout .frappe-control[data-fieldname]'
    )].filter(el => el.getClientRects().length).slice(0, 40).map(el => [
        el.dataset.fieldname || el.dataset.name || '',
        (el.querySelector('input:not([type=password]), textarea, select')?.value ||
         el.innerText || '').trim().slice(0, 160)
    ])""")
    return {
        "route": driver.route(), "breadcrumb": driver.breadcrumb(), "title": driver.title(),
        "feedback": {name: driver.feedback(name) for name in feedback},
        "dom": {key: crawler[key] for key in ("counts", "markers", "dialogFields", "alerts", "indicators")},
        "values": values,
    }


def capture(driver, step, store, directory, stem):
    if step.get("assert") == "ssim_vs_web":
        reference = capture_region(driver, directory, stem, step["region"])
        repeated = capture_region(driver, directory, f"{stem}-repeat", step["region"])
        floor = compare(reference, repeated, directory, f"{stem}-noise", 0)["meanSsim"]
        if floor < 0.95:
            raise RuntimeError("Repeated web crop SSIM fell below 0.95")
        return {"png": store.put("png", optimized_png(Path(reference["crop"]).read_bytes())),
                "region": step["region"], "threshold": floor - step["margin"]}
    # The Desk viewport excludes the browser chrome and any off-screen data.
    return {"png": store.put("png", optimized_png(driver.page.screenshot(animations="disabled", timeout=6000))),
            "region": "viewport"}


def bootstrap_rows(bench, store, secrets):
    rows = []
    for key, result in bench.bootstrap:
        media = "text/html" if key["path"] == "/app" else "application/json"
        body = result.encode() if media == "text/html" else canonical_json(result)
        rows.append({
            "request": key,
            "response": {"status": 200, "headers": {"content-type": media},
                         "body": store.put("http", response_body(body, media, secrets))},
        })
    return rows


def sidebar_asset_rows(bench, store):
    sprites = (
        "/assets/frappe/icons/lucide/icons.svg",
        "/assets/frappe/icons/module-icons.svg",
        "/assets/erpnext/icons/module-icons.svg",
        "/assets/frappe/images/frappe-framework-logo.svg",
        "/assets/erpnext/images/erpnext-logo.svg",
    )
    return [
        {"request": request_key("GET", path, b"", ""),
         "response": {"status": 200, "headers": {"content-type": "image/svg+xml"},
                      "body": store.put("http", bench.request("GET", path, raw=True).encode())}}
        for path in sprites
    ]


def perform_action(driver, step):
    action = step["action"]
    route = step.get("route", "")
    if action == "open_route" and canonical_route(route) in DESK_PAGES:
        # Standalone Desk pages render without the toolbar used by the E2E
        # driver's general route readiness check.
        response = driver.page.goto(route, wait_until="domcontentloaded", timeout=20000)
        if response is not None and not response.ok:
            raise RuntimeError(f"Desk page navigation returned HTTP {response.status}")
        driver.page.wait_for_function("Boolean(window.frappe?.get_route?.()?.length)", timeout=10000)
    else:
        getattr(driver, action)(**{key: value for key, value in step.items() if key != "action"})


def prepare_fixture(bench, cleanup, scenario, context):
    if scenario["name"] == "form_tag":
        cleanup.enter_context(bench.test_tag())
    stock = scenario["name"] in {"form_select_link", "form_grid"}
    cleanup.enter_context(bench.fixture(context["document"], context["original"], context["comment"], stock=stock))
    if scenario["name"] == "form_select_link":
        alternatives = bench.rows("Item Group", [
            ["is_group", "=", 0], ["name", "!=", bench.item_defaults["item_group"]],
        ], limit=1)
        if not alternatives:
            raise RuntimeError("The Link scenario needs a second leaf Item Group")
        context["item_group"] = alternatives[0]["name"]
    if scenario["name"] == "form_quick_entry":
        context["stock_uom"] = bench.item_defaults["stock_uom"]
    order_scenario = scenario["name"] in {"form_lifecycle", "form_grid_totals"}
    if order_scenario or scenario["name"] == "form_connections":
        context["customer"] = cleanup.enter_context(
            bench.customer_fixture(context["document"].lower()),
        )
    if order_scenario:
        context["order"] = cleanup.enter_context(bench.sales_order_fixture(
            context["document"].lower(), context["document"], context["customer"],
            tax_rate=10 if scenario["name"] == "form_grid_totals" else None,
        ))
    if scenario["name"] == "calendar_event":
        todo = cleanup.enter_context(bench.todo_fixture(context["document"].lower()))
        context["calendar_todo"] = todo["name"]
        context["calendar_description"] = todo["description"]
    if scenario["name"] == "kanban_move_card":
        kanban = cleanup.enter_context(bench.kanban_fixture(context["document"].lower()))
        context["kanban_board"] = kanban["board"]
        context["kanban_open_card"] = kanban["open_card"]
        context["kanban_closed_card"] = kanban["closed_card"]
    fixtures = context.setdefault("fixtures", {})
    for key in ("customer", "order", "calendar_todo", "kanban_open_card", "kanban_closed_card"):
        if key in context:
            fixtures[key] = context[key]


def record_scenario(web, bench, credentials, scenario, oracle, store, bootstrap, secrets):
    # Stable fixture strings make tapes comparable across refreshes. Bench.fixture
    # checks that the item is absent before taking ownership.
    fixture = digest(scenario["name"].encode())[:12]
    context = {"run": fixture, "document": f"E2E-{fixture}",
               "original": "Disposable desktop E2E baseline", "comment": f"e2e-tape-{fixture}"}
    if scenario["name"] == "form_connections":
        # Native initializes an unsaved Sales Order and sends its timestamps to ERPNext.
        context["transaction_clock"] = datetime.now(timezone.utc).isoformat()
    feedback = feedback_names(scenario, context)
    with TemporaryDirectory(prefix="oracle-record-") as scratch, ExitStack() as cleanup:
        if scenario_needs_fixture(scenario):
            prepare_fixture(bench, cleanup, scenario, context)
        driver = web.driver(credentials, context, VIEWPORT)
        cleanup.callback(driver.close)
        driver.page.add_init_script(path=INSPECT)
        account_tree = scenario["name"] == "oracle_app_account_view_tree"
        traffic = Traffic(driver.page, credentials.url, store, secrets, account_tree=account_tree, driver=driver)
        settle_timeout = 30 if account_tree else NETWORK_SETTLE_TIMEOUT

        # Account Tree loads many documents concurrently. Let Chromium own that
        # fan-out instead of nesting synchronous fetches inside route handlers.
        if account_tree:
            driver.page.unroute(credentials.url + "/api/method/**")
        else:
            # The shared driver retries RPCs. Extend the same admission
            # handling to document navigations and REST requests.
            oracle_routes = re.escape(credentials.url) + r"/(?:app|desk|api/resource)(?:/|\?|$)"
            driver.page.route(re.compile(oracle_routes), lambda route: retry_busy_request(driver, route))
        rows = []
        state = {}
        for index, raw in enumerate(scenario["steps"], 1):
            step = interpolate(raw, context)
            if "action" in step:
                before = driver.dom_snapshot()
                perform_action(driver, step)
                if account_tree and step["action"] == "open_route":
                    driver.page.locator(".tree-node:visible").first.wait_for(timeout=20000)
                traffic.settle(timeout=settle_timeout)
                state["dom_delta"] = dom_delta(before, driver.dom_snapshot())
            elif step["assert"] not in {"ssim_vs_web", "sidebar_matches_web"}:
                passed, _, _ = check_step(driver, bench, context, step, 7, state)
                if not passed:
                    raise RuntimeError(f"Web assertion failed at step {index} ({step['assert']})")
            outcome = snapshot(driver, feedback)
            if step.get("assert") == "sidebar_matches_web":
                outcome["sidebar"] = driver.sidebar_snapshot()
                if not outcome["sidebar"] or not outcome["sidebar"]["rows"]:
                    raise RuntimeError("Web Desk did not expose a populated module sidebar")
            image = capture(driver, step, store, Path(scratch), str(index))
            traffic.settle(timeout=settle_timeout)
            rows.append({"step": step, "outcome": redact(outcome, secrets), "image": image,
                         "traffic": traffic.drain()})
        return store.put("tape", canonical_json({
            "schema": SCHEMA, "oracle_key": digest(canonical_json(oracle)), "name": scenario["name"],
            "scenario_hash": digest(canonical_json(scenario)),
            "archetype": scenario_archetype(scenario["name"], scenario), "viewport": VIEWPORT,
            "context": context, "bootstrap": bootstrap, "native_extra": [], "steps": rows,
        }))


def main():
    scenarios = load_scenarios(SCENARIO_DIRS)
    selectable = load_scenarios(LIVE_SCENARIO_DIRS)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--credentials", type=Path, default=PACKAGE / "khitmee.env")
    parser.add_argument("--url", default="http://127.0.0.1:18087")
    parser.add_argument("--erpnext-version", required=True)
    parser.add_argument("--frappe-version", required=True)
    parser.add_argument("--site-data-hash", required=True, help="SHA-256 of the trusted seeded site snapshot")
    parser.add_argument("--scenario", action="append", choices=selectable)
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9a-f]{64}", args.site_data_hash):
        parser.error("--site-data-hash must be a lowercase SHA-256")
    if args.out.exists() and any(args.out.iterdir()):
        parser.error("--out must be a fresh directory")
    oracle = {"erpnext": args.erpnext_version, "frappe": args.frappe_version, "site": args.site_data_hash}
    try:
        credentials = Credentials.load(args.credentials, args.url)
        bench = RecordingBench(credentials)
        secrets = tuple(filter(None, (credentials.password, bench.csrf, *(cookie.value for cookie in bench.cookie_jar
                            if cookie.name in {"sid", "csrf_token"}))))
        store = Store(args.out)
        bootstrap = bootstrap_rows(bench, store, secrets)
        if any(step.get("assert") == "sidebar_matches_web"
               for name in args.scenario or scenarios for step in selectable[name]["steps"]):
            bootstrap += sidebar_asset_rows(bench, store)
        web = WebSession(storage_state_from_bench(credentials, bench))
    except Exception as error:
        print(f"Oracle setup failed ({type(error).__name__}, HTTP {getattr(error, 'status', 'unknown')})",
              file=sys.stderr)
        return 2
    recorded, failures = {}, {}
    try:
        for name in args.scenario or scenarios:
            try:
                recorded[name] = record_scenario(web, bench, credentials, selectable[name], oracle,
                                                 store, bootstrap, secrets)
                print(f"{name} recorded", flush=True)
            except Exception as error:
                # Playwright diagnostics may contain full authenticated headers.
                failures[name] = str(error) if type(error) is RuntimeError else type(error).__name__
                print(f"{name} failed: {failures[name]}", flush=True)
            store.write_manifest(oracle, recorded, failures)
    finally:
        web.close()
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
