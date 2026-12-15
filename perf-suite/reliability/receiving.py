import sys
import time
from concurrent.futures import ThreadPoolExecutor

from bench import LANE, PROJECTS, SEARCH, TRANSFER, Employee, Log, item, sale
from journeys import CANCEL, COMPANY, GET, INSERT, SHOP, TARGET, purchase
from ledger import audit, balances, compare, snapshot
from paired import catalog, submit

TRANSIT = "Goods In Transit - KMD"
MAP = "erpnext.stock.doctype.stock_entry.stock_entry.make_stock_in_entry"
CODE = "KM-00152"


def move(user, key, source, target, items, outgoing=None):
    if user.arm == "edge":
        request = {
            "client_voucher_id": key,
            "source_warehouse": source,
            "target_warehouse": target,
            "transfer_mode": "receive" if outgoing else "dispatch",
            "items": items,
            "outgoing_stock_entry": outgoing,
        }
        name = user.call(key, TRANSFER, request)["voucher_no"]
        if user.call(key + "-retry", TRANSFER, request)["voucher_no"] != name:
            raise ValueError("transfer replay produced a new reference")
        return name
    if outgoing:
        doc = user.call(key, MAP, {"source_name": outgoing})
        wanted = {i["item_code"]: i["qty"] for i in items}
        doc["items"] = [
            dict(r, t_warehouse=target, qty=wanted[r["item_code"]])
            for r in doc["items"]
            if r["item_code"] in wanted
        ]
    else:
        doc = {
            "doctype": "Stock Entry",
            "stock_entry_type": "Material Transfer",
            "purpose": "Material Transfer",
            "company": COMPANY,
            "add_to_transit": 1,
            "items": [dict(i, s_warehouse=source, t_warehouse=target) for i in items],
        }
    doc.update(from_warehouse=source, to_warehouse=target, docstatus=1)
    return user.call(key, INSERT, {"doc": doc})["name"]


def run(log, key):
    if not LANE:
        raise ValueError("disposable lane required")
    prices = catalog()

    def execute(arm):
        seller = Employee(arm, "cashier7", log)
        sender = Employee(arm, "warehouse3", log)
        receiver = Employee(arm, "warehouse4", log)
        buyer = Employee(arm, "purchasing3", log)
        manager = Employee(arm, "manager1", log)
        before = balances(arm)
        errors = []
        docs = {}
        evidence = {}

        def available(stage):
            if arm == "edge":
                payload = {
                    "q": CODE,
                    "warehouse": SHOP,
                    "price_list": "Standard Selling",
                    "limit": 5,
                }
                result = seller.call(stage, SEARCH, payload)["items"]
                qty = next(v["actual_qty"] for v in result if v["item_code"] == CODE)
            else:
                result = seller.call(
                    stage,
                    "frappe.client.get_value",
                    {
                        "doctype": "Bin",
                        "filters": {"warehouse": SHOP, "item_code": CODE},
                        "fieldname": "actual_qty",
                    },
                )
                qty = result["actual_qty"]
            evidence[stage] = qty
            if balances(arm)[SHOP, CODE][0] != qty:
                errors.append([stage, "stale quantity"])

        def transit():
            items = [item(CODE, 4), item("KM-00153", 3)]
            outgoing = move(sender, key + "out", SHOP, TRANSIT, items)
            docs["out"] = outgoing
            available("after-dispatch")
            docs["first"] = move(
                receiver, key + "first", TRANSIT, TARGET, [item(CODE, 1)], outgoing
            )
            docs["rest"] = move(
                receiver,
                key + "rest",
                TRANSIT,
                TARGET,
                [item(CODE, 3), items[1]],
                outgoing,
            )
            result = sender.call(
                "transit-state", GET, {"doctype": "Stock Entry", "name": outgoing}
            )
            evidence["received"] = [r["transferred_qty"] for r in result["items"]]
            if evidence["received"] != [4, 3]:
                errors.append("incomplete receipt")

        def supplier():
            doc = {
                "doctype": "Supplier",
                "supplier_name": "Campaign " + key,
                "supplier_group": "Khit Me Suppliers",
                "supplier_type": "Company",
                "country": "Cambodia",
            }
            denied = buyer.call(
                "request-supplier", INSERT, {"doc": doc}, expected=(403,)
            )
            if denied["error"] != "PermissionError":
                errors.append("unexpected supplier rejection")
            supplier = {"doctype": "Supplier", "name": "KM-SUP-001"}
            result = manager.call("supplier", GET, supplier)
            result["supplier_details"] = "Delivery by noon " + key
            manager.call("edit-supplier", "frappe.client.save", {"doc": result})
            updated = buyer.call("read-back", GET, supplier)
            evidence["supplier"] = updated["supplier_details"]
            if evidence["supplier"] != result["supplier_details"]:
                errors.append("supplier edit")

        def correction():
            draft = purchase("Purchase Receipt", "KM-00157")
            draft["docstatus"] = 0
            doc = buyer.call("prepare", INSERT, {"doc": draft})
            saved = buyer.call("confirm", "frappe.client.submit", {"doc": doc})
            docs["correction"] = saved["name"]
            repeated = buyer.call(
                "repeat", "frappe.client.submit", {"doc": doc}, expected=(200, 417, 409)
            )
            if repeated.get("name") and repeated["name"] != saved["name"]:
                errors.append("repeat created a second receipt")
            manager.call(
                "reverse",
                CANCEL,
                {"doctype": "Purchase Receipt", "name": saved["name"]},
            )
            verify = manager.call(
                "inspect", GET, {"doctype": "Purchase Receipt", "name": saved["name"]}
            )
            if verify["docstatus"] != 2:
                errors.append("failed reversal")

        def basket():
            available("abandoned")
            time.sleep(0.35)
            payload = sale(key + "basket", 1, [item(CODE, 2)], 200)
            docs["basket"] = submit(seller, "revised-basket", payload, prices)
            available("after-sale")

        for step in (supplier, basket, transit, correction):
            try:
                step()
            except (
                KeyError,
                TypeError,
                RuntimeError,
                ValueError,
                StopIteration,
            ) as error:
                errors.append([step.__name__, str(error)[:650]])
        saved = snapshot(arm, list(docs.values()))
        errors.extend(audit(arm, before, saved))
        if set(docs.values()) != saved.keys():
            errors.append("missing document")
        mapped = {k: saved.get(ref, {}) for k, ref in docs.items()}
        log.save(
            arm, {"names": docs, "docs": mapped, "observed": evidence, "errors": errors}
        )
        return mapped, errors

    with ThreadPoolExecutor(2) as pool:
        (stock, left), (edge, right) = pool.map(execute, PROJECTS)
    diffs = {
        k: compare(stock.get(k, {}), edge.get(k, {}))
        for k in stock.keys() | edge.keys()
    }
    log.save("summary", {"stock": left, "edge": right, "diffs": diffs})
    return int(bool(left or right or any(diffs.values())))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2]))
