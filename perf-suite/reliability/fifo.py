import argparse
import json
from collections import Counter
from decimal import Decimal
from pathlib import Path

from bench import LANE, PROJECTS, SALE, Log, rows
from intents import legacy_usd

MOVEMENTS = """
SELECT warehouse,item_code,voucher_no,actual_qty,qty_after_transaction,
    stock_value_difference,stock_value,stock_queue,valuation_rate,incoming_rate,outgoing_rate
FROM `tabStock Ledger Entry`
WHERE is_cancelled=0 AND warehouse LIKE 'Shop %'
ORDER BY warehouse,item_code,posting_date,posting_time,creation,name
"""


def replay(arm, sources):
    method = SALE if arm == "edge" else "frappe.client.insert"
    vouchers = set()
    for source in sources:
        with (source / "events.jsonl").open() as events:
            for event in map(json.loads, events):
                if (
                    event["arm"] == arm
                    and event.get("method") == method
                    and event["status"] == 200
                ):
                    vouchers.add(event["name"])
    if not vouchers:
        raise ValueError("No acknowledged sales")
    covered = set()
    previous = None
    counts = Counter()
    errors = []
    inspected = 0
    for (
        warehouse,
        code,
        ref,
        change,
        after,
        delta,
        value,
        raw,
        rate,
        incoming,
        outgoing,
    ) in rows(arm, MOVEMENTS):
        coordinate = warehouse, code
        if coordinate != previous:
            queue = []
            opening = Decimal(0)
            previous_rate = Decimal(0)
            active = False
            previous = coordinate
        if ref not in vouchers:
            if active:
                raise ValueError(
                    f"Foreign movement on sales-only lane {coordinate} {ref}"
                )
            queue = json.loads(raw or "[]", parse_float=Decimal)
            opening = Decimal(value)
            previous_rate = Decimal(rate)
            continue
        active = True
        inspected += 1
        covered.add(ref)
        remaining = -Decimal(change)
        if remaining <= 0:
            raise ValueError(f"Expected sale outflow {ref}")
        cost = Decimal(0)
        while remaining and queue:
            used = min(remaining, queue[0][0])
            cost += used * queue[0][1]
            queue[0][0] -= used
            remaining -= used
            if not queue[0][0]:
                queue.pop(0)
        if remaining:
            raise ValueError(f"Insufficient FIFO layers {ref} {coordinate}")
        expected = legacy_usd(opening - cost) if queue else Decimal(0)
        if not queue:
            retained_rate = Decimal(incoming) or Decimal(outgoing) or previous_rate
            queue = [[0, retained_rate]]
        for field, wanted, found in (
            ("queue", queue, json.loads(raw, parse_float=Decimal)),
            ("quantity", sum(layer[0] for layer in queue), Decimal(after)),
            ("value", expected, Decimal(value)),
            ("delta", expected - opening, Decimal(delta)),
        ):
            if wanted != found:
                counts[field] += 1
                if counts[field] <= 10:
                    errors.append([ref, coordinate, field, str(wanted), str(found)])
        opening = expected
        previous_rate = Decimal(rate)
    return {
        "movements": inspected,
        "invoices": len(covered),
        "missing": sorted(vouchers - covered),
        "mismatches": counts,
        "examples": errors,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description="Replay sales against opening FIFO layers on an isolated sales-only lane"
    )
    parser.add_argument("output")
    parser.add_argument("sources", type=Path, nargs="+")
    parser.add_argument("--candidate-only", action="store_true")
    args = parser.parse_args()
    if not LANE:
        parser.error("disposable lane required")
    output = Log(args.output)
    arms = ["edge"] if args.candidate_only else PROJECTS
    result = {arm: replay(arm, args.sources) for arm in arms}
    output.save("summary", result)
    raise SystemExit(int(any(r["missing"] or r["mismatches"] for r in result.values())))
