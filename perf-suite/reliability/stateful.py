import argparse
import json
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta
from decimal import Decimal
from pathlib import Path

from bench import LANE, PROJECTS, SITE, Employee, Log, docker, rows
from employees import COMPANY
from extended import evaluate
from ledger import audit, balances, snapshot

TODAY = datetime.now().date()
ITEMS = {"ITEM-A": 500, "ITEM-B": 501, "ITEM-C": 502, "ITEM-D": 503}
WAREHOUSES = {"SHOP-A": "Shop 1 - KMD", "SHOP-B": "Shop 2 - KMD"}
INSERT = "frappe.client.insert"
CANCEL = "frappe.client.cancel"


def decimal(value):
    return Decimal(str(value))


def posting_fields(posting):
    return {
        "posting_date": posting.date().isoformat(),
        "posting_time": posting.time().isoformat(),
        "set_posting_time": 1,
    }


def load_artifact(path):
    artifact = json.loads(Path(path).read_text())
    postings = [
        datetime.fromisoformat(operation["posting"])
        for operation in artifact["operations"]
        if "posting" in operation
    ]
    if postings:
        first = min(postings)
        target = datetime.combine(TODAY - timedelta(days=10), first.time())
        delta = target - first
    else:
        delta = timedelta()
    for operation in artifact["operations"]:
        if "posting" in operation:
            operation["posting"] = (
                datetime.fromisoformat(operation["posting"]) + delta
            ).isoformat()
    return artifact


def item_code(logical, offset):
    return f"KM-{offset + ITEMS[logical]:05d}"


def warehouse(logical):
    return WAREHOUSES[logical]


def line_doc(line, wh, offset, negative=False):
    qty = decimal(line["qty"])
    rate = decimal(line["rate"])
    discount = decimal(line["discount_amount"]) / qty
    sign = -1 if negative else 1
    return {
        "item_code": item_code(line["item_code"], offset),
        "qty": float(sign * qty),
        "uom": "Nos",
        "conversion_factor": 1,
        "price_list_rate": float(rate),
        "discount_amount": float(discount),
        "rate": float(rate - discount),
        "warehouse": wh,
    }


def apply_operation(user, operation, refs, offset):
    if operation["type"] == "receipt":
        wh = warehouse(operation["warehouse"])
        doc = {
            "doctype": "Purchase Receipt",
            "docstatus": 1,
            "company": COMPANY,
            "supplier": "KM-SUP-001",
            "currency": "USD",
            "conversion_rate": 1,
            "price_list_currency": "USD",
            **posting_fields(datetime.fromisoformat(operation["posting"])),
            "items": [
                {
                    "item_code": item_code(operation["item_code"], offset),
                    "qty": float(decimal(operation["qty"])),
                    "uom": "Nos",
                    "conversion_factor": 1,
                    "rate": float(decimal(operation["rate"])),
                    "warehouse": wh,
                }
            ],
        }
    elif operation["type"] == "sale":
        wh = warehouse(operation["warehouse"])
        doc = {
            "doctype": "Sales Invoice",
            "docstatus": 1,
            "company": COMPANY,
            "currency": "USD",
            "conversion_rate": 1,
            "price_list_currency": "USD",
            "customer": "KM-CUST-0001",
            "selling_price_list": "Standard Selling",
            "set_warehouse": wh,
            "update_stock": 1,
            **posting_fields(datetime.fromisoformat(operation["posting"])),
            "items": [line_doc(line, wh, offset) for line in operation["lines"]],
        }
    elif operation["type"] == "return":
        source = refs[operation["against_ref"]]
        wh = warehouse_from_lines(operation)
        doc = {
            "doctype": "Sales Invoice",
            "docstatus": 1,
            "company": COMPANY,
            "currency": "USD",
            "conversion_rate": 1,
            "price_list_currency": "USD",
            "customer": "KM-CUST-0001",
            "selling_price_list": "Standard Selling",
            "set_warehouse": wh,
            "update_stock": 1,
            "is_return": 1,
            "return_against": source,
            **posting_fields(datetime.fromisoformat(operation["posting"])),
            "items": [line_doc(line, wh, offset, negative=True) for line in operation["lines"]],
        }
    elif operation["type"] == "cancel":
        return user.call(
            "cancel-" + operation["ref"],
            CANCEL,
            {"doctype": "Sales Invoice", "name": refs[operation["ref"]]},
        ) or refs[operation["ref"]]
    else:
        raise ValueError(operation["type"])
    return user.call(operation["type"] + "-" + operation["ref"], INSERT, {"doc": doc})["name"]


def warehouse_from_lines(operation):
    return WAREHOUSES[operation["warehouse"]]


def apply_index(arm, users, operation, references, offset):
    try:
        name = apply_operation(users[arm], operation, references[arm], offset)
        if operation["type"] != "cancel":
            references[arm][operation["ref"]] = name
        return {"ok": True, "name": name}
    except (RuntimeError, KeyError, TypeError, ValueError) as exc:
        return {"ok": False, "error": str(exc)[:1200]}


REPOST_WAIT_SECONDS = 30


def pending_reposts(arm):
    result = rows(
        arm,
        "SELECT COUNT(*) FROM `tabRepost Item Valuation` "
        "WHERE docstatus=1 AND status IN ('Queued', 'In Progress')",
    )
    return int(result[0][0]) if result and result[0] else 0


def drain_reposts(arm, timeout=REPOST_WAIT_SECONDS):
    errors = []
    if pending_reposts(arm) == 0:
        return errors
    try:
        docker(
            "exec",
            f"{PROJECTS[arm][0]}-backend-1",
            "bench",
            "--site",
            SITE,
            "execute",
            "erpnext.stock.doctype.repost_item_valuation.repost_item_valuation.repost_entries",
        )
    except (OSError, subprocess.SubprocessError) as exc:
        errors.append(f"repost drain failed: {str(exc)[:500]}")
    deadline = time.monotonic() + timeout
    remaining = pending_reposts(arm)
    while remaining > 0 and time.monotonic() < deadline:
        time.sleep(0.5)
        remaining = pending_reposts(arm)
    if remaining > 0:
        errors.append(f"{remaining} valuation reposts still pending after {timeout}s")
    return errors


def compare_final(log, artifact, references, logical_order, before):
    with ThreadPoolExecutor(2) as pool:
        repost_errors = dict(zip(PROJECTS, pool.map(drain_reposts, PROJECTS)))
    errors = []
    order = [ref for ref in logical_order if all(ref in references[arm] for arm in PROJECTS)]
    names = {arm: [references[arm][ref] for ref in order] for arm in PROJECTS}
    snapshots = {arm: snapshot(arm, names[arm]) for arm in PROJECTS}
    states = {
        arm: [snapshots[arm].get(name, {}) for name in names[arm]] for arm in PROJECTS
    }
    evaluate(log, "final", states, names, errors)
    audit_errors = {}
    for arm in PROJECTS:
        audit_errors[arm] = audit(arm, before[arm], snapshots[arm])
    stock_bins = balances("stock")
    edge_bins = balances("edge")
    bin_mismatches = []
    for key in sorted(stock_bins.keys() | edge_bins.keys()):
        if stock_bins.get(key) != edge_bins.get(key):
            bin_mismatches.append([key, stock_bins.get(key), edge_bins.get(key)])
    result = {
        "compared_documents": len(order),
        "errors": errors,
        "audit_errors": audit_errors,
        "repost_errors": repost_errors,
        "bin_mismatches": bin_mismatches[:30],
        "bin_mismatch_count": len(bin_mismatches),
    }
    log.save("comparison", result)
    return result


def run(log, artifact_path, offset):
    if not LANE:
        raise RuntimeError("requires a lane")
    artifact = load_artifact(artifact_path)
    users = {arm: Employee(arm, "manager0", log) for arm in PROJECTS}
    before = {arm: balances(arm) for arm in PROJECTS}
    references = {arm: {} for arm in PROJECTS}
    logical_order = []
    operations = []
    stopped = None
    for index, operation in enumerate(artifact["operations"]):
        with ThreadPoolExecutor(2) as pool:
            results = dict(
                zip(
                    PROJECTS,
                    pool.map(
                        lambda arm: apply_index(
                            arm, users, operation, references, offset
                        ),
                        PROJECTS,
                    ),
                )
            )
        record = {"index": index, "type": operation["type"], "ref": operation["ref"], "arms": results}
        operations.append(record)
        log.save("operations", operations)
        if operation["type"] != "cancel":
            logical_order.append(operation["ref"])
        if not all(result["ok"] for result in results.values()):
            stopped = record
            break
    outcome = compare_final(log, artifact, references, logical_order, before)
    failures = (
        bool(stopped)
        or bool(outcome["errors"])
        or any(outcome["audit_errors"].values())
        or any((outcome.get("repost_errors") or {}).values())
        or bool(outcome["bin_mismatch_count"])
    )
    log.save(
        "summary",
        {
            "artifact": str(artifact_path),
            "seed": artifact["seed"],
            "coverage_classes": artifact["coverage_classes"],
            "planned_operations": len(artifact["operations"]),
            "executed_operations": len(operations),
            "stopped": stopped,
            "comparison": outcome,
            "failures": failures,
        },
    )
    return int(failures)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("artifact")
    parser.add_argument("--offset", type=int, default=700)
    args = parser.parse_args()
    raise SystemExit(run(Log(args.output), args.artifact, args.offset))
