"""Replay mixed seasonal stock events from a single opening state."""

import argparse
import json
import subprocess
from collections import Counter, defaultdict
from pathlib import Path

from compare_seasonal_cash_sales import debit_credit, layers, read_json
from compare_seasonal_valuation import STOCK_NANOS_PER_UNIT, exact_integer
from compare_stock_cash_sales import journal_key, round_trip


def inventory_journal(rows):
    accounts = {
        "Stock Adjustment - KMD": "stock_adjustment",
        "Stock Received But Not Billed - KMD": "received_not_billed",
    }
    result = []
    for row in rows:
        account = row["account"]
        if account.startswith("Stock - "):
            mapped = {"kind": "stock", "warehouse": account.removeprefix("Stock - ")}
        elif (
            account == "Creditors - KMD"
            and row["party_type"] == "Supplier"
            and row["party"]
        ):
            mapped = {"kind": "payable", "supplier": row["party"]}
        else:
            mapped = {"kind": accounts[account]}
        result.append(
            {
                "account": mapped,
                "debit_cents": exact_integer(row["debit"], 100),
                "credit_cents": exact_integer(row["credit"], 100),
            }
        )
    return result


def inventory_journal_key(row):
    return (
        json.dumps(row["account"], sort_keys=True),
        row["debit_cents"],
        row["credit_cents"],
    )


def compare_movement(row):
    return {
        "item_code": row["item_code"],
        "qty_delta": exact_integer(row["actual_qty"]),
        "qty_after": exact_integer(row["qty_after_transaction"]),
        "value_after_nanos": exact_integer(row["stock_value"], STOCK_NANOS_PER_UNIT),
        "value_delta_nanos": exact_integer(
            row["stock_value_difference"], STOCK_NANOS_PER_UNIT
        ),
        "layers_after": layers(row["stock_queue"]),
    }


def capture_inputs(replay):
    stock = replay / "stock"
    plan = read_json(replay / "native-plan.json")
    evidence = read_json(stock / "native-financial-comparison.json")
    stock_rows = read_json(stock / "seasonal-stock-openings.json")
    if not (
        evidence["passed"]
        and evidence["difference_count"] == 0
        and evidence["ledger_order_matches"]
        and evidence["voucher_numbers_match"]
        and evidence["whole_run_bins_match"]
        and evidence["operations"] == len(plan["operations"])
    ):
        raise ValueError("Native mixed replay evidence is incomplete")
    opening = defaultdict(dict)
    rates = {}
    catalog = defaultdict(set)
    for op in plan["operations"]:
        cid = op["client_voucher_id"]
        kind = op["type"]
        if kind == "purchase_invoice":
            if cid in stock_rows:
                raise ValueError("Received unexpected stock for a purchase invoice")
            continue
        for row in stock_rows[cid]:
            item = row["item_code"]
            warehouse = row["warehouse"]
            catalog[warehouse].add(op["actor_user"])
            if kind == "sale":
                rate = exact_integer(row["rate"], 100)
                if rates.setdefault(item, rate) != rate:
                    raise ValueError(
                        "Expected a fixed selling rate per item across the seasonal fixture"
                    )
            if item not in opening[warehouse]:
                queue = layers(row["opening_queue"])
                if sum(layer["qty"] for layer in queue) != exact_integer(
                    row["opening_qty"]
                ):
                    raise ValueError(
                        f"Mismatched opening quantity and FIFO queue for {item}"
                    )
                opening[warehouse][item] = {
                    "item_code": item,
                    "layers": queue,
                    "stock_value_nanos": exact_integer(
                        row["opening_value"], STOCK_NANOS_PER_UNIT
                    ),
                }
    for items in opening.values():
        for item, value in items.items():
            # Stock-only items are never priced by the posting kernel in this replay.
            value["rate_cents"] = rates.get(item, 1)
    return plan["operations"], stock_rows, opening, catalog


def prepare(op, rows, receipts):
    kind = op["type"]
    data = {
        "actor": op["actor_user"],
        "client_id": op["client_voucher_id"],
        "warehouse": op["warehouse"],
    }
    lines = [
        {"item_code": row["item_code"], "qty": exact_integer(row["qty"])}
        for row in op["input"]["items"]
    ]
    ordered = [(line["item_code"], line["qty"]) for line in lines]
    if kind == "sale":
        if [(r["item_code"], -r["actual_qty"]) for r in rows] != ordered:
            raise ValueError("Mismatched sale ledger line order")
        data.update(customer=op["input"]["customer"], lines=lines)
        return {"type": "sale", "data": data}, {
            "stock": [compare_movement(row) for row in rows]
        }
    if kind in {"purchase_receipt", "purchase_invoice"}:
        for line, value in zip(lines, op["input"]["items"], strict=True):
            line["incoming_rate_cents"] = exact_integer(value["rate"], 100)
        supplier = op["supplier"]
        if kind == "purchase_invoice":
            receipt = op["receipt_client_id"]
            data["operation"] = {
                "kind": "bill",
                "supplier": supplier,
                "receipt_actor": receipts[receipt],
                "receipt_client_id": receipt,
                "lines": lines,
            }
        else:
            if [(r["item_code"], r["actual_qty"]) for r in rows] != ordered:
                raise ValueError("Mismatched purchase receipt ledger line order")
            data["operation"] = {
                "kind": "receive",
                "supplier": supplier,
                "lines": lines,
            }
        return {"type": "inventory", "data": data}, {
            "withdrawn": [],
            "received": [compare_movement(row) for row in rows],
        }
    if kind == "transfer":
        source = op["warehouse"]
        target = op["target_warehouse"]
        outward = [row for row in rows if row["warehouse"] == source]
        inward = [row for row in rows if row["warehouse"] == target]
        if (
            len(outward) + len(inward) != len(rows)
            or [(r["item_code"], -r["actual_qty"]) for r in outward] != ordered
            or [(r["item_code"], r["actual_qty"]) for r in inward] != ordered
        ):
            raise ValueError("Mismatched transfer ledger line order")
        data["warehouse"] = target
        data["operation"] = {"kind": "transfer", "source": source, "lines": lines}
        return {"type": "inventory", "data": data}, {
            "withdrawn": [compare_movement(row) for row in outward],
            "received": [compare_movement(row) for row in inward],
        }
    raise ValueError(f"Unsupported stock operation {kind}")


def compare(replay, kernel):
    operations, stock_rows, opening, actors = capture_inputs(replay)
    snapshots = read_json(replay / "candidate-snapshots.json")
    receipts = {
        op["client_voucher_id"]: op["actor_user"]
        for op in operations
        if op["type"] == "purchase_receipt"
    }
    counts = Counter()
    examples = []
    with subprocess.Popen(
        kernel, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as run:
        try:
            for warehouse, items in opening.items():
                seeded, _ = round_trip(
                    run,
                    {
                        "type": "seed",
                        "data": {
                            "warehouse": warehouse,
                            "actors": sorted(actors[warehouse]),
                            "items": list(items.values()),
                        },
                    },
                )
                if seeded != {"type": "seeded"}:
                    raise ValueError(f"Failed to seed {warehouse}")
            for op in operations:
                cid = op["client_voucher_id"]
                kind = op["type"]
                command, expected = prepare(op, stock_rows.get(cid, []), receipts)
                result, _ = round_trip(run, command)
                comparison = result.get("data")
                expected_type = "committed" if kind == "sale" else "inventory_committed"
                if result["type"] != expected_type:
                    raise ValueError(f"{cid} failed to commit stock: {result}")
                counts[kind] += 1
                counts["movements"] += sum(len(rows) for rows in expected.values())
                for side, rows in expected.items():
                    for want, got in zip(rows, comparison[side], strict=True):
                        mismatch = sorted(
                            field for field in want if want[field] != got[field]
                        )
                        if mismatch:
                            counts["different_movements"] += 1
                            counts.update(f"{kind}.{field}" for field in mismatch)
                            if len(examples) < 6:
                                examples.append(
                                    {
                                        "voucher": cid,
                                        "item_code": want["item_code"],
                                        "movement": side,
                                        "fields": mismatch,
                                        "expected": {
                                            field: want[field] for field in mismatch
                                        },
                                        "actual": {
                                            field: got[field] for field in mismatch
                                        },
                                    }
                                )
                source = snapshots[cid]["snapshot"]
                if kind == "sale":
                    expected_journal = [
                        debit_credit(row, op["warehouse"]) for row in source["gl"]
                    ]
                    key = journal_key
                else:
                    expected_journal = inventory_journal(source["gl"])
                    key = inventory_journal_key
                counts["journal_rows"] += len(expected_journal)
                if sorted(comparison["journal"], key=key) != sorted(
                    expected_journal, key=key
                ):
                    counts["different_journals"] += 1
                    if len(examples) < 6:
                        examples.append(
                            {
                                "voucher": cid,
                                "expected": expected_journal,
                                "actual": comparison["journal"],
                            }
                        )
                if kind == "purchase_invoice":
                    linked = all(
                        row["purchase_receipt"] == op["receipt_client_id"]
                        for row in source["items"]
                    )
                    if not linked or comparison["purchase_link"] != {
                        "receipt_actor": receipts[op["receipt_client_id"]],
                        "receipt_client_id": op["receipt_client_id"],
                    }:
                        raise ValueError(
                            f"Stock purchase invoice {cid} was linked to a different receipt"
                        )
                    counts["receipt_links_compared"] += 1
        finally:
            run.stdin.close()
        if run.wait(timeout=20):
            raise RuntimeError("Kernel exited unsuccessfully")
    return {
        "scope": "mixed seasonal stock, journal account amounts and purchase links with one initialization per warehouse and item",
        "different_movements": 0,
        "different_journals": 0,
        **counts,
        "examples": examples,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("replay", type=Path)
    parser.add_argument("kernel", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.kernel:
        parser.error("supply the kernel command and a fresh database path")
    report = compare(args.replay, args.kernel)
    print(json.dumps(report, indent=2))
    raise SystemExit(
        bool(report["different_movements"] or report["different_journals"])
    )
