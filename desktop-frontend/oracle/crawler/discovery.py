"""Build a bounded site-ranked crawl plan from Desk metadata."""

from dataclasses import dataclass
import json
import re
from urllib.parse import quote


CORE = (
    "Sales Invoice", "Item", "Customer", "Stock Entry", "Payment Entry",
    "Purchase Invoice", "Journal Entry", "Supplier", "Warehouse", "Account",
)
RANK_CANDIDATES = (
    "GL Entry", "Stock Ledger Entry", "Payment Ledger Entry", "Sales Order",
    "Delivery Note", "Purchase Order", "Purchase Receipt", "Quotation",
    "Material Request", "Price List", "Item Price", "Address", "Contact",
    "Batch", "Serial No", "Bin", "POS Invoice", "POS Opening Entry",
    "POS Closing Entry", "Sales Taxes and Charges Template", "UOM", "Item Group",
    "Company", "Currency", "File", "Comment", "ToDo", "Communication",
)
VIEWS = (
    ("Report", "report"), ("Kanban", "kanban"), ("Calendar", "calendar"),
    ("Dashboard", "dashboard"), ("Tree", "tree"),
)
FALLBACK_WORKSPACES = ("Selling", "Stock", "Buying", "Accounting", "Accounts")
REPORT_TYPES = ["Query Report", "Script Report"]


def slug(label):
    return re.sub(r"[^a-z0-9]+", "-", label.lower()).strip("-")


@dataclass(frozen=True)
class Target:
    doctype: str
    archetype: str
    route: str
    desk: tuple
    stable_route: bool = True


def discoverable_doctypes(oracle):
    rows = oracle.rows(
        "DocType", filters={"istable": 0, "issingle": 0}, fields=["name"],
        order_by="name asc", limit_page_length=0,
    )
    names = sorted({row.get("name", "") for row in rows if row.get("name")})
    return names or sorted(set(CORE + RANK_CANDIDATES))


def rank_sample(oracle, sample_size):
    counts = {}
    for doctype in discoverable_doctypes(oracle):
        result = oracle.get_json("/api/method/frappe.client.get_count", {"doctype": doctype})
        count = result.get("message")
        if type(count) is int:
            counts[doctype] = count
    ranked = sorted(counts, key=lambda name: (-counts[name], name))
    return ranked[:sample_size]


def workspaces(oracle):
    rows = oracle.rows(
        "Workspace", fields=["name"], order_by="name asc", limit_page_length=0,
    )
    names = sorted({row.get("name", "") for row in rows if row.get("name")})
    return names or list(FALLBACK_WORKSPACES)


def document(oracle, doctype, name):
    payload = oracle.get_json("/api/resource/" + quote(doctype, safe="") + "/" + quote(name, safe=""), {})
    return payload.get("data", {})


def walk_link_items(value):
    if isinstance(value, dict):
        link = value.get("link_to")
        kind = value.get("link_type") or value.get("type")
        if isinstance(link, str) and isinstance(kind, str):
            yield kind, link
        for child in value.values():
            yield from walk_link_items(child)
    elif isinstance(value, list):
        for child in value:
            yield from walk_link_items(child)
    elif isinstance(value, str) and value.startswith(("[", "{")):
        try:
            yield from walk_link_items(json.loads(value))
        except ValueError:
            return


def workspace_links(oracle, names):
    links = set()
    for name in names:
        doc = document(oracle, "Workspace", name)
        links.update(walk_link_items(doc))
    return links


def query_reports(oracle, workspace_names):
    reports = oracle.rows(
        "Report", filters={"disabled": 0, "is_standard": "Yes", "report_type": ["in", REPORT_TYPES]},
        fields=["name", "ref_doctype", "report_type"], order_by="name asc", limit_page_length=0,
    )
    by_name = {report["name"]: report for report in reports if report.get("name")}
    linked = {link for kind, link in workspace_links(oracle, workspace_names)
              if kind.casefold() == "report" and link in by_name}
    return [(name, by_name[name].get("ref_doctype", "")) for name in sorted(linked)]


def print_formats(oracle):
    return oracle.rows(
        "Print Format", filters={"disabled": 0}, fields=["name", "doc_type"],
        order_by="name asc", limit_page_length=0,
    )


def plan(oracle, sample_size, related_limit, *, sample=None):
    if sample is None:
        sample = rank_sample(oracle, sample_size)
    targets = []
    seen = set()

    def add(target):
        key = target.archetype, target.route, target.desk
        if key not in seen:
            seen.add(key)
            targets.append(target)

    for doctype in sample:
        base = "/app/" + slug(doctype)
        add(Target(doctype, "list", base, ("List", doctype, "list")))
        for view, archetype in VIEWS:
            add(Target(doctype, archetype, f"{base}/view/{archetype}", ("List", doctype, view)))
        add(Target(doctype, "form", base + "/new", ("Form", doctype, "@new")))
        latest = oracle.rows(doctype, fields=["name"], order_by="modified desc, name asc", limit_page_length=1)
        if latest:
            name = latest[0]["name"]
            add(Target(doctype, "form", base + "/{latest}", ("Form", doctype, name), False))
            add(Target(doctype, "print", f"/app/print/{slug(doctype)}/{{latest}}",
                       ("print", doctype, name), False))

    workspace_names = workspaces(oracle)
    for workspace in workspace_names:
        add(Target("", "workspace", "/app/" + slug(workspace), ("Workspaces", workspace)))

    reports = query_reports(oracle, workspace_names)
    report_names = {name for name, _doctype in reports}
    for name, doctype in reports:
        add(Target(doctype, "query-report", "/app/query-report/" + quote(name, safe=""),
                   ("query-report", name)))
    if related_limit:
        per_doctype = {}
        related = oracle.rows(
            "Report", filters={"ref_doctype": ["in", sample], "disabled": 0, "is_standard": "Yes",
                               "report_type": ["in", REPORT_TYPES]},
            fields=["name", "ref_doctype"], order_by="name asc", limit_page_length=0,
        )
        for report in related:
            name, doctype = report["name"], report["ref_doctype"]
            count = per_doctype.get(doctype, 0)
            if count < related_limit and name not in report_names:
                add(Target(doctype, "query-report", "/app/query-report/" + quote(name, safe=""),
                           ("query-report", name)))
                per_doctype[doctype] = count + 1

    formats = print_formats(oracle)
    if formats:
        add(Target("Print Format", "list", "/app/print-format", ("List", "Print Format", "list")))
    for index, row in enumerate(formats, 1):
        name = row.get("name")
        if name:
            add(Target("Print Format", "form", f"/app/print-format/{{print-format-{index}}}",
                       ("Form", "Print Format", name), False))

    for page in ("desktop", "modules", "user-profile"):
        add(Target("", "page", "/app/" + page, (page,)))
    return sample, targets
