"""Compare the Rust posting kernel with a fresh ERPNext cash-sale receipt."""

import argparse
import json
import statistics
import subprocess
import time
from pathlib import Path


def journal_key(row):
    return row["account"], row["debit_cents"], row["credit_cents"]


def round_trip(run, command):
    start = time.perf_counter_ns()
    run.stdin.write(json.dumps(command) + "\n")
    run.stdin.flush()
    response = run.stdout.readline()
    if not response:
        raise RuntimeError("Kernel exited before responding")
    return json.loads(response), (time.perf_counter_ns() - start) / 1e6


def compare(capture, kernel):
    cases = [
        json.loads(line) for line in capture.read_text(encoding="utf-8").splitlines()
    ]
    if len(cases) != 14 or cases[0]["type"] != "seed":
        raise ValueError(
            "Expected the native opening state, 12 accepted sales, and an oversell"
        )
    results = []
    with subprocess.Popen(
        kernel, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as run:
        try:
            seeded, _ = round_trip(run, cases[0])
            if seeded != {"type": "seeded"}:
                raise RuntimeError("Kernel did not confirm imported opening state")
            sequence = 0
            accepted = []
            for case in cases[1:]:
                command = {key: case[key] for key in ("type", "data")}
                actual, wall_ms = round_trip(run, command)
                if "native_error" in case:
                    if actual != {"type": "rejected", "data": case["native_error"]}:
                        raise ValueError(
                            f"Kernel rejected differently from stock: {actual!r}"
                        )
                    continue
                sequence += 1
                expected = dict(case["native"], sequence=sequence)
                actual_receipt = actual.get("data")
                if actual["type"] != "committed":
                    raise ValueError(
                        f"{case['data']['client_id']} did not commit: {actual!r}"
                    )
                for receipt in (actual_receipt, expected):
                    receipt["journal"].sort(key=journal_key)
                differences = [
                    field
                    for field in expected
                    if actual_receipt.get(field) != expected[field]
                ]
                if differences or actual_receipt.keys() != expected.keys():
                    raise ValueError(
                        f"{case['data']['client_id']} differs from ERPNext: {differences}"
                    )
                accepted.append((command, actual))
                results.append(
                    {
                        "lines": len(expected["lines"]),
                        "native_wall_ms": case["native_wall_ms"],
                        "native_process_cpu_ms": case["native_cpu_ms"],
                        "native_process_peak_rss_kib": case["native_peak_rss_kib"],
                        "kernel_round_trip_ms": wall_ms,
                    }
                )
            for command, original in accepted:
                replay, _ = round_trip(run, command)
                if replay["type"] == "committed":
                    replay["data"]["journal"].sort(key=journal_key)
                if replay != original:
                    raise ValueError(
                        f"{command['data']['client_id']} replay did not reproduce its original receipt"
                    )
        finally:
            run.stdin.close()
        if run.wait(timeout=20):
            raise RuntimeError("Kernel exited unsuccessfully")
    by_size = {}
    for size in (10, 50, 200):
        group = [result for result in results if result["lines"] == size]
        if len(group) != 4:
            raise ValueError(f"Missing restored native {size}-line cases")
        by_size[size] = {
            "samples": len(group),
            "median_native_wall_ms": statistics.median(
                row["native_wall_ms"] for row in group
            ),
            "median_native_process_cpu_ms": statistics.median(
                row["native_process_cpu_ms"] for row in group
            ),
            "median_kernel_round_trip_ms": statistics.median(
                row["kernel_round_trip_ms"] for row in group
            ),
        }
    return {
        "scope": "synthetic plain same-currency cash sales with multiple FIFO cost layers",
        "committed": len(results),
        "insufficient_stock_rejections": len(cases) - 1 - len(results),
        "identical_kernel_replays": len(accepted),
        "native_process_peak_rss_kib": max(
            row["native_process_peak_rss_kib"] for row in results
        ),
        "native_voucher_numbers_compared": False,
        "comparison": by_size,
        "samples": results,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path)
    parser.add_argument("kernel", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.kernel:
        parser.error("supply the kernel command and fresh database path")
    print(json.dumps(compare(args.capture, args.kernel), indent=2))
