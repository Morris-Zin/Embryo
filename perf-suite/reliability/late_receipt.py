import sys
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta
from decimal import Decimal
from zoneinfo import ZoneInfo

from bench import LANE, PROJECTS, Employee, Log, item, quote, rows
from journeys import INSERT, SHOP, move, purchase
from ledger import audit, balances, snapshot


def run(log, key, code):
    if not LANE:
        raise RuntimeError("requires disposable lane")
    earlier = datetime.now(ZoneInfo("Asia/Yangon")) - timedelta(seconds=30)

    def exercise(arm):
        buyer = Employee(arm, "purchasing1", log)
        sender = Employee(arm, "warehouse1", log)
        start = balances(arm)
        transfer = move(sender, key, [item(code, 3)])
        receipt = purchase(
            "Purchase Receipt",
            code,
            qty=7,
            rate=12.345,
            set_posting_time=1,
            posting_date=str(earlier.date()),
            posting_time=earlier.strftime("%H:%M:%S"),
        )
        ref = buyer.call("late-receipt", INSERT, {"doc": receipt})["name"]
        docs = snapshot(arm, [transfer, ref])
        log.save(arm, docs)
        sql = f"""SELECT actual_qty,stock_value FROM tabBin WHERE item_code={quote(code)} AND warehouse={quote(SHOP)};
        SELECT SUM(actual_qty),SUM(stock_value_difference) FROM `tabStock Ledger Entry`
          WHERE is_cancelled=0 AND item_code={quote(code)} AND warehouse={quote(SHOP)};
        SELECT status FROM `tabRepost Item Valuation` WHERE item_code={quote(code)} AND warehouse={quote(SHOP)}"""
        data = rows(arm, sql)
        errors = audit(arm, start, docs)
        if list(map(Decimal, data[0])) != list(map(Decimal, data[1])):
            errors.append("Bin differs from cumulative SLE")
        return {
            "opening": start[SHOP, code],
            "expected_qty": start[SHOP, code][0] + 4,
            "bin_ledger_reposts": data,
            "errors": errors,
        }

    with ThreadPoolExecutor(2) as pool:
        result = dict(zip(PROJECTS, pool.map(exercise, PROJECTS)))
    log.save("summary", result)
    return int(any(r["errors"] for r in result.values()))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2], sys.argv[3]))
