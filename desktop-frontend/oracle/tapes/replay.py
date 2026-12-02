"""Drive the native Desk in parallel against a captured web corpus."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
from urllib.parse import quote

from impact import changed_paths, select_scenarios
from replay_server import LOGIN, REPLAY_PASSWORD, Replay, business_request, request_rows, serve
from tape import Store, atomic_write, canonical_json, digest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "e2e"))

from drivers import SetupError, until
from drivers.native import Mcp, NativeDriver, wait_for_tcp_port
from run import PACKAGE, SCENARIO_DIRS, scenario_archetype
from scenario import interpolate, load_scenarios
from visual import capture_header, compare


@dataclass(frozen=True)
class ReplayCredentials:
    url: str
    user: str
    password: str = REPLAY_PASSWORD


class HeadlessDriver(NativeDriver):
    def __init__(self, credentials, executable, context, viewport, diagnostics, renderer):
        super().__init__(credentials, executable, context, viewport)
        self.renderer = renderer
        self.diagnostics = diagnostics
        self.observed_tree = None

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
        })
        if route.startswith("/desk/"):
            route = "/app/" + route.removeprefix("/desk/")
        if not route.startswith(("/app/", "/app?")) and route != "/app":
            raise SetupError("Only local Desk routes may be replayed")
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


def request_diff(expected, observed):
    expected = [key for key in expected if business_request(key)]
    actual = [row["request"] for row in observed
              if row["match"] != "bootstrap" and business_request(row["request"])]
    expected_counts = Counter(map(canonical_json, expected))
    actual_counts = Counter(map(canonical_json, actual))
    return {
        "passed": expected == actual and not any(row["match"] == "unmatched" for row in observed),
        "expected": expected, "actual": actual,
        "missing": [json.loads(key) for key in (expected_counts - actual_counts).elements()],
        "extra": [json.loads(key) for key in (actual_counts - expected_counts).elements()],
        "unmatched": [row["request"] for row in observed if row["match"] == "unmatched"],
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


def replay_scenario(store, tape, executable, directory, renderer):
    start = time.monotonic()
    directory.mkdir(parents=True, exist_ok=True)
    replay = Replay(store, tape)
    login = next(row["request"] for row in tape["bootstrap"] if row["request"]["path"] == LOGIN)
    steps = []
    with serve(replay) as url:
        driver = HeadlessDriver(ReplayCredentials(url, login["args"]["usr"]), executable,
                                tape["context"], tuple(tape["viewport"]), directory / "native.log", renderer)
        blocked = False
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
                        getattr(driver, step["action"])(**{key: value for key, value in step.items() if key != "action"})
                    if not replay.idle():
                        raise RuntimeError("Native API traffic did not settle")
                    expected = row["outcome"]
                    actual = driver.observe(expected["feedback"])
                    if step.get("assert") == "feedback_shown":
                        label = step["value"]
                        if actual["feedback"][label] != expected["feedback"][label]:
                            actual = until(lambda: driver.observe(expected["feedback"]),
                                           lambda observed: observed["feedback"][label] == expected["feedback"][label],
                                           timeout=0.8)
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
                        candidate = capture_header(driver, directory, f"{index + 1}-native")
                        metrics = compare({"crop": str(reference)}, candidate, directory,
                                          f"{index + 1}-ssim", image["threshold"])
                        result["ssim"] = {"value": metrics["meanSsim"],
                                          "threshold": image["threshold"], "passed": metrics["passed"]}
                    elif step.get("assert") == "server_state":
                        result["server_state"] = "recorded web readback; replay verifies preceding write traffic"
                except Exception as error:
                    result["error"] = f"{type(error).__name__}: {error}"
                    blocked = "action" in step
        finally:
            driver.close()
        for index, result in enumerate(steps):
            if result["status"] == "SKIP":
                continue
            result["requests"] = request_diff(request_rows(tape["steps"][index]["traffic"]), replay.requests(index))
            if (result.get("error") or result.get("outcome_diff") or not result["requests"]["passed"]
                    or not result.get("ssim", {}).get("passed", True)):
                result["status"] = "FAIL"
    return {"status": "FAIL" if any(row["status"] != "PASS" for row in steps) else "PASS",
            "seconds": round(time.monotonic() - start, 3), "steps": steps, "traffic": replay.requests()}


def run_matrix(store, names, scenarios, executable, out, workers, renderer):
    start = time.monotonic()
    manifest = store.manifest()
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
            jobs[pool.submit(replay_scenario, store, tape, executable, out / name, renderer)] = name
        for job in as_completed(jobs):
            name = jobs[job]
            try:
                results[name] = job.result()
            except Exception as error:
                results[name] = {"status": "BLOCKED", "error": f"{type(error).__name__}: {error}"}
            print(f"{name}: {results[name]['status']} ({results[name].get('seconds', 0):.2f}s)", flush=True)
    totals = dict(Counter(result["status"] for result in results.values()))
    report = {"oracle": manifest["oracle"], "workers": workers, "renderer": renderer, "seconds": round(time.monotonic() - start, 3),
              "counts": totals, "scenarios": results}
    atomic_write(out / "report.json", canonical_json(report) + b"\n")
    print(f"{len(names)} selected in {report['seconds']:.2f}s, {totals}", flush=True)
    return 2 if totals.get("BLOCKED") else int(bool(totals.get("FAIL")))


def main():
    scenarios = load_scenarios(SCENARIO_DIRS)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--native-exe", type=Path, default=PACKAGE / "khitmee-desktop.exe")
    parser.add_argument("--renderer", choices=("skia", "software"), default="skia")
    parser.add_argument("--workers", type=int, choices=range(1, 9), default=4)
    parser.add_argument("--scenario", action="append", choices=scenarios)
    parser.add_argument("--base", help="Select the impact of the Git merge-base diff")
    args = parser.parse_args()
    if args.base and args.scenario:
        parser.error("--base and --scenario are mutually exclusive")
    if not args.native_exe.is_file():
        parser.error(f"Native executable missing: {args.native_exe}")
    if args.out.exists() and any(args.out.iterdir()):
        parser.error("--out must be a fresh directory")
    names = (select_scenarios(scenarios, changed_paths(args.base), scenario_archetype)
             if args.base else args.scenario or list(scenarios))
    if not names:
        atomic_write(args.out / "report.json", canonical_json({"counts": {}, "scenarios": {}, "seconds": 0}))
        print("No impacted Desk scenarios")
        return 0
    return run_matrix(Store(args.corpus), names, scenarios,
                      args.native_exe.resolve(), args.out.resolve(), args.workers, args.renderer)


if __name__ == "__main__":
    raise SystemExit(main())
