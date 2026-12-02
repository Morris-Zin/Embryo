"""Action selection and privacy-preserving Desk observations."""

import re
from urllib.parse import quote, unquote

from discovery import slug


DENY = re.compile(
    r"\b(save|submit|cancel|delete|amend|email|e-mail|send|rename|duplicate|remove|"
    r"assign|share|publish|archive|restore|logout|sign out|upload|import|export|"
    r"download|print|merge|update|create|edit|enable|disable|rebuild|sync)\b", re.I,
)
LABELS = {
    "actions", "add filter", "apply filters", "clear filters", "close", "collapse",
    "columns", "day", "expand", "filter", "filter by", "filters", "group by", "hide filters",
    "list view", "load more", "menu", "more", "next", "next page", "previous",
    "previous page", "refresh", "report view", "reset filters", "select fields", "month",
    "show filters", "sort", "sort by", "today", "toggle dropdown", "view", "view list", "week",
}
SHORTCUTS = {"escape": "Escape", "ctrl+k": "Control+k", "ctrl+g": "Control+g"}
FEEDBACK_LABELS = LABELS | {"saved", "keyboard shortcuts", "search", "global search"}
STATUS_LABELS = {"draft", "submitted", "cancelled", "not saved", "enabled", "disabled",
                 "active", "inactive", "open", "closed", "paid", "unpaid", "overdue"}
FIELD_IDENTIFIER = re.compile(r"[a-z][a-z0-9_]{0,63}")
CONTROL_TYPES = frozenset("""
    Attach|Attach Image|Autocomplete|Barcode|Button|Check|Code|Color|Column Break|Currency|
    Data|Date|Datetime|Duration|Dynamic Link|Float|Fold|Geolocation|Heading|HTML|HTML Editor|
    Icon|Image|Int|JSON|Link|Long Text|Markdown Editor|MultiCheck|MultiSelect|Password|Percent|
    Phone|Rating|Read Only|Section Break|Select|Signature|Small Text|Tab Break|Table|
    Table MultiSelect|Text|Text Editor|Time
""".strip().replace("\n", "").replace("|    ", "|").split("|"))


def safe_action(element):
    label = element["label"].strip().casefold()
    kind = element["kind"]
    if element["disabled"] or DENY.search(" ".join((label, element["dataLabel"], unquote(element["href"] or "")))):
        return None
    href = element["href"] or ""
    if href and not href.startswith(("/app/", "/desk/", "#")):
        return None
    if kind == "field":
        return "focus" if element["type"] in CONTROL_TYPES and element["type"] != "Password" else None
    if kind in {"breadcrumb", "sidebar", "list-row", "link"}:
        return "click" if href.startswith(("/app/", "/desk/")) or (
            kind == "sidebar" and label in {"selling", "stock", "buying", "accounting", "home"}
        ) else None
    if kind == "section":
        return "click"
    if kind in {"grid-action", "tree-node"}:
        return "click" if element["expandable"] else None
    if kind == "menu" and not element["modal"]:
        return "click"
    if label in LABELS or kind == "sort" or (kind == "paging" and label in {"20", "100", "500"}):
        return "click"
    return None


def route_example(tokens, stable_pages):
    if not tokens:
        return None
    kind = str(tokens[0]).casefold()
    if kind in {"list", "form", "print", "tree"} and len(tokens) > 1:
        doctype = slug(str(tokens[1]))
        base = "/app/" + doctype
        if kind == "list":
            view = str(tokens[2]).casefold() if len(tokens) > 2 else "list"
            if view == "list":
                return base
            return base + "/view/" + (view if view in {"report", "tree", "kanban", "calendar", "dashboard"} else "{view}")
        if kind == "tree":
            return base + "/view/tree"
        if kind == "print":
            return "/app/print/" + doctype + "/{document}"
        name = str(tokens[2]) if len(tokens) > 2 else ""
        return base + ("/new" if name.startswith("new-") else "/{document}")
    if kind in {"workspaces", "workspace", "query-report"} and len(tokens) > 1:
        path = "/app/" + ("query-report/" + quote(str(tokens[1]), safe="") if kind == "query-report"
                          else slug(str(tokens[1])))
        return path if path in stable_pages else "/app/{page}"
    path = "/app/" + slug(kind)
    return path if path in stable_pages else "/app/{page}"


def identity(element):
    field = element["field"]
    label = element["label"]
    data_label = unquote(element["dataLabel"])
    permitted = LABELS | {"selling", "stock", "buying", "accounting", "home"} | {
        "20", "100", "500", "expand row",
    }
    return {
        "role": element["role"] if element["role"] in {
            "link", "button", "tab", "menuitem", "input", "select", "textarea", "summary",
        } else "control",
        "kind": element["kind"],
        "label": (label if label.casefold() in permitted else
                  element.get("fieldLabel") if field and field.replace("_", " ") ==
                  (element.get("fieldLabel") or "").casefold() else None),
        "data_label": data_label if data_label.casefold() in permitted else None,
        "fieldname": field if FIELD_IDENTIFIER.fullmatch(field) else None,
        "control_type": element["type"] if element["type"] in CONTROL_TYPES else element["kind"],
    }


def action_name(element, action):
    if action != "click":
        return action
    label = (element.get("label") or "").casefold()
    if label in LABELS and label not in {"20", "100", "500"}:
        return slug(label).replace("-", "_")
    return {
        "grid-action": "expand_row", "list-row": "open_row", "tree-node": "toggle_node",
        "breadcrumb": "navigate", "sidebar": "navigate", "link": "navigate", "sort": "toggle_sort",
        "paging": "page_size", "menu": "open_menu", "section": "toggle_section",
    }.get(element["kind"], "click")


def delta(before, after):
    def categories(values, permitted, placeholder):
        return sorted({value if value.casefold() in permitted else placeholder for value in values if value})

    def dialog(row):
        return {
            "title": row["title"] if row["title"].casefold() in FEEDBACK_LABELS else "{dialog}",
            "fields": sorted([name, kind] for name, kind in row["fields"]
                             if isinstance(name, str) and FIELD_IDENTIFIER.fullmatch(name)
                             and kind in CONTROL_TYPES),
        }

    return {
        "dom": {key: count - before["counts"].get(key, 0) for key, count in after["counts"].items()
                if count != before["counts"].get(key, 0)},
        "alerts": categories(after["alerts"], FEEDBACK_LABELS, "{message}"),
        "indicators_before": categories(before["indicators"], STATUS_LABELS, "{status}"),
        "indicators_after": categories(after["indicators"], STATUS_LABELS, "{status}"),
        "dialogs_opened": [dialog(row) for row in after["dialogFields"] if row not in before["dialogFields"]],
    }
