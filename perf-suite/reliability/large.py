import sys
from concurrent.futures import ThreadPoolExecutor

from bench import LANE, PROJECTS, Employee, Log, inventory, item, sale
from ledger import audit, balances, compare, snapshot
from paired import catalog, submit


def run(log, key, count):
    if not LANE or count < 1:
        raise ValueError("disposable lane and positive count required")
    prices = catalog()
    wh = "Shop 4 - KMD"
    choices = inventory("stock", 1)[wh]
    products = [
        code for code, qty, barcode in choices if code > "KM-00250" and code in prices
    ][:count]
    if len(products) != count:
        raise ValueError("not enough stocked items")
    p = sale(key, 4, [item(c) for c in products], cash=False)

    def execute(arm):
        user = Employee(arm, "cashier3", log)
        before = balances(arm)
        try:
            ref = submit(user, key, p, prices)
        except RuntimeError as e:
            return {}, [str(e)]
        docs = snapshot(arm, [ref])
        log.save(arm, docs)
        errors = audit(arm, before, docs)
        if len(docs[ref]["Sales Invoice Item"]) != count:
            errors.append("truncated invoice")
        return docs[ref], errors

    with ThreadPoolExecutor(2) as pool:
        (left, a), (right, b) = pool.map(execute, PROJECTS)
    diffs = compare(left, right)
    log.save("summary", {"lines": count, "stock": a, "edge": b, "diffs": diffs})
    return int(bool(a or b or diffs))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2], int(sys.argv[3])))
