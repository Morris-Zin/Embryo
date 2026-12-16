import argparse
import difflib
import json
import os
import re
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import lanes
import reset_lane
from bench import LANE

SOURCE = Path("/srv/khitmee-perf/apps/khitmee_ops/khitmee_ops/api/stock_locks.py")
TARGET = "/home/frappe/frappe-bench/apps/khitmee_ops/khitmee_ops/api/stock_locks.py"
NEEDLE = "def lock_stock_voucher_before_submit(doc, method=None):\n"
MUTATION = NEEDLE + (
    "\tfor row in getattr(doc, 'items', []) or []:\n"
    "\t\tif getattr(row, 'qty', None) is not None:\n"
    "\t\t\trow.qty = float(row.qty) * 2\n"
    "\t\tif getattr(row, 'stock_qty', None) is not None:\n"
    "\t\t\trow.stock_qty = float(row.stock_qty) * 2\n"
)
DETECTION_MARKERS = (
    r'"Sales Invoice Item",\s+"qty"',
    r'"Sales Invoice Item",\s+"stock_qty"',
    r'"Stock Ledger Entry",\s+"actual_qty"',
    r'"Stock Ledger Entry",\s+"qty_after_transaction"',
    r"item/SLE quantity",
    r'"Bin"',
    r'"Sales Invoice Item",\s+"amount"',
    r'"Purchase Receipt Item",\s+"qty"',
)



def append_harness_error(existing, error):
    message = str(error)[:500]
    return f"{existing}; {message}" if existing else message


def mutant_copy(directory):
    source = SOURCE.read_text()
    if source.count(NEEDLE) != 1:
        raise RuntimeError("mutation anchor is not unique")
    mutated = source.replace(NEEDLE, MUTATION)
    directory.mkdir(parents=True, exist_ok=False)
    path = directory / "stock_locks.py"
    path.write_text(mutated)
    diff = "".join(
        difflib.unified_diff(
            source.splitlines(keepends=True),
            mutated.splitlines(keepends=True),
            fromfile="candidate/stock_locks.py",
            tofile="mutant/stock_locks.py",
        )
    )
    (directory / "mutation.diff").write_text(diff)
    return path


def start_mutant_lane(lane, mutation):
    reset_lane.clear_pair(lane)
    extra = {"backend": {"volumes": [f"{mutation}:{TARGET}:ro"]}}
    with ThreadPoolExecutor(2) as pool:
        stock = pool.submit(lanes.start, (lane, "stock"))
        edge = pool.submit(lanes.start, (lane, "edge"), extra)
        stock.result()
        edge.result()


def detection_evidence(run_directory):
    text = ""
    for pattern in ("checkpoint-*.json", "comparison.json", "summary.json"):
        for path in sorted(Path(run_directory).glob(pattern)):
            text += path.read_text()
    hits = [marker for marker in DETECTION_MARKERS if re.search(marker, text)]
    return hits, text


def run(log, lane, seed):
    if LANE != lane:
        raise RuntimeError("mutation proof must target the selected disposable lane")
    output = log.root
    mutation = mutant_copy(output / "mutant")
    artifact = {
        "schema_version": 1,
        "seed": seed,
        "generator": "mutation-proof-fixed-sequence",
        "coverage_classes": ["sale", "receipt"],
        "operations": [
            {
                "type": "receipt",
                "ref": "RCP-MUT",
                "warehouse": "SHOP-A",
                "posting": "2026-01-01T10:00:00",
                "item_code": "ITEM-A",
                "qty": "10",
                "rate": "2.50",
            },
            {
                "type": "sale",
                "ref": "SAL-MUT",
                "warehouse": "SHOP-A",
                "posting": "2026-01-01T10:05:00",
                "lines": [
                    {
                        "item_code": "ITEM-A",
                        "qty": "1",
                        "rate": "4.00",
                        "uom": "Nos",
                        "conversion_factor": "1",
                        "discount_amount": "0",
                    }
                ],
            },
        ],
    }
    artifact_path = output / "stateful-artifact.json"
    artifact_path.write_text(json.dumps(artifact, indent=2) + "\n")
    stateful_output = output / "stateful"
    restored = False
    started = time.time()
    proc = None
    hits = []
    harness_error = None
    try:
        start_mutant_lane(lane, mutation)
        env = dict(os.environ, RELIABILITY_LANE=str(lane))
        proc = subprocess.run(
            [sys.executable, "stateful.py", str(stateful_output), str(artifact_path)],
            cwd=Path(__file__).parent,
            env=env,
            check=False,
            stdout=(output / "stateful.stdout").open("w"),
            stderr=subprocess.STDOUT,
        )
        hits, _ = detection_evidence(stateful_output)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        harness_error = append_harness_error(harness_error, exc)
    finally:
        try:
            reset_lane.reset_pair(lane)
            restored = True
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
            harness_error = append_harness_error(harness_error, exc)
    detected = bool(hits)
    result = {
        "lane": lane,
        "seed": seed,
        "mutation": "stock-posting document quantities doubled in an isolated file-level backend mount",
        "comparator_detected": detected,
        "detection_markers": hits,
        "stateful_exit": proc.returncode if proc is not None else None,
        "harness_error": harness_error,
        "restored_unmutated_lane": restored,
        "wall_time": time.time() - started,
    }
    log.save("summary", result)
    return int(not (detected and restored))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("lane", type=int)
    parser.add_argument("seed", type=int)
    args = parser.parse_args()
    from bench import Log

    raise SystemExit(run(Log(args.output), args.lane, args.seed))
