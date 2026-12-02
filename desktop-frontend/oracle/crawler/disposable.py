"""Scoped disposable-document write probes created and removed by this process."""

from contextlib import contextmanager
import re
from urllib.parse import quote
from uuid import uuid4

from transport import CrawlError


RESOURCE = "/api/resource/UOM"
SAVE_RPC = "/api/method/frappe.desk.form.save.savedocs"
PREFIX = "e2e-crawler-"
MARKER = "Desk crawler disposable fixture"
EDIT = "Desk crawler disposable edit"
SYNC_TIME = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z")
KANBAN_DOCTYPE = "Kanban Board"
KANBAN_RESOURCE = "/api/resource/" + quote(KANBAN_DOCTYPE, safe="")
TODO_RESOURCE = "/api/resource/ToDo"
CONTROLLED_COLUMNS = {"Open", "Closed", "Open Edited", "e2e-crawler-row"}
CHILD_ROW_KEYS = {
    "name", "doctype", "parent", "parentfield", "parenttype", "docstatus", "idx",
    "column_name", "status", "indicator", "order", "creation", "modified", "modified_by", "owner", "__unsaved",
}


def permits_save(name, baseline, method, path, query, body):
    if not re.fullmatch(PREFIX + r"[0-9a-f]{32}", name):
        return False
    if method != "POST" or path != SAVE_RPC or query or not isinstance(body, dict):
        return False
    if set(body) != {"action", "doc"} or body["action"] != "Save":
        return False
    doc = body["doc"]
    if not isinstance(doc, dict):
        return False
    fixed = {"name": name, "doctype": "UOM", "uom_name": name, "enabled": 0,
             "docstatus": 0, "description": EDIT}
    if any(doc.get(key) != value for key, value in fixed.items()):
        return False
    return all(
        key in fixed or (key == "__unsaved" and value in (0, 1))
        or (key == "__last_sync_on" and isinstance(value, str) and SYNC_TIME.fullmatch(value))
        or (not key.startswith("__") and key in baseline and baseline[key] == value)
        for key, value in doc.items()
    )


def _valid_child_row(row, parent, baseline_columns, baseline_row=None):
    if not isinstance(row, dict) or not set(row) <= CHILD_ROW_KEYS:
        return False
    fixed = {
        "doctype": "Kanban Board Column", "parent": parent, "parentfield": "columns",
        "parenttype": KANBAN_DOCTYPE, "docstatus": 0,
    }
    if any(row.get(key) != value for key, value in fixed.items()):
        return False
    if not re.fullmatch(r"[A-Za-z0-9_-]{1,40}", str(row.get("name", ""))):
        return False
    if type(row.get("idx")) is not int or not 1 <= row["idx"] <= 6:
        return False
    if row.get("status", "Active") not in {"Active", "Archived"}:
        return False
    indicators = {"Blue", "Cyan", "Gray", "Green", "Light Blue", "Orange", "Pink", "Purple", "Red", "Yellow"}
    if row.get("indicator", "Gray") not in indicators:
        return False
    if isinstance(baseline_row, dict):
        if row.get("order") != baseline_row.get("order"):
            return False
    elif row.get("order") not in (None, "", "[]"):
        return False
    allowed_columns = set(baseline_columns) | CONTROLLED_COLUMNS
    return row.get("column_name") in allowed_columns


def permits_kanban_save(name, baseline, method, path, query, body):
    """Permit only child-column edits on one owned Kanban Board fixture."""
    if not re.fullmatch(PREFIX + r"(?:kanban|grid)-[0-9a-f]{32}", name):
        return False
    if method != "POST" or path != SAVE_RPC or query or not isinstance(body, dict):
        return False
    if set(body) != {"action", "doc"} or body["action"] != "Save":
        return False
    doc = body["doc"]
    if not isinstance(doc, dict):
        return False
    fixed = {
        "name": name, "doctype": KANBAN_DOCTYPE, "kanban_board_name": name,
        "reference_doctype": "ToDo", "field_name": "status", "docstatus": 0,
    }
    if any(doc.get(key) != value for key, value in fixed.items()):
        return False
    baseline_rows = {row.get("name"): row for row in baseline.get("columns", [])
                     if isinstance(row, dict)}
    baseline_columns = {row.get("column_name") for row in baseline_rows.values()}
    for key, value in doc.items():
        if key == "columns":
            if not isinstance(value, list) or len(value) > 6:
                return False
            if not all(_valid_child_row(row, name, baseline_columns, baseline_rows.get(row.get("name")))
                       for row in value):
                return False
        elif key in fixed:
            continue
        elif (key == "__unsaved" and value in (0, 1)) or (
                key == "__last_sync_on" and isinstance(value, str) and SYNC_TIME.fullmatch(value)):
            continue
        elif key.startswith("__") or key not in baseline or baseline[key] != value:
            return False
    return True


def resource_path(doctype, name=None):
    path = "/api/resource/" + quote(doctype, safe="")
    return path + ("/" + quote(name, safe="") if name else "")


def fixture_document(oracle, method, path, **options):
    response = oracle.pacer.run(lambda: oracle.context.request.fetch(
        path, method=method, max_redirects=0, timeout=15000, **options,
    ))
    try:
        if response.status == 404 and method == "GET":
            return None
        if not response.ok:
            raise CrawlError(f"Disposable fixture {method} returned HTTP {response.status}")
        if method != "DELETE":
            return response.json()["data"]
    finally:
        response.dispose()


def owned(doc, name):
    return (doc.get("name") == name == doc.get("uom_name")
            and doc.get("description") in {MARKER, EDIT}
            and doc.get("enabled") == 0 and doc.get("docstatus") == 0)


def owned_todo(doc, token):
    text = doc.get("description") or ""
    return (token in text and len(text) <= 180 and doc.get("docstatus") == 0
            and doc.get("status") in {"Open", "Closed"})


def owned_kanban_board(doc, name):
    return (doc.get("name") == name == doc.get("kanban_board_name")
            and doc.get("reference_doctype") == "ToDo" and doc.get("field_name") == "status"
            and doc.get("docstatus") == 0)


def remove_owned_document(oracle, path, headers, owned_current):
    # A response can be lost after the server commits. Check ownership again
    # before a retry and require an absent record even after a successful call.
    for _ in range(2):
        current = fixture_document(oracle, "GET", path)
        if current is None:
            return
        if not owned_current(current):
            raise CrawlError("Disposable cleanup refused an identity mismatch")
        try:
            fixture_document(oracle, "DELETE", path, headers=headers)
        except Exception:
            pass
    if fixture_document(oracle, "GET", path) is not None:
        raise CrawlError("Disposable cleanup readback still found the document")


def remove_fixture(oracle, path, name, headers):
    remove_owned_document(oracle, path, headers, lambda current: owned(current, name))


@contextmanager
def disposable_uom(oracle):
    name = PREFIX + uuid4().hex
    path = RESOURCE + "/" + name
    csrf = oracle.page.evaluate("window.frappe.csrf_token")
    if not csrf or fixture_document(oracle, "GET", path) is not None:
        raise CrawlError("Could not establish a unique disposable UOM")
    headers = {"X-Frappe-CSRF-Token": csrf}
    try:
        doc = fixture_document(oracle, "POST", RESOURCE, headers=headers, data={
            "uom_name": name, "description": MARKER, "enabled": 0,
        })
        if not owned(doc, name):
            raise CrawlError("Bench did not preserve the disposable UOM identity")
        yield name, doc
    finally:
        remove_fixture(oracle, path, name, headers)


@contextmanager
def disposable_kanban(oracle, *, grid=False):
    token = uuid4().hex
    kind = "grid" if grid else "kanban"
    board_name = PREFIX + kind + "-" + token
    card_token = PREFIX + "card-" + token
    board_path = KANBAN_RESOURCE + "/" + quote(board_name, safe="")
    csrf = oracle.page.evaluate("window.frappe.csrf_token")
    if not csrf or fixture_document(oracle, "GET", board_path) is not None:
        raise CrawlError("Could not establish a unique disposable Kanban Board")
    headers = {"X-Frappe-CSRF-Token": csrf}
    cards = []
    board = None
    try:
        if not grid:
            for status in ("Open", "Closed"):
                title = card_token + "-" + status.lower()
                card = fixture_document(oracle, "POST", TODO_RESOURCE, headers=headers, data={
                    "description": title, "status": status, "priority": "Medium",
                })
                if not owned_todo(card, card_token):
                    raise CrawlError("Bench did not preserve a disposable ToDo identity")
                cards.append(card)
        board = fixture_document(oracle, "POST", KANBAN_RESOURCE, headers=headers, data={
            "kanban_board_name": board_name, "reference_doctype": "ToDo", "field_name": "status",
            "private": 0, "use_kanban_v2": 1, "title_field": "name",
            "columns": [{"column_name": "Open"}, {"column_name": "Closed"}],
        })
        if not owned_kanban_board(board, board_name):
            raise CrawlError("Bench did not preserve the disposable Kanban Board identity")
        yield {"board_name": board_name, "board": board, "cards": cards, "headers": headers}
    finally:
        if board is not None:
            remove_owned_document(
                oracle, board_path, headers, lambda current: owned_kanban_board(current, board_name),
            )
        for card in reversed(cards):
            name = card.get("name", "")
            remove_owned_document(
                oracle, TODO_RESOURCE + "/" + quote(name, safe=""), headers,
                lambda current, token=card_token: owned_todo(current, token),
            )
