import sys
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta
from decimal import Decimal
from zoneinfo import ZoneInfo

from bench import LANE, PROJECTS, SITE, Employee, Log, docker, item, quote, rows
from journeys import INSERT, SHOP, TARGET, move, purchase
from ledger import audit, balances, snapshot


def check_movements(docs, transfer, receipt, code):
    errors = []
    for ref, expected in (
        (transfer, [(SHOP, code, -3), (TARGET, code, 3)]),
        (receipt, [(SHOP, code, 7)]),
    ):
        actual = sorted(
            (r[1], r[0], r[4])
            for r in docs.get(ref, {}).get("Stock Ledger Entry", [])
            if not r[12]
        )
        if actual != expected:
            errors.append([ref, "unexpected stock movements", expected, actual])
    return errors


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
        immediate_docs = snapshot(arm, [transfer, ref])
        log.save(arm + "-immediate", immediate_docs)
        sql = f"""SELECT actual_qty,stock_value FROM tabBin WHERE item_code={quote(code)} AND warehouse={quote(SHOP)};
        SELECT SUM(actual_qty),SUM(stock_value_difference) FROM `tabStock Ledger Entry`
          WHERE is_cancelled=0 AND item_code={quote(code)} AND warehouse={quote(SHOP)};
        SELECT status FROM `tabRepost Item Valuation` WHERE item_code={quote(code)} AND warehouse={quote(SHOP)}"""
        immediate = rows(arm, sql)
        errors = []
        expected_qty = start[SHOP, code][0] + 4

        def consistent(data):
            return (
                len(data) >= 2
                and Decimal(data[0][0]) == expected_qty
                and list(map(Decimal, data[0])) == list(map(Decimal, data[1]))
            )

        if not consistent(immediate):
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
            except Exception as exc:
                errors.append(["repost drain failed", str(exc)[:500]])
        final = immediate
        deadline = time.monotonic() + 10
        while not consistent(final) and time.monotonic() < deadline:
            time.sleep(0.5)
            final = rows(arm, sql)
        docs = snapshot(arm, [transfer, ref])
        log.save(arm, docs)
        errors.extend(audit(arm, start, docs))
        errors.extend(check_movements(docs, transfer, ref, code))
        if not consistent(final):
            errors.append("final Bin differs from expected net receipt or cumulative SLE after repost wait")
        return {
            "opening": start[SHOP, code],
            "expected_qty": expected_qty,
            "immediate_bin_ledger_reposts": immediate,
            "final_bin_ledger_reposts": final,
            "immediate_consistent": consistent(immediate),
            "final_consistent": consistent(final),
            "errors": errors,
        }

    with ThreadPoolExecutor(2) as pool:
        result = dict(zip(PROJECTS, pool.map(exercise, PROJECTS)))
    log.save("summary", result)
    return int(any(r["errors"] for r in result.values()))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2], sys.argv[3]))
