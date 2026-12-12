#!/usr/bin/env python3
"""Measure ERPNext Stock Balance latency, memory and SQL row counts in a private stack."""

import argparse
import json
import re
import subprocess
import sys
import time
from pathlib import Path

COMPANY = "Khit Me Distribution"
WAREHOUSES = ("Dist Hub 1", "Dist Hub 2", "Shop 1", "Shop 2", "Shop 3", "Shop 4")
DATE_30D_FROM = "2026-10-27"
DATE_1D_FROM = "2026-11-26"
DATE_TO = "2026-11-26"

CONTAINER_PROBE = r'''
import inspect
import json
import resource
import sys
import time
from pathlib import Path

import frappe

site = sys.argv[1]
case = json.loads(sys.argv[2])
frappe.init(site=site, sites_path="/home/frappe/frappe-bench/sites")
frappe.connect()
frappe.set_user("Administrator")


def memory_now():
    values = {}
    try:
        for line in Path("/proc/self/status").read_text().splitlines():
            if line.startswith(("VmRSS:", "VmHWM:")):
                values[line.split(":", 1)[0]] = int(line.split()[1]) * 1024
    except (OSError, ValueError, IndexError):
        pass
    values["ru_maxrss"] = int(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss) * 1024
    return values


def compact_sql(sql):
    return re.sub(r"\s+", " ", str(sql)).strip()


import re


def classify(sql):
    text = compact_sql(sql).lower()
    if "from `tabstock ledger entry`" in text and "stock reconciliation" in text and "count(" in text:
        return "stock_reconciliation_count"
    if "from `tabstock ledger entry`" in text:
        return "stock_ledger_scan"
    if "from `tabstock closing balance`" in text:
        return "stock_closing_balance_rows"
    if "from `tabstock closing entry`" in text:
        return "stock_closing_entry_lookup"
    if "from (`tabstock entry`" in text or "from `tabstock entry`" in text or "opening stock" in text:
        return "opening_voucher_lookup"
    if "stock reservation" in text:
        return "reserved_stock"
    if "from `tabitem`" in text:
        return "item_metadata"
    if "from `tabwarehouse`" in text:
        return "warehouse_metadata"
    if "from `tabreport`" in text or "report" in text and "docperm" in text:
        return "report_permission"
    return "other"


def run_report(filters):
    original_sql = frappe.db.sql
    records = []
    explain_candidates = []

    def traced_sql(*args, **kwargs):
        sql = args[0] if args else kwargs.get("query", "")
        values = args[1] if len(args) > 1 else kwargs.get("values")
        record = {
            "sequence": len(records),
            "class": classify(sql),
            "sql": compact_sql(sql)[:1200],
            "values_preview": repr(values)[:500],
            "iterator": bool(kwargs.get("as_iterator")),
            "rows": 0,
            "execute_ms": 0.0,
            "finished": False,
        }
        records.append(record)
        started = time.perf_counter()
        result = original_sql(*args, **kwargs)
        record["execute_ms"] = round((time.perf_counter() - started) * 1000.0, 3)
        if inspect.isgenerator(result):
            explain_candidates.append((record, sql, values))

            def counting_rows():
                try:
                    for row in result:
                        record["rows"] += 1
                        yield row
                finally:
                    record["finished"] = True

            return counting_rows()
        try:
            record["rows"] = len(result)
        except TypeError:
            record["rows"] = 0
        record["finished"] = True
        if record["class"] == "stock_ledger_scan":
            explain_candidates.append((record, sql, values))
        return result

    frappe.db.sql = traced_sql
    started = time.perf_counter()
    cpu_started = time.process_time()
    raw = frappe.get_attr("frappe.desk.query_report.run")(
        "Stock Balance",
        filters=filters,
        ignore_prepared_report=True,
        are_default_filters=False,
    )
    core_seconds = time.perf_counter() - started
    cpu_seconds = time.process_time() - cpu_started
    frappe.db.sql = original_sql

    encode_started = time.perf_counter()
    wire = frappe.as_json(raw)
    encode_seconds = time.perf_counter() - encode_started

    explain_rows = []
    explain_error = None
    candidates = sorted(explain_candidates, key=lambda item: item[0]["rows"], reverse=True)
    if candidates:
        _record, sql, values = candidates[0]
        try:
            if values is not None and str(type(values)).endswith("EmptyQueryValues'>"):
                values = None
            explain_rows = original_sql(f"EXPLAIN {sql}", values, as_dict=True)
        except Exception as exc:
            explain_error = str(exc)

    grouped = {}
    for record in records:
        bucket = grouped.setdefault(record["class"], {"queries": 0, "rows": 0, "execute_ms": 0.0})
        bucket["queries"] += 1
        bucket["rows"] += int(record["rows"] or 0)
        bucket["execute_ms"] += float(record["execute_ms"] or 0.0)
    for bucket in grouped.values():
        bucket["execute_ms"] = round(bucket["execute_ms"], 3)

    top_queries = sorted(records, key=lambda row: row["rows"], reverse=True)[:12]
    return {
        "seconds": core_seconds,
        "cpu_seconds": cpu_seconds,
        "encode_seconds": encode_seconds,
        "wire_bytes": len(wire.encode("utf-8")),
        "result_rows": len(raw.get("result") or []),
        "columns": len(raw.get("columns") or []),
        "add_total_row": raw.get("add_total_row"),
        "skip_total_row": raw.get("skip_total_row"),
        "query_count": len(records),
        "query_rows_total": sum(int(row["rows"] or 0) for row in records),
        "query_groups": grouped,
        "top_queries": top_queries,
        "explain_largest_stock_ledger_scan": explain_rows,
        "explain_error": explain_error,
    }


baseline_memory = memory_now()
first = run_report(case["filters"])
after_first_memory = memory_now()
second = run_report(case["filters"])
after_second_memory = memory_now()

closing = frappe.get_list(
    "Stock Closing Entry",
    filters={
        "company": case["filters"]["company"],
        "to_date": ["<", case["filters"]["from_date"]],
        "docstatus": 1,
        "status": "Completed",
    },
    fields=["name", "to_date", "creation"],
    order_by="to_date desc, creation desc",
    limit_page_length=1,
)
cardinalities = {}
for table in ("Stock Ledger Entry", "Stock Closing Entry", "Stock Closing Balance", "Item", "Warehouse"):
    cardinalities[table] = frappe.db.count(table)

print("SB_PROBE_JSON " + json.dumps({
    "case": case["label"],
    "baseline_memory": baseline_memory,
    "after_first_memory": after_first_memory,
    "after_second_memory": after_second_memory,
    "first": first,
    "warm_second": {
        key: second[key]
        for key in ("seconds", "cpu_seconds", "encode_seconds", "wire_bytes", "result_rows", "query_count", "query_rows_total")
    },
    "selected_closing_entry": closing[0] if closing else None,
    "table_cardinalities": cardinalities,
}, default=str, sort_keys=True))
'''


def run_container_case(args, case):
    name = f"{args.name}-probe-{case['sequence']}"
    command = [
        "docker", "run", "--rm", "-i",
        "--name", name,
        "--network", args.network,
        "--memory", args.probe_memory,
        "--memory-swap", args.probe_memory,
        "-w", "/home/frappe/frappe-bench/sites",
        "-e", "PYTHONDONTWRITEBYTECODE=1",
        "-e", "PYTHONPATH=/home/frappe/frappe-bench/apps/khitmee_ops",
        "-v", f"{args.sites_volume}:/home/frappe/frappe-bench/sites:rw",
        "-v", f"{args.apps_path}:/home/frappe/frappe-bench/apps/khitmee_ops:ro",
        args.image,
        "/home/frappe/frappe-bench/env/bin/python", "-", args.site, json.dumps(case, separators=(",", ":")),
    ]
    started = time.monotonic()
    result = subprocess.run(command, input=CONTAINER_PROBE, text=True, capture_output=True, timeout=args.timeout)
    elapsed = time.monotonic() - started
    if result.returncode != 0:
        raise RuntimeError(f"{case['label']} failed rc={result.returncode}\nSTDOUT:\n{result.stdout[-3000:]}\nSTDERR:\n{result.stderr[-3000:]}")
    marker = "SB_PROBE_JSON "
    for line in result.stdout.splitlines():
        if line.startswith(marker):
            payload = json.loads(line[len(marker):])
            payload["label"] = case["label"]
            payload["warehouse"] = case["warehouse"]
            payload["window"] = case["window"]
            payload["closing_mode"] = case["closing_mode"]
            payload["container_wall_seconds_including_startup"] = round(elapsed, 3)
            return payload
    raise RuntimeError(f"{case['label']} produced no probe JSON\nSTDOUT:\n{result.stdout[-3000:]}\nSTDERR:\n{result.stderr[-3000:]}")


def build_cases():
    cases = []
    sequence = 0
    for warehouse in WAREHOUSES:
        warehouse_name = f"{warehouse} - KMD"
        for window, from_date in (("1d", DATE_1D_FROM), ("30d", DATE_30D_FROM)):
            for mode, ignore in (("closing-enabled", 0), ("ignore-closing", 1)):
                filters = {
                    "company": COMPANY,
                    "warehouse": warehouse_name,
                    "from_date": from_date,
                    "to_date": DATE_TO,
                }
                if ignore:
                    filters["ignore_closing_balance"] = 1
                sequence += 1
                cases.append({
                    "sequence": sequence,
                    "label": f"{window}-{warehouse.replace(' ', '_')}-{mode}",
                    "warehouse": warehouse_name,
                    "window": window,
                    "closing_mode": mode,
                    "filters": filters,
                })
    return cases


def scalar_values(rows, key):
    return sorted({row.get(key) for row in rows})


def summarize(cases):
    first_seconds = [row["first"]["seconds"] for row in cases]
    max_case = max(cases, key=lambda row: row["first"]["seconds"])
    memory_deltas = []
    target_shares = []
    ignore_sle_shares = []
    for row in cases:
        base = row["baseline_memory"].get("VmHWM") or row["baseline_memory"].get("ru_maxrss") or 0
        peak = row["after_first_memory"].get("VmHWM") or row["after_first_memory"].get("ru_maxrss") or 0
        row["first_peak_memory_delta_bytes"] = max(0, peak - base)
        memory_deltas.append(row["first_peak_memory_delta_bytes"])

        first = row["first"]
        groups = first.get("query_groups") or {}
        group_ms = {name: float((groups.get(name) or {}).get("execute_ms") or 0.0) for name in groups}
        sql_ms = sum(group_ms.values())
        target_ms = group_ms.get("stock_closing_balance_rows", 0.0) + group_ms.get("stock_ledger_scan", 0.0)
        share = target_ms / (first["seconds"] * 1000.0) if first["seconds"] else 0.0
        target_shares.append(share)
        if row["closing_mode"] == "ignore-closing" and first["seconds"]:
            ignore_sle_shares.append(group_ms.get("stock_ledger_scan", 0.0) / (first["seconds"] * 1000.0))
        row["latency_attribution"] = {
            "sql_execute_ms_total": round(sql_ms, 3),
            "stock_closing_balance_execute_ms": round(group_ms.get("stock_closing_balance_rows", 0.0), 3),
            "stock_ledger_execute_ms": round(group_ms.get("stock_ledger_scan", 0.0), 3),
            "closing_plus_stock_ledger_execute_ms": round(target_ms, 3),
            "closing_plus_stock_ledger_share_of_core_latency": round(share, 6),
            "python_row_processing_and_report_overhead_seconds": round(max(0.0, first["seconds"] - sql_ms / 1000.0), 6),
        }

    min_target_share = min(target_shares) if target_shares else 0.0
    max_target_share = max(target_shares) if target_shares else 0.0
    return {
        "case_count": len(cases),
        "first_latency_min_seconds": min(first_seconds),
        "first_latency_median_seconds": sorted(first_seconds)[len(first_seconds) // 2],
        "first_latency_max_seconds": max(first_seconds),
        "slowest_case": max_case["label"],
        "slowest_seconds": max_case["first"]["seconds"],
        "max_first_peak_memory_delta_bytes": max(memory_deltas),
        "max_first_peak_memory_delta_mib": round(max(memory_deltas) / (1024 * 1024), 3),
        "closing_plus_stock_ledger_latency_share_min": round(min_target_share, 6),
        "closing_plus_stock_ledger_latency_share_max": round(max_target_share, 6),
        "ignore_closing_stock_ledger_latency_share_max": round(max(ignore_sle_shares) if ignore_sle_shares else 0.0, 6),
        "materiality_gate": {
            "decision": "pass" if max_target_share >= 0.15 else "fail",
            "criterion": "closing-balance and stock-ledger row retrieval alone must account for at least 15% of core report latency or project at least a 10% gain",
            "measured_target_latency_share_max": round(max_target_share, 6),
        },
        "warehouses": scalar_values(cases, "warehouse"),
        "windows": scalar_values(cases, "window"),
        "closing_modes": scalar_values(cases, "closing_mode"),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--name", default="khitmee-w3-sb-private")
    parser.add_argument("--network", default=None)
    parser.add_argument("--sites-volume", default=None)
    parser.add_argument("--apps-path", default="/srv/khitmee-perf/apps/khitmee_ops")
    parser.add_argument("--image", default="frappe/erpnext:v16.60.0")
    parser.add_argument("--site", default="bench-loadtest.localhost")
    parser.add_argument("--probe-memory", default="768m")
    parser.add_argument("--timeout", type=int, default=240)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--commit", default=None)
    parser.add_argument("--only", action="append", default=None)
    args = parser.parse_args()
    args.network = args.network or f"{args.name}-net"
    args.sites_volume = args.sites_volume or f"{args.name}-sites"

    selected = build_cases()
    if args.only:
        wanted = set(args.only)
        selected = [case for case in selected if case["label"] in wanted or case["warehouse"] in wanted or case["window"] in wanted]
    if not selected:
        raise RuntimeError("no cases selected")

    started = time.time()
    rows = []
    for case in selected:
        print(f"probe {case['sequence']}/{len(build_cases())}: {case['label']}", flush=True)
        rows.append(run_container_case(args, case))

    payload = {
        "schema": "khitmee-edge-wave3-stock-balance-bottleneck-v1",
        "measured_at_unix": started,
        "commit": args.commit,
        "target": "ERPNext Python Stock Balance query report",
        "method": {
            "isolation": "one fresh throwaway Frappe container per case against the private read-only fixture; sequential execution",
            "network": args.network,
            "sites_volume": args.sites_volume,
            "image": args.image,
            "memory_cap": args.probe_memory,
            "latency_scope": "frappe.desk.query_report.run core call, excluding process/container startup; serialization measured separately",
            "memory_scope": "per-process VmHWM increase from post-connect baseline to after the first report",
        },
        "summary": summarize(rows),
        "cases": rows,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")
    print(f"wrote {args.output}")


if __name__ == "__main__":
    main()
