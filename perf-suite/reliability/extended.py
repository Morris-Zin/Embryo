import argparse
import copy
import datetime
import json
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal, ROUND_DOWN
from zoneinfo import ZoneInfo

from bench import LANE, PROJECTS, Employee, Log, item
from employees import COMPANY
from ledger import compare, invariants, snapshot

TODAY = datetime.datetime.now(ZoneInfo("Asia/Yangon")).date()
SHOP = "Shop 1 - KMD"
INSERT = "frappe.client.insert"
GET = "frappe.client.get"
CANCEL = "frappe.client.cancel"
CENT = Decimal("0.01")


def sale_doc(code, qty=4, **extra):
    doc = {
        "doctype": "Sales Invoice",
        "docstatus": 1,
        "company": COMPANY,
        "currency": "USD",
        "conversion_rate": 1,
        "price_list_currency": "USD",
        "customer": "KM-CUST-0001",
        "selling_price_list": "Standard Selling",
        "set_warehouse": SHOP,
        "update_stock": 1,
        "items": [dict(item(code, qty), warehouse=SHOP)],
    }
    doc.update(extra)
    return doc


def normalize_doc(doc, names):
    logical = {name: f"document-{index}" for index, name in enumerate(names)}
    copied = copy.deepcopy(doc)
    for rows in copied.values():
        for row in rows:
            for index, value in enumerate(row):
                if isinstance(value, str) and value in logical:
                    row[index] = logical[value]
    return copied


def evaluate(log, step, states, names, errors):
    count = max((len(docs) for docs in states.values()), default=0)
    for index in range(count):
        candidates = []
        for arm in PROJECTS:
            docs = states[arm]
            if index >= len(docs) or not docs[index]:
                errors.append([arm, step, index, "missing document"])
                candidates.append({})
                continue
            doc = docs[index]
            errors.extend([arm, step, index, err] for err in invariants(doc))
            candidates.append(normalize_doc(doc, names[arm]))
        diffs = compare(*candidates)
        if diffs:
            errors.append(["differential", step, index, diffs])
    log.save("matrix", {"steps": [step], "errors": errors})


def payment(user, key, kind, name, numerator=1, denominator=1):
    previous = user.call(key + "-before", GET, {"doctype": kind, "name": name})
    prepared = user.call(
        key + "-prepare",
        "erpnext.accounts.doctype.payment_entry.payment_entry.get_payment_entry",
        {"dt": kind, "dn": name, "bank_account": "Cash - KMD"},
    )
    amount = Decimal(str(prepared["paid_amount"])) * numerator / denominator
    amount = amount.quantize(CENT, rounding=ROUND_DOWN)
    prepared.update(
        docstatus=1,
        mode_of_payment="Cash",
        reference_no=key,
        reference_date=str(TODAY),
        paid_amount=float(amount),
        received_amount=float(amount),
    )
    if len(prepared.get("references", [])) != 1:
        raise ValueError("payment does not allocate exactly one document")
    prepared["references"][0]["allocated_amount"] = float(amount)
    created = user.call(key + "-insert", INSERT, {"doc": prepared})
    reopened = user.call(key + "-inspect", GET, {"doctype": kind, "name": name})
    expected = Decimal(str(previous["outstanding_amount"])) - amount
    if Decimal(str(reopened["outstanding_amount"])) != expected:
        raise ValueError("partial payment outstanding")
    return created["name"], amount


def scenario_partial_payments(user, key, code):
    names = []
    states = {}

    def save(step, *refs):
        names.extend(refs)
        states[step] = [snapshot(user.arm, names).get(name, {}) for name in names]

    invoice = user.call("partial-sale", INSERT, {"doc": sale_doc(code, 4)})["name"]
    save("partial-sale", invoice)
    paid, amount = payment(user, key + "-half", "Sales Invoice", invoice, 1, 2)
    save("partial-payment", paid)
    remainder, remainder_amount = payment(user, key + "-rest", "Sales Invoice", invoice)
    save("final-payment", remainder)
    if amount + remainder_amount <= 0:
        raise ValueError("nonpositive payments")
    return names, states


def scenario_taxes(user, key, code):
    doc = sale_doc(
        code,
        2,
        taxes_and_charges="Cambodia Tax - KMD",
        taxes=[
            {
                "charge_type": "On Net Total",
                "account_head": "VAT - KMD",
                "rate": 10,
                "description": "VAT",
            }
        ],
        additional_discount_percentage=5,
    )
    invoice = user.call("taxed-sale", INSERT, {"doc": doc})
    names = [invoice["name"]]
    states = {"taxed-sale": [snapshot(user.arm, names)[invoice["name"]]]}
    header = user.call("taxed-inspect", GET, {"doctype": "Sales Invoice", "name": invoice["name"]})
    if len(header.get("taxes", [])) != 1 or not header["total_taxes_and_charges"]:
        raise ValueError("missing sales tax")
    return names, states


def scenario_partial_return(user, key, code):
    names = []
    states = {}

    def save(step, *refs):
        names.extend(refs)
        states[step] = [snapshot(user.arm, names).get(name, {}) for name in names]

    invoice = user.call("return-source", INSERT, {"doc": sale_doc(code, 4)})["name"]
    save("return-source", invoice)
    draft = user.call(
        "partial-return-map",
        "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_sales_return",
        {"source_name": invoice},
    )
    for row in draft["items"]:
        row["qty"] = row["qty"] / 2
        row["stock_qty"] = row["stock_qty"] / 2
    draft.update(docstatus=1, update_stock=1)
    note = user.call("partial-return-insert", INSERT, {"doc": draft})
    save("partial-return", note["name"])
    return names, states


def scenario_stock_reconciliation(user, key, code):
    names = []
    states = {}
    before = user.call(
        "reconciliation-bin",
        "frappe.client.get_value",
        {
            "doctype": "Bin",
            "filters": {"warehouse": SHOP, "item_code": code},
            "fieldname": json.dumps(["actual_qty", "valuation_rate"]),
        },
    )
    qty = Decimal(str(before["actual_qty"])) + 2
    valuation = Decimal(str(before["valuation_rate"] or 10))
    doc = {
        "doctype": "Stock Reconciliation",
        "docstatus": 1,
        "company": COMPANY,
        "posting_date": str(TODAY),
        "posting_time": "12:00:00",
        "purpose": "Stock Reconciliation",
        "set_posting_time": 1,
        "items": [
            {
                "item_code": code,
                "warehouse": SHOP,
                "qty": float(qty),
                "valuation_rate": float(valuation),
            }
        ],
        "expense_account": "Stock Adjustment - KMD",
    }
    reconciliation = user.call("stock-reconciliation", INSERT, {"doc": doc})["name"]
    names.append(reconciliation)
    states["stock-reconciliation"] = [snapshot(user.arm, names)[reconciliation]]
    after = user.call(
        "reconciliation-after",
        "frappe.client.get_value",
        {"doctype": "Bin", "filters": {"warehouse": SHOP, "item_code": code}, "fieldname": "actual_qty"},
    )
    if Decimal(str(after["actual_qty"])) != qty:
        raise ValueError("reconciliation quantity")
    user.call("reconciliation-cancel", CANCEL, {"doctype": "Stock Reconciliation", "name": reconciliation})
    states["reconciliation-cancel"] = [snapshot(user.arm, names)[reconciliation]]
    return names, states


def scenario_purchase_order(user, key, code):
    names = []
    states = {}

    def save(step, *refs):
        names.extend(refs)
        states[step] = [snapshot(user.arm, names).get(name, {}) for name in names]

    order_doc = {
        "doctype": "Purchase Order",
        "docstatus": 1,
        "company": COMPANY,
        "supplier": "KM-SUP-001",
        "currency": "USD",
        "conversion_rate": 1,
        "price_list_currency": "USD",
        "items": [
            dict(item(code, 6), warehouse=SHOP, rate=7.555, schedule_date=str(TODAY))
        ],
    }
    order = user.call("purchase-order", INSERT, {"doc": order_doc})["name"]
    save("purchase-order", order)
    first = user.call(
        "purchase-receipt-first-map",
        "erpnext.buying.doctype.purchase_order.purchase_order.make_purchase_receipt",
        {"source_name": order},
    )
    first["docstatus"] = 1
    first["items"][0]["qty"] = 2
    first_receipt = user.call("purchase-receipt-first", INSERT, {"doc": first})["name"]
    save("purchase-receipt-first", first_receipt)
    second = user.call(
        "purchase-receipt-second-map",
        "erpnext.buying.doctype.purchase_order.purchase_order.make_purchase_receipt",
        {"source_name": order},
    )
    second["docstatus"] = 1
    if second["items"][0]["qty"] != 4:
        raise ValueError("remaining purchase order quantity")
    second["items"][0]["qty"] = 3
    second_receipt = user.call("purchase-receipt-second", INSERT, {"doc": second})["name"]
    save("purchase-receipt-second", second_receipt)
    return names, states


def customer_search_probe(edge_user):
    result = edge_user.call(
        "customer-search",
        "khitmee_ops.api.search.search_customers",
        {"query": "Khit Customer 00", "start": 0, "page_length": 5},
    )
    customers = result.get("customers", [])
    if len(customers) != 5 or not result.get("has_more"):
        raise ValueError("customer search page")
    expected = [f"Khit Customer {index:04d}" for index in range(1, 6)]
    if [row.get("customer_name") for row in customers] != expected:
        raise ValueError("customer search order/filter")
    if result.get("next_start") != 5:
        raise ValueError("customer search pagination")


def run_scenario(arm, scenario, key, offset, log):
    roles = {
        "partial_payments": "accountant0",
        "taxes": "accountant0",
        "partial_return": "manager0",
        "stock_reconciliation": "manager0",
        "purchase_order": "purchasing0",
        "customer_search": "cashier0",
    }
    user = Employee(arm, roles[scenario], log)
    if scenario == "customer_search":
        if arm != "edge":
            return [], {}
        customer_search_probe(user)
        return [], {}
    index = {
        "partial_payments": 30,
        "taxes": 31,
        "partial_return": 32,
        "stock_reconciliation": 33,
        "purchase_order": 34,
    }[scenario]
    code = f"KM-{offset + index:05d}"
    fn = {
        "partial_payments": scenario_partial_payments,
        "taxes": scenario_taxes,
        "partial_return": scenario_partial_return,
        "stock_reconciliation": scenario_stock_reconciliation,
        "purchase_order": scenario_purchase_order,
    }[scenario]
    return fn(user, key + scenario, code)


def run(log, key, offset):
    if not LANE:
        raise RuntimeError("requires a lane")
    errors = {}
    scenarios = (
        "partial_payments",
        "taxes",
        "partial_return",
        "stock_reconciliation",
        "purchase_order",
        "customer_search",
    )
    for scenario in scenarios:
        errors[scenario] = []
        if scenario == "customer_search":
            try:
                run_scenario("edge", scenario, key, offset, log)
            except (RuntimeError, KeyError, TypeError, ValueError) as exc:
                errors[scenario].append(["edge", str(exc)[:800]])
            continue
        def guarded(arm):
            try:
                return run_scenario(arm, scenario, key, offset, log), None
            except (RuntimeError, KeyError, TypeError, ValueError) as exc:
                return ([], {}), str(exc)[:800]

        with ThreadPoolExecutor(2) as pool:
            results = dict(zip(PROJECTS, pool.map(guarded, PROJECTS)))
        names = {}
        states = {}
        operation_errors = []
        for arm, ((arm_names, arm_states), error) in results.items():
            names[arm] = arm_names
            states[arm] = arm_states
            if error:
                operation_errors.append([arm, error])
                errors[scenario].append([arm, error])
        if operation_errors:
            continue
        for step in sorted({step for state in states.values() for step in state}):
            step_states = {arm: states[arm].get(step, []) for arm in PROJECTS}
            evaluate(log, scenario + "/" + step, step_states, names, errors[scenario])
    try:
        log.save("summary", {"key": key, "offset": offset, "errors": errors})
    except Exception:
        import traceback

        traceback.print_exc()
        raise
    return int(any(errors.values()))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("key")
    parser.add_argument("--offset", type=int, default=400)
    args = parser.parse_args()
    raise SystemExit(run(Log(args.output), args.key, args.offset))
