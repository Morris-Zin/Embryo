"""Compare complete cash-sale projections using the exact opening stock of each sale."""

import argparse
import json
import subprocess
from collections import Counter
from decimal import Decimal
from pathlib import Path

from compare_seasonal_valuation import STOCK_NANOS_PER_UNIT, exact_integer
from compare_stock_cash_sales import journal_key, round_trip

ACCOUNT_TYPES = {
    "Cash - KMD": "cash",
    "Debtors - KMD": "receivables",
    "Sales - KMD": "sales",
    "Cost of Goods Sold - KMD": "cost_of_goods_sold",
}


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"), parse_float=Decimal)


def layers(encoded):
    return [
        {
            "qty": exact_integer(quantity),
            "cost": float(cost),
        }
        for quantity, cost in json.loads(encoded, parse_float=Decimal)
        if quantity
    ]


def debit_credit(row, warehouse):
    account = row["account"]
    return {
        "account": "stock"
        if account == f"Stock - {warehouse}"
        else ACCOUNT_TYPES[account],
        "debit_cents": exact_integer(row["debit"], 100),
        "credit_cents": exact_integer(row["credit"], 100),
    }


def compare(replay, kernel, *, project=False):
    stock = replay / "stock"
    plan = read_json(replay / "native-plan.json")
    reference = read_json(stock / "native-financial-comparison.json")
    inputs = read_json(stock / "seasonal-sale-openings.json")
    snapshots = read_json(replay / "candidate-snapshots.json")
    sales = [
        operation for operation in plan["operations"] if operation["type"] == "sale"
    ]
    if not (
        reference["passed"]
        and reference["difference_count"] == 0
        and reference["ledger_order_matches"]
        and reference["sections_compared"]["sle"] == len(plan["operations"])
        and set(inputs) == {sale["client_voucher_id"] for sale in sales}
    ):
        raise ValueError(
            "Expected the completed independent stock replay of all planned vouchers"
        )
    comparisons = Counter()
    samples = []
    with subprocess.Popen(
        kernel, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as run:
        try:
            for operation in sales:
                cid = operation["client_voucher_id"]
                warehouse = operation["warehouse"]
                actor = operation["actor_user"]
                saved = snapshots[cid]["snapshot"]
                sale_inputs = operation["input"]
                lines = sale_inputs["items"]
                stock_rows = inputs[cid]
                if not (len(lines) == len(stock_rows) == len(saved["items"])):
                    raise ValueError(f"Wrong number of stock entries for {cid}")
                isolated_warehouse = f"{warehouse}/{cid}"
                opening = []
                resolved = []
                expected_stock = []
                expected_lines = []
                order = []
                for line, row, native_line in zip(
                    lines, stock_rows, saved["items"], strict=True
                ):
                    code = line["item_code"]
                    quantity = exact_integer(line["qty"])
                    rate = exact_integer(row["rate"], 100)
                    if not (
                        code == row["item_code"] == native_line["item_code"]
                        and quantity == -exact_integer(row["actual_qty"])
                        and rate == exact_integer(native_line["rate"], 100)
                        and row["warehouse"] == native_line["warehouse"] == warehouse
                        and line["uom"] == native_line["uom"] == "Nos"
                    ):
                        raise ValueError(
                            f"Unexpected stock or sales line identity for {cid}"
                        )
                    order.append({"item_code": code, "qty": quantity})
                    opening.append(
                        {
                            "item_code": code,
                            "rate_cents": rate,
                            "layers": layers(row["opening_queue"]),
                            "stock_value_nanos": exact_integer(
                                row["opening_value"], STOCK_NANOS_PER_UNIT
                            ),
                        }
                    )
                    resolved.append(
                        {
                            "quantity": quantity,
                            "opening_quantity": exact_integer(row["opening_qty"]),
                            "opening": opening[-1],
                        }
                    )
                    expected_stock.append(
                        {
                            "item_code": code,
                            "qty_delta": -quantity,
                            "qty_after": exact_integer(row["qty_after_transaction"]),
                            "value_delta_nanos": exact_integer(
                                row["stock_value_difference"], STOCK_NANOS_PER_UNIT
                            ),
                            "value_after_nanos": exact_integer(
                                row["stock_value"], STOCK_NANOS_PER_UNIT
                            ),
                            "layers_after": layers(row["stock_queue"]),
                        }
                    )
                    expected_lines.append(
                        {
                            "item_code": code,
                            "qty": quantity,
                            "rate_cents": rate,
                            "amount_cents": exact_integer(native_line["amount"], 100),
                        }
                    )
                if project:
                    result, _ = round_trip(run, resolved)
                else:
                    seeded, _ = round_trip(
                        run,
                        {
                            "type": "seed",
                            "data": {
                                "warehouse": isolated_warehouse,
                                "actors": [actor],
                                "items": opening,
                            },
                        },
                    )
                    if seeded != {"type": "seeded"}:
                        raise ValueError(f"Failed to seed opening state for {cid}")
                    result, _ = round_trip(
                        run,
                        {
                            "type": "sale",
                            "data": {
                                "actor": actor,
                                "warehouse": isolated_warehouse,
                                "customer": sale_inputs["customer"],
                                "client_id": cid,
                                "lines": order,
                            },
                        },
                    )
                expected = {
                    "total_cents": exact_integer(saved["doc"]["grand_total"], 100),
                    "paid_cents": exact_integer(saved["doc"]["paid_amount"], 100),
                    "lines": expected_lines,
                    "stock": expected_stock,
                    "journal": sorted(
                        [debit_credit(row, warehouse) for row in saved["gl"]],
                        key=journal_key,
                    ),
                }
                mismatches = []
                if result["type"] == ("sale_projected" if project else "committed"):
                    result["data"]["journal"].sort(key=journal_key)
                    mismatches = [
                        field
                        for field, expected_value in expected.items()
                        if result["data"][field] != expected_value
                    ]
                else:
                    mismatches.append("terminal_outcome")
                comparisons["sales"] += 1
                comparisons["lines"] += len(lines)
                if mismatches:
                    comparisons["sales_with_differences"] += 1
                    comparisons.update(f"{field}_differences" for field in mismatches)
                    if len(samples) < 10:
                        samples.append(
                            {"client_voucher_id": cid, "differences": mismatches}
                        )
        finally:
            run.stdin.close()
        if run.wait(timeout=20):
            raise RuntimeError("Kernel exited unsuccessfully")
    return {
        "scope": "all seasonal cash sales evaluated individually with stock predecessor state and resolved item prices",
        "mode": "stateless_projection" if project else "sqlite_posting",
        "sales_with_differences": 0,
        **comparisons,
        "examples": samples,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", action="store_true")
    parser.add_argument("replay", type=Path)
    parser.add_argument("kernel", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.kernel:
        parser.error("supply the kernel command and its arguments")
    report = compare(args.replay, args.kernel, project=args.project)
    print(json.dumps(report, indent=2))
    raise SystemExit(bool(report["sales_with_differences"]))
