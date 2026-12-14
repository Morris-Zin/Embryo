#!/usr/bin/env python3
"""Controlled-name causality probe for ERPNext Material Transfer GL counterpart selection."""

from __future__ import annotations

import argparse
import json
import sys
import time
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import perf_parity


def qrows(frappe, sql: str, values: tuple[Any, ...] = ()) -> list[dict[str, Any]]:
    return frappe.db.sql(sql, values, as_dict=True)


def run_case(
    frappe,
    vouchers_mod,
    transfer_inputs: dict[str, Any],
    source: str,
    target: str,
    line_count: int,
    source_sorts_first: bool,
    iteration: int,
) -> dict[str, Any]:
    from erpnext.stock.doctype.stock_ledger_entry.stock_ledger_entry import StockLedgerEntry

    source_name, target_name = ("aaaaaaaaaa", "zzzzzzzzzz") if source_sorts_first else ("zzzzzzzzzz", "aaaaaaaaaa")
    assigned: list[str] = []
    original_autoname = StockLedgerEntry.autoname

    def controlled_autoname(self):
        idx = len(assigned)
        if idx == 0:
            name = source_name
        elif idx == line_count:
            name = target_name
        else:
            name = f"m{idx:09d}"
        self.name = name
        if self.meta.autoname == "hash":
            self.to_rename = 0
        assigned.append(name)

    frappe.db.rollback()
    perf_parity.clear_document_cache(frappe)
    StockLedgerEntry.autoname = controlled_autoname
    error = None
    payload = None
    t0 = time.monotonic()
    try:
        client_id = f"controlled-transfer-against-{line_count}L-{int(source_sorts_first)}-{iteration}"
        payload = perf_parity.build_new_transfer(frappe, vouchers_mod, transfer_inputs, client_id)()
    except Exception as exc:
        error = f"{type(exc).__name__}: {exc}"
    finally:
        StockLedgerEntry.autoname = original_autoname
    submit_ms = (time.monotonic() - t0) * 1000.0
    if error or not payload:
        frappe.db.rollback()
        perf_parity.clear_document_cache(frappe)
        return {"error": error, "submit_ms": submit_ms, "assigned_names": assigned}

    voucher_no = payload["voucher_no"]
    detail_rows = qrows(
        frappe,
        "SELECT `name`, `idx`, `item_code` FROM `tabStock Entry Detail` WHERE `parent` = %s ORDER BY `idx` ASC",
        (voucher_no,),
    )
    sle_rows = qrows(
        frappe,
        "SELECT `name`, `warehouse`, `voucher_detail_no`, `actual_qty` "
        "FROM `tabStock Ledger Entry` WHERE `voucher_type` = 'Stock Entry' "
        "AND `voucher_no` = %s AND `is_cancelled` = 0",
        (voucher_no,),
    )
    gl_rows = qrows(
        frappe,
        "SELECT `account`, `against`, `debit`, `credit` FROM `tabGL Entry` "
        "WHERE `voucher_type` = 'Stock Entry' AND `voucher_no` = %s",
        (voucher_no,),
    )
    by_detail: dict[str, list[dict[str, Any]]] = {}
    for row in sle_rows:
        by_detail.setdefault(str(row["voucher_detail_no"]), []).append(row)
    first_detail = str(detail_rows[0]["name"]) if detail_rows else ""
    first_legs = by_detail.get(first_detail, [])
    first_leg = first_legs[0] if first_legs else {}
    adjustment_rows = [row for row in gl_rows if "Stock Adjustment" in str(row.get("account"))]
    result = {
        "source_sorts_first": source_sorts_first,
        "iteration": iteration,
        "submit_ms": submit_ms,
        "assigned_names": assigned,
        "first_detail_idx": detail_rows[0].get("idx") if detail_rows else None,
        "first_leg_names_unordered": [str(row["name"]) for row in first_legs],
        "first_leg_warehouses_unordered": [str(row["warehouse"]) for row in first_legs],
        "first_leg_min_hash_name_first": bool(first_legs and first_leg.get("name") == min(str(row["name"]) for row in first_legs)),
        "first_leg_is_source": bool(first_leg and first_leg.get("warehouse") == source),
        "first_leg_is_target": bool(first_leg and first_leg.get("warehouse") == target),
        "adjustment_present": bool(adjustment_rows),
        "adjustment_rows": [
            {"account": str(row["account"]), "against": str(row["against"]), "debit": str(row["debit"]), "credit": str(row["credit"])}
            for row in adjustment_rows
        ],
    }
    if adjustment_rows:
        result["adjustment_against"] = str(adjustment_rows[0]["against"])
    frappe.db.rollback()
    perf_parity.clear_document_cache(frappe)
    return result


def run_probe(args: argparse.Namespace) -> dict[str, Any]:
    frappe, site = perf_parity.connect_frappe(args.site)
    from khitmee_ops.api import vouchers as vouchers_mod

    source = perf_parity.resolve_warehouse(frappe, args.source)
    target = perf_parity.resolve_warehouse(frappe, args.target)
    before_counts = perf_parity.persisted_table_counts(frappe)
    warehouse_rows = qrows(
        frappe,
        "SELECT `name`, `account` FROM `tabWarehouse` WHERE `name` IN (%s, %s)",
        (source, target),
    )
    account_by_warehouse = {str(row["name"]): str(row.get("account") or "") for row in warehouse_rows}
    transfer_items = perf_parity.choose_sale_inputs(frappe, source, args.seed + 200, lines=args.line_count, override=False)["items"]
    transfer_inputs = {"source": source, "target": target, "items": transfer_items}
    cases = []
    for iteration in range(args.iterations):
        for source_sorts_first in (False, True):
            cases.append(
                run_case(frappe, vouchers_mod, transfer_inputs, source, target, args.line_count, source_sorts_first, iteration)
            )
    after_counts = perf_parity.persisted_table_counts(frappe)
    count_delta = {k: after_counts.get(k, 0) - before_counts.get(k, 0) for k in sorted(set(before_counts) | set(after_counts))}
    valid = [case for case in cases if case.get("adjustment_present")]
    result = {
        "schema": "edge-wave2-transfer-adjustment-controlled-v1",
        "site": site,
        "source": source,
        "target": target,
        "warehouse_rows": warehouse_rows,
        "seed": args.seed,
        "line_count": args.line_count,
        "cases": cases,
        "controlled_pair_count": len(valid),
        "min_hash_first_count": sum(1 for case in valid if case.get("first_leg_min_hash_name_first")),
        "against_matches_controlled_order_count": sum(
            1
            for case in valid
            if (case.get("first_leg_is_source") and case.get("adjustment_against") == account_by_warehouse.get(source))
            or (case.get("first_leg_is_target") and case.get("adjustment_against") == account_by_warehouse.get(target))
        ),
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
    parser.add_argument("--seed", type=int, default=43)
    parser.add_argument("--line-count", type=int, default=3)
    parser.add_argument("--iterations", type=int, default=2)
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
