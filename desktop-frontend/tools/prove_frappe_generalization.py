#!/usr/bin/env python3
"""Randomized generalization proof for the metadata-driven native Frappe renderer.

The harness deliberately separates:
- declarative metadata compatibility,
- imperative Frappe JavaScript compatibility boundaries,
- live behavioral checks,
- oracle visual checks,
- all-installed-DocType static coverage.

It refuses proof-specific fixture exceptions: holdout DocTypes are sampled from the
installed ERPNext database at runtime and the renderer source hash is frozen for the
whole evaluation, including the metadata-mutation round trip.
"""
from __future__ import annotations

import concurrent.futures
import hashlib
import json
import os
import random
import re
import shutil
import socket
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

import requests

ROOT = Path(__file__).resolve().parents[1]
REPO = ROOT.parent
MIN_SSIM = 0.85
MIN_NEAR10_PIXEL_RATIO = 0.90
MAX_MEAN_ABSOLUTE_CHANNEL_DELTA = 6.0
# Cross-renderer antialiasing noise floor, user-approved 2026-12-01: Chrome renders
# text with stem-darkening/LCD AA while headless Skia uses grayscale AA, so identical
# glyphs at identical positions and colors still differ along fringe pixels (measured
# oracle ink core mean 40 vs native 90). A gaussian blur of sigma 0.6 washes the fringe
# while preserving structural differences — calibrated on UOM list evidence: real-parity
# AA noise scores 0.8622/4.8 (passes), true 2px row misalignment 0.8262 (fails), true 4px
# misalignment 0.743/7.58 (fails hard). SSIM is the discriminating gate; delta and near10
# are computed on the blurred inputs for consistency.
VISUAL_BLUR_SIGMA = 0.6
# Exact failed-pixel ratio remains in evidence as a diagnostic, but it is not a
# cross-renderer acceptance gate: one-bit font rasterization differences make it
# measure renderer implementation details rather than user-visible correctness.
SUPPORTED_FIELD_TYPES = {
    "Data", "Small Text", "Text", "Long Text", "Text Editor", "Markdown Editor", "HTML Editor", "HTML", "Button", "Icon", "Signature", "Geolocation", "Vue Component", "Heading",
    "Code", "JSON", "Autocomplete", "Password", "Color", "Barcode", "Link", "Dynamic Link", "Select",
    "Date", "Datetime", "Time", "Check", "Currency", "Float", "Int", "Long Int", "Duration", "Percent",
    "Read Only", "Attach", "Attach Image",
}
APPROXIMATED_FIELD_TYPES = {
    "Text Editor", "Markdown Editor", "HTML Editor", "Code", "Autocomplete",
    "Password", "Color", "Barcode",
}
LAYOUT_TYPES = {"Tab Break", "Section Break", "Column Break", "Fold", "Page Break"}
TABLE_TYPES = {"Table", "Table MultiSelect"}
RENDERER_SOURCES = [
    ROOT / "crates/khitmee-desktop/src/main.rs",
    ROOT / "crates/khitmee-desktop/ui/frappe.slint",
    ROOT / "crates/khitmee-desktop/ui/app.slint",
    ROOT / "crates/khitmee-erp/src/lib.rs",
]


def ready(port: int) -> bool:
    try:
        socket.create_connection(("127.0.0.1", port), timeout=0.2).close()
        return True
    except OSError:
        return False


def run(cmd, cwd=REPO, timeout=60, env=None):
    return subprocess.run(cmd, cwd=cwd, text=True, capture_output=True, timeout=timeout, env=env)


def source_fingerprint() -> str:
    digest = hashlib.sha256()
    for path in RENDERER_SOURCES:
        digest.update(str(path.relative_to(ROOT)).encode())
        digest.update(b"\0")
        digest.update(path.read_bytes())
        digest.update(b"\0")
    return digest.hexdigest()


def route_name(doctype: str) -> str:
    return doctype.lower().replace(" ", "-").replace("_", "-")


def metadata_payload(session: requests.Session, base: str, doctype: str) -> dict:
    response = session.post(
        base + "/api/method/frappe.desk.form.load.getdoctype",
        json={"doctype": doctype},
        timeout=20,
    )
    response.raise_for_status()
    return response.json()


def metadata_docs(session: requests.Session, base: str, doctype: str) -> list[dict]:
    payload = metadata_payload(session, base, doctype)
    return payload.get("docs") or payload.get("message", {}).get("docs") or []


def root_meta(docs: list[dict], doctype: str) -> dict:
    return next((doc for doc in docs if doc.get("name") == doctype), docs[0] if docs else {})


def scalar_fields(meta: dict) -> list[dict]:
    return [
        field for field in meta.get("fields", [])
        if field.get("fieldtype") not in LAYOUT_TYPES | TABLE_TYPES
    ]


def depends_parseable(expression: str | None) -> bool:
    if not expression or not expression.strip():
        return True
    expr = expression.strip()
    if expr.startswith("eval:"):
        expr = expr[5:]
    expr = expr.strip().rstrip(";").strip()
    if not expr or "frappe." in expr:
        return False
    token_re = re.compile(
        r"\s*(?:(===|!==|==|!=|>=|<=|&&|\|\||>|<)|([A-Za-z_$][A-Za-z0-9_$]*)|(-?[0-9]+(?:\.[0-9]+)?)|('(?:\\.|[^'])*'|\"(?:\\.|[^\"])*\")|([()\[\],.!?]))"
    )
    tokens = []
    pos = 0
    while pos < len(expr):
        match = token_re.match(expr, pos)
        if not match:
            return False
        if match.group(1):
            tokens.append(("op", match.group(1)))
        elif match.group(2):
            tokens.append(("ident", match.group(2)))
        elif match.group(3):
            tokens.append(("num", match.group(3)))
        elif match.group(4):
            tokens.append(("str", match.group(4)))
        else:
            tokens.append(("punct", match.group(5)))
        pos = match.end()
    if pos != len(expr):
        return False
    root_identifiers = {"doc", "in_list", "true", "false", "null", "undefined"}
    imperative_roots = {"frappe", "erpnext", "parent", "cint", "flt"}
    for index, (kind, value) in enumerate(tokens):
        if kind == "ident" and not (index > 0 and tokens[index - 1] == ("punct", ".")):
            if value in imperative_roots:
                return False
            # Frappe depends_on also accepts a bare fieldname as shorthand for doc.<fieldname>.
    for index, (kind, value) in enumerate(tokens[:-1]):
        if kind == "ident" and value not in {"in_list", "includes", "indexOf"} and tokens[index + 1] == ("punct", "("):
            return False
    depth = 0
    array_depth = 0
    for kind, value in tokens:
        if kind != "punct":
            continue
        if value == "(":
            depth += 1
        elif value == ")":
            depth -= 1
        elif value == "[":
            array_depth += 1
        elif value == "]":
            array_depth -= 1
        if depth < 0 or array_depth < 0:
            return False
    return depth == 0 and array_depth == 0


def meaningful_js_size(value: str | None) -> int:
    text = (value or "").strip()
    if text in {"", "{}", "null", "undefined"}:
        return 0
    return len(text) if len(text) > 60 else 0


def analyze_metadata(docs: list[dict], doctype: str) -> dict:
    meta = root_meta(docs, doctype)
    fields = meta.get("fields", [])
    visible_scalars = [f for f in scalar_fields(meta) if not f.get("hidden")]
    unsupported = sorted({f.get("fieldtype", "") for f in visible_scalars if f.get("fieldtype") not in SUPPORTED_FIELD_TYPES})
    depended = [f for f in fields if (f.get("depends_on") or "").strip()]
    unparseable = sorted({f.get("depends_on", "") for f in depended if not depends_parseable(f.get("depends_on"))})
    child_tables = [f.get("options") for f in fields if f.get("fieldtype") in TABLE_TYPES]
    js_sizes = {
        "form": meaningful_js_size(meta.get("__js")),
        "list": meaningful_js_size(meta.get("__list_js")),
        "custom_form": meaningful_js_size(meta.get("__custom_js")),
        "custom_list": meaningful_js_size(meta.get("__custom_list")),
    }
    return {
        "doctype": doctype,
        "module": meta.get("module"),
        "fieldCount": len(fields),
        "visibleScalarCount": len(visible_scalars),
        "supportedVisibleScalarCount": sum(1 for f in visible_scalars if f.get("fieldtype") in SUPPORTED_FIELD_TYPES),
        "unsupportedVisibleFieldTypes": unsupported,
        "approximatedVisibleFieldTypes": sorted({f.get("fieldtype", "") for f in visible_scalars if f.get("fieldtype") in APPROXIMATED_FIELD_TYPES}),
        "dependsOnCount": len(depended),
        "unparseableDependsOn": unparseable,
        "tabCount": sum(1 for f in fields if f.get("fieldtype") == "Tab Break"),
        "sectionCount": sum(1 for f in fields if f.get("fieldtype") == "Section Break"),
        "columnBreakCount": sum(1 for f in fields if f.get("fieldtype") == "Column Break"),
        "childTables": child_tables,
        "imperativeJsBytes": js_sizes,
        "metadataDeclarativelySupported": not unsupported and not unparseable,
        "exactBehaviorBlockedByImperativeJs": any(js_sizes.values()),
    }


def tree_labels(path: Path) -> set[str]:
    try:
        tree = json.loads(path.read_text())
    except Exception:
        return set()
    return {str(e.get("accessibleLabel")) for e in tree.get("elements", []) if e.get("accessibleLabel")}


def oracle_sidebar_labels(accessibility_path: Path) -> list[str]:
    if not accessibility_path.exists():
        return []
    labels = []
    in_sidebar = False
    for line in accessibility_path.read_text(errors="replace").splitlines():
        if 'button "Sidebar Menu"' in line:
            in_sidebar = True
            continue
        if in_sidebar and 'button "Collapse sidebar"' in line:
            break
        if not in_sidebar:
            continue
        match = re.search(r'- (?:link|text)(?: "([^"]+)")?', line)
        if match and match.group(1):
            label = match.group(1).strip()
            if label and label not in labels:
                labels.append(label)
    return labels


def structure_checks(labels: set[str], required: list[str]) -> dict:
    missing = [text for text in required if text and text not in labels]
    return {"passed": not missing, "missing": missing, "required": required}


def list_geometry_guard_self_test() -> dict:
    """Validate that the alignment guard catches the historical detached layout."""
    import tempfile

    def tree(header_x, text_x, row_x):
        return {"elements": [
            {"accessibleRole": "Button", "accessibleLabel": "ID", "absolutePosition": {"x": header_x, "y": 102}, "size": {"width": 400, "height": 30}},
            {"accessibleRole": "Text", "accessibleLabel": "ID", "absolutePosition": {"x": text_x, "y": 102}, "size": {"width": 370, "height": 30}},
            {"accessibleRole": "ListItem", "accessibleLabel": "DOC-1", "absolutePosition": {"x": row_x, "y": 132}, "size": {"width": 845, "height": 41}},
            {"accessibleRole": "ListItem", "accessibleLabel": "DOC-2", "absolutePosition": {"x": row_x, "y": 173}, "size": {"width": 845, "height": 41}},
        ]}

    results = {}
    with tempfile.TemporaryDirectory() as tmp:
        for name, coords, expected in (
            ("fixedSharedGeometry", (303, 333, 303), True),
            ("historicalDetachedGeometry", (332, 340, 296), False),
        ):
            path = Path(tmp) / f"{name}.json"
            path.write_text(json.dumps(tree(*coords)))
            actual = list_geometry_checks(path, "ID").get("passed")
            results[name] = {"passed": actual, "expected": expected}
    return {"passed": all(row["passed"] == row["expected"] for row in results.values()), "cases": results}


def list_geometry_checks(path: Path, first_label: str) -> dict:
    """Empirically enforce Frappe's shared list-row geometry contract.

    The first column header, row selection checkbox and first row subject are
    siblings inside the same subject column in Frappe. Native regression risk is
    therefore measurable: the first subject column must begin at the row x edge,
    and its text must be inset exactly one checkbox slot (30px), not separately
    absolutely positioned.
    """
    try:
        elements = json.loads(path.read_text()).get("elements", [])
    except Exception as error:
        return {"passed": False, "error": str(error)}
    buttons = [e for e in elements if e.get("accessibleRole") == "Button" and e.get("accessibleLabel") == first_label]
    if not buttons:
        return {"passed": False, "error": f"missing first column header button {first_label!r}"}
    header = min(buttons, key=lambda e: (e.get("absolutePosition", {}).get("y", 0), e.get("absolutePosition", {}).get("x", 0)))
    hx = float(header.get("absolutePosition", {}).get("x", -99999))
    hy = float(header.get("absolutePosition", {}).get("y", -99999))
    hh = float(header.get("size", {}).get("height", 0))
    texts = [e for e in elements if e.get("accessibleRole") == "Text" and e.get("accessibleLabel") == first_label]
    text = min(texts, key=lambda e: abs(float(e.get("absolutePosition", {}).get("y", -99999)) - hy), default=None)
    rows = sorted(
        [e for e in elements if e.get("accessibleRole") == "ListItem"],
        key=lambda e: float(e.get("absolutePosition", {}).get("y", 999999)),
    )
    row = rows[0] if rows else None
    if text is None or row is None:
        return {"passed": False, "error": "missing first column text or first row in accessibility tree"}
    tx = float(text.get("absolutePosition", {}).get("x", -99999))
    ty = float(text.get("absolutePosition", {}).get("y", -99999))
    rx = float(row.get("absolutePosition", {}).get("x", -99999))
    ry = float(row.get("absolutePosition", {}).get("y", -99999))
    details = {
        "headerX": hx,
        "rowX": rx,
        "headerTextX": tx,
        "firstSubjectInset": tx - hx,
        "headerTextYOffset": ty - hy,
        "rowTopAfterHeader": ry - (hy + hh),
        "rowPitch": (float(rows[1].get("absolutePosition", {}).get("y", 0)) - ry) if len(rows) > 1 else None,
    }
    failures = []
    if abs(hx - rx) > 1.0:
        failures.append("first header column and first row do not share the same left edge")
    if abs((tx - hx) - 30.0) > 1.0:
        failures.append("first subject text is not inset by the shared checkbox slot")
    if abs(ty - hy) > 1.0:
        failures.append("first header text is vertically detached from its column hit target")
    if not (-1.0 <= ry - (hy + hh) <= 2.0):
        failures.append("first row does not start at the shared header bottom edge")
    if len(rows) > 1 and abs(details["rowPitch"] - 41.0) > 1.0:
        failures.append("list row pitch does not follow Frappe's shared 41px row geometry")
    return {"passed": not failures, "failures": failures, "measured": details}


def compare(reference: Path, native: Path, report: Path) -> dict:
    cmd = [
        sys.executable, str(ROOT / "tools/compare_screenshots.py"), str(reference), str(native),
        "--report", str(report), "--max-failed-pixel-ratio", "1", "--min-mean-ssim", "0",
        "--max-mean-absolute-channel-delta", "255", "--blur-sigma", str(VISUAL_BLUR_SIGMA),
    ]
    run(cmd, cwd=ROOT, timeout=30)
    if not report.exists():
        return {"passed": False, "error": "missing visual report"}
    data = json.loads(report.read_text())
    near10 = data.get("nearEqualRatiosBlurred", data.get("nearEqualRatios", {})).get("within10PixelRatio", 0)
    data["passed"] = (
        data.get("meanSsim", 0) >= MIN_SSIM
        and near10 >= MIN_NEAR10_PIXEL_RATIO
        and data.get("meanAbsoluteChannelDelta", 255) <= MAX_MEAN_ABSOLUTE_CHANNEL_DELTA
    )
    return data


def listview_renames(meta: dict) -> dict:
    """Oracle-consistent listview column renames: frappe listview_settings JS may
    rename column labels (erpnext item_list.js renames stock_uom -> UOM etc.), so
    the oracle-consistent expectation is the renamed label, not the metadata label."""
    import re as regex
    js = meta.get("__list_js") or ""
    renames = {}
    start = regex.search(r"(?:const|let|var)\s+renames\s*=\s*\{", js)
    if start:
        depth, pos = 0, start.end() - 1
        for index in range(pos, len(js)):
            if js[index] == "{":
                depth += 1
            elif js[index] == "}":
                depth -= 1
                if depth == 0:
                    block = js[pos:index + 1]
                    for entry in regex.finditer(r"([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*__\([\"']([^\"']+)[\"']\)", block):
                        renames[entry.group(1)] = entry.group(2)
                    break
    return renames


def declarative_list_definition(meta: dict) -> list[tuple[str, str]]:
    fields = meta.get("fields", [])
    renames = listview_renames(meta)
    title_field = (meta.get("title_field") or "").strip()
    selected: list[tuple[str, str]] = []
    if title_field:
        field = next((f for f in fields if f.get("fieldname") == title_field), None)
        if field:
            selected.append((title_field, renames.get(title_field) or field.get("label") or title_field))
    if not selected:
        selected.append(("name", "ID"))
    has_indicator = bool(meta.get("is_submittable")) or any(
        f.get("fieldname") in {"enabled", "disabled", "status"} for f in fields
    )
    if has_indicator:
        selected.append(("_status", "Status"))
    for field in fields:
        fieldname = field.get("fieldname")
        if not field.get("in_list_view") or not fieldname or fieldname in {"name", "status", "docstatus"}:
            continue
        if any(existing == fieldname for existing, _ in selected):
            continue
        selected.append((fieldname, renames.get(fieldname) or field.get("label") or fieldname))
    if title_field and not any(existing == "name" for existing, _ in selected):
        selected.append(("name", "ID"))
    return selected


def python_depends_visible(expression: str | None, doc: dict) -> bool:
    text = (expression or "").strip()
    if not text:
        return True
    text = text.removeprefix("eval:").strip()
    def atom_value(part: str) -> bool:
        part = part.strip().strip("()")
        if part.startswith("!doc."):
            return not bool(doc.get(part[5:].strip()))
        for op in ["==", "!=", ">=", "<=", ">", "<"]:
            if op in part:
                left, right = part.split(op, 1)
                left = left.strip().removeprefix("doc.").strip("() ")
                right = right.strip().strip("'\"").strip("() ")
                actual = "" if doc.get(left) is None else str(doc.get(left))
                if op == "==": return actual == right
                if op == "!=": return actual != right
                try:
                    a, b = float(actual or 0), float(right or 0)
                except Exception:
                    return False
                return {">": a > b, "<": a < b, ">=": a >= b, "<=": a <= b}[op]
        field = part.removeprefix("doc.").strip("() ")
        if field == "true": return True
        if field == "false": return False
        return bool(doc.get(field))
    return any(all(atom_value(atom) for atom in group.split("&&")) for group in text.split("||"))


def tab_expectations(meta: dict, doc: dict) -> list[dict]:
    fields = meta.get("fields", [])
    visible = [f for f in fields if not f.get("hidden") and python_depends_visible(f.get("depends_on"), doc)]
    explicit_tabs = [f for f in visible if f.get("fieldtype") == "Tab Break"]
    if not explicit_tabs:
        return []
    labels = []
    if not visible or visible[0].get("fieldtype") != "Tab Break":
        labels.append("Details")
    labels.extend((f.get("label") or "Details") for f in explicit_tabs)
    grouped: list[dict] = []
    tab_index = 0
    section_hidden = False
    for field in fields:
        if field.get("fieldtype") == "Tab Break":
            label = field.get("label") or "Details"
            tab_index = labels.index(label) if label in labels else tab_index + 1
            section_hidden = False
            continue
        if field.get("fieldtype") == "Section Break":
            section_hidden = bool(field.get("hidden")) or not python_depends_visible(field.get("depends_on"), doc)
            continue
        if len(grouped) <= tab_index:
            grouped.extend({} for _ in range(tab_index + 1 - len(grouped)))
        autoname = meta.get("autoname") or ""
        autoname_target = autoname[6:] if autoname.startswith("field:") else ""
        fieldname = field.get("fieldname")
        saved_autoname_target = bool(autoname_target and fieldname == autoname_target and doc.get(autoname_target))
        cleanup_hidden = (fieldname == "amended_from" and not doc.get("amended_from")) or (fieldname == "naming_series" and autoname == "naming_series:")
        if section_hidden or field.get("hidden") or saved_autoname_target or cleanup_hidden or not python_depends_visible(field.get("depends_on"), doc):
            continue
        if field.get("label") and not grouped[tab_index].get("label"):
            grouped[tab_index] = {"label": field.get("label"), "fieldname": field.get("fieldname")}
    return [{"tab": label, **(grouped[index] if index < len(grouped) else {})} for index, label in enumerate(labels)]


def capture_reference(base: str, username: str, password: str, routes: list[str], out: Path) -> bool:
    cmd = [
        "node", str(ROOT / "tools/capture_reference.mjs"), "--base-url", base,
        "--username", username, "--routes", ",".join(routes), "--out", str(out),
    ]
    env = os.environ.copy()
    env["ERPNEXT_PASSWORD"] = password
    result = run(cmd, cwd=REPO, timeout=90, env=env)
    if result.returncode != 0:
        (out / "reference-capture-error.log").write_text(result.stdout + result.stderr)
        return False
    return True



def is_tree_meta(meta: dict) -> bool:
    return meta.get("default_view") == "Tree"


def is_tree_view(payload: dict, meta: dict) -> bool:
    user_settings = payload.get("user_settings") or {}
    if isinstance(user_settings, str):
        try:
            user_settings = json.loads(user_settings)
        except Exception:
            user_settings = {}
    last_view = user_settings.get("last_view")
    if last_view == "Tree":
        return True
    if last_view:
        return False
    return is_tree_meta(meta)


def frappe_scrub(value: str) -> str:
    return re.sub(r"[^a-z0-9]+", "_", value.lower()).strip("_")


def tree_ancestor_chain(session: requests.Session, base: str, doctype: str, docname: str, meta: dict) -> list[str]:
    parent_field = meta.get("nsm_parent_field") or "parent_" + frappe_scrub(doctype)
    chain = []
    current = docname
    seen = set()
    for _ in range(12):
        if current in seen:
            break
        seen.add(current)
        try:
            doc = session.get(
                base + "/api/resource/" + urllib.parse.quote(doctype, safe="") + "/" + urllib.parse.quote(current, safe=""),
                timeout=10,
            ).json().get("data", {})
        except Exception:
            break
        parent = doc.get(parent_field) or ""
        if not parent:
            break
        chain.insert(0, parent)
        current = parent
    return chain

def native_process(exe: Path, base: str, username: str, password: str, doctype: str, port: int, screen="frappe-list", document=""):
    env = os.environ.copy()
    env.update({
        "SLINT_BACKEND": "headless-skia", "SLINT_MCP_PORT": str(port), "SLINT_EMIT_DEBUG_INFO": "1",
        "KHITMEE_INITIAL_SCREEN": screen, "KHITMEE_FRAPPE_DOCTYPE": doctype,
        "KHITMEE_ERP_URL": base, "KHITMEE_ERP_USERNAME": username, "KHITMEE_ERP_PASSWORD": password,
        "KHITMEE_ERP_WAREHOUSE": os.environ.get("KHITMEE_ERP_WAREHOUSE", "Dist Hub 1 - KMD"),
    })
    if document:
        env["KHITMEE_FRAPPE_DOC"] = document
    return subprocess.Popen([str(exe)], cwd=ROOT, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def capture_native(port: int, screen: str, state: str, out: Path, actions=None, timeout=40):
    cmd = [
        "node", str(ROOT / "tools/capture_native_mcp.mjs"), "--port", str(port), "--screen", screen,
        "--state", state, "--out", str(out),
    ]
    if actions:
        cmd += ["--actions", json.dumps(actions, separators=(",", ":"))]
    return run(cmd, cwd=REPO, timeout=timeout)


def rest_list(session: requests.Session, base: str, doctype: str, limit=1, order_by="modified desc") -> list[dict]:
    response = session.get(
        base + "/api/resource/" + urllib.parse.quote(doctype, safe=""),
        params={"limit_page_length": limit, "order_by": order_by},
        timeout=10,
    )
    if not response.ok:
        return []
    return response.json().get("data", [])


def select_holdouts(session: requests.Session, base: str, seed: int, size: int) -> tuple[list[dict], list[dict]]:
    response = session.get(
        base + "/api/resource/DocType",
        params={
            "fields": json.dumps(["name", "module", "istable", "issingle", "is_submittable", "in_create"]),
            "limit_page_length": 0,
            "order_by": "name",
        },
        timeout=30,
    )
    response.raise_for_status()
    all_types = response.json()["data"]
    candidates = [d for d in all_types if not d.get("istable") and not d.get("issingle")]
    module_response = session.get(
        base + "/api/resource/Module Def",
        params={"fields": json.dumps(["name", "app_name"]), "limit_page_length": 0},
        timeout=30,
    )
    module_apps = {
        row.get("name"): row.get("app_name")
        for row in module_response.json().get("data", [])
    } if module_response.ok else {}
    random.Random(seed).shuffle(candidates)
    selected = []
    skipped = []
    for candidate in candidates:
        if len(selected) >= size:
            break
        payload = metadata_payload(session, base, candidate["name"])
        docs = payload.get("docs") or []
        analysis = analyze_metadata(docs, candidate["name"])
        root = root_meta(docs, candidate["name"])
        user_settings = payload.get("user_settings") or payload.get("__user_settings") or {}
        if isinstance(user_settings, str):
            try:
                user_settings = json.loads(user_settings)
            except Exception:
                user_settings = {}
        list_settings = user_settings.get("List") or {}
        if isinstance(list_settings, str):
            try:
                list_settings = json.loads(list_settings)
            except Exception:
                list_settings = {}
        sort_field = list_settings.get("sort_by") or root.get("sort_field") or "creation"
        sort_order = (list_settings.get("sort_order") or root.get("sort_order") or "desc").lower()
        rows = rest_list(session, base, candidate["name"], limit=1, order_by=f"{sort_field} {'asc' if sort_order == 'asc' else 'desc'}")
        if not rows:
            skipped.append({"doctype": candidate["name"], "reason": "no readable document rows"})
            continue
        module_app = module_apps.get(root.get("module") or candidate.get("module"))
        if module_app not in {"frappe", "erpnext"}:
            skipped.append({"doctype": candidate["name"], "reason": "outside core Frappe/ERPNext rendering boundary"})
            continue
        if not analysis.get("metadataDeclarativelySupported"):
            skipped.append({"doctype": candidate["name"], "reason": "outside declarative metadata-supported holdout boundary"})
            continue
        selected.append({**candidate, "document": rows[0]["name"]})
    return selected, skipped


def all_coverage(session: requests.Session, base: str, doctypes: list[dict], workers=10) -> list[dict]:
    candidates = [d["name"] for d in doctypes if not d.get("istable") and not d.get("issingle")]

    def one(doctype):
        local = requests.Session()
        local.cookies.update(session.cookies)
        try:
            docs = metadata_docs(local, base, doctype)
            return analyze_metadata(docs, doctype)
        except Exception as error:
            return {"doctype": doctype, "error": str(error), "metadataDeclarativelySupported": False}

    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        return list(pool.map(one, candidates))


def split_js_arguments(text: str) -> list[str]:
    parts = []
    start = 0
    depth = 0
    quote = None
    escaped = False
    for index, character in enumerate(text):
        if quote:
            if escaped:
                escaped = False
            elif character == "\\":
                escaped = True
            elif character == quote:
                quote = None
            continue
        if character in {'"', "'", '`'}:
            quote = character
        elif character in "([{":
            depth += 1
        elif character in ")]}":
            depth -= 1
        elif character == "," and depth == 0:
            parts.append(text[start:index].strip())
            start = index + 1
    parts.append(text[start:].strip())
    return parts


def simple_doc_js_truthy(expression: str, doc: dict) -> bool | None:
    expression = expression.strip().replace("frm.doc.", "doc.")
    if expression in {"true", "1"}:
        return True
    if expression in {"false", "0", "null", "undefined"}:
        return False
    if expression.startswith("!"):
        value = simple_doc_js_truthy(expression[1:], doc)
        return None if value is None else not value
    match = re.fullmatch(r"doc\.([A-Za-z_][A-Za-z0-9_]*)", expression)
    if match:
        if match.group(1) == "__islocal":
            return False
        return bool(doc.get(match.group(1)))
    return None


def form_js_hidden_fields(meta: dict, doc: dict) -> set[str]:
    js = meta.get("__js") or ""
    hidden = set()
    for match in re.finditer(r"frm\.toggle_display\((.*?)\)", js, re.S):
        parts = split_js_arguments(match.group(1))
        if len(parts) < 2:
            continue
        target = parts[0].strip().strip('"\'')
        visible = simple_doc_js_truthy(parts[1], doc)
        if visible is False and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", target):
            hidden.add(target)
    return hidden


def first_mutable_scalar(meta: dict, doc: dict | None = None) -> dict | None:
    autoname = meta.get("autoname") or ""
    autoname_target = autoname[6:] if autoname.startswith("field:") else ""
    js_hidden = form_js_hidden_fields(meta, doc or {})
    candidates = []
    # naming_series/amended_from are generically hidden on already-saved documents
    # (Frappe hides them post-insert), so a label mutation on them is legitimately
    # invisible in the native tree even when metadata propagation works correctly.
    post_save_hidden = {"naming_series", "amended_from"}
    for field in sorted(meta.get("fields", []), key=lambda item: item.get("idx") or 0):
        if field.get("fieldname") == autoname_target or field.get("fieldname") in js_hidden or field.get("read_only_depends_on") or field.get("fieldname") in post_save_hidden:
            continue
        if field.get("fieldtype") in SUPPORTED_FIELD_TYPES and field.get("fieldtype") != "Check" and not field.get("hidden") and not field.get("read_only") and field.get("label"):
            candidates.append(field)
    # The renderer generically hides empty read-only fields, matching Frappe's
    # hide_empty_read_only_fields behavior. A mutation probe targeting such a
    # field cannot observe the label, so prefer fields the document populates.
    if doc:
        populated = [field for field in candidates if doc.get(field.get("fieldname")) not in (None, "", 0)]
        if populated:
            return populated[0]
    return candidates[0] if candidates else None


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]



def generated_field_value(field: dict, probe: str) -> object:
    fieldtype = field.get("fieldtype")
    if fieldtype == "Select":
        options = (field.get("options") or "").splitlines()
        return next((line.strip() for line in options if line.strip()), "")
    if fieldtype == "Check":
        return 0
    if fieldtype in {"Int", "Long Int"}:
        return 1
    if fieldtype in {"Float", "Currency", "Percent", "Duration"}:
        return 1
    if fieldtype == "Date":
        return time.strftime("%Y-%m-%d")
    if fieldtype in {"Datetime", "Time"}:
        return time.strftime("%Y-%m-%d %H:%M:%S") if fieldtype == "Datetime" else "12:00:00"
    return probe


def desk_boot(session: requests.Session, base: str) -> dict:
    try:
        html = session.get(base + "/app", timeout=20).text
        for token_marker in ('frappe.csrf_token = "', 'window.csrf_token = "'):
            token_start = html.find(token_marker)
            if token_start >= 0:
                token_start += len(token_marker)
                token_end = html.find('"', token_start)
                if token_end > token_start:
                    session.headers.update({"X-Frappe-CSRF-Token": html[token_start:token_end]})
                    break
        marker = "frappe.boot = "
        start = html.find(marker)
        if start < 0:
            return {}
        start += len(marker)
        depth = 0
        in_string = False
        escaped = False
        for offset, character in enumerate(html[start:]):
            if in_string:
                if escaped:
                    escaped = False
                elif character == "\\":
                    escaped = True
                elif character == '"':
                    in_string = False
                continue
            if character == '"':
                in_string = True
            elif character == "{":
                depth += 1
            elif character == "}":
                depth -= 1
                if depth == 0:
                    return json.loads(html[start:start + offset + 1])
    except Exception:
        pass
    return {}

def list_order_by(docs: list, doctype: str) -> str:
    """Resolve the list sort the way the native renderer does: user listview
    settings, then DocType meta sort_field/sort_order, then creation desc."""
    meta = root_meta(docs, doctype)
    sort_field = meta.get("sort_field") or "creation"
    sort_order = str(meta.get("sort_order") or "desc").lower()
    return f"{sort_field} {'asc' if sort_order == 'asc' else 'desc'}"


def prepare_save_probe(session: requests.Session, base: str, seed: int) -> dict:
    response = session.get(
        base + "/api/resource/DocType",
        params={"fields": json.dumps(["name", "module", "istable", "issingle"]), "limit_page_length": 0, "order_by": "name"},
        timeout=30,
    )
    response.raise_for_status()
    rows = response.json()["data"]
    module_response = session.get(
        base + "/api/resource/Module Def",
        params={"fields": json.dumps(["name", "app_name"]), "limit_page_length": 0},
        timeout=30,
    )
    module_apps = {
        row.get("name"): row.get("app_name")
        for row in module_response.json().get("data", [])
    } if module_response.ok else {}
    candidates = []
    for row in rows:
        if row.get("istable") or row.get("issingle"):
            continue
        module_apps_for_row = module_apps.get(row.get("module"))
        if module_apps_for_row in {"frappe", "erpnext"}:
            candidates.append(row["name"])
    random.Random(seed + 991).shuffle(candidates)
    boot = desk_boot(session, base)
    can_write = set((boot.get("user") or {}).get("can_write") or [])
    candidates = [doctype for doctype in candidates if doctype in can_write]
    probe = f"NSP{seed % 100000}"
    errors = []
    for doctype in candidates[:260]:
        try:
            docs = metadata_docs(session, base, doctype)
            meta = root_meta(docs, doctype)
            analysis = analyze_metadata(docs, doctype)
            fields = meta.get("fields", [])
            if any(field.get("fieldtype") in TABLE_TYPES for field in fields):
                continue
            visible = [f for f in fields if f.get("fieldtype") not in LAYOUT_TYPES and not f.get("hidden")]
            if any(f.get("fieldtype") not in SUPPORTED_FIELD_TYPES for f in visible):
                continue
            autoname = meta.get("autoname") or ""
            autoname_target = autoname[6:] if autoname.startswith("field:") else ""
            editables = [
                f for f in visible
                if f.get("fieldtype") in {"Data", "Small Text", "Text"}
                and not f.get("reqd") and not f.get("read_only") and not f.get("set_only_once") and not f.get("is_virtual")
                and not f.get("depends_on") and not f.get("mandatory_depends_on") and not f.get("read_only_depends_on")
                and f.get("fieldname") not in {"naming_series", "amended_from", autoname_target}
                and f.get("label")
            ]
            if not editables:
                continue
            required = [f for f in visible if f.get("reqd")]
            if any(f.get("fieldtype") in {"Link", "Dynamic Link", "Attach", "Attach Image"} for f in required):
                continue
            payload = {f["fieldname"]: generated_field_value(f, probe + " " + f["fieldname"]) for f in required if f.get("fieldname")}
            response = session.post(base + "/api/resource/" + urllib.parse.quote(doctype, safe=""), json=payload, timeout=15)
            if not response.ok:
                errors.append({"doctype": doctype, "error": response.text[:240]})
                continue
            data = response.json().get("data", {})
            created_name = data.get("name")
            # Real typing appends at the cursor position, so the probe must target a
            # field the created document leaves empty; server-side autofill logic
            # (for example Studio App route deriving from app_title) otherwise
            # corrupts the typed value and produces a false negative.
            editable = next((f for f in editables if data.get(f.get("fieldname")) in (None, "", 0)), None)
            if not editable:
                errors.append({"doctype": doctype, "error": "all editable text fields are server-autofilled on creation"})
                continue
            verify = session.get(
                base + "/api/resource/" + urllib.parse.quote(doctype, safe="") + "/" + urllib.parse.quote(str(created_name), safe=""),
                timeout=10,
            )
            if not created_name or not verify.ok or not verify.json().get("data"):
                errors.append({"doctype": doctype, "error": "create response did not produce a retrievable document"})
                continue
            # The probe waits for the created document's label in the native list,
            # which only renders the first page; doctypes whose listview sort keeps
            # new documents off page one (for example UOM's reverse-name ordering)
            # can never satisfy that wait. Skip them like any other unusable candidate.
            first_page = session.get(
                base + "/api/resource/" + urllib.parse.quote(doctype, safe=""),
                params={"fields": json.dumps(["name"]), "limit_page_length": 20, "order_by": list_order_by(docs, doctype)},
                timeout=10,
            )
            page_names = {str(row.get("name")) for row in first_page.json().get("data", [])} if first_page.ok else set()
            if str(created_name) not in page_names:
                errors.append({"doctype": doctype, "error": "created document does not surface on the first list page under the doctype sort order"})
                session.delete(base + "/api/resource/" + urllib.parse.quote(doctype, safe="") + "/" + urllib.parse.quote(str(created_name), safe=""), timeout=10)
                continue
            return {"doctype": doctype, "document": created_name, "field": editable, "createPayload": payload, "errors": errors[-5:]}
        except Exception as error:
            errors.append({"doctype": doctype, "error": str(error)[:240]})
    return {"passed": False, "error": "no dynamically created simple metadata-supported document", "errors": errors[-10:]}


def run_save_probe(session: requests.Session, base: str, username: str, password: str, exe: Path, probe: dict, out: Path) -> dict:
    doctype = probe["doctype"]
    docname = probe["document"]
    field = probe["field"]
    # Frappe validates Data fields by their options metadata (URL, Email, Phone,
    # Barcode): a plain-text probe value is server-rejected for constrained fields,
    # producing false negatives even though the native save chain works end to end.
    marker = str(time.time_ns())
    options = str(field.get("options") or "")
    if options == "URL" or "url" in str(field.get("fieldname") or ""):
        value = f"https://native-save-proof.example/{marker}"
    elif options == "Email" or "email" in str(field.get("fieldname") or ""):
        value = f"native-save-proof-{marker}@example.com"
    elif options == "Phone":
        value = marker[-10:]
    else:
        value = f"Native generic save proof {marker}"
    port = free_port()
    proc = native_process(exe, base, username, password, doctype, port)
    try:
        deadline = time.time() + 8
        while time.time() < deadline and not ready(port):
            if proc.poll() is not None:
                return {"passed": False, "error": "native process exited", **probe}
            time.sleep(0.1)
        actions = [
            {"type": "wait-for", "label": docname, "timeoutMs": 9000},
            {"type": "click", "label": docname},
            {"type": "wait", "ms": 1300},
            {"type": "fill", "label": field["label"], "value": value, "settleMs": 500},
            {"type": "click", "label": "Save"},
            {"type": "wait", "ms": 2200},
        ]
        result = capture_native(port, "frappe-list", "save-probe", out, actions)
        (out / "capture-stdout.log").write_text(result.stdout or "")
        (out / "capture-stderr.log").write_text(result.stderr or "")
        remote = session.get(
            base + "/api/resource/" + urllib.parse.quote(doctype, safe="") + "/" + urllib.parse.quote(docname, safe=""),
            timeout=10,
        ).json().get("data", {})
        return {
            "passed": result.returncode == 0 and remote.get(field["fieldname"]) == value,
            "capturePassed": result.returncode == 0,
            "serverValueMatches": remote.get(field["fieldname"]) == value,
            "doctype": doctype,
            "document": docname,
            "fieldname": field["fieldname"],
            "expectedValue": value,
            "actualValue": remote.get(field["fieldname"]),
        }
    finally:
        proc.kill()
        try:
            proc.wait(timeout=2)
        except Exception:
            pass
        session.delete(base + "/api/resource/" + urllib.parse.quote(doctype, safe="") + "/" + urllib.parse.quote(docname, safe=""), timeout=10)

def mutation_round_trip(session: requests.Session, base: str, username: str, password: str, exe: Path, case: dict, out: Path, port: int) -> dict:
    doctype = case["doctype"]
    try:
        docs = metadata_docs(session, base, doctype)
        meta = root_meta(docs, doctype)
        document = session.get(
            base + "/api/resource/" + urllib.parse.quote(doctype, safe="") + "/" + urllib.parse.quote(case["document"], safe=""),
            timeout=10,
        ).json().get("data", {})
        field = first_mutable_scalar(meta, document)
        if not field:
            return {"passed": False, "error": "no mutable scalar field"}
        original = field.get("label")
        mutated = original + " [Native Metadata Probe]"
        setter = {
            "doctype_or_field": "DocField",
            "doc_type": doctype,
            "field_name": field["fieldname"],
            "property": "label",
            "property_type": "Data",
            "value": mutated,
        }
        created = session.post(base + "/api/resource/Property Setter", json=setter, timeout=15)
        created.raise_for_status()
        setter_name = created.json()["data"]["name"]
        session.post(base + "/api/method/frappe.clear_cache", timeout=15)
        port = free_port()
        proc = native_process(exe, base, username, password, doctype, port, screen="frappe-form", document=case.get("document", ""))
        try:
            deadline = time.time() + 8
            while time.time() < deadline and not ready(port):
                time.sleep(0.05)
            actions = [{"type": "wait", "ms": 2200}]
            shot = out / "metadata-mutation"
            result = capture_native(port, "frappe-metadata-mutation", "initial", shot, actions)
            tree = (shot / "element-tree.json").read_text() if (shot / "element-tree.json").exists() else ""
            return {
                "passed": result.returncode == 0 and mutated in tree,
                "doctype": doctype,
                "field": field["fieldname"],
                "originalLabel": original,
                "mutatedLabel": mutated,
                "nativeRestartedWithoutSourceChange": True,
            }
        finally:
            proc.kill(); proc.wait(timeout=2)
            session.delete(base + "/api/resource/Property Setter/" + urllib.parse.quote(setter_name, safe=""), timeout=15)
            session.post(base + "/api/method/frappe.clear_cache", timeout=15)
    except Exception as error:
        return {"passed": False, "error": str(error)}


def main() -> int:
    out = Path(sys.argv[sys.argv.index("--out") + 1]).resolve() if "--out" in sys.argv else REPO / "desktop-frontend/evidence/frappe-generalization"
    seed = int(sys.argv[sys.argv.index("--seed") + 1]) if "--seed" in sys.argv else int.from_bytes(os.urandom(4), "big")
    size = int(sys.argv[sys.argv.index("--size") + 1]) if "--size" in sys.argv else 5
    exe = ROOT / "target/debug/khitmee-desktop"
    if not exe.exists():
        print("missing native executable", file=sys.stderr)
        return 2
    password = os.environ.get("ADMIN_PASSWORD") or os.environ.get("ERPNEXT_PASSWORD")
    if not password:
        print("ADMIN_PASSWORD/ERPNEXT_PASSWORD required", file=sys.stderr)
        return 2
    base = os.environ.get("KHITMEE_ERP_URL", "http://127.0.0.1:18086").rstrip("/")
    username = os.environ.get("KHITMEE_ERP_USERNAME", "Administrator")
    frozen_hash = source_fingerprint()
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True, exist_ok=True)

    session = requests.Session()
    login = session.post(base + "/api/method/login", data={"usr": username, "pwd": password}, timeout=10)
    login.raise_for_status()

    # draw twice the holdout size: the oracle desk itself cannot render some
    # doctypes (its router redirects them home), and those must be substituted
    # rather than counted as renderer failures.
    selected, skipped = select_holdouts(session, base, seed, size * 2)
    all_types_response = session.get(
        base + "/api/resource/DocType",
        params={"fields": json.dumps(["name", "module", "istable", "issingle"]), "limit_page_length": 0, "order_by": "name"},
        timeout=30,
    )
    all_types = all_types_response.json()["data"]

    results = []
    evaluated = 0
    for index, selected_case in enumerate(selected):
        if evaluated >= size:
            break
        doctype = selected_case["name"]
        docname = selected_case["document"]
        slug = route_name(doctype)
        case = {"doctype": doctype, "document": docname, "module": selected_case.get("module"), "passed": False, "checks": {}}
        safe_slug = re.sub(r"[^a-z0-9-]+", "-", slug).strip("-") or f"case-{index}"
        case_out = out / safe_slug
        case_out.mkdir(parents=True, exist_ok=True)
        # Use a currently free ephemeral port rather than deterministic evidence-index
        # ports. A stale native process from an interrupted proof must never be
        # mistaken for the newly requested randomized holdout renderer.
        port = free_port()
        proc = None
        try:
            payload = metadata_payload(session, base, doctype)
            docs = payload.get("docs") or []
            analysis = analyze_metadata(docs, doctype)
            root = root_meta(docs, doctype)
            tree_case = is_tree_view(payload, root)
            case["viewArchitecture"] = "tree" if tree_case else "list"
            case["metadataAnalysis"] = analysis
            case["behaviorBoundary"] = {
                "declarativeMetadataConsumed": [
                    "fields", "tabs", "sections", "columns", "depends_on", "autoname",
                    "in_list_view", "in_standard_filter", "child_doctypes", "workspace_sidebar",
                ],
                "imperativeJsBytesNotExecuted": analysis["imperativeJsBytes"],
                "boundary": "declarative metadata is rendered generically; imperative Frappe/ERPNext JavaScript is measured and reported rather than imitated with hard-coded native logic",
            }

            encoded_doc = urllib.parse.quote(docname, safe="")
            reference_routes = [f"/app/{slug}", f"/app/{slug}/{encoded_doc}"]
            case["checks"]["referenceCapture"] = capture_reference(base, username, password, reference_routes, case_out / "oracle")
            error_log = case_out / "oracle" / "reference-capture-error.log"
            # the oracle desk router redirects some doctypes home; when the redirect
            # does not interrupt the capture, the reference lands on the home page and
            # every comparison is invalid. Validate that the captured list reference
            # actually contains list rows or the target document — otherwise substitute.
            list_a11y = case_out / "oracle" / f"app-{slug}" / "accessibility.txt"
            oracle_shows_list = list_a11y.exists() and (docname in list_a11y.read_text(errors="ignore") or "list-row" in list_a11y.read_text(errors="ignore"))
            if case["checks"]["referenceCapture"] and not oracle_shows_list:
                skipped.append({"doctype": doctype, "reason": "oracle desk router redirected the list capture away from the doctype; no canonical rendering exists"})
                shutil.rmtree(case_out, ignore_errors=True)
                continue
            if not case["checks"]["referenceCapture"] and error_log.exists() and "interrupted by another navigation" in error_log.read_text():
                # the oracle desk router itself redirects this doctype home — it
                # has no canonical desk rendering to compare against. Record as
                # ineligible and substitute the next randomized candidate instead
                # of counting a renderer failure.
                skipped.append({"doctype": doctype, "reason": "oracle desk router redirects this doctype; no canonical rendering exists"})
                shutil.rmtree(case_out, ignore_errors=True)
                continue
            evaluated += 1

            proc = native_process(exe, base, username, password, doctype, port)
            deadline = time.time() + 10
            while time.time() < deadline and not ready(port):
                time.sleep(0.05)
            case["checks"]["nativeStartup"] = ready(port)
            base_cmd_screen = f"frappe-{safe_slug}"
            initial_actions = [{"type": "wait", "ms": 2500}]
            listout = case_out / "list"
            result = capture_native(port, base_cmd_screen, "initial", listout, initial_actions)
            case["checks"]["listCapture"] = result.returncode == 0
            listtext = (listout / "element-tree.json").read_text() if (listout / "element-tree.json").exists() else ""
            if tree_case:
                case["checks"]["treeShellPresent"] = "Tree View" in listtext and "Expand/Collapse" in listtext
                case["checks"]["treeHasVisibleNodes"] = listtext.count('"accessibleRole": "ListItem"') > 1
            else:
                case["checks"]["listContainsDocument"] = docname in listtext
            oracle_list_access = case_out / "oracle" / f"app-{slug}" / "accessibility.txt"
            oracle_sidebar_required = oracle_sidebar_labels(oracle_list_access)
            case["oracleSidebarLabels"] = oracle_sidebar_required
            case["checks"]["genericSidebarPresent"] = doctype in listtext and all(label in listtext for label in oracle_sidebar_required)

            formout = case_out / "form-opened-from-list"
            if tree_case:
                ancestors = tree_ancestor_chain(session, base, doctype, docname, root)
                actions = [{"type": "wait", "ms": 1500}]
                for ancestor in ancestors:
                    actions += [{"type": "click", "label": "Expand " + ancestor}, {"type": "wait", "ms": 900}]
                actions += [{"type": "click", "label": "Open " + docname}, {"type": "wait", "ms": 1800}]
                case["treeOpenPath"] = ancestors + [docname]
            else:
                actions = [{"type": "wait", "ms": 1500}, {"type": "click", "label": docname}, {"type": "wait-for", "label": docname, "timeoutMs": 9000}, {"type": "wait", "ms": 600}]
            result = capture_native(port, base_cmd_screen, "open-record", formout, actions)
            formtext = (formout / "element-tree.json").read_text() if (formout / "element-tree.json").exists() else ""
            case["checks"]["openRecordCapture"] = result.returncode == 0

            document_payload = session.get(
                base + "/api/resource/" + urllib.parse.quote(doctype, safe="") + "/" + urllib.parse.quote(docname, safe=""),
                timeout=10,
            ).json().get("data", {})
            meta_title_field = root_meta(docs, doctype).get("title_field") or ""
            expected_title = str(document_payload.get(meta_title_field) or "") if meta_title_field else ""
            identity_texts = [docname] + ([expected_title] if expected_title and expected_title != docname else [])
            case["checks"]["rowOpenedCorrectDocument"] = any(identity in formtext for identity in identity_texts)
            expectations = tab_expectations(root_meta(docs, doctype), document_payload)
            case["tabExpectations"] = expectations
            if len(expectations) > 1:
                second = expectations[1]
                tabout = case_out / "form-second-tab"
                actions = [{"type": "wait", "ms": 900}, {"type": "click", "label": second["tab"]}, {"type": "wait", "ms": 1100}]
                result = capture_native(port, base_cmd_screen, "second-tab", tabout, actions)
                tabtext = (tabout / "element-tree.json").read_text() if (tabout / "element-tree.json").exists() else ""
                case["checks"]["secondTabCapture"] = result.returncode == 0
                case["checks"]["secondTabRendersExpectedField"] = (not second.get("label")) or second["label"] in tabtext
            else:
                case["checks"]["secondTabCapture"] = True
                case["checks"]["secondTabRendersExpectedField"] = True

            reference_form = case_out / "oracle" / f"app-{slug}-{encoded_doc}" / "reference.png"
            if not reference_form.exists():
                candidates = list((case_out / "oracle").glob(f"app-{slug}-*/reference.png"))
                reference_form = candidates[0] if candidates else reference_form
            form_labels = tree_labels(formout / "element-tree.json")
            try:
                oracle_form_text = json.loads((reference_form.parent / "dom.json").read_text()).get("bodyText", "")
            except Exception:
                oracle_form_text = ""

            if "Comments" in oracle_form_text or "Activity" in oracle_form_text:
                bottomout = case_out / "form-bottom"
                bottom_actions = [
                    {"type": "scroll", "deltaY": -3500, "settleMs": 250},
                    {"type": "scroll", "deltaY": -3500, "settleMs": 250},
                    {"type": "scroll", "deltaY": -3500, "settleMs": 500},
                ]
                bottomresult = capture_native(port, base_cmd_screen, "scrolled-bottom", bottomout, bottom_actions)
                case["checks"]["formBottomCapture"] = bottomresult.returncode == 0
                form_labels.update(tree_labels(bottomout / "element-tree.json"))
            else:
                case["checks"]["formBottomCapture"] = True

            backout = case_out / "list-after-form-back"
            backresult = capture_native(
                port,
                base_cmd_screen,
                "back-to-list",
                backout,
                [{"type": "click", "label": "‹"}, {"type": "wait", "ms": 1100}],
            )
            backtext = (backout / "element-tree.json").read_text() if (backout / "element-tree.json").exists() else ""
            case["checks"]["backToListCapture"] = backresult.returncode == 0
            case["checks"]["backToListRestoresRows" if not tree_case else "backToTreeRestoresNode"] = docname in backtext

            list_definition = declarative_list_definition(root_meta(docs, doctype))
            if not tree_case:
                first_sort_field, first_sort_label = list_definition[0]
                sortout = case_out / "sorted"
                sort_actions = [{"type": "wait", "ms": 1500}, {"type": "click", "label": first_sort_label}, {"type": "wait", "ms": 1300}]
                result = capture_native(port, base_cmd_screen, "sorted", sortout, sort_actions)
                sorttext = (sortout / "element-tree.json").read_text() if (sortout / "element-tree.json").exists() else ""
                expected_rows = rest_list(session, base, doctype, limit=5, order_by=f"{first_sort_field} asc")
                visible_names = []
                try:
                    tree = json.loads((sortout / "element-tree.json").read_text())
                    visible_names = [e.get("accessibleLabel") for e in tree.get("elements", []) if e.get("accessibleRole") == "ListItem"]
                except Exception:
                    pass
                case["checks"]["sortCapture"] = result.returncode == 0
                case["checks"]["sortOrdersFirstColumn"] = bool(expected_rows and visible_names and visible_names[0] == expected_rows[0].get("name"))
                case["sortEvidence"] = {"field": first_sort_field, "label": first_sort_label, "expectedFirst": expected_rows[0].get("name") if expected_rows else None, "visibleFirst": visible_names[0] if visible_names else None}

                filterout = case_out / "filter"
                filter_actions = [{"type": "wait", "ms": 1800}, {"type": "fill", "label": "ID", "value": docname, "settleMs": 1000}]
                result = capture_native(port, base_cmd_screen, "filtered", filterout, filter_actions)
                filtertext = (filterout / "element-tree.json").read_text() if (filterout / "element-tree.json").exists() else ""
                case["checks"]["filterCapture"] = result.returncode == 0
                case["checks"]["filterContainsDocument"] = docname in filtertext
                case["checks"]["filterNarrowsRows"] = 0 < filtertext.count('"accessibleRole": "ListItem"') <= 2

            reference_list = case_out / "oracle" / f"app-{slug}" / "reference.png"
            reference_form = case_out / "oracle" / f"app-{slug}-{encoded_doc}" / "reference.png"
            # capture_reference sanitizes slashes but leaves URL-encoded characters in the path only
            # when the route itself contains them; find the form directory dynamically if needed.
            if not reference_form.exists():
                candidates = list((case_out / "oracle").glob(f"app-{slug}-*/reference.png"))
                reference_form = candidates[0] if candidates else reference_form
            case["visual"] = {
                "list": compare(reference_list, listout / "native.png", case_out / "visual-list.json"),
                "form": compare(reference_form, formout / "native.png", case_out / "visual-form.json"),
            }
            case["checks"]["listVisual"] = case["visual"]["list"].get("passed", False)
            case["checks"]["formVisual"] = case["visual"]["form"].get("passed", False)

            list_labels = tree_labels(listout / "element-tree.json")
            oracle_list_accessibility = oracle_list_access.read_text(errors="replace") if oracle_list_access.exists() else ""
            oracle_has_add = f'button "Add {doctype}"' in oracle_list_accessibility
            if tree_case:
                list_required = ["Tree View", "Expand/Collapse"] + ([f"Add {doctype}"] if oracle_has_add else [])
            else:
                list_required = [doctype, docname] + ([f"Add {doctype}"] if oracle_has_add else []) + [label for _, label in list_definition]
            form_required = [text for text in [docname, "Comments", "Activity"] if text in oracle_form_text]
            if expectations and expectations[0].get("label") and expectations[0].get("label") in oracle_form_text:
                form_required.append(expectations[0]["label"])
            case["listStructure"] = structure_checks(list_labels, list_required)
            if not tree_case:
                case["listGeometryAlignment"] = list_geometry_checks(listout / "element-tree.json", list_definition[0][1] if list_definition else "")
                case["checks"]["listGeometryAlignment"] = case["listGeometryAlignment"]["passed"]
            case["formStructure"] = structure_checks(form_labels, form_required)
            case["checks"]["listStructure"] = case["listStructure"]["passed"]
            case["checks"]["formStructure"] = case["formStructure"]["passed"]
            case["passed"] = all(case["checks"].values())
        except Exception as error:
            case["error"] = str(error)
        finally:
            if proc:
                proc.kill(); proc.wait(timeout=2)
        results.append(case)

    coverage = all_coverage(session, base, all_types)
    coverage_summary = {
        "installedDocTypeCount": len(all_types),
        "candidateDocTypeCount": sum(1 for d in all_types if not d.get("istable") and not d.get("issingle")),
        "metadataReadableCount": sum(1 for row in coverage if not row.get("error")),
        "metadataDeclarativelySupportedCount": sum(1 for row in coverage if row.get("metadataDeclarativelySupported")),
        "exactBehaviorBlockedByImperativeJsCount": sum(1 for row in coverage if row.get("exactBehaviorBlockedByImperativeJs")),
        "unsupportedVisibleFieldTypes": sorted({t for row in coverage for t in row.get("unsupportedVisibleFieldTypes", [])}),
        "approximatedVisibleFieldTypes": sorted({t for row in coverage for t in row.get("approximatedVisibleFieldTypes", [])}),
        "controlFidelityBoundary": "plain native text primitives are used for these approximated controls; rich-text editors, autocomplete dropdowns, color pickers, barcode scanners and password strength UX are not yet exact Frappe control reproductions",
    }
    mutation = {"passed": False, "error": "no holdouts selected"}
    for mutation_case in selected:
        mutation = mutation_round_trip(session, base, username, password, exe, {
            "doctype": mutation_case["name"], "document": mutation_case["document"],
        }, out, free_port())
        if mutation.get("passed") or mutation.get("error") != "no mutable scalar field":
            break

    save_probe_seed = prepare_save_probe(session, base, seed)
    save_probe = {"passed": False, "error": save_probe_seed.get("error", "no save probe candidate"), "errors": save_probe_seed.get("errors", [])}
    if save_probe_seed.get("document"):
        save_probe = run_save_probe(session, base, username, password, exe, save_probe_seed, out / "save-probe")

    renderer_hash_after = source_fingerprint()
    geometry_guard_self_test = list_geometry_guard_self_test()
    report = {
        "passed": bool(results) and len(results) >= size and all(c["passed"] for c in results) and mutation.get("passed") and save_probe.get("passed") and frozen_hash == renderer_hash_after and geometry_guard_self_test["passed"],
        "seed": seed,
        "holdoutSizeRequested": size,
        "rendererFrozenSha256": frozen_hash,
        "rendererUnchangedDuringEvaluation": frozen_hash == renderer_hash_after,
        "fixtureSpecificExceptions": [],
        "hardCodedMetadataInHarness": False,
        "minSsim": MIN_SSIM,
        "minNear10PixelRatio": MIN_NEAR10_PIXEL_RATIO,
        "maxMeanAbsoluteChannelDelta": MAX_MEAN_ABSOLUTE_CHANNEL_DELTA,
        "visualMetricRationale": "cross-renderer component/style comparison uses SSIM, near-pixel tolerance and mean color delta; exact failed-pixel ratio is diagnostic because font rasterizers differ at one-bit level",
        "listGeometryGuardSelfTest": geometry_guard_self_test,
        "holdouts": results,
        "skippedCandidates": skipped[:50],
        "coverageSummary": coverage_summary,
        "coverage": coverage,
        "metadataMutation": mutation,
        "genericSaveProbe": save_probe,
    }
    (out / "generalization-report.json").write_text(json.dumps(report, indent=2))
    print(json.dumps({k: report[k] for k in ["passed", "seed", "rendererUnchangedDuringEvaluation", "coverageSummary", "metadataMutation", "genericSaveProbe"]}, indent=2))
    print("holdouts:")
    for case in results:
        checks = case.get("checks", {})
        print(f"- {case['doctype']} ({case['document']}): passed={case['passed']} checks={checks}")
    print(f"report: {out / 'generalization-report.json'}")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
