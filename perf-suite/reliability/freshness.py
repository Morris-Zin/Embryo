import csv
import datetime
import io
import json
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal

from bench import LANE, PROJECTS, SEARCH, Employee, Log, inventory, item, sale
from employees import COMPANY
from journeys import SHOP, TODAY
from ledger import audit, balances, snapshot
from paired import catalog, submit


def run(log, key, code):
    if not LANE:
        raise RuntimeError("requires disposable lane")
    prices = catalog()
    stock = inventory("stock", 100)[SHOP]
    barcode = next(b for c, _, b in stock if c == code)
    filters = {
        "company": COMPANY,
        "warehouse": [SHOP],
        "from_date": str(TODAY - datetime.timedelta(days=30)),
        "to_date": str(TODAY),
    }

    def exercise(arm):
        reader = Employee(arm, "cashier2", log)
        writer = Employee(arm, "cashier3", log)
        manager = Employee(arm, "manager1", log)
        before = balances(arm)
        initial = before[SHOP, code][0]
        errors = []
        names = []

        def check(step):
            if arm == "edge":
                data = reader.call(
                    step,
                    SEARCH,
                    {
                        "q": barcode,
                        "warehouse": SHOP,
                        "price_list": "Standard Selling",
                        "limit": 5,
                    },
                )
                (hit,) = data["items"]
                if hit["item_code"] != code:
                    raise ValueError("wrong item")
            else:
                hit = reader.call(
                    step,
                    "frappe.client.get_value",
                    {
                        "doctype": "Bin",
                        "filters": {"warehouse": SHOP, "item_code": code},
                        "fieldname": "actual_qty",
                    },
                )
            observed = Decimal(str(hit["actual_qty"]))
            expected = initial - len(names)
            if observed != expected:
                errors.append([step, expected, observed])

        def export(stage):
            data = manager.call(
                stage,
                "frappe.desk.query_report.export_query",
                {
                    "report_name": "Stock Ledger",
                    "filters": json.dumps(filters),
                    "file_format_type": "CSV",
                    "ignore_visible_idx": 1,
                    "export_in_background": 0,
                },
                form=True,
            )
            (log.root / f"{arm}-{stage}.csv").write_bytes(data)
            return [
                row
                for row in csv.DictReader(io.StringIO(data.decode("utf-8-sig")))
                if row["Item"] == code
            ]

        check("warm")
        with ThreadPoolExecutor(1) as pool:
            pending = pool.submit(export, "during")
            time.sleep(0.1)
            for i in range(12):
                step = key + str(i)
                names.append(submit(writer, step, sale(step, 1, [item(code)]), prices))
                check(step)
            during = pending.result()
        after = export("after")
        timing = next(
            e for e in log.events if e["arm"] == arm and e["step"] == "during"
        )
        overlap = sum(
            timing["start"] < e["end"] and timing["end"] > e["start"]
            for e in log.events
            if e["arm"] == arm and e["employee"] == "cashier3"
        )
        if not overlap:
            errors.append("no overlap")
        if not during or during != after[: len(during)]:
            errors.append("inconsistent export prefix")
        posted = [r for r in after if r["Voucher #"] in names]
        if [r["Voucher #"] for r in posted] != names:
            errors.append("export missing or reordered sale")
        for i, row in enumerate(posted, 1):
            if Decimal(row["Balance Qty"]) != initial - i:
                errors.append(["export balance", i, row["Balance Qty"]])
        errors.extend(audit(arm, before, snapshot(arm, names)))
        return {
            "opening": initial,
            "overlap": overlap,
            "during": len(during),
            "after": len(after),
            "posted": len(posted),
            "closing": after[-1]["Balance Qty"],
            "errors": errors,
        }

    with ThreadPoolExecutor(2) as pool:
        results = dict(zip(PROJECTS, pool.map(exercise, PROJECTS)))
    log.save("summary", results)
    return int(
        any(r["errors"] for r in results.values())
        or results["edge"]["closing"] != results["stock"]["closing"]
    )


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2], sys.argv[3]))
