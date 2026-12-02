"""Run the same Desk journey against Edge and the native Slint application."""

from __future__ import annotations

import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
from functools import partial
import json
from pathlib import Path
import time
from uuid import uuid4

from bench import Bench, Credentials
from drivers import SetupError, until
from drivers.native import NativeDriver
from drivers.web import WebDriver
from scenario import interpolate, load_scenarios
from visual import capture_header, compare


ROOT = Path(__file__).resolve().parent
PACKAGE = Path("E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64")
VIEWPORT = (1366, 768)


def screenshot(driver, directory, stem, row):
    path = directory / f"{stem}.png"
    try:
        driver.screenshot(path)
        row["screenshot"] = str(path)
    except Exception as error:
        row["screenshot_error"] = str(error)


def check_visual(driver, step, target, directory, stem, reference):
    if target == "native" and "baseline" not in reference:
        return "BLOCKED", "a passing web calibration", "web header baseline unavailable", {}

    candidate = capture_header(driver, directory, stem)
    if target == "web":
        repeat = capture_header(driver, directory, f"{stem}-repeat")
        baseline = compare(candidate, repeat, directory, f"{stem}-web-noise", 0)
        floor = baseline["meanSsim"]
        if floor < 0.95:
            return "FAIL", "web repeat SSIM >= 0.95", floor, {**candidate, "metrics": baseline}
        reference.update(capture=candidate, baseline=floor)
        return "PASS", "web repeat SSIM >= 0.95", floor, {**candidate, "metrics": baseline}

    threshold = reference["baseline"] - step["margin"]
    metrics = compare(reference["capture"], candidate, directory, f"{stem}-vs-web", threshold)
    geometry = driver.header_geometry() if hasattr(driver, "header_geometry") else None
    return ("PASS" if metrics["passed"] else "FAIL", f"SSIM >= {threshold:.5f}",
            metrics["meanSsim"], {**candidate, "metrics": metrics, "geometry": geometry})


def check_step(driver, bench, context, step, timeout):
    assertion = step["assert"]
    expected = step.get("value")
    if assertion == "route_is":
        expected = step.get("route", expected)
        probe = driver.route
    elif assertion == "title_contains":
        actual = until(driver.title, lambda title: expected.casefold() in title.casefold(), timeout)
        return expected.casefold() in actual.casefold(), expected, actual
    elif assertion == "breadcrumb_is":
        probe = driver.breadcrumb
    elif assertion == "breadcrumb_contains":
        actual = until(driver.breadcrumb, lambda crumbs: expected in crumbs, timeout)
        return expected in actual, f"breadcrumb contains {expected}", actual
    elif assertion == "feedback_shown":
        probe = partial(driver.feedback, expected)
        presence = step.get("present", True)
        actual = until(probe, lambda visible: visible is presence, timeout)
        return actual is presence, f"{expected}: {'visible' if presence else 'hidden'}", (
            f"{expected}: {'visible' if actual else 'hidden'}"
        )
    elif assertion == "control_shown":
        probe = partial(driver.control_shown, expected)
        expected = step.get("present", True)
    elif assertion == "server_state":
        probe = partial(bench.check, context["document"], step["check"])
    else:
        raise ValueError(f"Unsupported assertion {assertion!r}")
    actual = until(probe, lambda value: value == expected, timeout)
    return actual == expected, expected, actual


def execute(driver, bench, scenario, context, target, directory, reference, timeout=7):
    directory.mkdir(parents=True, exist_ok=True)
    results = []
    blocked = None
    for index, raw in enumerate(scenario["steps"], 1):
        step = interpolate(raw, context)
        verb = step.get("action") or step["assert"]
        stem = f"{index:02d}-{verb}"
        row = {"index": index, "step": step, "status": "PASS"}
        results.append(row)
        if verb == "open_route":
            blocked = None
        if blocked:
            row.update(status="SKIP", actual=f"blocked by step {blocked}")
            continue
        now = time.monotonic()
        try:
            if "action" in step:
                arguments = {key: value for key, value in step.items() if key != "action"}
                row["expected"] = arguments or "action completes"
                getattr(driver, verb)(**arguments)
            elif verb == "ssim_vs_web":
                status, expected, actual, evidence = check_visual(
                    driver, step, target, directory, stem, reference,
                )
                row.update(status=status, expected=expected, actual=actual, **evidence)
            else:
                passed, expected, actual = check_step(driver, bench, context, step, step.get("timeout", timeout))
                row.update(status="PASS" if passed else "FAIL", expected=expected, actual=actual)
                if not passed and verb == "route_is":
                    blocked = index
        except SetupError as error:
            row.update(status="BLOCKED", actual=str(error), error_type=type(error).__name__)
            blocked = index
        except Exception as error:
            row.update(status="FAIL", actual=str(error), error_type=type(error).__name__)
            if "action" in step or verb == "route_is":
                blocked = index
        if row["status"] in {"FAIL", "BLOCKED"} and "screenshot" not in row:
            screenshot(driver, directory, stem, row)
        row["seconds"] = round(time.monotonic() - now, 3)

    if any(row["status"] == "BLOCKED" for row in results):
        status = "BLOCKED"
    elif any(row["status"] == "FAIL" for row in results):
        status = "FAIL"
    else:
        status = "PASS"
    report = {"status": status, "steps": results}
    if status == "PASS":
        screenshot(driver, directory, "final", report)
    return report


def run_target(factory, bench, scenario, context, target, directory, reference):
    report = {"status": "BLOCKED", "steps": []}
    started_fixture = False
    try:
        with ExitStack() as cleanup:
            if scenario["name"] == "form_tag":
                cleanup.enter_context(bench.test_tag())
            if scenario["name"] in {"form_select_link", "form_grid"}:
                cleanup.enter_context(bench.fixture(context["document"], context["original"], context["comment"], stock=True))
            else:
                cleanup.enter_context(bench.fixture(context["document"], context["original"], context["comment"]))
            if scenario["name"] == "form_select_link":
                alternatives = bench.rows("Item Group", [
                    ["is_group", "=", 0], ["name", "!=", bench.item_defaults["item_group"]],
                ], limit=1)
                if not alternatives:
                    raise SetupError("The Link scenario needs a second leaf Item Group")
                context["item_group"] = alternatives[0]["name"]
            if scenario["name"] == "form_quick_entry":
                context["stock_uom"] = bench.item_defaults["stock_uom"]
            if scenario["name"] in {"form_connections", "form_lifecycle"}:
                context["customer"] = cleanup.enter_context(
                    bench.customer_fixture(context["document"].lower()),
                )
            if scenario["name"] == "form_lifecycle":
                context["order"] = cleanup.enter_context(bench.sales_order_fixture(
                    context["document"].lower(), context["document"], context["customer"],
                ))
            started_fixture = True
            driver = factory(context)
            try:
                report = execute(driver, bench, scenario, context, target, directory, reference)
            finally:
                driver.close()
    except Exception as error:
        key = "cleanup_error" if started_fixture and report["steps"] else "setup_error"
        report.update(status="BLOCKED", **{key: str(error)})
    report["fixture"] = context["document"]
    return report


def write_report(directory, reports, metadata):
    (directory / "report.json").write_text(json.dumps({
        **metadata, "scenarios": reports,
    }, indent=2) + "\n", encoding="utf-8")
    targets = metadata["targets"]
    lines = [
        "# Desktop Desk E2E", "", "| Scenario | " + " | ".join(targets) + " |",
        "| --- |" + " --- |" * len(targets),
    ]
    for name, report in reports.items():
        lines.append(f"| {name} | " + " | ".join(report[target]["status"] for target in targets) + " |")
    for name, report in reports.items():
        lines.extend(["", f"## {name}"])
        for target in targets:
            outcome = report[target]
            lines.extend(["", f"### {target} — {outcome['status']}", ""])
            for key in ("setup_error", "cleanup_error"):
                if key in outcome:
                    lines.append(f"- {key.replace('_', ' ').capitalize()} — {outcome[key]}")
            for row in outcome["steps"]:
                if row["status"] == "SKIP":
                    continue
                description = row["step"].get("action") or row["step"]["assert"]
                line = f"- {row['index']}. `{description}` — **{row['status']}**"
                if "actual" in row:
                    line += f". Expected `{row.get('expected', 'step completes')}`. Observed `{row['actual']}`."
                for key, caption in (("screenshot", "Screenshot"), ("crop", "Header crop")):
                    if key in row:
                        line += f" [{caption}]({Path(row[key]).relative_to(directory).as_posix()})"
                if "screenshot_error" in row:
                    line += f" Screenshot unavailable ({row['screenshot_error']})."
                if "metrics" in row:
                    metrics = row["metrics"]
                    for key, caption in (("report", "Metrics"), ("diffImage", "Diff")):
                        line += f" [{caption}]({Path(metrics[key]).relative_to(directory).as_posix()})"
                for overlap in (row.get("geometry") or {}).get("notSavedOverlap", []):
                    line += f" Not Saved intersects {overlap['control']} by {overlap['area']:g} px²."
                lines.append(line)
            if "screenshot" in outcome:
                path = Path(outcome["screenshot"]).relative_to(directory).as_posix()
                lines.append(f"- [Final screenshot]({path})")
    (directory / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def main(argv=None):
    scenarios = load_scenarios(ROOT / "scenarios")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=("web", "native", "both"), default="both")
    parser.add_argument("--scenario", choices=[*scenarios, "all"], default="all")
    parser.add_argument("--credentials", type=Path, default=PACKAGE / "khitmee.env")
    parser.add_argument("--native-exe", type=Path, default=PACKAGE / "khitmee-desktop.exe")
    parser.add_argument("--url", default="http://127.0.0.1:18086")
    parser.add_argument("--out", type=Path, help="Fresh artifact directory")
    parser.add_argument("--headed", action="store_true")
    args = parser.parse_args(argv)
    targets = ("web", "native") if args.target == "both" else (args.target,)
    names = list(scenarios) if args.scenario == "all" else [args.scenario]
    run = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S")
    directory = (args.out or ROOT / "test-results" / f"{run}-{uuid4().hex[:6]}").resolve()
    directory.mkdir(parents=True, exist_ok=False)
    metadata = {"schema": 1, "run": run, "targets": targets, "viewport": VIEWPORT}
    reports = {}
    try:
        credentials = Credentials.load(args.credentials, args.url)
        bench = Bench(credentials)
    except Exception as error:
        reports = {name: {target: {"status": "BLOCKED", "setup_error": str(error), "steps": []}
                          for target in targets} for name in names}
        write_report(directory, reports, metadata)
        print(f"Bench setup blocked: {error}\n{directory / 'report.md'}")
        return 2

    factories = {
        "web": lambda context: WebDriver(credentials, context, VIEWPORT, args.headed),
        "native": lambda context: NativeDriver(credentials, args.native_exe.resolve(), context, VIEWPORT),
    }
    for name in names:
        nonce = uuid4().hex[:12]
        context = {
            "run": f"{run}-{nonce[:6]}", "document": f"E2E-{nonce}",
            "original": "Disposable desktop E2E baseline", "comment": f"e2e-{run}-{nonce}",
        }
        reports[name] = {}
        reference = {}
        for target in targets:
            outcome = run_target(factories[target], bench, scenarios[name], context, target,
                                 directory / name / target, reference)
            reports[name][target] = outcome
            print(f"{name:22} {target:6} {outcome['status']}", flush=True)
        write_report(directory, reports, metadata)
    print(directory / "report.md")
    statuses = {outcome["status"] for row in reports.values() for outcome in row.values()}
    return 2 if "BLOCKED" in statuses else int("FAIL" in statuses)


if __name__ == "__main__":
    raise SystemExit(main())
