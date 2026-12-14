#!/usr/bin/env python3
"""Rank manager query-report shapes through one Khitmee Edge endpoint."""

from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path
from typing import Any

import report_delivery_probe as delivery

COMPANY = delivery.COMPANY
DATE_TO = delivery.DATE_TO
DATE_1D = delivery.DATE_1D
DATE_30D = delivery.DATE_30D_FROM
DATE_1Y = delivery.DATE_1Y_FROM
START_2M_FROM = "2025-11-26"
START_2M_TO = "2025-12-31"
YTD_FROM = "2026-01-01"
SHOP1 = delivery.SHOP1


def gp_shape(
    group_by: str,
    from_date: str,
    returned: int,
    *,
    to_date: str = DATE_TO,
    extra: dict[str, Any] | None = None,
) -> dict[str, Any]:
    filters: dict[str, Any] = {
        "company": COMPANY,
        "from_date": from_date,
        "to_date": to_date,
        "group_by": group_by,
        "include_returned_invoices": returned,
    }
    if extra:
        filters.update(extra)
    return {"kind": "query_report", "report_name": "Fast Gross Profit", "filters": filters}


def sb_shape(
    label_from: str,
    *,
    warehouse: str | None,
    ignore_closing: bool,
    to_date: str = DATE_TO,
) -> dict[str, Any]:
    filters: dict[str, Any] = {
        "company": COMPANY,
        "from_date": label_from,
        "to_date": to_date,
    }
    if warehouse:
        filters["warehouse"] = warehouse
    if ignore_closing:
        filters["ignore_closing_balance"] = 1
    return {"kind": "query_report", "report_name": "Stock Balance", "filters": filters}


def tail_workloads() -> dict[str, dict[str, Any]]:
    workloads: dict[str, dict[str, Any]] = {}
    windows = (
        ("30d", DATE_30D, DATE_TO),
        ("start_2m", START_2M_FROM, START_2M_TO),
        ("1y", DATE_1Y, DATE_TO),
    )
    for window, from_date, to_date in windows:
        for group_by in ("Warehouse", "Monthly"):
            for returned in (0, 1):
                key = f"gp_{group_by.lower()}_{window}_ret{returned}"
                workloads[key] = gp_shape(group_by, from_date, returned, to_date=to_date)

    for window, from_date, to_date in windows:
        for returned in (0, 1):
            key = f"gp_invoice_{window}_page1_ret{returned}"
            workloads[key] = gp_shape(
                "Invoice",
                from_date,
                returned,
                to_date=to_date,
                extra={"invoice_page": 1},
            )

    for window, from_date in (("1d", DATE_1D), ("30d", DATE_30D)):
        for returned in (0, 1):
            key = f"gp_invoice_{window}_shop1_full_ret{returned}"
            workloads[key] = gp_shape(
                "Invoice",
                from_date,
                returned,
                extra={"warehouse": SHOP1},
            )

    for window, from_date in (("1d", DATE_1D), ("30d", DATE_30D)):
        for returned in (0, 1):
            key = f"gp_item_{window}_shop1_ret{returned}"
            workloads[key] = gp_shape(
                "Item Code",
                from_date,
                returned,
                extra={"warehouse": SHOP1},
            )

    stock_shapes = (
        ("sb_1d_shop1_closing", DATE_1D, SHOP1, False),
        ("sb_1d_shop1_ignore_closing", DATE_1D, SHOP1, True),
        ("sb_30d_shop1_closing", DATE_30D, SHOP1, False),
        ("sb_30d_shop1_ignore_closing", DATE_30D, SHOP1, True),
        ("sb_ytd_all_closing", YTD_FROM, None, False),
        ("sb_ytd_all_ignore_closing", YTD_FROM, None, True),
    )
    for key, from_date, warehouse, ignore_closing in stock_shapes:
        workloads[key] = sb_shape(from_date, warehouse=warehouse, ignore_closing=ignore_closing)
    return workloads


def selected_workloads(all_workloads: dict[str, dict[str, Any]], selector: str) -> list[str]:
    if selector == "all":
        return list(all_workloads)
    names = [part.strip() for part in selector.split(",") if part.strip()]
    missing = [name for name in names if name not in all_workloads]
    if missing:
        raise RuntimeError(f"unknown workloads: {','.join(missing)}")
    return names


def summarize_rows(rows: list[dict[str, Any]]) -> dict[str, Any]:
    return {
        "total_ms": delivery.summarize(rows, "total_ms"),
        "ttfb_ms": delivery.summarize(rows, "ttfb_ms"),
        "transfer_after_first_byte_ms": {
            "median": delivery.median([row["total_ms"] - row["ttfb_ms"] for row in rows]),
        },
        "payload_bytes": delivery.summarize(rows, "payload_bytes"),
        "wire_bytes": delivery.summarize(rows, "wire_bytes"),
        "edge_handler_ms": delivery.summarize(rows, "edge_handler_ms"),
        "statuses": sorted({row["status"] for row in rows}),
        "handlers": sorted({str(row.get("edge_handler_header") or "") for row in rows}),
        "edge_log_handlers": sorted({str(row.get("edge_handled_by") or "") for row in rows}),
        "fallback_reasons": sorted({str(row.get("fallback_reason") or "") for row in rows if row.get("fallback_reason")}),
        "rows": sorted({row.get("rows") for row in rows}),
        "sha256": sorted({str(row.get("sha256")) for row in rows}),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--env-file", type=Path, required=True)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--user", default="Administrator")
    parser.add_argument("--samples", type=int, default=3)
    parser.add_argument("--warmups", type=int, default=1)
    parser.add_argument("--workloads", default="all")
    parser.add_argument("--edge-container", required=True)
    parser.add_argument("--timeout", type=float, default=240.0)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--label", required=True)
    args = parser.parse_args()

    if args.samples < 1:
        raise SystemExit("--samples must be positive")

    env = delivery.parse_env_file(args.env_file)
    password = env.get("ADMIN_PASSWORD", "")
    if not password:
        raise SystemExit("missing ADMIN_PASSWORD")

    workloads = tail_workloads()
    names = selected_workloads(workloads, args.workloads)
    started_epoch = int(time.time())
    client = delivery.ProbeHttp(args.base_url, timeout=args.timeout)
    cookie, csrf, bootstrap = delivery.login_and_csrf(client, args.user, password)

    samples: list[dict[str, Any]] = []
    for warmup in range(args.warmups):
        for name in names:
            delivery.measure_query_report(
                client,
                cookie,
                csrf,
                workloads[name],
                f"{args.label}-{name}-w{warmup}",
                "gzip",
            )
    for sample_index in range(args.samples):
        for name in names:
            request_id = f"{args.label}-{name}-s{sample_index}"
            row = delivery.measure_query_report(
                client,
                cookie,
                csrf,
                workloads[name],
                request_id,
                "gzip",
            )
            row["workload"] = name
            row["sample_index"] = sample_index
            row["filters"] = workloads[name]["filters"]
            row["report_name"] = workloads[name]["report_name"]
            row["edge_handler_header"] = row["headers"].get("x-khitmee-edge-handler", "")
            row["fallback_reason"] = row["headers"].get("x-khitmee-edge-fallback-reason", "")
            samples.append(row)
            print(
                f"{name} s{sample_index}: {row['total_ms']:.1f}ms status={row['status']} "
                f"handler={row['edge_handler_header'] or '-'} rows={row.get('rows')}",
                flush=True,
            )
    client.close()

    logs = delivery.collect_logs("", args.edge_container, started_epoch)
    correlations = delivery.correlate_logs(samples, logs)
    grouped: dict[str, list[dict[str, Any]]] = {}
    for row in samples:
        edge = (correlations.get(row["request_id"]) or {}).get("edge") or {}
        row["edge_handler_ms"] = float(edge.get("duration_ms") or 0.0)
        row["edge_handled_by"] = edge.get("handled_by") or ""
        if edge.get("fallback_reason"):
            row["fallback_reason"] = edge.get("fallback_reason")
        grouped.setdefault(str(row["workload"]), []).append(row)

    summary = {name: summarize_rows(rows) for name, rows in grouped.items()}
    ranked = sorted(
        (
            {
                "workload": name,
                "median_total_ms": (values["total_ms"].get("median") or 0.0),
                "median_edge_handler_ms": (values["edge_handler_ms"].get("median") or 0.0),
                "handlers": values["handlers"],
                "fallback_reasons": values["fallback_reasons"],
                "rows": values["rows"],
            }
            for name, values in summary.items()
        ),
        key=lambda row: row["median_total_ms"],
        reverse=True,
    )

    payload = {
        "schema": "edge-wave3-report-tail-probe-v1",
        "label": args.label,
        "started_epoch": started_epoch,
        "base_url": args.base_url,
        "samples_per_workload": args.samples,
        "warmups_per_workload": args.warmups,
        "bootstrap": bootstrap,
        "workloads": {name: workloads[name] for name in names},
        "samples": samples,
        "summary": summary,
        "ranked": ranked,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")
    print(json.dumps({"out": str(args.out), "ranked": ranked[:12]}, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
