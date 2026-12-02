"""Collect bounded, read-only observations from the ERPNext Desk in Edge."""

import argparse
import os
from pathlib import Path
import re
import sys
import time
import traceback
from urllib.parse import unquote

from artifacts import Corpus
from behavior import SHORTCUTS, action_name, delta, identity, route_example, safe_action
from discovery import Target, plan
from disposable import EDIT, RESOURCE, SAVE_RPC, disposable_uom, fixture_document, permits_save
from fixture_probes import observe_disposable_fixtures, record_dialog_state
from transport import Credentials, CrawlError, Desk


ROOT = Path(__file__).resolve().parent
NAVIGATE = "(parts) => { window.frappe.set_route(...parts); }"


def snapshot(page):
    return page.evaluate("window.__deskCrawlerInspect()")


def reached(target, state):
    route = tuple(str(part).casefold() for part in state["route"])
    expected = tuple(part.casefold() for part in target.desk)
    if expected[-1] == "@new":
        if state.get("quickEntryType", "").casefold() == expected[1]:
            return bool(state["dialogFields"])
        matched = route[:2] == expected[:2] and state["formType"].casefold() == expected[1] and state["formNew"]
    elif target.archetype == "list":
        matched = route in {expected, expected[:2]}
    elif target.archetype == "tree":
        matched = route in {expected, ("tree", expected[1])}
    elif target.archetype == "workspace":
        matched = route in {expected, expected[1:], ("workspace", expected[1])}
    elif target.archetype == "form":
        matched = route == expected and state["formName"] == target.desk[-1] and not state["formNew"]
    elif target.archetype == "query-report":
        return route[:2] == expected and state.get("reportName") == target.desk[-1] and state["markers"]["page"]
    else:
        matched = route[:len(expected)] == expected
    return matched and (state["markers"][target.archetype] or
                        (expected[-1] == "@new" and bool(state["dialogFields"])))


def navigate(page, target, diagnostics=False, timeout=3.5):
    page.wait_for_function("Boolean(window.frappe?.get_route?.() && window.__deskCrawlerInspect)", timeout=10000)
    page.keyboard.press("Escape")
    if target.desk[-1] == "@new":
        # The JS wrapper deliberately discards the promise. Rendering is checked below.
        page.evaluate("(parts) => { window.frappe.new_doc(parts[1]); }", target.desk)
    elif target.archetype == "workspace":
        page.evaluate(NAVIGATE, [target.route.removeprefix("/app/")])
    else:
        page.evaluate(NAVIGATE, target.desk)
    deadline = time.monotonic() + timeout
    while True:
        state = snapshot(page)
        if reached(target, state):
            return state
        if time.monotonic() >= deadline:
            if diagnostics:
                markers = ",".join(key for key, present in state["markers"].items() if present)
                print(f"  actual={route_example(state['route'], set())} markers={markers} "
                      f"dialog={bool(state['dialogFields'])}", flush=True)
            return None
        page.wait_for_timeout(180)


def probe(page, element, action):
    if action == "press":
        page.keyboard.press(element["keys"])
        return
    locator = page.locator(f'[data-crawler-id="{element["id"]}"]')
    if action == "focus":
        locator.focus(timeout=1000)
    else:
        locator.click(timeout=1200)


def action_candidates(state):
    for element in state["elements"]:
        action = safe_action(element)
        if action:
            yield element, action
    for shortcut in state["shortcuts"]:
        keys = SHORTCUTS.get(shortcut["keys"].casefold())
        if keys:
            yield {"kind": "shortcut", "keys": keys}, "press"


def priority(candidate, corpus, archetype, last_action=False):
    element, action = candidate
    kind = element["kind"]
    tier = {
        "filter": 0, "sort": 0, "paging": 0, "field": 0, "grid-action": 0, "tree-node": 0,
        "kanban-card": 0,
        "menu": 1, "menu-item": 1, "button": 1, "section": 1,
        "shortcut": 2, "list-row": 3, "breadcrumb": 3, "sidebar": 3, "link": 4,
    }.get(kind, 2)
    if kind == "grid-action" or (kind == "list-row" and last_action):
        tier = -1
    label = identity(element) if action != "press" else element
    category = label.get("control_type", kind)
    seen = corpus.entries.get((archetype, category, action_name(label, action)), {}).get("count", 0)
    return (tier, seen)


def inspect_shortcuts(state):
    return sorted({shortcut["keys"].lower() for shortcut in state["shortcuts"]
                   if re.fullmatch(r"[a-zA-Z0-9_+ -]{1,32}", shortcut["keys"])})


def inspect_shortcut_details(state):
    rows = {}
    for row in state.get("shortcutDetails", []):
        keys = row.get("keys", "").lower()
        description = re.sub(r"\s+", " ", row.get("description", "")).strip()[:120]
        scope = row.get("scope") if row.get("scope") in {"global", "page"} else "global"
        if re.fullmatch(r"[a-zA-Z0-9_+/-]{1,32}", keys):
            rows[keys] = {"description": description, "scope": scope}
    return rows


def runner_route(state, stable_pages):
    # Preserve the shell spelling expected by the current web driver. Only
    # standard public routes seen in the crawl plan can enter scenarios.
    semantic = route_example(state["route"], stable_pages)
    if semantic not in stable_pages or semantic.endswith("/new"):
        return None, None
    path = state["path"].rstrip("/")
    suffix = unquote(semantic.removeprefix("/app"))
    actual = unquote(path)
    if semantic == "/app/selling" and actual == "/desk/selling/home":
        return path, semantic
    if not actual.endswith(suffix) or not actual.startswith(("/desk/", "/app/")):
        return None, None
    shell = actual[5:-len(suffix)].strip("/") if actual.startswith("/desk/") else ""
    if shell and not re.fullmatch(r"[a-z0-9-]+", shell):
        return None, None
    if actual.startswith("/desk/"):
        result = "/app" + actual.removeprefix("/desk")
        if result.startswith("/app/stock/item"):
            result = "/app" + result.removeprefix("/app/stock")
    else:
        result = actual
    if semantic == result == "/app/item":
        return semantic, result
    return path, result


def observe(oracle, target, state, corpus, stable_pages, limit, playwright_error):
    page = oracle.page
    tried = set()
    for index in range(limit):
        # Refresh the inventory after every interaction. New menu and dialog
        # controls are eligible once visible, within the same page budget.
        choice = None
        candidates = sorted(action_candidates(state), key=lambda item: priority(
            item, corpus, target.archetype, last_action=index == limit - 1,
        ))
        for element, action in candidates:
            label = identity(element) if action != "press" else {"kind": "shortcut", "keys": element["keys"]}
            category = label.get("control_type", "shortcut")
            key = category, action, label.get("label"), label.get("keys")
            if key not in tried and (not state["dialogFields"] or element.get("modal") or action == "press"):
                choice = element, action, label, category, key
                break
        if choice is None:
            return
        element, action, label, category, key = choice
        tried.add(key)
        oracle.calls = []
        try:
            probe(page, element, action)
            page.wait_for_timeout(220)
            after = snapshot(page)
            # Allow in-flight Desk callbacks to update the visible UI.
            if oracle.calls:
                page.wait_for_timeout(150)
                after = snapshot(page)
            calls = oracle.calls
        except playwright_error:
            state = snapshot(page)
            continue
        finally:
            oracle.calls = None
        changed = after["route"] != state["route"]
        result = route_example(after["route"], stable_pages) if changed else target.route
        corpus.record(target, category, action_name(label, action), {
            "element": label, "calls": calls, "result_route": result, "route_changed": changed,
            "feedback": delta(state, after),
        })
        if changed:
            source, _ = runner_route(state, stable_pages)
            _, destination = runner_route(after, stable_pages)
            if source and destination:
                corpus.add_scenario(target, destination, element, source=source)
            return
        if target.desk[-1] == "@new" and not reached(target, after):
            return
        state = after
        if getattr(oracle, "cooldown", False):
            raise CrawlError("Server requested a longer cooldown during the crawl")


def observe_disposable_save(oracle, corpus):
    page = oracle.page
    with disposable_uom(oracle) as (name, baseline):
        target = Target("UOM", "form", "/app/uom/{disposable}", ("Form", "UOM", name), False)
        if navigate(page, target) is None:
            raise CrawlError("Disposable UOM form did not render")
        editor = page.locator('.form-layout:visible [data-fieldname="description"] textarea:visible').first
        editor.fill(EDIT)
        editor.press("Tab")
        before = snapshot(page)
        oracle.write_permission = lambda *request: permits_save(name, baseline, *request)
        oracle.calls = []
        try:
            page.locator(".page-head:visible").get_by_role("button", name="Save", exact=True).first.click()
            page.wait_for_function("!window.cur_frm?.is_dirty()", timeout=8000)
            after = snapshot(page)
            calls = oracle.calls
        finally:
            oracle.calls = None
            oracle.write_permission = None
        saved = fixture_document(oracle, "GET", RESOURCE + "/" + name)
        if (not saved or saved.get("description") != EDIT
                or not any(call["path"] == SAVE_RPC and call["status"] == 200 for call in calls)):
            raise CrawlError("Disposable save was not confirmed by readback")
        corpus.visit(target, "observed")
        corpus.record(target, "button", "save", {
            "element": {"role": "button", "label": "Save", "kind": "button", "control_type": "button"},
            "calls": calls, "result_route": target.route, "route_changed": False,
            "feedback": delta(before, after),
        })


def main():
    from playwright.sync_api import Error, sync_playwright

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sample-size", type=int, default=30, choices=range(6, 61),
                        help="Number of non-single, non-child DocTypes ranked by live row count")
    parser.add_argument("--related-per-doctype", type=int, default=2, choices=range(11))
    parser.add_argument("--actions-per-route", type=int, default=10, choices=range(1, 61))
    parser.add_argument("--headed", action="store_true")
    parser.add_argument("--exercise-write", action="store_true", help="Save and clean up a disabled disposable UOM")
    parser.add_argument("--exercise-fixtures", action="store_true",
                        help="Probe disposable Kanban/grid/keyboard/dialog behaviour and clean it up")
    parser.add_argument("--fixtures-only", action="store_true",
                        help="Skip the route expansion crawl; requires --exercise-fixtures")
    parser.add_argument("--diagnostics", action="store_true", help="Print redacted navigation diagnostics")
    parser.add_argument("--retry-unavailable", nargs="+", choices=(
        "list", "form", "report", "tree", "kanban", "calendar", "dashboard", "print", "query-report",
        "workspace", "page",
    ), help="Retry previously unavailable routes of these archetypes on the same bench")
    parser.add_argument("--revisit-route", action="append", default=[],
                        help="Include an already observed route in a retry run")
    args = parser.parse_args()
    if args.revisit_route and not args.retry_unavailable:
        parser.error("--revisit-route requires --retry-unavailable")
    if args.fixtures_only and not args.exercise_fixtures:
        parser.error("--fixtures-only requires --exercise-fixtures")
    try:
        # Playwright debug traffic may include authentication headers.
        for key in ("DEBUG", "PWDEBUG"):
            os.environ.pop(key, None)
        with sync_playwright() as playwright, Desk(playwright, Credentials.load(), args.headed) as oracle:
            page = oracle.page
            page.add_init_script(path=ROOT / "inspect.js")
            page.goto("/app", wait_until="domcontentloaded", timeout=25000)
            page.wait_for_function("Boolean(window.frappe?.set_route && window.frappe?.get_route?.())", timeout=25000)
            corpus = Corpus.read(ROOT) if args.retry_unavailable or args.fixtures_only else Corpus()
            if args.fixtures_only:
                sample, targets = [], []
            else:
                sample, targets = plan(
                    oracle, args.sample_size, args.related_per_doctype,
                    sample=(corpus.sample if args.retry_unavailable and len(corpus.sample) >= args.sample_size
                            else None),
                )
                corpus.sample = list(sample)
                print("Sample: " + ", ".join(sample), flush=True)
            stable_pages = {target.route for target in targets if target.stable_route}
            if args.retry_unavailable:
                targets = [target for target in targets if target.route in args.revisit_route or (
                    target.archetype in args.retry_unavailable
                    and corpus.visits[target.archetype].get(target.route) != "observed"
                )]
            for target_index, target in enumerate(targets, 1):
                if args.diagnostics:
                    oracle.calls = []
                try:
                    state = navigate(page, target, args.diagnostics)
                except Error as error:
                    state = None
                    if args.diagnostics:
                        print(f"  navigation interrupted ({type(error).__name__})", flush=True)
                finally:
                    calls = oracle.calls
                    oracle.calls = None
                if state or corpus.visits[target.archetype].get(target.route) != "observed":
                    corpus.visit(target, "observed" if state else "unavailable")
                print(f"{'Observed' if state else 'Unavailable'} {target.route}", flush=True)
                if args.diagnostics and not state and calls:
                    print("  " + ", ".join(f"{call['path']} [{call['status']}]" for call in calls), flush=True)
                    print("  blocked RPCs: " + ", ".join(sorted(oracle.blocked)), flush=True)
                if state:
                    corpus.shortcuts[target.archetype].update(inspect_shortcuts(state))
                    corpus.shortcut_details[target.archetype].update(inspect_shortcut_details(state))
                    record_dialog_state(target, state, corpus)
                    source, result = runner_route(state, stable_pages)
                    if source and result:
                        corpus.add_scenario(target, result, source=source)
                    observe(oracle, target, state, corpus, stable_pages, args.actions_per_route, Error)
                if getattr(oracle, "cooldown", False):
                    raise CrawlError("Server requested a longer cooldown during the crawl")
                if not args.fixtures_only and target_index % 10 == 0:
                    corpus.write(ROOT)
                    print(f"Checkpointed crawler artifacts after {target_index} routes.", flush=True)
            print("Blocked RPCs: " + ", ".join(sorted(oracle.blocked)), flush=True)
            shortcuts = set().union(*corpus.shortcuts.values())
            print("Shortcut registrations: " + ", ".join(sorted(shortcuts)), flush=True)
            if not args.fixtures_only and sum(outcome == "observed" for outcome in corpus.visits["list"].values()) < 6:
                raise CrawlError("Fewer than six DocType lists rendered. Corpus left untouched.")
            if not args.fixtures_only:
                corpus.write(ROOT)
            if args.exercise_write:
                observe_disposable_save(oracle, corpus)
                corpus.write(ROOT)
            if args.exercise_fixtures:
                observe_disposable_fixtures(oracle, corpus, Error, navigate, observe)
                corpus.write(ROOT)
            print(f"Wrote {len(corpus.entries)} corpus entries and {len(corpus.scenarios)} scenarios.", flush=True)
    except CrawlError as error:
        print(error, file=sys.stderr)
        return 1
    except Exception as error:
        trace = traceback.extract_tb(error.__traceback__)
        frame = next((frame for frame in reversed(trace) if Path(frame.filename).parent == ROOT), trace[0])
        print(f"Crawl stopped ({type(error).__name__}) in {Path(frame.filename).name}:{frame.lineno}.",
              file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
