#!/usr/bin/env python3
"""Rollback-only probe for ERPNext Material Transfer adjustment-row ordering."""

from __future__ import annotations

import argparse
import json
import statistics
import sys
import time
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import perf_parity


def median(values: list[float]) -> float | None:
    return statistics.median(values) if values else None


def qrows(frappe, sql: str, values: tuple[Any, ...] = ()) -> list[dict[str, Any]]:
    return frappe.db.sql(sql, values, as_dict=True)


def seed_list(spec: str) -> list[int]:
    if "-" in spec:
        start, end = [int(x) for x in spec.split("-", 1)]
        return list(range(start, end + 1))
    return [int(x) for x in spec.split(",") if x.strip()]


def run_probe(args: argparse.Namespace) -> dict[str, Any]:
    frappe, site = perf_parity.connect_frappe(args.site)
    from khitmee_ops.api import vouchers as vouchers_mod
    from khitmee_ops.api.payloads import idempotency_key

    source = perf_parity.resolve_warehouse(frappe, args.source)
    target = perf_parity.resolve_warehouse(frappe, args.target)
    company = perf_parity.company_for_warehouse(frappe, source)
    before_counts = perf_parity.persisted_table_counts(frappe)
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())

    index_rows = qrows(frappe, "SHOW INDEX FROM `tabStock Ledger Entry`")
    indexes: dict[str, list[str]] = {}
    for row in index_rows:
        indexes.setdefault(str(row.get("Key_name")), []).append(str(row.get("Column_name")))

    account_rows = qrows(
        frappe,
        "SELECT `name`, `account`, `company` FROM `tabWarehouse` WHERE `name` IN (%s, %s)",
        (source, target),
    )
    company_defaults = qrows(
        frappe,
        "SELECT `name`, `default_inventory_account`, `stock_adjustment_account`, `default_expense_account` FROM `tabCompany` WHERE `name` = %s",
        (company,),
    )

    cases: list[dict[str, Any]] = []
    seeds = seed_list(args.seeds)
    line_counts = [int(x) for x in args.line_counts.split(",") if x.strip()]
    for line_count in line_counts:
        for seed in seeds:
            for repeat in range(args.repeats):
                transfer_items = perf_parity.choose_sale_inputs(
                    frappe, source, seed + 200, lines=line_count, override=False
                )["items"]
                transfer_inputs = {"source": source, "target": target, "items": transfer_items}
                client_id = f"probe-transfer-adjustment-{seed}-{line_count}L-r{repeat}"
                frappe.db.rollback()
                perf_parity.clear_document_cache(frappe)
                t0 = time.monotonic()
                error = None
                payload = None
                try:
                    payload = perf_parity.build_new_transfer(frappe, vouchers_mod, transfer_inputs, client_id)()
                except Exception as exc:  # evidence must record fixture/validation failures, not hide them
                    error = f"{type(exc).__name__}: {exc}"
                submit_ms = (time.monotonic() - t0) * 1000.0
                if error or not payload:
                    frappe.db.rollback()
                    perf_parity.clear_document_cache(frappe)
                    cases.append({
                        "seed": seed,
                        "repeat": repeat,
                        "line_count": line_count,
                        "error": error,
                        "submit_ms": submit_ms,
                    })
                    continue

                voucher_no = payload["voucher_no"]
                detail_rows = qrows(
                    frappe,
                    "SELECT `name`, `idx`, `item_code` FROM `tabStock Entry Detail` WHERE `parent` = %s ORDER BY `idx` ASC",
                    (voucher_no,),
                )
                # This intentionally reproduces StockController.get_stock_ledger_details:
                # same filters and selected ordering contract, namely no ORDER BY.
                sle_rows = qrows(
                    frappe,
                    "SELECT `name`, `warehouse`, `stock_value_difference`, `valuation_rate`, "
                    "`voucher_detail_no`, `item_code`, `posting_date`, `posting_time`, `actual_qty`, "
                    "`qty_after_transaction`, `project`, `creation` "
                    "FROM `tabStock Ledger Entry` WHERE `voucher_type` = 'Stock Entry' "
                    "AND `voucher_no` = %s AND `is_cancelled` = 0",
                    (voucher_no,),
                )
                gl_rows = qrows(
                    frappe,
                    "SELECT `account`, `against`, `debit`, `credit`, `cost_center` "
                    "FROM `tabGL Entry` WHERE `voucher_type` = 'Stock Entry' AND `voucher_no` = %s",
                    (voucher_no,),
                )
                explain_rows = []
                if not cases or line_count != cases[-1].get("line_count"):
                    explain_rows = qrows(
                        frappe,
                        "EXPLAIN SELECT `name`, `warehouse`, `stock_value_difference`, `valuation_rate`, "
                        "`voucher_detail_no`, `item_code`, `posting_date`, `posting_time`, `actual_qty`, "
                        "`qty_after_transaction`, `project` "
                        "FROM `tabStock Ledger Entry` WHERE `voucher_type` = 'Stock Entry' "
                        "AND `voucher_no` = %s AND `is_cancelled` = 0",
                        (voucher_no,),
                    )

                by_detail: dict[str, list[dict[str, Any]]] = {}
                for row in sle_rows:
                    by_detail.setdefault(str(row["voucher_detail_no"]), []).append(row)
                first_detail = str(detail_rows[0]["name"]) if detail_rows else ""
                first_legs = by_detail.get(first_detail, [])
                first_leg = first_legs[0] if first_legs else {}
                first_names = [str(row["name"]) for row in first_legs]
                first_warehouses = [str(row["warehouse"]) for row in first_legs]
                first_qty_signs = ["out" if float(row["actual_qty"]) < 0 else "in" for row in first_legs]
                min_name_first = bool(first_names and first_leg.get("name") == min(first_names))
                max_name_first = bool(first_names and first_leg.get("name") == max(first_names))
                adjustment_rows = [
                    {
                        "account": str(row.get("account")),
                        "against": str(row.get("against")),
                        "debit": str(row.get("debit")),
                        "credit": str(row.get("credit")),
                    }
                    for row in gl_rows
                    if "Stock Adjustment" in str(row.get("account"))
                ]
                gl_accounts = [str(row.get("account")) for row in gl_rows]
                idem = idempotency_key("transfer", client_id, user=frappe.session.user)
                cases.append({
                    "seed": seed,
                    "repeat": repeat,
                    "line_count": line_count,
                    "client_voucher_id": client_id,
                    "idempotency_key_sha256": idem,
                    "voucher_no_series": voucher_no.rsplit("-", 1)[0],
                    "submit_ms": submit_ms,
                    "first_detail_idx": detail_rows[0].get("idx") if detail_rows else None,
                    "first_detail_item": detail_rows[0].get("item_code") if detail_rows else None,
                    "first_leg_warehouses_unordered": first_warehouses,
                    "first_leg_names_unordered": first_names,
                    "first_leg_qty_signs_unordered": first_qty_signs,
                    "first_leg_min_hash_name_first": min_name_first,
                    "first_leg_max_hash_name_first": max_name_first,
                    "first_leg_is_source": bool(first_leg and first_leg.get("warehouse") == source),
                    "first_leg_is_target": bool(first_leg and first_leg.get("warehouse") == target),
                    "gl_row_count": len(gl_rows),
                    "gl_accounts": gl_accounts,
                    "adjustment_rows": adjustment_rows,
                    "adjustment_present": bool(adjustment_rows),
                    "adjustment_against": adjustment_rows[0]["against"] if adjustment_rows else None,
                    "explain": explain_rows,
                })
                frappe.db.rollback()
                perf_parity.clear_document_cache(frappe)

    after_counts = perf_parity.persisted_table_counts(frappe)
    count_delta = {k: after_counts.get(k, 0) - before_counts.get(k, 0) for k in sorted(set(before_counts) | set(after_counts))}

    grouped: dict[str, dict[str, Any]] = {}
    for line_count in line_counts:
        rows = [c for c in cases if c.get("line_count") == line_count and not c.get("error")]
        adjustments = [c for c in rows if c.get("adjustment_present")]
        against_values = [str(c.get("adjustment_against")) for c in adjustments]
        source_first = sum(1 for c in rows if c.get("first_leg_is_source"))
        target_first = sum(1 for c in rows if c.get("first_leg_is_target"))
        min_first = sum(1 for c in rows if c.get("first_leg_min_hash_name_first"))
        max_first = sum(1 for c in rows if c.get("first_leg_max_hash_name_first"))
        lat = [float(c["submit_ms"]) for c in rows]
        grouped[str(line_count)] = {
            "n": len(rows),
            "errors": len([c for c in cases if c.get("line_count") == line_count and c.get("error")]),
            "submit_ms_median": median(lat),
            "submit_ms_min": min(lat) if lat else None,
            "submit_ms_max": max(lat) if lat else None,
            "adjustment_present": len(adjustments),
            "adjustment_absent": len(rows) - len(adjustments),
            "adjustment_frequency": (len(adjustments) / len(rows)) if rows else None,
            "against_counts": {v: against_values.count(v) for v in sorted(set(against_values))},
            "first_leg_source_count": source_first,
            "first_leg_target_count": target_first,
            "first_leg_min_hash_name_first_count": min_first,
            "first_leg_max_hash_name_first_count": max_first,
        }

    result = {
        "schema": "edge-wave2-transfer-adjustment-probe-v1",
        "started_utc": started,
        "site": site,
        "company": company,
        "source": source,
        "target": target,
        "warehouse_rows": account_rows,
        "company_defaults": company_defaults,
        "stock_ledger_indexes": indexes,
        "cases": cases,
        "groups_by_line_count": grouped,
        "persisted_table_count_delta": count_delta,
        "persisted_writes": sum(max(0, int(v)) for v in count_delta.values()),
    }
    frappe.destroy()
    return result


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--site", default="bench-loadtest.localhost")
    parser.add_argument("--source", default="Dist Hub 1")
    parser.add_argument("--target", default="Shop 2")
    parser.add_argument("--seeds", default="42-61")
    parser.add_argument("--line-counts", default="3,20,50")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--json-out", default="")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    result = run_probe(args)
    text = json.dumps(result, indent=2, sort_keys=True)
    if args.json_out:
        Path(args.json_out).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
