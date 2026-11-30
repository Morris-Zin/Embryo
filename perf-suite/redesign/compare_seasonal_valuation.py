"""Replay stock valuation from the opening coordinates in a verified seasonal replay."""

import argparse
import json
import subprocess
from decimal import Decimal
from pathlib import Path

from compare_stock_cash_sales import round_trip

STOCK_NANOS_PER_UNIT = 1_000_000_000


class UnsupportedPrecision(ValueError):
    pass


def exact_integer(value, scale=1):
    scaled = Decimal(value) * scale
    if scaled != scaled.to_integral_value():
        raise UnsupportedPrecision(
            f"Opening or ledger data exceeds the supported precision: {value}"
        )
    return int(scaled)


def compare(capture, kernel):
    proof = json.loads(capture.read_text(encoding="utf-8"))["first_touch_valuation"]
    cases = proof["fixtures"]
    if (
        proof["stock_value_precision"] != 2
        or proof["rounding_method"] != "Banker's Rounding (legacy)"
    ):
        raise ValueError("Expected the benchmark's two-decimal legacy stock rounding")
    if (
        not cases
        or len({case["id"] for case in cases}) != len(cases)
        or len(cases) != proof["lines"]
    ):
        raise ValueError("Incomplete or duplicate first-touch valuation cases")

    failures = []
    subcent_deltas = 0
    with subprocess.Popen(
        kernel, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as run:
        try:
            for case in cases:
                warehouse = case["id"]
                qty = exact_integer(case["quantity"])
                layers = [
                    {
                        "qty": exact_integer(quantity),
                        "cost": float(cost),
                    }
                    for quantity, cost in case["opening_layers"]
                ]
                seed = {
                    "type": "seed",
                    "data": {
                        "warehouse": warehouse,
                        "actors": ["cashier"],
                        "items": [
                            {
                                "item_code": "item",
                                "rate_cents": 100,
                                "layers": layers,
                                "stock_value_nanos": exact_integer(
                                    case["stored_opening_value"], STOCK_NANOS_PER_UNIT
                                ),
                            }
                        ],
                    },
                }
                if round_trip(run, seed)[0] != {"type": "seeded"}:
                    raise ValueError(f"Failed to seed valuation case {warehouse}")
                sale = {
                    "type": "sale",
                    "data": {
                        "actor": "cashier",
                        "client_id": warehouse,
                        "warehouse": warehouse,
                        "customer": "synthetic",
                        "lines": [{"item_code": "item", "qty": qty}],
                    },
                }
                response, _ = round_trip(run, sale)
                expected = {
                    "qty_after": exact_integer(case["closing_quantity"]),
                    "value_after_nanos": exact_integer(
                        case["stock_value"], STOCK_NANOS_PER_UNIT
                    ),
                    "value_delta_nanos": exact_integer(
                        case["stock_value_difference"], STOCK_NANOS_PER_UNIT
                    ),
                }
                if expected["value_delta_nanos"] % (STOCK_NANOS_PER_UNIT // 100):
                    subcent_deltas += 1
                if response["type"] != "committed":
                    failures.append({"case": warehouse, "terminal_outcome": response})
                    continue
                actual = {key: response["data"]["stock"][0][key] for key in expected}
                if actual != expected:
                    failures.append(
                        {"case": warehouse, "expected": expected, "actual": actual}
                    )
        finally:
            run.stdin.close()
        if run.wait(timeout=20):
            raise RuntimeError("Kernel exited unsuccessfully")

    return {
        "scope": "stock valuation on first-touch seasonal sale lines replayed individually",
        "lines": len(cases),
        "subcent_stock_value_deltas": subcent_deltas,
        "difference_count": len(failures),
        "examples": failures[:10],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path)
    parser.add_argument("kernel", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.kernel:
        parser.error("supply the kernel command and a fresh database path")
    report = compare(args.capture, args.kernel)
    print(json.dumps(report, indent=2))
    raise SystemExit(bool(report["difference_count"]))
