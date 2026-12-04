"""Single-document write probe for a disabled UOM created by this process."""

from contextlib import contextmanager
import re
from uuid import uuid4

from transport import CrawlError


RESOURCE = "/api/resource/UOM"
SAVE_RPC = "/api/method/frappe.desk.form.save.savedocs"
PREFIX = "e2e-crawler-"
MARKER = "Desk crawler disposable fixture"
EDIT = "Desk crawler disposable edit"
SYNC_TIME = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z")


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


def remove_fixture(oracle, path, name, headers):
    # A response can be lost after the server commits. Check ownership again
    # before a retry and require an absent record even after a successful call.
    for _ in range(2):
        current = fixture_document(oracle, "GET", path)
        if current is None:
            return
        if not owned(current, name):
            raise CrawlError("Disposable cleanup refused an identity mismatch")
        try:
            fixture_document(oracle, "DELETE", path, headers=headers)
        except Exception:
            pass
    if fixture_document(oracle, "GET", path) is not None:
        raise CrawlError("Disposable cleanup readback still found the document")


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
