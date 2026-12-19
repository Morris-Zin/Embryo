import argparse
import json
from collections import Counter
from decimal import ROUND_FLOOR, Decimal
from pathlib import Path

from bench import SALE, Log, rows
from ledger import TABLES, invariants, snapshot
from paired import catalog


def legacy_usd(value):
    cents = (value * 100 + Decimal("0.5")).to_integral_value(rounding=ROUND_FLOOR)
    return cents / 100


def verify(doc, request, prices, accounts):
    if not doc.get("Sales Invoice"):
        return ["missing acknowledged invoice"]
    errors = invariants(doc)
    invoice = dict(
        zip(TABLES["Sales Invoice"][1], doc["Sales Invoice"][0], strict=True)
    )
    lines = request["items"]
    expected = [
        (
            i,
            line["item_code"],
            line["qty"],
            prices[line["item_code"]],
            request["warehouse"],
        )
        for i, line in enumerate(lines, 1)
    ]
    item_fields = TABLES["Sales Invoice Item"][1]
    actual = sorted(
        (
            item["idx"],
            item["item_code"],
            item["qty"],
            item["price_list_rate"],
            item["warehouse"],
        )
        for item in (
            dict(zip(item_fields, row, strict=True))
            for row in doc.get("Sales Invoice Item", [])
        )
    )
    if actual != expected:
        errors.append("basket or price")
    due = sum(qty * rate for _, _, qty, rate, _ in expected)
    cash = due if request["payment_mode"] else Decimal(0)
    unpaid = due - cash
    fields = {
        "grand_total": due,
        "currency": "USD",
        "customer": request["customer"],
        "paid_amount": cash,
        "outstanding_amount": unpaid,
        "docstatus": 1,
    }
    errors.extend(k for k, v in fields.items() if invoice[k] != v)
    ledger = Counter()
    for row in doc.get("GL Entry", []):
        if not row[14]:
            ledger[row[0]] += row[3] - row[4]
    cost = -sum(
        legacy_usd(r[10]) for r in doc.get("Stock Ledger Entry", []) if not r[12]
    )
    stock = accounts[request["warehouse"]]
    if ledger != Counter(
        {
            "Cash - KMD": cash,
            "Debtors - KMD": unpaid,
            "Sales - KMD": -due,
            "Cost of Goods Sold - KMD": cost,
            stock: -cost,
        }
    ):
        errors.append("GL vs revenue, cash, debtors and stock movements")
    settlement = sorted(
        r[7]
        for r in doc.get("Payment Ledger Entry", [])
        if not r[10] and r[4] == request["customer"]
    )
    if settlement != ([-cash, due] if cash else [due]):
        errors.append("payment ledger")
    return errors


def sale_references():
    return dict(
        rows(
            "edge",
            "SELECT idempotency_key,reference_name FROM `tabKhitmee Idempotency Log` WHERE reference_doctype='Sales Invoice'",
        )
    )


def intent_key(event):
    return (
        event["employee"] + "@example.com:sale:" + event["request"]["client_voucher_id"]
    )


def run(log, folders):
    prices = catalog()
    accounts = dict(rows("stock", "select name,account from tabWarehouse"))
    keys = sale_references()
    replies = {}
    requests = {}
    failures = []
    attempts = 0
    for folder in folders:
        with (folder / "events.jsonl").open() as events:
            for event in map(json.loads, events):
                if event.get("method") != SALE:
                    continue
                attempts += 1
                p = event["request"]
                key = intent_key(event)
                if requests.setdefault(key, p) != p:
                    failures.append([key, "intent changed"])
                if event["status"] == 200:
                    name = event["name"]
                    if (
                        not name
                        or replies.setdefault(key, name) != name
                        or keys.get(key) != name
                    ):
                        failures.append(
                            [key, "unstable reference or missing idempotency record"]
                        )
    for key in requests.keys() - replies.keys():
        if key in keys:
            failures.append([key, "committed without acknowledgment", keys[key]])
    if len(set(replies.values())) != len(replies):
        failures.append("shared invoice number")
    names = list(replies.values())
    reverse = {v: k for k, v in replies.items()}
    for index in range(0, len(names), 300):
        batch = names[index : index + 300]
        docs = snapshot("edge", batch, True)
        for name in batch:
            key = reverse[name]
            if errors := verify(docs.get(name, {}), requests[key], prices, accounts):
                failures.append([key, name, errors])
    log.save(
        "summary",
        {
            "attempts": attempts,
            "intents": len(requests),
            "acknowledged": len(names),
            "distinct": len(reverse),
            "errors": failures,
        },
    )
    return int(bool(failures) or len(replies) != len(requests) or not replies)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Reconcile isolated plain USD sales before returns or payments"
    )
    parser.add_argument("output")
    parser.add_argument("sources", type=Path, nargs="+")
    args = parser.parse_args()
    raise SystemExit(run(Log(args.output), args.sources))
