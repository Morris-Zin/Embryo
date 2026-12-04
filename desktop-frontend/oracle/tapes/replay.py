"""Drive the native Desk in parallel against a captured web corpus."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from contextlib import ExitStack
from copy import deepcopy
from dataclasses import dataclass
from datetime import datetime, timedelta
from functools import partial
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
from urllib.parse import quote
from uuid import uuid4

from impact import base_inventory, selection_for
from replay_server import LOGIN, REPLAY_PASSWORD, Replay, business_request, request_rows, serve
from tape import CLIENT_BOOKKEEPING, Store, atomic_write, canonical_json, digest, match_key, read_request

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "e2e"))

from drivers import SetupError, canonical_route, until
from drivers.native import Mcp, NativeDriver, launch_environment, wait_for_tcp_port
from run import Credentials, LIVE_SCENARIO_DIRS, PACKAGE, SCENARIO_DIRS, check_step, dom_delta, scenario_archetype, scenario_needs_fixture
from native_extra import NativeExtraRecorder
from record import prepare_fixture
from scenario import interpolate, load_scenarios, validate_scenario
from visual import capture_region, compare


INVOCATION_ERROR = 3


class ReplayArgumentParser(argparse.ArgumentParser):
    def error(self, message):
        self.print_usage(sys.stderr)
        self.exit(INVOCATION_ERROR, f"{self.prog}: error: {message}\n")


@dataclass(frozen=True)
class ReplayCredentials:
    url: str
    user: str
    password: str = REPLAY_PASSWORD


def calendar_clock(tape):
    """Replay the recorded month independently of the runner's clock and zone."""
    if tape["archetype"] != "calendar":
        return None

    def nearest_sunday(stamp):
        # FullCalendar uses Sunday midnight for both ends of its month grid.
        days_since_sunday = (stamp.weekday() + 1) % 7
        if days_since_sunday > 3:
            days_since_sunday -= 7
        return (stamp - timedelta(days=days_since_sunday)).replace(
            hour=0, minute=0, second=0, microsecond=0,
        )

    for step in tape["steps"]:
        for row in step["traffic"]:
            request = row["request"]
            if request["path"] != "/api/method/frappe.desk.calendar.get_events":
                continue
            try:
                start = datetime.fromisoformat(request["args"]["start"])
                end = datetime.fromisoformat(request["args"]["end"])
            except (KeyError, ValueError):
                continue
            sunday = nearest_sunday(start)
            end_sunday = nearest_sunday(end)
            offset = start - sunday
            if (end_sunday - sunday != timedelta(weeks=6)
                    or abs(offset) >= timedelta(days=1) or end - end_sunday != offset):
                continue
            # The month starts somewhere in the first week. Its last day is
            # enough to select the same month even when the week spans months.
            anchor = (sunday + timedelta(days=6)).date()
            return f"{anchor.isoformat()},{int(offset.total_seconds())}"
    return None


class HeadlessDriver(NativeDriver):
    def __init__(self, credentials, executable, context, viewport, diagnostics, renderer, crawler=False, calendar_fixture_clock=None):
        super().__init__(credentials, executable, context, viewport)
        self.renderer = renderer
        self.diagnostics = diagnostics
        self.observed_tree = None
        self.crawler = crawler
        self.calendar_fixture_clock = calendar_fixture_clock

    def open_route(self, route):
        self.close()
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
        env = {key: value for key, value in os.environ.items()
               if not key.upper().startswith(("KHITMEE_", "SLINT_"))}
        env.update({
            "SLINT_BACKEND": f"headless-{self.renderer}", "SLINT_MCP_PORT": str(port),
            "SLINT_EMIT_DEBUG_INFO": "1", "SLINT_SCALE_FACTOR": "1",
            "KHITMEE_ALLOW_MULTIPLE_INSTANCES": "1",
            "KHITMEE_ERP_URL": self.credentials.url, "KHITMEE_ERP_USER": self.credentials.user,
            "KHITMEE_ERP_PASS": self.credentials.password, "NO_PROXY": "127.0.0.1,localhost",
            "KHITMEE_STATE_DIR": str(self.diagnostics.parent),
            "APPDATA": str(self.diagnostics.parent / "appdata"),
        })
        if self.calendar_fixture_clock:
            env["KHITMEE_TAPE_CALENDAR_CLOCK"] = self.calendar_fixture_clock
        if clock := self.context.get("transaction_clock"):
            env["KHITMEE_TAPE_TRANSACTION_CLOCK"] = clock
        width, height = self.viewport
        atomic_write(self.diagnostics.parent / "desktop-state.json", canonical_json({
            "schema_version": 1, "last_route": "/app", "sidebar_collapsed": False, "theme": "light",
            "window": {"width": width, "height": height, "x": None, "y": None, "maximized": False},
        }))
        if route.startswith("/desk/"):
            route = "/app/" + route.removeprefix("/desk/")
        if not route.startswith(("/app/", "/app?")) and route != "/app":
            raise SetupError("Only local Desk routes may be replayed")
        launch = launch_environment(route)
        self.builder_heading = f"Report: {launch['doctype']}" if launch["screen"] == "frappe-report" else ""
        standalone = canonical_route(route) in {"/app/desktop", "/app/modules", "/app/user-profile"}
        if launch.get("new_route"):
            env.pop("KHITMEE_INITIAL_SCREEN", None)
        elif launch["screen"] in {"frappe-tree", "frappe-report"}:
            # The native router opens the canonical path directly, even on tapes
            # without a captured Desk boot response to resolve the sidebar shell.
            route = canonical_route(route)
        elif not launch.get("route") and (not self.crawler or (launch["screen"] != "workspace" and not standalone)):
            env.update({
                "KHITMEE_INITIAL_SCREEN": launch["screen"], "KHITMEE_FRAPPE_DOCTYPE": launch["doctype"],
                "KHITMEE_FRAPPE_DOCUMENT": launch["document"], "KHITMEE_REPORT_NAME": launch["report"],
            })
        with self.diagnostics.open("ab") as diagnostics:
            self.process = subprocess.Popen(
                [str(self.executable), quote(route, safe="/%?=&")],
                env=env, cwd=self.diagnostics.parent, stdout=diagnostics, stderr=diagnostics,
            )
        if not wait_for_tcp_port(port, self.process, timeout=10):
            raise SetupError("Headless Slint MCP port did not open")
        self.mcp = Mcp(port)
        self.mcp.initialize()
        self.window = self.wait_for_authenticated_window(timeout=7)
        if self.window is None:
            raise SetupError("Headless Slint MCP did not expose an authenticated Desk window")
        if not until(self.desk_ready, timeout=3):
            raise SetupError("Headless Desk did not become ready")
        self.actual_viewport = self.window_properties()["size"]

    def tree(self):
        return self.observed_tree if self.observed_tree is not None else super().tree()

    def observe(self, feedback):
        self.observed_tree = super().tree()
        try:
            return {
                "route": self.route(), "title": self.title(), "breadcrumb": self.breadcrumb(),
                "feedback": {label: self.feedback(label) for label in feedback},
            }
        finally:
            self.observed_tree = None


def request_diff(expected, observed, fixture_id=None):
    def action(key):
        return business_request(key) and not read_request(key) and key["path"] not in CLIENT_BOOKKEEPING

    expected = [match_key(key, fixture_id) for key in expected if action(key)]
    actual = [row["request"] for row in observed
              if row["match"] != "bootstrap" and action(row["request"])]
    expected_counts = Counter(map(canonical_json, expected))
    actual_counts = Counter(map(canonical_json, actual))
    return {
        "passed": expected == actual,
        "expected": expected, "actual": actual,
        "missing": [json.loads(key) for key in (expected_counts - actual_counts).elements()],
        "extra": [json.loads(key) for key in (actual_counts - expected_counts).elements()],
        "unmatched": [row["request"] for row in observed if row["match"] == "unmatched"],
        "unmatched_writes": [row["request"] for row in observed
                             if row["match"] == "unmatched" and action(row["request"])],
        "native_extra_reads": sum(row["match"] == "native_extra" for row in observed),
        "unmatched_reads": sum(row["match"] == "unmatched" and read_request(row["request"]) for row in observed),
    }


def compare_outcome(expected, actual):
    def normalize(value):
        return " ".join(value.split())

    diff = {}
    for key in ("route", "title", "breadcrumb", "feedback"):
        left, right = expected[key], actual[key]
        if key == "title":
            left, right = normalize(left), normalize(right)
        elif key == "breadcrumb":
            left, right = list(map(normalize, left)), list(map(normalize, right))
        if left != right:
            diff[key] = {"expected": left, "actual": right}
    return diff


def replay_scenario(store, tape, executable, directory, renderer, record_miss=None):
    start = time.monotonic()
    directory.mkdir(parents=True, exist_ok=True)
    replay = Replay(store, tape, record_miss)
    login = next(row["request"] for row in tape["bootstrap"] if row["request"]["path"] == LOGIN)
    steps = []
    with serve(replay) as url:
        driver = HeadlessDriver(ReplayCredentials(url, login["args"]["usr"]), executable,
                                tape["context"], tuple(tape["viewport"]), directory / "native.log", renderer,
                                crawler=tape["name"].startswith("oracle_"),
                                calendar_fixture_clock=calendar_clock(tape))
        blocked = False
        state = {}
        needs_dom = any(row["step"].get("assert") == "dom_delta" for row in tape["steps"])
        try:
            for index, row in enumerate(tape["steps"]):
                step = row["step"]
                opener = step.get("action") == "open_route"
                if opener:
                    driver.close()
                    blocked = False
                if blocked:
                    steps.append({"step": step, "status": "SKIP"})
                    continue
                replay.begin(index, bootstrap=opener)
                result = {"step": step, "status": "PASS"}
                steps.append(result)
                try:
                    if "action" in step:
                        before = driver.dom_snapshot() if needs_dom and not opener else None
                        if index and step["action"] == "click_control" and step.get("label") == "Close Error":
                            previous = tape["steps"][index - 1]["outcome"].get("dom", {})
                            if any(dialog.get("title") == "Error" for dialog in previous.get("dialogFields", [])):
                                driver.find("Close Error", "Button")
                        getattr(driver, step["action"])(**{key: value for key, value in step.items() if key != "action"})
                    if not replay.idle():
                        raise RuntimeError("Native API traffic did not settle")
                    if needs_dom and "action" in step and not opener:
                        state["dom_delta"] = dom_delta(before, driver.dom_snapshot())
                    expected = row["outcome"]
                    actual = driver.observe(expected["feedback"])
                    result["outcome_diff"] = compare_outcome(expected, actual)
                    image = row["image"]
                    if opener:
                        result["viewport"] = driver.actual_viewport
                    if step.get("assert") == "ssim_vs_web":
                        size = driver.actual_viewport
                        if (size["width"], size["height"]) != driver.viewport:
                            raise SetupError(f"Visual comparison requires viewport {driver.viewport}, got {size}")
                        reference = directory / f"{index + 1}-web.png"
                        reference.write_bytes(store.read("png", image["png"]))
                        candidate = capture_region(driver, directory, f"{index + 1}-native", step["region"])
                        metrics = compare({"crop": str(reference)}, candidate, directory,
                                          f"{index + 1}-ssim", image["threshold"])
                        result["ssim"] = {"value": metrics["meanSsim"],
                                          "threshold": image["threshold"], "passed": metrics["passed"]}
                    elif step.get("assert") == "server_state":
                        result["server_state"] = "recorded web readback; replay verifies preceding write traffic"
                    elif step.get("assert") == "sidebar_matches_web":
                        want = expected["sidebar"]
                        got = until(driver.sidebar_snapshot, lambda value: value == want, timeout=7)
                        result["assertion"] = {"passed": got == want, "expected": want, "actual": got}
                    elif "assert" in step:
                        passed, want, got = check_step(driver, None, tape["context"], step, 7, state)
                        result["assertion"] = {"passed": passed, "expected": want, "actual": got}
                except Exception as error:
                    result["error"] = f"{type(error).__name__}: {error}"
                    blocked = "action" in step
        finally:
            driver.close()
        for index, result in enumerate(steps):
            if result["status"] == "SKIP":
                continue
            result["requests"] = request_diff(request_rows(tape["steps"][index]["traffic"]),
                                              replay.requests(index), replay.fixture_id)
            tree_route = tape["steps"][index]["outcome"]["route"].endswith("/view/tree")
            tree_chrome_diff = tree_route and {"route", "title", "breadcrumb"}.intersection(
                result.get("outcome_diff", {})
            )
            if (result.get("error") or not result["requests"]["passed"]
                    or not result.get("assertion", {}).get("passed", True)
                    or not result.get("ssim", {}).get("passed", True) or tree_chrome_diff):
                result["status"] = "FAIL"
    if record_miss is not None:
        tape["native_extra"] = sorted(replay.extra.values(), key=lambda row: canonical_json(row["request"]))
    return {"status": "FAIL" if any(row["status"] != "PASS" for row in steps) else "PASS",
            "seconds": round(time.monotonic() - start, 3), "steps": steps, "traffic": replay.requests()}


def replay_job(store, tape, scenario, executable, out, renderer, recorder):
    with ExitStack() as cleanup:
        record_miss = recorder
        if recorder is not None and not recorder.matches_session(tape):
            raise SetupError("Native read recording requires the web tape's oracle user")
        if recorder is not None and scenario_needs_fixture(scenario):
            recorded_context = tape["context"]
            context = deepcopy(recorded_context)
            context["document"] = f"E2E-{uuid4().hex[:12]}"
            prepare_fixture(recorder.bench, cleanup, scenario, context)
            replacements = [(recorded_context["document"], context["document"])]
            for key in ("customer", "order", "calendar_todo", "calendar_description",
                        "kanban_board", "kanban_open_card", "kanban_closed_card"):
                if key in recorded_context and key in context:
                    replacements.append((recorded_context[key], context[key]))
            record_miss = partial(recorder, fixture=tuple(replacements))
        result = replay_scenario(store, tape, executable, out, renderer, record_miss)
        if recorder is not None:
            result["updated_tape"] = store.put("tape", canonical_json(tape))
        return result


def run_matrix(store, names, scenarios, executable, out, workers, renderer, recorder=None):
    start = time.monotonic()
    manifest = store.manifest()
    corpus_digest = digest(canonical_json(manifest))
    results = {}
    with ThreadPoolExecutor(max_workers=workers) as pool:
        jobs = {}
        for name in names:
            identifier = manifest["scenarios"].get(name)
            if not identifier:
                results[name] = {"status": "BLOCKED", "error": manifest["failures"].get(name, "No scenario tape")}
                continue
            try:
                tape = store.tape(identifier)
                if (tape["name"] != name or tape["oracle_key"] != manifest["oracle_key"]
                        or tape["scenario_hash"] != digest(canonical_json(scenarios[name]))):
                    raise ValueError("Tape does not match the oracle and current scenario definition")
                steps = [interpolate(step, tape["context"]) for step in scenarios[name]["steps"]]
                if [row["step"] for row in tape["steps"]] != steps:
                    raise ValueError("Recorded actions differ from the current scenario")
            except (KeyError, OSError, ValueError) as error:
                results[name] = {"status": "BLOCKED", "error": str(error)}
                continue
            jobs[pool.submit(replay_job, store, tape, scenarios[name], executable, out / name, renderer, recorder)] = name
        for job in as_completed(jobs):
            name = jobs[job]
            try:
                results[name] = job.result()
                if recorder is not None:
                    manifest["scenarios"][name] = results[name].pop("updated_tape")
                    store.write_manifest(manifest["oracle"], manifest["scenarios"], manifest["failures"])
            except Exception as error:
                results[name] = {"status": "BLOCKED", "error": f"{type(error).__name__}: {error}"}
            print(f"{name}: {results[name]['status']} ({results[name].get('seconds', 0):.2f}s)", flush=True)
    totals = dict(Counter(result["status"] for result in results.values()))
    read_metrics = Counter(row["match"] for result in results.values() for row in result.get("traffic", [])
                           if read_request(row["request"]))
    report = {"oracle": manifest["oracle"], "corpus_digest": corpus_digest,
              "workers": workers, "renderer": renderer, "seconds": round(time.monotonic() - start, 3),
              "counts": totals, "read_metrics": dict(read_metrics), "scenarios": results}
    atomic_write(out / "report.json", canonical_json(report) + b"\n")
    print(f"{len(names)} selected in {report['seconds']:.2f}s, {totals}", flush=True)
    return report


def replay_exit_code(counts):
    return 2 if counts.get("BLOCKED") else int(bool(counts.get("FAIL")))


def run_repeated(run, out, repeat):
    totals = Counter()
    scenarios = {}
    runs = []
    for index in range(1, repeat + 1):
        directory = f"run-{index:02d}"
        print(f"Replay {index}/{repeat}", flush=True)
        report = run(out=out / directory)
        totals.update(report["counts"])
        runs.append({"report": f"{directory}/report.json", "counts": report["counts"]})
        for name, result in report["scenarios"].items():
            scenarios.setdefault(name, Counter())[result["status"]] += 1

    below_100 = {name: dict(counts) for name, counts in sorted(scenarios.items()) if counts["PASS"] != repeat}
    for name, counts in below_100.items():
        print(f"Below 100% pass: {name} ({counts.get('PASS', 0)}/{repeat} PASS, "
              f"{counts.get('FAIL', 0)} FAIL, {counts.get('BLOCKED', 0)} BLOCKED)", flush=True)
    summary = {"repeat": repeat, "runs": runs, "counts": dict(totals), "below_100_percent": below_100}
    atomic_write(out / "repeat-summary.json", canonical_json(summary) + b"\n")
    print(f"{len(below_100)} of {len(scenarios)} scenarios below 100% pass across {repeat} replays", flush=True)
    return replay_exit_code(totals)


def main():
    scenarios = load_scenarios(SCENARIO_DIRS)
    selectable = load_scenarios(LIVE_SCENARIO_DIRS)
    parser = ReplayArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--native-exe", type=Path, default=PACKAGE / "khitmee-desktop.exe")
    parser.add_argument("--renderer", choices=("skia", "software"), default="skia")
    parser.add_argument("--workers", type=int, choices=range(1, 9), default=4)
    parser.add_argument("--repeat", type=int, default=1, metavar="N",
                        help="Run N independent replays and report every scenario below 100%% pass")
    selection_args = parser.add_mutually_exclusive_group()
    selection_args.add_argument("--scenario", action="append", choices=selectable)
    selection_args.add_argument("--base", help="Select the impact against this exact Git base")
    selection_args.add_argument("--selection", type=Path, help="Replay a frozen impact plan")
    parser.add_argument("--baseline-replay", action="store_true", help="Replay the plan against its base definitions")
    parser.add_argument("--record-on-miss", metavar="CREDENTIALS", type=Path,
                        help="Absolute env file for recording read misses into a disposable corpus")
    parser.add_argument("--oracle-url", default="http://127.0.0.1:18087")
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat must be at least 1")
    if args.repeat > 1 and args.record_on_miss:
        parser.error("--repeat cannot be combined with --record-on-miss")
    if args.baseline_replay and not args.selection:
        parser.error("--baseline-replay requires --selection")
    if args.record_on_miss and not args.record_on_miss.is_absolute():
        parser.error("--record-on-miss requires an absolute credentials path")
    if not args.native_exe.is_file():
        parser.error(f"Native executable missing: {args.native_exe}")
    if args.out.exists() and (not args.out.is_dir() or any(args.out.iterdir())):
        parser.error("--out must be a fresh directory")
    selection = None
    if args.base:
        selection = selection_for(args.base, scenarios, scenario_archetype, validate_scenario)
    elif args.selection:
        selection = json.loads(args.selection.read_bytes())
    if not scenarios:
        parser.error("No Desk scenarios in the candidate inventory")
    if args.baseline_replay:
        scenarios, _ = base_inventory(selection["base_revision"], validate_scenario)
        names = selection["expected"]
    elif selection is not None:
        required = set(selection["expected"] + selection["added"]) - selection["removals"].keys()
        missing = required - scenarios.keys()
        if args.base and missing:
            parser.error("Missing candidate scenarios: " + ", ".join(sorted(missing)))
        names = sorted(required & scenarios.keys())
    else:
        names = args.scenario or list(scenarios)
        if args.scenario:
            scenarios = selectable
    store = Store(args.corpus)
    recorder = None
    if args.record_on_miss:
        try:
            recorder = NativeExtraRecorder(store, Credentials.load(args.record_on_miss, args.oracle_url))
            manifest = store.manifest()
            recorder.preload(
                tape for identifier in manifest["scenarios"].values()
                if (tape := store.tape(identifier))["oracle_key"] == manifest["oracle_key"]
            )
        except Exception as error:
            print(f"Native extra recorder setup failed ({type(error).__name__})", file=sys.stderr)
            return INVOCATION_ERROR
    run = partial(run_matrix, store, names, scenarios, args.native_exe.resolve(),
                  workers=1 if recorder else args.workers, renderer=args.renderer, recorder=recorder)
    out = args.out.resolve()
    if args.repeat > 1:
        return run_repeated(run, out, args.repeat)
    return replay_exit_code(run(out=out)["counts"])


if __name__ == "__main__":
    raise SystemExit(main())
