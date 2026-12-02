"""Use the live E2E scenarios and crawler DOM inspection to record Oracle Tapes."""

import argparse
from contextlib import ExitStack
from io import BytesIO
import json
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
import time
from urllib.parse import urlsplit

from tape import SCHEMA, Store, canonical_json, digest, redact, request_key, response_body

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "e2e"))

from run import (Bench, Credentials, PACKAGE, SCENARIO_DIRS, VIEWPORT, WebSession,
                 check_step, dom_delta, scenario_archetype, scenario_needs_fixture,
                 storage_state_from_bench)
from drivers import canonical_route
from scenario import interpolate, load_scenarios
from visual import capture_header, compare

INSPECT = ROOT / "oracle" / "crawler" / "inspect.js"
LOGIN = "/api/method/login"
SESSION_USER = "/api/method/frappe.auth.get_logged_user"
FEEDBACK = {"Not Saved", "Saved", "Assigned", "Comment added", "Tag added"}
SAFE_HEADERS = {"content-type", "location", "content-language"}
DESK_PAGES = {"/app/desktop", "/app/modules", "/app/user-profile"}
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
    def __init__(self, page, url, store, secrets):
        self.page = page
        parsed = urlsplit(url)
        self.origin = (parsed.scheme, parsed.hostname, parsed.port)
        self.store = store
        self.secrets = secrets
        self.rows = []
        self.pending = {}
        self.errors = []
        self.last_change = time.monotonic()
        page.on("request", self.start)
        page.on("requestfinished", self.finish)
        page.on("requestfailed", self.fail)

    def start(self, request):
        parsed = urlsplit(request.url)
        if parsed.scheme not in {"http", "https"} or parsed.path.startswith("/assets/"):
            return
        self.last_change = time.monotonic()
        row = {"request": request_key(request.method, request.url, request.post_data_buffer or b"",
                                      request.headers.get("content-type", ""), self.secrets)}
        if (parsed.scheme, parsed.hostname, parsed.port) != self.origin:
            row["external"] = True
            row["host"] = parsed.hostname
        self.rows.append(row)
        self.pending[request] = row

    def finish(self, request):
        row = self.pending.get(request)
        if row is None:
            return
        # Playwright event handlers run inside the browser event loop. Waiting
        # for a response body there can deadlock recording, especially for
        # streamed or large responses, so retain the response object and read it
        # after network settlement instead.
        try:
            response = request.response()
            if response.status == 429:
                self.errors.append("Desk recording exhausted HTTP 429 retries")
                return
            headers = {key: value for key, value in response.headers.items() if key in SAFE_HEADERS}
            row["response_capture"] = (response, redact(headers, self.secrets))
        except Exception as error:
            self.errors.append(f"Could not capture HTTP response at {row['request']['path']} "
                               f"({type(error).__name__})")
        finally:
            self.pending.pop(request, None)
            self.last_change = time.monotonic()

    def fail(self, request):
        row = self.pending.pop(request, None)
        if row is not None:
            row["failure"] = "browser request failed"
            self.last_change = time.monotonic()

    def settle(self, timeout=25):
        deadline = time.monotonic() + timeout
        while any(not urlsplit(request.url).path.startswith("/socket.io/") for request in self.pending) or (
            time.monotonic() - self.last_change < 0.18
        ):
            if time.monotonic() >= deadline:
                paths = ", ".join(row["request"]["path"] for row in self.pending.values())
                raise RuntimeError(f"Desk network did not settle: {paths}")
            self.page.wait_for_timeout(50)

    def drain(self):
        rows, self.rows = self.rows, []
        for row in rows:
            capture = row.pop("response_capture", None)
            if capture is None:
                continue
            response, headers = capture
            try:
                media = headers.get("content-type", "")
                body = b"" if 300 <= response.status < 400 or response.status == 204 else response.body()
                row["response"] = {
                    "status": response.status, "headers": headers,
                    "body": self.store.put("http", response_body(body, media, self.secrets)),
                }
            except Exception as error:
                self.errors.append(f"Could not capture HTTP response at {row['request']['path']} "
                                   f"({type(error).__name__})")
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
        reference = capture_header(driver, directory, stem)
        repeated = capture_header(driver, directory, f"{stem}-repeat")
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


def record_scenario(web, bench, credentials, scenario, oracle, store, bootstrap, secrets):
    # Stable fixture strings make tapes comparable across refreshes. Bench.fixture
    # checks that the item is absent before taking ownership.
    fixture = digest(scenario["name"].encode())[:12]
    context = {"run": fixture, "document": f"E2E-{fixture}",
               "original": "Disposable desktop E2E baseline", "comment": f"e2e-tape-{fixture}"}
    feedback = feedback_names(scenario, context)
    with TemporaryDirectory(prefix="oracle-record-") as scratch, ExitStack() as cleanup:
        if scenario_needs_fixture(scenario):
            if scenario["name"] == "form_tag":
                cleanup.enter_context(bench.test_tag())
            cleanup.enter_context(bench.fixture(context["document"], context["original"], context["comment"]))
        driver = web.driver(credentials, context, VIEWPORT)
        cleanup.callback(driver.close)
        driver.page.add_init_script(path=INSPECT)
        traffic = Traffic(driver.page, credentials.url, store, secrets)

        # The shared driver retries method calls. Extend the same admission
        # handling to document navigations and REST requests.
        long_account_tree = r"api/method/erpnext\.accounts\.utils\.get_account_balances_coa"
        oracle_routes = re.escape(credentials.url) + rf"/(?:app|desk|api/resource|{long_account_tree})(?:/|\?|$)"
        driver.page.route(re.compile(oracle_routes), lambda route: retry_busy_request(driver, route))
        rows = []
        state = {}
        for index, raw in enumerate(scenario["steps"], 1):
            step = interpolate(raw, context)
            if "action" in step:
                before = driver.dom_snapshot()
                perform_action(driver, step)
                traffic.settle(timeout=NETWORK_SETTLE_TIMEOUT)
                state["dom_delta"] = dom_delta(before, driver.dom_snapshot())
            elif step["assert"] != "ssim_vs_web":
                passed, _, _ = check_step(driver, bench, context, step, 7, state)
                if not passed:
                    raise RuntimeError(f"Web assertion failed at step {index} ({step['assert']})")
            outcome = snapshot(driver, feedback)
            image = capture(driver, step, store, Path(scratch), str(index))
            traffic.settle(timeout=NETWORK_SETTLE_TIMEOUT)
            rows.append({"step": step, "outcome": redact(outcome, secrets), "image": image,
                         "traffic": traffic.drain()})
        return store.put("tape", canonical_json({
            "schema": SCHEMA, "oracle_key": digest(canonical_json(oracle)), "name": scenario["name"],
            "scenario_hash": digest(canonical_json(scenario)),
            "archetype": scenario_archetype(scenario["name"], scenario), "viewport": VIEWPORT,
            "context": context, "bootstrap": bootstrap, "steps": rows,
        }))


def main():
    scenarios = load_scenarios(SCENARIO_DIRS)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--credentials", type=Path, default=PACKAGE / "khitmee.env")
    parser.add_argument("--url", default="http://127.0.0.1:18087")
    parser.add_argument("--erpnext-version", required=True)
    parser.add_argument("--frappe-version", required=True)
    parser.add_argument("--site-data-hash", required=True, help="SHA-256 of the trusted seeded site snapshot")
    parser.add_argument("--scenario", action="append", choices=scenarios)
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
        web = WebSession(storage_state_from_bench(credentials, bench))
    except Exception as error:
        print(f"Oracle setup failed ({type(error).__name__}, HTTP {getattr(error, 'status', 'unknown')})",
              file=sys.stderr)
        return 2
    recorded, failures = {}, {}
    try:
        for name in args.scenario or scenarios:
            try:
                recorded[name] = record_scenario(web, bench, credentials, scenarios[name], oracle,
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
