import random
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal

from bench import LANE, SEARCH, Employee, Log, percentiles, rows


def run(log):
    if not LANE:
        raise RuntimeError("requires a lane")
    query = """select b.warehouse,b.item_code,t.item_name,t.stock_uom,i.barcode,p.price_list_rate,b.actual_qty
        from tabBin b join `tabItem Barcode` i on i.parent=b.item_code
        join tabItem t on t.name=b.item_code join `tabItem Price` p on p.item_code=b.item_code
        where b.warehouse like 'Shop %' and p.price_list='Standard Selling'
        and b.item_code>'KM-00250' order by b.warehouse,b.item_code"""
    cases = rows("stock", query)
    if not cases or cases != rows("edge", query):
        raise ValueError("unmatched catalog")
    random.Random(LANE).shuffle(cases)
    users = []
    for i in range(8, 20):
        if i >= 14:
            time.sleep(2.6)
        users.append(Employee("edge", f"cashier{i}", log))

    def scans(i):
        user = users[i]
        for wh, code, name, uom, barcode, price, qty in cases[i :: len(users)]:
            params = {
                "q": barcode,
                "warehouse": wh,
                "price_list": "Standard Selling",
                "limit": 5,
            }
            step = wh + "-" + code
            hits = user.call(
                step, SEARCH, params, expected=(200, 429, 500, 502, 503, 504)
            )
            expected = {
                "item_code": code,
                "item_name": name,
                "stock_uom": uom,
                "barcode": barcode,
                "rate": Decimal(price),
                "actual_qty": Decimal(qty),
            }
            result = hits.get("items", [])
            if len(result) == 1:
                for field in ("rate", "actual_qty"):
                    if result[0].get(field) is not None:
                        result[0][field] = Decimal(str(result[0][field]))
            if result != [expected]:
                log.write(
                    {
                        "step": step,
                        "failure": "barcode",
                        "expected": str(expected),
                        "actual": str(result)[:400],
                    }
                )

    with ThreadPoolExecutor(len(users)) as pool:
        list(pool.map(scans, range(len(users))))
    failures = sum("failure" in e for e in log.events)
    log.save(
        "summary",
        {
            "planned": len(cases),
            "failures": failures,
            "handlers": Counter(e["handler"] for e in log.events if "handler" in e),
            "ms": percentiles([e["ms"] for e in log.events if "ms" in e]),
        },
    )
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1])))
