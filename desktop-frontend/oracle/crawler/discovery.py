"""Build a bounded site-ranked crawl plan from Desk metadata."""

from dataclasses import dataclass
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


def slug(label):
    return re.sub(r"[^a-z0-9]+", "-", label.lower()).strip("-")


@dataclass(frozen=True)
class Target:
    doctype: str
    archetype: str
    route: str
    desk: tuple
    stable_route: bool = True


def rank_sample(oracle, core_limit, top):
    counts = {}
    for doctype in CORE[:core_limit] + (RANK_CANDIDATES if top else ()):
        result = oracle.get_json("/api/method/frappe.client.get_count", {"doctype": doctype})
        count = result.get("message")
        if type(count) is int:
            counts[doctype] = count
    rank = lambda name: (-counts.get(name, -1), name)
    extra = sorted((name for name in RANK_CANDIDATES if counts.get(name, 0) > 0), key=rank)[:top]
    return sorted([*CORE[:core_limit], *extra], key=rank)


def plan(oracle, core_limit, top, related_limit, *, sample=None):
    if sample is None:
        sample = rank_sample(oracle, core_limit, top)
    targets = []
    for doctype in sample:
        base = "/app/" + slug(doctype)
        targets.append(Target(doctype, "list", base, ("List", doctype, "list")))
        targets.extend(Target(doctype, archetype, f"{base}/view/{archetype}", ("List", doctype, view))
                       for view, archetype in VIEWS)
        targets.append(Target(doctype, "form", base + "/new", ("Form", doctype, "@new")))
        latest = oracle.rows(doctype, fields=["name"], order_by="modified desc, name asc", limit_page_length=1)
        if latest:
            name = latest[0]["name"]
            targets.append(Target(doctype, "form", base + "/{latest}", ("Form", doctype, name), False))
            targets.append(Target(doctype, "print", f"/app/print/{slug(doctype)}/{{latest}}",
                                  ("print", doctype, name), False))
    if related_limit:
        reports = oracle.rows(
            "Report", filters={"ref_doctype": ["in", sample], "disabled": 0, "is_standard": "Yes",
                               "report_type": ["in", ["Query Report", "Script Report"]]},
            fields=["name", "ref_doctype"], order_by="name asc", limit_page_length=0,
        )
        per_doctype = {}
        for report in reports:
            name, doctype = report["name"], report["ref_doctype"]
            count = per_doctype.get(doctype, 0)
            if count < related_limit:
                targets.append(Target(doctype, "query-report", "/app/query-report/" + quote(name, safe=""),
                                      ("query-report", name)))
                per_doctype[doctype] = count + 1
    for workspace in ("Selling", "Stock", "Buying", "Accounting", "Accounts"):
        targets.append(Target("", "workspace", "/app/" + slug(workspace), ("Workspaces", workspace)))
    for page in ("desktop", "modules", "user-profile"):
        targets.append(Target("", "page", "/app/" + page, (page,)))
    return sample, targets
