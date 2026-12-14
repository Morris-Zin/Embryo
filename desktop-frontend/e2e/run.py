"""Run the same Desk journey against Edge and the native Slint application."""

from __future__ import annotations

import argparse
from contextlib import ExitStack
import os
from datetime import datetime, timezone
from functools import partial
import hashlib
import json
from pathlib import Path
import sys
import time
from uuid import uuid4

from bench import Bench, Credentials
from drivers import SetupError, canonical_route, route_parts, until
from drivers.native import NativeDriver
from drivers.web import WebSession, storage_state_from_bench
from scenario import interpolate, load_scenarios
from visual import capture_header, capture_region, compare


ROOT = Path(__file__).resolve().parent
CRAWLER_SCENARIOS = ROOT.parent / "oracle" / "crawler" / "scenarios"
SCENARIO_DIRS = (ROOT / "scenarios", CRAWLER_SCENARIOS)
LIVE_SCENARIO_DIRS = (*SCENARIO_DIRS, ROOT / "live_scenarios")
PACKAGE = Path("E:/Khitmee-ERPNext/desktop-frontend/dist/Khitmee-Desktop-win64")
VIEWPORT = (1366, 768)
MATRIX_DIR = ROOT / "matrix"


def native_executable_metadata(path):
    stat = path.stat()
    digest = hashlib.sha256()
    with path.open("rb") as executable:
        for chunk in iter(lambda: executable.read(1024 * 1024), b""):
            digest.update(chunk)
    return {
        "path": str(path),
        "mtime_utc": datetime.fromtimestamp(stat.st_mtime, timezone.utc).isoformat().replace("+00:00", "Z"),
        "sha256": digest.hexdigest(),
    }


def screenshot(driver, directory, stem, row):
    path = directory / f"{stem}.png"
    try:
        driver.screenshot(path)
        row["screenshot"] = str(path)
    except Exception as error:
        row["screenshot_error"] = str(error)


def check_visual(driver, step, target, directory, stem, reference):
    reference = reference.setdefault(stem, {})
    if target == "native" and "baseline" not in reference:
        name = "header" if step["region"] == "form_header" else "sidebar"
        return "BLOCKED", "a passing web calibration", f"web {name} baseline unavailable", {}

    capture = capture_header if step["region"] == "form_header" else partial(capture_region, region=step["region"])
    candidate = capture(driver, directory, stem)
    if target == "web":
        repeat = capture(driver, directory, f"{stem}-repeat")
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


def shape_matches(expected, actual):
    if isinstance(expected, dict):
        return isinstance(actual, dict) and all(
            key in actual and shape_matches(value, actual[key]) for key, value in expected.items()
        )
    if isinstance(expected, list):
        return isinstance(actual, list) and all(item in actual for item in expected)
    return expected == actual


def dom_delta(before, after):
    if before is None or after is None:
        return {}
    return {
        key: after.get(key, 0) - before.get(key, 0)
        for key in sorted(set(before) | set(after))
        if after.get(key, 0) != before.get(key, 0)
    }


def check_step(driver, bench, context, step, timeout, state=None):
    assertion = step["assert"]
    expected = step.get("value")
    if assertion == "route_is":
        expected = canonical_route(step.get("route", expected))
        probe = lambda: canonical_route(driver.route())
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
    elif assertion == "form_number":
        probe = partial(driver.form_number, step["field"], step["label"], step.get("table"), step.get("row", 1))
    elif assertion == "server_state":
        service_pending_requests = getattr(driver, "service_pending_requests", None)

        def probe():
            if service_pending_requests:
                service_pending_requests()
            return bench.check(context["document"], step["check"])
    elif assertion == "rpc_shape":
        def matching_calls():
            calls = driver.rpc_calls() if hasattr(driver, "rpc_calls") else []
            return [call for call in calls if shape_matches(step["check"], call)]

        matched = until(matching_calls, bool, timeout)
        calls = driver.rpc_calls() if hasattr(driver, "rpc_calls") else []
        return bool(matched), step["check"], calls
    elif assertion == "dialog_fields":
        if not hasattr(driver, "dialog_fields"):
            return False, expected, "driver does not expose dialog fields"
        actual = until(driver.dialog_fields, lambda fields: shape_matches(expected, fields), timeout)
        return shape_matches(expected, actual), expected, actual
    elif assertion == "dom_delta":
        actual = (state or {}).get("dom_delta", {})
        return shape_matches(step["check"], actual), step["check"], actual
    else:
        raise ValueError(f"Unsupported assertion {assertion!r}")
    actual = until(probe, lambda value: value == expected, timeout)
    return actual == expected, expected, actual


def snapshot_dom(driver):
    if not hasattr(driver, "dom_snapshot"):
        return None
    try:
        return driver.dom_snapshot()
    except Exception:
        return None


def execute(driver, bench, scenario, context, target, directory, reference, timeout=12):
    directory.mkdir(parents=True, exist_ok=True)
    results = []
    blocked = None
    state = {}
    needs_dom = any(step.get("assert") == "dom_delta" for step in scenario["steps"])
    for index, raw in enumerate(scenario["steps"], 1):
        step = interpolate(raw, context)
        if scenario.get("name") == "form_tag" and (tag := context.get("tag")):
            if step.get("action") == "add_tag":
                step["tag"] = tag
            elif step.get("check", {}).get("kind") == "tag":
                step["check"]["tag"] = tag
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
                before = snapshot_dom(driver) if needs_dom else None
                getattr(driver, verb)(**arguments)
                after = snapshot_dom(driver) if needs_dom else None
                state["dom_delta"] = dom_delta(before, after)
                if state["dom_delta"]:
                    row["dom_delta"] = state["dom_delta"]
            elif verb == "ssim_vs_web":
                status, expected, actual, evidence = check_visual(
                    driver, step, target, directory, stem, reference,
                )
                row.update(status=status, expected=expected, actual=actual, **evidence)
            elif verb == "sidebar_matches_web":
                if target == "web":
                    actual = until(driver.sidebar_snapshot, bool, timeout)
                    if not actual or not actual["rows"]:
                        raise SetupError("Web Desk did not expose a populated module sidebar")
                    reference[stem] = actual
                    row.update(actual=actual)
                elif stem not in reference:
                    raise SetupError("Web sidebar snapshot is unavailable")
                else:
                    expected = reference[stem]
                    actual = until(driver.sidebar_snapshot, lambda value: value == expected, timeout)
                    row.update(status="PASS" if actual == expected else "FAIL", expected=expected, actual=actual)
            else:
                passed, expected, actual = check_step(driver, bench, context, step, step.get("timeout", timeout), state)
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


def scenario_needs_fixture(scenario):
    fixture_actions = {
        "open_list_row", "set_field", "click_action", "add_tag", "add_comment", "assign_to",
        "choose_link", "grid_action", "move_kanban_card",
    }
    for step in scenario["steps"]:
        if step.get("action") in fixture_actions or step.get("assert") == "server_state":
            return True
    serialized = json.dumps(scenario["steps"])
    return any(token in serialized for token in (
        "{document}", "{original}", "{comment}", "{customer}", "{order}", "{calendar_", "{kanban_",
    ))


def check_native_viewport(report, viewport):
    from PIL import Image

    for row in [*report["steps"], report]:
        if path := row.get("screenshot"):
            with Image.open(path) as capture:
                if capture.size != viewport:
                    report.update(status="BLOCKED", viewport_error=(
                        f"Native screenshot size {capture.size}, expected {viewport}"
                    ))
                    return


def run_target(factory, bench, scenario, context, target, directory, reference):
    report = {"status": "BLOCKED", "steps": []}
    started_fixture = False
    close_error = None
    needs_fixture = scenario_needs_fixture(scenario)
    try:
        with ExitStack() as cleanup:
            if needs_fixture:
                if scenario["name"] == "form_tag":
                    cleanup.enter_context(bench.test_tag(context.get("tag", "e2e-test")))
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
                taxed_order = scenario["name"] in {"form_grid_totals", "form_tax_account", "form_transaction_tax_edits"}
                order_scenario = taxed_order or scenario["name"] == "form_lifecycle"
                if order_scenario or scenario["name"] in {"form_connections", "form_new_delivery_note"}:
                    context["customer"] = cleanup.enter_context(
                        bench.customer_fixture(context["document"].lower()),
                    )
                if order_scenario:
                    context["order"] = cleanup.enter_context(bench.sales_order_fixture(
                        context["document"].lower(), context["document"], context["customer"],
                        tax_rate=10 if taxed_order else None,
                    ))
                if scenario["name"] == "form_tax_account":
                    context["tax_account"] = bench.get("Sales Order", context["order"])["taxes"][0]["account_head"]
                if scenario["name"] == "form_new_delivery_note":
                    context["site_today"] = cleanup.enter_context(
                        bench.delivery_note_draft(context["customer"], context["document"]),
                    )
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
                started_fixture = True
            driver = factory(context)
            try:
                report = execute(driver, bench, scenario, context, target, directory, reference)
                if target == "native" and hasattr(driver, "viewport"):
                    check_native_viewport(report, driver.viewport)
            finally:
                try:
                    driver.close()
                except Exception as error:
                    close_error = str(error)
    except Exception as error:
        key = "cleanup_error" if started_fixture and report["steps"] else "setup_error"
        report.update(status="BLOCKED", **{key: str(error)})
    if close_error:
        report["driver_close_error"] = close_error
    if needs_fixture:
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
            for key in ("setup_error", "cleanup_error", "viewport_error"):
                if key in outcome:
                    lines.append(f"- {key.replace('_', ' ').capitalize()} — {outcome[key]}")
            if previous := outcome.get("previous_attempt"):
                lines.append(f"- Retried after {previous['viewport_error']}.")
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


def add_common_arguments(parser):
    parser.add_argument("--credentials", type=Path, default=PACKAGE / "khitmee.env")
    parser.add_argument("--native-exe", type=Path, default=PACKAGE / "khitmee-desktop.exe")
    parser.add_argument("--url", default="http://127.0.0.1:18087")
    parser.add_argument("--out", type=Path, help="Fresh artifact directory")
    parser.add_argument("--headed", action="store_true")


def blocked_reports(names, targets, error):
    return {
        name: {
            target: {"status": "BLOCKED", "setup_error": str(error), "steps": []}
            for target in targets
        }
        for name in names
    }


def run_batch(args, scenarios, names, targets, run, directory):
    directory.mkdir(parents=True, exist_ok=False)
    metadata = {"schema": 1, "run": run, "targets": targets, "viewport": VIEWPORT}
    if "native" in targets:
        metadata["native_executable"] = native_executable_metadata(args.native_exe.resolve())
    reports = {}
    try:
        credentials = Credentials.load(args.credentials, args.url)
        bench = Bench(credentials)
    except Exception as error:
        reports = blocked_reports(names, targets, error)
        write_report(directory, reports, metadata)
        print(f"Bench setup blocked: {error}\n{directory / 'report.md'}")
        return reports, metadata, 2

    web_session = None
    if "web" in targets:
        try:
            web_session = WebSession(storage_state_from_bench(credentials, bench), args.headed)
            metadata["web_browser"] = {"channel": "msedge", "version": web_session.browser.version}
        except Exception as error:
            reports = blocked_reports(names, targets, error)
            write_report(directory, reports, metadata)
            print(f"Web setup blocked: {error}\n{directory / 'report.md'}")
            return reports, metadata, 2

    factories = {
        "web": lambda context: web_session.driver(credentials, context, VIEWPORT),
        "native": lambda context: NativeDriver(credentials, args.native_exe.resolve(), context, VIEWPORT),
    }
    try:
        for name in names:
            nonce = uuid4().hex[:12]
            context = {
                "run": f"parity-{run}-{nonce[:6]}", "document": f"e2e-parity-{nonce}",
                "original": "Disposable desktop E2E baseline", "comment": f"e2e-parity-{run}-{nonce}",
                "tag": f"e2e-parity-{nonce}",
            }
            reports[name] = {}
            reference = {}
            for target in targets:
                view, doctypes = {
                    "coverage_list_controls": ("List", ("GL Entry", "Item", "Payment Entry")),
                    "coverage_report_controls": ("Report", ("GL Entry", "Journal Entry", "Payment Entry")),
                }.get(name, ("", ()))
                outcome = {"status": "BLOCKED", "steps": []}
                try:
                    with ExitStack() as restore:
                        for doctype in doctypes:
                            settings = bench.view_settings(doctype)
                            restore.callback(bench.restore_view_settings, doctype, settings, (view, "last_view"))
                        outcome = run_target(factories[target], bench, scenarios[name], context, target,
                                             directory / name / target, reference)
                        if outcome.get("viewport_error") and not outcome.get("cleanup_error"):
                            previous = outcome
                            outcome = run_target(factories[target], bench, scenarios[name], context, target,
                                                 directory / name / target / "retry", reference)
                            outcome["previous_attempt"] = previous
                except Exception as error:
                    key = "cleanup_error" if outcome["steps"] else "setup_error"
                    outcome.update(status="BLOCKED", **{key: str(error)})
                reports[name][target] = outcome
                print(f"{name:22} {target:6} {outcome['status']}", flush=True)
            write_report(directory, reports, metadata)
    finally:
        if web_session is not None:
            web_session.close()
    print(directory / "report.md")
    statuses = {outcome["status"] for row in reports.values() for outcome in row.values()}
    return reports, metadata, 2 if "BLOCKED" in statuses else int("FAIL" in statuses)


def scenario_archetype(name, scenario):
    if name.startswith("form_"):
        return "form"
    if name.startswith("list_"):
        return "list"
    steps = scenario.get("steps", [])
    opener = next((step for step in steps if step.get("action") == "open_route"), {})
    parts = route_parts(canonical_route(opener.get("route", "/app")))
    if not parts:
        return "workspace"
    if parts[0] == "query-report":
        return "query-report"
    if parts[0] == "print":
        return "print"
    if len(parts) >= 3 and parts[1] == "view":
        return parts[2]
    if len(parts) >= 2:
        return "form"
    if parts[0] in {"desktop", "modules", "user-profile"}:
        return "page"
    if parts[0] in {
        "accounting", "accounts", "buying", "crm", "home", "hr", "manufacturing",
        "payroll", "projects", "quality-management", "selling", "setup", "stock", "support",
    }:
        return "workspace"
    return "list"


def scenario_control_action(name, scenario):
    owner = {
        "form_assign": ("assignment", "add_remove"),
        "form_comment": ("comment", "add_delete"),
        "form_header_visual": ("form-header", "ssim_vs_web"),
        "form_save": ("save", "shortcut_and_button"),
        "form_tag": ("tag", "add_remove"),
        "list_open_back": ("list-row", "open_row"),
        "sidebar_switch": ("sidebar", "navigate"),
    }
    if name in owner:
        return owner[name]
    for step in scenario.get("steps", []):
        action = step.get("action")
        if action == "click_sidebar":
            return "sidebar", "navigate"
        if action and action != "open_route":
            return action.replace("_", "-"), action
    return "route", "open_route"


def screenshot_path(row):
    return row.get("screenshot") or row.get("crop") or ""


def failure_details(outcome):
    reason = outcome.get("setup_error") or outcome.get("cleanup_error") or outcome.get("viewport_error") or ""
    row = {}
    if not reason:
        row = next((step for step in outcome.get("steps", []) if step["status"] in {"FAIL", "BLOCKED"}), {})
        if row:
            verb = row["step"].get("action") or row["step"].get("assert")
            reason = f"step {row['index']} {verb}: {row.get('actual', row['status'])}"
    if not screenshot_path(row):
        row = next((step for step in outcome.get("steps", []) if screenshot_path(step)), row)
    return reason, screenshot_path(row) or (outcome.get("screenshot", "") if reason else "")


def matrix_relative(path, matrix_directory):
    if not path:
        return ""
    try:
        return Path(os.path.relpath(path, matrix_directory)).as_posix()
    except ValueError:
        # Windows cannot express a relative path across drives; keep the artifact reachable.
        return Path(path).as_posix()


def table_cell(value):
    return str(value).replace("|", "\\|").replace("\r", " ").replace("\n", " ")


def scenario_coverage_entries(name, scenario):
    declared = scenario.get("coverage") or []
    if declared:
        return [(entry["archetype"], entry["control"], entry["action"]) for entry in declared]
    control, action = scenario_control_action(name, scenario)
    return [(scenario_archetype(name, scenario), control, action)]


def write_matrix(reports, metadata, matrix_directory=MATRIX_DIR):
    matrix_directory.mkdir(parents=True, exist_ok=True)
    rows = []
    counts = {}
    for name, report in reports.items():
        scenario = report.get("scenario_data", {})
        for archetype, control, action in scenario_coverage_entries(name, scenario):
            row = {"scenario": name, "archetype": archetype, "control_action": f"{control}/{action}"}
            bucket = counts.setdefault(archetype, {"total": 0, "web_pass": 0, "native_pass": 0, "both_pass": 0})
            bucket["total"] += 1
            for target in metadata["targets"]:
                outcome = report[target]
                reason, shot = failure_details(outcome)
                row[target] = {
                    "status": outcome["status"],
                    "failure_reason": reason,
                    "screenshot": matrix_relative(shot, matrix_directory),
                }
                if outcome["status"] == "PASS":
                    bucket[f"{target}_pass"] += 1
            if all(report[target]["status"] == "PASS" for target in metadata["targets"]):
                bucket["both_pass"] += 1
            rows.append(row)
    summary = {
        "total": len(rows),
        "web_pass": sum(row["web"]["status"] == "PASS" for row in rows) if "web" in metadata["targets"] else 0,
        "native_pass": sum(row["native"]["status"] == "PASS" for row in rows) if "native" in metadata["targets"] else 0,
        "both_pass": sum(all(row[target]["status"] == "PASS" for target in metadata["targets"]) for row in rows),
        "archetypes": counts,
    }
    scenario_counts = {"total": len(reports)}
    for target in metadata["targets"]:
        scenario_counts[target] = {
            status: sum(report[target]["status"] == status for report in reports.values())
            for status in ("PASS", "FAIL", "BLOCKED")
        }
    scenario_counts["both_pass"] = sum(
        all(report[target]["status"] == "PASS" for target in metadata["targets"])
        for report in reports.values()
    )
    summary["scenarios"] = scenario_counts
    payload = {"schema": 1, "run": metadata["run"], "summary": summary, "rows": rows}
    if metadata.get("native_executable"):
        payload["native_executable"] = metadata["native_executable"]
    if metadata.get("web_browser"):
        payload["web_browser"] = metadata["web_browser"]
    if metadata.get("retests"):
        payload["retests"] = metadata["retests"]
    (matrix_directory / "latest.json").write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    run_label = f"Run `{metadata['run']}`"
    if metadata.get("retests"):
        run_label += " with targeted reruns"
    lines = [
        "# Desktop/web parity matrix", "",
        f"{run_label} shows {scenario_counts['both_pass']}/{scenario_counts['total']} scenarios passing on both targets. "
        f"Web passes {scenario_counts.get('web', {}).get('PASS', 0)}/{scenario_counts['total']} and "
        f"native passes {scenario_counts.get('native', {}).get('PASS', 0)}/{scenario_counts['total']}.",
        f"Both targets pass {summary['both_pass']}/{summary['total']} coverage rows. "
        f"Web passes {summary['web_pass']}/{summary['total']} and native passes {summary['native_pass']}/{summary['total']}.",
    ]
    executable = metadata.get("native_executable")
    if executable:
        lines.append(
            f"Native executable `{executable['path']}` built `{executable['mtime_utc']}`, "
            f"SHA-256 `{executable['sha256']}`."
        )
        if revision := executable.get("source_revision"):
            lines.append(f"Native source revision `{revision}`.")
    if browser := metadata.get("web_browser"):
        lines.append(f"Web browser `{browser['channel']}` version `{browser['version']}`.")
    if retests := metadata.get("retests"):
        lines.extend(["", "Evidence includes targeted reruns of these scenarios after harness fixes.", ""])
        for retest in retests:
            line = f"- `{retest['scenario']}` ({', '.join(retest['targets'])}), run `{retest['run']}`."
            if note := retest.get("note"):
                line += f" {note}"
            lines.append(line)
    lines.extend([
        "",
        "| Archetype | Control/action | Scenario | Web | Native | Web failure | Native failure | Web screenshot | Native screenshot |",
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- |",
    ])
    for row in rows:
        lines.append(
            f"| {row['archetype']} | {row['control_action']} | {row['scenario']} | "
            f"{row['web']['status']} | {row['native']['status']} | "
            f"{table_cell(row['web']['failure_reason'])} | {table_cell(row['native']['failure_reason'])} | "
            f"{table_cell(row['web']['screenshot'])} | {table_cell(row['native']['screenshot'])} |"
        )
    lines.extend(["", "## Archetype counts", "", "| Archetype | Total | Web pass | Native pass | Both pass |", "| --- | ---: | ---: | ---: | ---: |"])
    for archetype, count in sorted(counts.items()):
        lines.append(
            f"| {archetype} | {count['total']} | {count['web_pass']} | {count['native_pass']} | {count['both_pass']} |"
        )
    (matrix_directory / "latest.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return payload


def run_main(argv):
    scenarios = load_scenarios(LIVE_SCENARIO_DIRS)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=("web", "native", "both"), default="both")
    parser.add_argument("--scenario", choices=[*scenarios, "all"], action="append",
                        help="Scenario to run, repeatable. Defaults to all scenarios.")
    add_common_arguments(parser)
    args = parser.parse_args(argv)
    targets = ("web", "native") if args.target == "both" else (args.target,)
    names = list(scenarios) if not args.scenario or "all" in args.scenario else list(dict.fromkeys(args.scenario))
    run = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S")
    directory = (args.out or ROOT / "test-results" / f"{run}-{uuid4().hex[:6]}").resolve()
    _reports, _metadata, status = run_batch(args, scenarios, names, targets, run, directory)
    return status


def matrix_main(argv):
    scenarios = load_scenarios(LIVE_SCENARIO_DIRS)
    parser = argparse.ArgumentParser(description="Run every scenario on web and native and write matrix/latest.")
    add_common_arguments(parser)
    args = parser.parse_args(argv)
    targets = ("web", "native")
    names = list(scenarios)
    run = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S")
    directory = (args.out or ROOT / "test-results" / f"{run}-matrix-{uuid4().hex[:6]}").resolve()
    reports, metadata, status = run_batch(args, scenarios, names, targets, run, directory)
    for name in names:
        if name in reports:
            reports[name]["scenario_data"] = scenarios[name]
    write_matrix(reports, metadata)
    print(MATRIX_DIR / "latest.md")
    return status


def main(argv=None):
    arguments = list(sys.argv[1:] if argv is None else argv)
    if arguments and arguments[0] == "matrix":
        return matrix_main(arguments[1:])
    return run_main(arguments)


if __name__ == "__main__":
    raise SystemExit(main())
