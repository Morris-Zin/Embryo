"""Explicit disposable Kanban, child-grid, keyboard, and dialog probes."""

from pathlib import Path

from behavior import delta, route_example
from discovery import Target
from disposable import disposable_kanban, fixture_document, permits_kanban_save
from transport import CrawlError


def snapshot(page):
    return page.evaluate("window.__deskCrawlerInspect()")


def capture_probe(oracle, target, corpus, control, action, element, perform, *, write_permission=None):
    """Record one explicitly controlled UI interaction with its RPC and UI delta."""
    page = oracle.page
    before = snapshot(page)
    oracle.calls = []
    if write_permission is not None:
        oracle.write_permission = write_permission
    try:
        perform()
        page.wait_for_timeout(260)
        if oracle.calls:
            page.wait_for_timeout(160)
        after = snapshot(page)
        calls = list(oracle.calls)
    except Exception as error:
        print(f"  probe interrupted ({type(error).__name__}): {str(error).splitlines()[0][:180]}", flush=True)
        if oracle.calls:
            print("  probe RPCs: " + ", ".join(
                f"{call['path']} [{call['status']}]" for call in oracle.calls
            ), flush=True)
        raise
    finally:
        oracle.calls = None
        oracle.write_permission = None
    changed = after["route"] != before["route"]
    corpus.record(target, control, action, {
        "element": element, "calls": calls,
        "result_route": route_example(after["route"], set()) if changed else target.route,
        "route_changed": changed, "feedback": delta(before, after),
    })
    return after


def record_dialog_state(target, state, corpus, *, control="dialog", action="present"):
    if not state.get("dialogFields"):
        return
    before = {
        "counts": {**state["counts"], "dialogs": 0},
        "dialogFields": [], "alerts": [], "indicators": state["indicators"],
    }
    corpus.record(target, control, action, {
        "element": {"kind": control, "control_type": control, "role": "dialog"},
        "calls": [], "result_route": target.route, "route_changed": False,
        "feedback": delta(before, state),
    })


def click_save(page):
    page.locator(".page-head:visible").get_by_role("button", name="Save", exact=True).first.click()
    page.wait_for_function("!window.cur_frm?.is_dirty()", timeout=10000)


def observe_kanban_fixture(oracle, corpus, playwright_error, navigate, observe):
    page = oracle.page
    with disposable_kanban(oracle) as fixture:
        board_name = fixture["board_name"]
        target = Target("ToDo", "kanban", "/app/todo/view/kanban/{disposable}",
                        ("List", "ToDo", "Kanban", board_name), False)
        page.wait_for_timeout(500)
        state = navigate(page, target, diagnostics=True, timeout=10.0)
        if state is None:
            # The board-list RPC can briefly trail the REST commit on a busy shared bench.
            page.reload(wait_until="domcontentloaded", timeout=15000)
            page.wait_for_function("Boolean(window.frappe?.set_route && window.frappe?.get_route?.())", timeout=15000)
            state = navigate(page, target, diagnostics=True, timeout=10.0)
        if state is None:
            corpus.visit(target, "unavailable")
            raise CrawlError("Disposable Kanban board did not render")
        corpus.visit(target, "observed")
        page.wait_for_selector(".kn-card, .kanban-card", timeout=10000)

        # Select a card, open the same permanent-delete confirmation Desk uses for
        # Kanban bulk actions, then dismiss it without confirming.
        try:
            capture_probe(
                oracle, target, corpus, "kanban-card", "select",
                {"kind": "kanban-card", "control_type": "kanban-card", "role": "control"},
                lambda: page.locator(".kn-card:visible, .kanban-card:visible").first.click(),
            )
            capture_probe(
                oracle, target, corpus, "button", "confirm_delete",
                {"kind": "button", "control_type": "button", "role": "button", "label": "Delete"},
                lambda: page.locator(".kn-sel-delete:visible").first.click(),
            )
            try:
                page.get_by_role("button", name="No", exact=True).click(timeout=1500)
            except playwright_error:
                page.keyboard.press("Escape")
            page.wait_for_timeout(320)
        except playwright_error:
            pass

        # Opening a card is the navigation interaction; return to the board afterwards.
        # Prefer the title link, but tolerate virtualized cards whose title has not yet
        # been painted by falling back to the card's native double-click opener.
        def open_first_card():
            try:
                page.wait_for_selector(".kn-card-title", timeout=2500)
                # Keyboard activation is the accessible equivalent of the title link and
                # avoids flaky pointer hit-tests while the virtualized board rerenders.
                page.locator(".kn-card-title:visible, .kanban-card a:visible").first.evaluate(
                    "(element) => element.focus()"
                )
                page.keyboard.press("Enter")
            except playwright_error:
                print("  kanban card diagnostics: " + str(page.evaluate(
                    "({cards: document.querySelectorAll('.kn-card').length, "
                    "titles: document.querySelectorAll('.kn-card-title').length, "
                    "dialogs: document.querySelectorAll('.modal.show').length, "
                    "children: document.querySelector('.kn-card')?.childElementCount || 0})"
                )), flush=True)
                page.locator(".kn-card:visible, .kanban-card:visible").first.dblclick(timeout=2000)

        capture_probe(
            oracle, target, corpus, "kanban-card", "open_card",
            {"kind": "kanban-card", "control_type": "kanban-card", "role": "link"},
            open_first_card,
        )
        page.wait_for_function("window.cur_frm?.doctype === 'ToDo'", timeout=8000)
        if navigate(page, target) is None:
            raise CrawlError("Could not return to the disposable Kanban board")

        # Exercise the non-mutating board chrome with the ordinary bounded observer.
        observe(oracle, target, snapshot(page), corpus, {target.route}, 4, playwright_error)


def grid_columns(page):
    return page.evaluate("(window.cur_frm?.doc?.columns || []).map((row) => row.column_name)")


def save_grid_fixture(oracle, target, corpus, fixture, permission_state):
    def permission(*request):
        return permits_kanban_save(fixture["board_name"], permission_state["baseline"], *request)

    capture_probe(
        oracle, target, corpus, "button", "save",
        {"kind": "button", "control_type": "button", "role": "button", "label": "Save"},
        lambda: click_save(oracle.page), write_permission=permission,
    )
    saved = fixture_document(
        oracle, "GET", "/api/resource/Kanban%20Board/" + fixture["board_name"],
    )
    permission_state["baseline"] = saved
    return saved


def observe_grid_fixture(oracle, corpus, navigate):
    page = oracle.page
    with disposable_kanban(oracle, grid=True) as fixture:
        board_name = fixture["board_name"]
        target = Target("Kanban Board", "form", "/app/kanban-board/{disposable}",
                        ("Form", "Kanban Board", board_name), False)
        state = navigate(page, target, diagnostics=True, timeout=8.0)
        if state is None:
            corpus.visit(target, "unavailable")
            raise CrawlError("Disposable Kanban Board form did not render")
        corpus.visit(target, "observed")
        page.wait_for_selector('[data-fieldname="columns"] .grid-row', timeout=10000)
        grid = '.form-layout:visible [data-fieldname="columns"]'
        rows = page.locator(grid + ' .grid-body .rows > .grid-row')
        permission = {"baseline": fixture["board"]}

        # Expand the first child row and edit its Data control inside the grid form.
        capture_probe(
            oracle, target, corpus, "grid-action", "expand_row",
            {"kind": "grid-action", "control_type": "grid-action", "role": "button", "label": "Expand row"},
            lambda: rows.first.locator(".btn-open-row").first.click(),
        )
        capture_probe(
            oracle, target, corpus, "shortcut", "press",
            {"kind": "shortcut", "control_type": "shortcut", "keys": "ctrl+down"},
            lambda: page.keyboard.press("Control+ArrowDown"),
        )
        capture_probe(
            oracle, target, corpus, "shortcut", "press",
            {"kind": "shortcut", "control_type": "shortcut", "keys": "ctrl+up"},
            lambda: page.keyboard.press("Control+ArrowUp"),
        )
        editor = page.locator(grid + ' [data-fieldname="column_name"] input:visible').first
        capture_probe(
            oracle, target, corpus, "Data", "edit",
            {"kind": "field", "control_type": "Data", "role": "input", "fieldname": "column_name"},
            lambda: (editor.fill("Open Edited"), editor.press("Tab")),
        )
        if "Open Edited" not in grid_columns(page):
            raise CrawlError("Grid edit did not update the disposable child row")
        page.keyboard.press("Escape")
        page.wait_for_timeout(180)
        saved = save_grid_fixture(oracle, target, corpus, fixture, permission)
        if "Open Edited" not in [row.get("column_name") for row in saved.get("columns", [])]:
            raise CrawlError("Grid edit was not confirmed by readback")

        # Add a row through the grid footer. Frappe focuses the first editable input.
        before_count = len(grid_columns(page))
        capture_probe(
            oracle, target, corpus, "button", "add_row",
            {"kind": "button", "control_type": "button", "role": "button", "label": "Add row"},
            lambda: page.locator(grid + " .grid-add-row:visible").first.click(),
        )
        def fill_added_row():
            # Frappe focuses the first editable input in the newly added row.
            # Use that focus rather than positional inputs, which also occur in open row forms.
            added = page.locator(grid + ' [data-fieldname="column_name"] input:focus:visible').first
            added.fill("e2e-crawler-row", timeout=2000)
            added.press("Tab")

        capture_probe(
            oracle, target, corpus, "Data", "edit",
            {"kind": "field", "control_type": "Data", "role": "input", "fieldname": "column_name"},
            fill_added_row,
        )
        columns = grid_columns(page)
        if len(columns) != before_count + 1 or "e2e-crawler-row" not in columns:
            details = page.evaluate(
                "({columns: (window.cur_frm?.doc?.columns || []).map((row) => row.column_name), "
                "rows: document.querySelectorAll('" + grid + " .grid-body .rows > .grid-row').length, "
                "focused: document.activeElement?.dataset?.fieldname || document.activeElement?.className || ''})"
            )
            raise CrawlError("Grid add did not create the controlled child row: " + str(details))
        page.keyboard.press("Escape")
        page.wait_for_timeout(180)
        saved = save_grid_fixture(oracle, target, corpus, fixture, permission)
        if "e2e-crawler-row" not in [row.get("column_name") for row in saved.get("columns", [])]:
            raise CrawlError("Grid add was not confirmed by readback")

        # Select only the controlled row and delete it locally, then confirm by Save/readback.
        index = grid_columns(page).index("e2e-crawler-row")
        row = rows.nth(index)
        capture_probe(
            oracle, target, corpus, "Check", "select_row",
            {"kind": "field", "control_type": "Check", "role": "input", "fieldname": "__checked"},
            lambda: row.locator(".grid-row-check").first.click(),
        )
        capture_probe(
            oracle, target, corpus, "button", "delete_row",
            {"kind": "button", "control_type": "button", "role": "button", "label": "Delete row"},
            lambda: page.locator(grid + " .grid-remove-rows:visible").first.click(),
        )
        page.wait_for_function(
            "!(window.cur_frm?.doc?.columns || []).some((row) => row.column_name === 'e2e-crawler-row')",
            timeout=5000,
        )
        saved = save_grid_fixture(oracle, target, corpus, fixture, permission)
        if "e2e-crawler-row" in [row.get("column_name") for row in saved.get("columns", [])]:
            raise CrawlError("Grid delete was not confirmed by readback")

        # Record safe grid-local keyboard navigation and the shortcut-help dialog.
        capture_probe(
            oracle, target, corpus, "shortcut", "press",
            {"kind": "shortcut", "control_type": "shortcut", "keys": "shift+/"},
            lambda: page.keyboard.press("Shift+/"),
        )
        record_dialog_state(target, snapshot(page), corpus, control="dialog", action="keyboard_shortcuts")
        capture_probe(
            oracle, target, corpus, "shortcut", "press",
            {"kind": "shortcut", "control_type": "shortcut", "keys": "escape"},
            lambda: page.keyboard.press("Escape"),
        )


def observe_disposable_fixtures(oracle, corpus, playwright_error, navigate, observe):
    root = Path(__file__).parent
    try:
        observe_kanban_fixture(oracle, corpus, playwright_error, navigate, observe)
    finally:
        corpus.write(root)
    try:
        observe_grid_fixture(oracle, corpus, navigate)
    finally:
        corpus.write(root)
