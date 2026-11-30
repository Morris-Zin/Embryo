"""Compare stateless FIFO transfers with a committed stock ERPNext replay."""

import argparse
import json
import subprocess
from pathlib import Path

from compare_mixed_stock import capture_inputs, compare_movement, prepare
from compare_seasonal_cash_sales import layers
from compare_seasonal_valuation import STOCK_NANOS_PER_UNIT, exact_integer
from compare_stock_cash_sales import round_trip
from probe_sale_projection import decimal_rate


def opening(row):
    return {
        "quantity": exact_integer(row["opening_qty"]),
        "stock_value_nanos": exact_integer(row["opening_value"], STOCK_NANOS_PER_UNIT),
        "layers": layers(row["opening_queue"]),
    }


def compare(replay, kernel):
    operations, stock_rows, _, _ = capture_inputs(replay)
    transfers = line_count = 0
    differences = []
    with subprocess.Popen(
        [kernel, "--project-transfer"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as process:
        for operation in operations:
            if operation["type"] != "transfer":
                continue
            cid = operation["client_voucher_id"]
            rows = stock_rows[cid]
            prepare(
                operation, rows, {}
            )  # Validate both ledger legs against input order.
            sources = [r for r in rows if r["warehouse"] == operation["warehouse"]]
            targets = [
                r for r in rows if r["warehouse"] == operation["target_warehouse"]
            ]
            pairs = list(zip(sources, targets, strict=True))
            lines = [
                {
                    "item_code": source["item_code"],
                    "quantity": -exact_integer(source["actual_qty"]),
                    "source": opening(source),
                    "target": opening(target),
                }
                for source, target in pairs
            ]
            result, _ = round_trip(process, lines)
            transfers += 1
            line_count += len(lines)
            if result["type"] != "transfer_projected":
                differences.append({"client_voucher_id": cid, "result": result})
                continue
            for index, ((source, target), projected) in enumerate(
                zip(pairs, result["data"], strict=True), start=1
            ):
                fields = []
                for name, row in (("withdrawn", source), ("received", target)):
                    if projected[name] != compare_movement(row):
                        fields.append(name)
                if decimal_rate(projected["incoming_rate"]) != decimal_rate(
                    target["incoming_rate"]
                ):
                    fields.append("incoming_rate")
                if fields:
                    differences.append(
                        {"client_voucher_id": cid, "line": index, "fields": fields}
                    )
        process.stdin.close()
        if process.wait(timeout=15) != 0:
            raise RuntimeError("Transfer projection process failed")
    return {
        "passed": transfers > 0 and not differences,
        "transfers": transfers,
        "lines": line_count,
        "difference_count": len(differences),
        "differences": differences[:20],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("replay", type=Path)
    parser.add_argument("kernel", type=Path)
    args = parser.parse_args()
    summary = compare(args.replay, args.kernel)
    print(json.dumps(summary, indent=2))
    raise SystemExit(not summary["passed"])
