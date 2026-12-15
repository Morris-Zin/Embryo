#!/usr/bin/env python3
"""Audit SLE chain consistency vs tabBin using server-side window functions.

Read-only. Reports only mismatches:
- chain_breaks: rows where qty_after_transaction != prev qty_after_transaction + actual_qty
  in ERPNext repost order (posting_datetime, creation)
- bin_mismatches: pairs where tabBin.actual_qty != latest chain qty_after_transaction
Usage inside the private WSL harness host:
  python3 audit_chain_consistency.py <user> <password> <database> [out.json]
Requires the docker container name to be passed as env W5_DB_CONTAINER (default khitmee-w5-ceiling-db-1).
"""
import json
import os
import subprocess
import sys

CONTAINER = os.environ.get("W5_DB_CONTAINER", "khitmee-w5-ceiling-db-1")

CHAIN_BREAK_SQL = (
    "SELECT COUNT(*) FROM ("
    "SELECT qty_after_transaction, actual_qty, "
    "LAG(qty_after_transaction) OVER (PARTITION BY item_code, warehouse ORDER BY posting_datetime, creation) AS prev_q "
    "FROM `tabStock Ledger Entry` WHERE is_cancelled = 0) t "
    "WHERE prev_q IS NOT NULL AND qty_after_transaction <> prev_q + actual_qty"
)
CHAIN_BREAK_SAMPLE_SQL = (
    "SELECT item_code, warehouse, name, voucher_type, voucher_no, CAST(prev_q AS DECIMAL(22,6)), CAST(actual_qty AS DECIMAL(22,6)), CAST(qty_after_transaction AS DECIMAL(22,6)) FROM ("
    "SELECT item_code, warehouse, name, voucher_type, voucher_no, qty_after_transaction, actual_qty, "
    "LAG(qty_after_transaction) OVER (PARTITION BY item_code, warehouse ORDER BY posting_datetime, creation) AS prev_q "
    "FROM `tabStock Ledger Entry` WHERE is_cancelled = 0) t "
    "WHERE prev_q IS NOT NULL AND qty_after_transaction <> prev_q + actual_qty LIMIT 200"
)
BIN_MISMATCH_SQL = (
    "SELECT COUNT(*) FROM `tabBin` b JOIN ("
    "SELECT item_code, warehouse, qty_after_transaction, "
    "ROW_NUMBER() OVER (PARTITION BY item_code, warehouse ORDER BY posting_datetime DESC, creation DESC) AS rn "
    "FROM `tabStock Ledger Entry` WHERE is_cancelled = 0) t "
    "ON t.item_code = b.item_code AND t.warehouse = b.warehouse AND t.rn = 1 "
    "WHERE b.actual_qty <> t.qty_after_transaction"
)
BIN_MISMATCH_SAMPLE_SQL = (
    "SELECT b.item_code, b.warehouse, CAST(b.actual_qty AS DECIMAL(22,6)), CAST(t.qty_after_transaction AS DECIMAL(22,6)) FROM `tabBin` b JOIN ("
    "SELECT item_code, warehouse, qty_after_transaction, "
    "ROW_NUMBER() OVER (PARTITION BY item_code, warehouse ORDER BY posting_datetime DESC, creation DESC) AS rn "
    "FROM `tabStock Ledger Entry` WHERE is_cancelled = 0) t "
    "ON t.item_code = b.item_code AND t.warehouse = b.warehouse AND t.rn = 1 "
    "WHERE b.actual_qty <> t.qty_after_transaction LIMIT 200"
)
COUNT_SQL = "SELECT (SELECT COUNT(*) FROM `tabStock Ledger Entry` WHERE is_cancelled = 0), (SELECT COUNT(*) FROM `tabBin`)"


def mysql(user, password, db, query):
    out = subprocess.run(
        ["docker", "exec", CONTAINER, "mariadb", "-u", user, f"-p{password}", db,
         "--batch", "--raw", "--silent", "-e", query],
        capture_output=True, text=True, timeout=600,
    )
    if out.returncode != 0:
        raise RuntimeError(f"mysql rc={out.returncode}: {out.stderr[:400]}")
    return [ln.split("	") for ln in out.stdout.splitlines() if ln.strip()]


def main():
    user, password, db = sys.argv[1], sys.argv[2], sys.argv[3]
    out_path = sys.argv[4] if len(sys.argv) > 4 else None
    counts = mysql(user, password, db, COUNT_SQL)[0]
    breaks_n = int(mysql(user, password, db, CHAIN_BREAK_SQL)[0][0])
    mism_n = int(mysql(user, password, db, BIN_MISMATCH_SQL)[0][0])
    breaks = mysql(user, password, db, CHAIN_BREAK_SAMPLE_SQL) if breaks_n else []
    mism = mysql(user, password, db, BIN_MISMATCH_SAMPLE_SQL) if mism_n else []
    result = {
        "sle_rows": int(counts[0]),
        "bin_rows": int(counts[1]),
        "chain_break_count": breaks_n,
        "bin_mismatch_count": mism_n,
        "chain_breaks": [
            {"item": r[0], "warehouse": r[1], "sle": r[2], "voucher": f"{r[3]}/{r[4]}",
             "prev_qty_after": r[5], "actual_qty": r[6], "qty_after": r[7]}
            for r in breaks
        ],
        "bin_mismatches": [
            {"item": r[0], "warehouse": r[1], "bin_actual_qty": r[2], "chain_qty_after": r[3]}
            for r in mism
        ],
    }
    text = json.dumps(result, indent=1)
    if out_path:
        with open(out_path, "w", encoding="utf-8") as fh:
            fh.write(text + "\n")
    print(text[:4000])


if __name__ == "__main__":
    main()
