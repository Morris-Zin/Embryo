"""Live desktop and browser adapters for the shared scenario vocabulary."""

import re
import time
from urllib.parse import quote, unquote, urlsplit


MODULE_PREFIXES = {
    "accounts", "accounting", "assets", "build", "buying", "core", "crm", "erpnext",
    "hr", "manufacturing", "payroll", "projects", "quality-management",
    "selling", "setup", "stock", "support",
}
PAGE_SLUGS = {"desktop", "modules", "user-profile"}


def desk_slug(value):
    """Encode a human Desk object name the way the shared route vocabulary does."""
    return quote(value.strip().lower().replace(" ", "-"), safe="")


def route_parts(route):
    """Return decoded Desk path segments without the app/desk prefix."""
    path = unquote(urlsplit(route).path).strip("/")
    parts = [part for part in path.split("/") if part]
    if parts and parts[0] in {"app", "desk"}:
        parts = parts[1:]
    return parts


def canonical_route(route):
    """Normalize Desk's module-qualified spellings into the shared `/app` vocabulary.

    ERPNext may spell a list as `/desk/stock/item` or `/app/selling/customer`
    depending on how it was reached. The native router uses the canonical
    `/app/item` and `/app/customer` forms. Route assertions compare that
    semantic route rather than the incidental module prefix.
    """
    raw = [part for part in unquote(urlsplit(route).path).strip("/").split("/") if part]
    if raw and raw[0] not in {"app", "desk"}:
        return "/" + "/".join(raw)
    parts = route_parts(route)
    if not parts:
        return "/app"
    if parts[-1:] == ["home"] and len(parts) == 2:
        parts.pop()
    if len(parts) >= 4 and parts[2] == "view" and parts[0] in MODULE_PREFIXES:
        parts = [parts[1], *parts[2:]]
    elif len(parts) >= 3 and parts[1] == "query-report" and parts[0] in MODULE_PREFIXES:
        parts = parts[1:]
    elif len(parts) >= 2 and parts[0] in MODULE_PREFIXES and parts[1] not in {"view", "query-report"}:
        parts = parts[1:]
    if len(parts) == 3 and parts[1:] == ["view", "list"]:
        # Desk v16 expands the default list route to `/view/list`; that is a
        # spelling of the same canonical list route used by the native shell.
        parts = parts[:1]
    elif len(parts) == 4 and parts[1:] == ["view", "calendar", "default"]:
        parts = parts[:3]
    elif len(parts) == 3 and parts[0] == "print":
        parts[1] = desk_slug(parts[1])
    return "/app" + ("/" + "/".join(parts) if parts else "")


class ActionError(RuntimeError):
    """A requested interaction could not be completed through the UI."""


class SetupError(ActionError):
    """The target could not start the requested journey."""


def numeric_value(text):
    match = re.search(r"-?\d[\d,]*(?:\.\d+)?", text or "")
    return float(match.group().replace(",", "")) if match else None


def until(probe, predicate=bool, timeout=7):
    deadline = time.monotonic() + timeout
    while True:
        actual = probe()
        if predicate(actual) or time.monotonic() >= deadline:
            return actual
        time.sleep(0.12)
