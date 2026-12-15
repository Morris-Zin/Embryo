import argparse
import time
from concurrent.futures import ThreadPoolExecutor

from bench import LANE, PROJECTS, Employee, Log, item, quote, rows
from journeys import INSERT, SHOP, move, purchase
from ledger import audit, balances, snapshot


def run(log, key, offset):
    if not LANE:
        raise RuntimeError("requires disposable lane")

    def exercise(arm):
        buyer = Employee(arm, "purchasing1", log)
        sender = Employee(arm, "warehouse1", log)
        start = balances(arm)
        names = []
        results = []
        errors = []
        with ThreadPoolExecutor(1) as pool:
            for index in range(24):
                code = f"KM-{offset + index:05d}"
                delay = index % 12 * 0.008
                receipt = purchase("Purchase Receipt", code, qty=7, rate=12.345)
                pending = pool.submit(buyer.call, code, INSERT, {"doc": receipt})
                time.sleep(delay)
                transfer = ref = None
                try:
                    transfer = move(sender, key + code, [item(code, 3)])
                    names.append(transfer)
                except RuntimeError as exc:
                    errors.append([code, "transfer", str(exc)[:500]])
                try:
                    ref = pending.result()["name"]
                    names.append(ref)
                except RuntimeError as exc:
                    errors.append([code, "receipt", str(exc)[:500]])
                results.append([code, delay, ref, transfer])
        docs = snapshot(arm, names)
        log.save(arm, docs)
        history = rows(
            arm,
            f"""SELECT item_code,voucher_no,posting_time,creation,actual_qty,qty_after_transaction
            FROM `tabStock Ledger Entry` WHERE warehouse='Shop 1 - KMD'
            AND item_code BETWEEN {quote(results[0][0])} AND {quote(results[-1][0])} AND is_cancelled=0
            ORDER BY item_code,posting_date,posting_time,creation""",
        )
        log.save(arm + "-order", [row for row in history if row[1] in names])
        final = balances(arm)
        log.save(
            arm + "-balances",
            [[c, start[SHOP, c], final[SHOP, c]] for c, *_ in results],
        )
        errors.extend(audit(arm, start, docs))
        for code, _, receipt, transfer in results:
            change = (7 if receipt else 0) - (3 if transfer else 0)
            if final[SHOP, code][0] != start[SHOP, code][0] + change:
                errors.append(
                    [
                        code,
                        f"expected net {change}",
                        start[SHOP, code][0],
                        final[SHOP, code][0],
                    ]
                )
        return {"attempts": results, "errors": errors}

    with ThreadPoolExecutor(2) as pool:
        result = dict(zip(PROJECTS, pool.map(exercise, PROJECTS)))
    log.save("summary", result)
    return int(any(r["errors"] for r in result.values()))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("key")
    parser.add_argument("--offset", type=int, default=190)
    args = parser.parse_args()
    raise SystemExit(run(Log(args.output), args.key, args.offset))
