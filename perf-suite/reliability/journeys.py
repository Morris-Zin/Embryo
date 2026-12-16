import argparse
import datetime
import time
from concurrent.futures import ThreadPoolExecutor
from zoneinfo import ZoneInfo

from bench import LANE, PROJECTS, TRANSFER, Employee, Log, item, sale
from employees import COMPANY
from ledger import compare, invariants, snapshot
from paired import catalog, submit

TODAY = datetime.datetime.now(ZoneInfo("Asia/Yangon")).date()
SHOP = "Shop 1 - KMD"
TARGET = "Shop 2 - KMD"
INSERT = "frappe.client.insert"
GET = "frappe.client.get"
CANCEL = "frappe.client.cancel"


def purchase(kind, code, qty=3, rate=7.555, **extra):
    return dict(
        doctype=kind,
        docstatus=1,
        company=COMPANY,
        supplier="KM-SUP-001",
        currency="USD",
        conversion_rate=1,
        price_list_currency="USD",
        items=[dict(item(code, qty), warehouse=SHOP, rate=rate)],
        **extra,
    )


def move(user, key, items):
    if user.arm == "edge":
        result = user.call(
            key,
            TRANSFER,
            {
                "client_voucher_id": key,
                "source_warehouse": SHOP,
                "target_warehouse": TARGET,
                "transfer_mode": "direct",
                "items": items,
            },
        )
        return result["voucher_no"]
    doc = {
        "doctype": "Stock Entry",
        "company": COMPANY,
        "docstatus": 1,
        "stock_entry_type": "Material Transfer",
        "purpose": "Material Transfer",
        "from_warehouse": SHOP,
        "to_warehouse": TARGET,
        "items": [dict(row, s_warehouse=SHOP, t_warehouse=TARGET) for row in items],
    }
    return user.call(key, INSERT, {"doc": doc})["name"]


def run(log, key, offset):
    if not LANE:
        raise RuntimeError("requires a lane")
    prices = catalog()
    failures = []
    users = {
        a: {
            role: Employee(a, role + "0", log)
            for role in ("cashier", "purchasing", "accountant", "manager", "warehouse")
        }
        for a in PROJECTS
    }

    def task(arm):
        people = users[arm]
        buyer = people["purchasing"]
        manager = people["manager"]
        accountant = people["accountant"]
        warehouse = people["warehouse"]
        cashier = people["cashier"]
        names = []
        states = {}
        payment_targets = {}

        def save(step, *refs):
            names.extend(refs)
            saved = snapshot(arm, names)
            states[step] = [saved.get(n, {}) for n in names]
            log.save(arm, states)
            if any(not doc for doc in states[step]):
                raise ValueError("missing doc")

        def code(i):
            return f"KM-{offset + i:05d}"

        def sell(label, i):
            payload = sale(key + label, 1, [item(code(i), 2)], cash=False)
            return submit(cashier, label, payload, prices)

        def receive():
            buyer.call("supplier", GET, {"doctype": "Supplier", "name": "KM-SUP-001"})
            doc = purchase("Purchase Receipt", code(1))
            receipt = buyer.call("receive", INSERT, {"doc": doc})["name"]
            save("receive", receipt)
            manager.call("cancel", CANCEL, {"doctype": doc["doctype"], "name": receipt})
            save("cancel")
            amended = buyer.call(
                "amend",
                INSERT,
                {
                    "doc": dict(
                        doc,
                        amended_from=receipt,
                        items=[dict(item(code(1), 4), warehouse=SHOP, rate=7.565)],
                    )
                },
            )
            save("amend", amended["name"])

        def payable():
            doc = purchase("Purchase Invoice", code(2), update_stock=1)
            bill = buyer.call("bill", INSERT, {"doc": doc})
            save("bill", bill["name"])
            pay("Purchase Invoice", bill["name"])

        def pay(kind, name, amended_from=None):
            params = {"dt": kind, "dn": name, "bank_account": "Cash - KMD"}
            payment = accountant.call(
                "prepare-payment",
                "erpnext.accounts.doctype.payment_entry.payment_entry.get_payment_entry",
                params,
            )
            payment.update(
                docstatus=1,
                mode_of_payment="Cash",
                reference_no=key,
                reference_date=str(TODAY),
            )
            if amended_from:
                payment["amended_from"] = amended_from
            settled = accountant.call("pay", INSERT, {"doc": payment})
            payment_targets[len(names)] = (kind, name)
            save(kind + ("-repaid" if amended_from else "-paid"), settled["name"])
            reopened = accountant.call("inspect", GET, {"doctype": kind, "name": name})
            if reopened["outstanding_amount"] != 0:
                raise ValueError("outstanding after full payment")
            return settled["name"]

        def receivable():
            invoice = sell("credit", 3)
            save("credit", invoice)
            payment = pay("Sales Invoice", invoice)
            accountant.call(
                "reverse", CANCEL, {"doctype": "Payment Entry", "name": payment}
            )
            save("reversed")
            restored = accountant.call(
                "reconcile", GET, {"doctype": "Sales Invoice", "name": invoice}
            )
            if (
                restored["outstanding_amount"] != restored["grand_total"]
                or not restored["grand_total"]
            ):
                raise ValueError("receivable not restored after reversal")
            pay("Sales Invoice", invoice, payment)

        def returned():
            invoice = sell("returnable", 4)
            save("returnable", invoice)
            draft = manager.call(
                "map",
                "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_sales_return",
                {"source_name": invoice},
            )
            draft.update(docstatus=1, update_stock=1)
            note = manager.call("return", INSERT, {"doc": draft})
            save("return", note["name"])

        def transfer():
            warehouse.call(
                "available",
                "frappe.client.get_value",
                {
                    "doctype": "Bin",
                    "filters": {"warehouse": SHOP, "item_code": code(5)},
                    "fieldname": "actual_qty",
                },
            )
            time.sleep(0.4)
            name = move(warehouse, key + "move", [item(code(5)), item(code(6), 2)])
            save("transfer", name)

        def backdate():
            doc = purchase(
                "Purchase Receipt",
                code(7),
                posting_date=str(TODAY - datetime.timedelta(days=2)),
                set_posting_time=1,
                posting_time="11:17:01",
            )
            save("backdated", buyer.call("backdated", INSERT, {"doc": doc})["name"])

        for fn in (receivable, returned, transfer, receive, payable, backdate):
            try:
                fn()
            except (RuntimeError, KeyError, TypeError, ValueError) as exc:
                failures.append([arm, fn.__name__, str(exc)[:800]])
            time.sleep(0.25)
        for step, docs in states.items():
            for index, (kind, invoice) in payment_targets.items():
                if index >= len(docs):
                    continue
                references = docs[index].get("Payment Entry Reference", [])
                if len(references) != 1 or references[0][:2] != [kind, invoice]:
                    failures.append(
                        [arm, step, "wrong payment target", kind, invoice, references]
                    )
                    continue
                references[0][1] = names.index(invoice)
        return states

    with ThreadPoolExecutor(2) as pool:
        stock, edge = pool.map(task, PROJECTS)
    for step in sorted(stock.keys() | edge.keys()):
        a, b = stock.get(step, []), edge.get(step, [])
        if len(a) != len(b):
            failures.append([step, "document count", len(a), len(b)])
            continue
        for i, (left, right) in enumerate(zip(a, b)):
            diffs = compare(left, right)
            if diffs:
                failures.append([step, i, diffs])
            for doc in (left, right):
                errors = invariants(doc)
                if errors:
                    failures.append([step, i, errors])
    log.save(
        "summary",
        {"key": key, "offset": offset, "steps": list(stock), "failures": failures},
    )
    return int(bool(failures))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("key")
    parser.add_argument("offset", type=int)
    args = parser.parse_args()
    raise SystemExit(run(Log(args.output), args.key, args.offset))
