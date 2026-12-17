import csv
import hashlib
import io
import json
import sys
import time
from concurrent.futures import ThreadPoolExecutor

from bench import LANE, PROJECTS, REPORT, Employee, Log, item, sale
from journeys import COMPANY, GET, SHOP, TODAY, datetime
from paired import catalog, submit


def report_label(kind):
    if kind in {"Gross Profit", "Fast Gross Profit"}:
        return "Gross Profit"
    return kind


def run(log, key):
    if not LANE:
        raise RuntimeError("requires a lane")
    prices = catalog()

    def campaign(arm):
        manager = Employee(arm, "manager1", log)
        cashier = Employee(arm, "cashier1", log)
        results = {}
        for i, kind in enumerate(("Stock Balance", "Gross Profit")):
            filters = {
                "company": COMPANY,
                "from_date": str(TODAY - datetime.timedelta(days=30)),
                "to_date": str(TODAY),
            }
            if i:
                filters.update(group_by="Warehouse", include_returned_invoices=1)
            else:
                filters.update(warehouse=[SHOP])

            def read(stage, kind=kind, filters=filters, i=i):
                data = manager.call(
                    stage,
                    REPORT,
                    {
                        "report_name": kind,
                        "filters": filters,
                        "ignore_prepared_report": 1,
                        "are_default_filters": False,
                    },
                )
                rows = data["result"]
                if not rows:
                    raise ValueError("empty report")
                label = report_label(kind)
                event = manager.last_event or {}
                if (
                    arm == "edge"
                    and label == "Gross Profit"
                    and (event.get("handler") != "rust" or event.get("fallback"))
                ):
                    raise ValueError("candidate Gross Profit was not native")
                results[label, stage] = rows
                log.save(f"{arm}-{i}-{stage}", rows)

            read("before")
            with ThreadPoolExecutor(1) as pool:
                job = pool.submit(read, "during")
                time.sleep(0.075)
                step = key + str(i)
                ref = submit(cashier, step, sale(step, 1, [item("KM-00001")]), prices)
                job.result()
            manager.call("inspect", GET, {"doctype": "Sales Invoice", "name": ref})
            read("after")
            history = dict(filters, to_date=str(TODAY - datetime.timedelta(days=1)))
            export_kind = kind if i else "Stock Ledger"
            content = manager.call(
                "export",
                "frappe.desk.query_report.export_query",
                {
                    "report_name": export_kind,
                    "filters": json.dumps(history),
                    "file_format_type": "CSV",
                    "ignore_visible_idx": 1,
                    "export_in_background": 0,
                },
                form=True,
                expected=(403,) if i else (200,),
            )
            if i:
                continue
            (log.root / f"{arm}-{i}.csv").write_bytes(content)
            exported = list(csv.reader(io.StringIO(content.decode("utf-8-sig"))))
            if len(exported) < 2 or len(exported[0]) < 2 or b"<!DOCTYPE" in content:
                raise ValueError("empty CSV")
            results[export_kind, "export"] = exported
        return results

    with ThreadPoolExecutor(2) as pool:
        stock, edge = pool.map(campaign, PROJECTS)
    checks = {}
    for (kind, stage), candidate in edge.items():
        reference = stock[kind, stage]
        allowed = (
            [reference]
            if stage != "during"
            else [stock[kind, s] for s in ("before", "after")]
        )
        checks[kind + " " + stage] = {
            "stock": len(reference),
            "edge": len(candidate),
            "exact": candidate in allowed,
            "edge_digest": hashlib.sha256(
                json.dumps(candidate, sort_keys=True).encode()
            ).hexdigest(),
        }
    log.save("summary", checks)
    return int(not all(r["exact"] for r in checks.values()))


if __name__ == "__main__":
    raise SystemExit(run(Log(sys.argv[1]), sys.argv[2]))
