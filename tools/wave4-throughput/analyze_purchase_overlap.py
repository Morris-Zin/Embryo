#!/usr/bin/env python3
import argparse
import json
import math
import re
from datetime import datetime
from pathlib import Path


def parse_ts(value):
    return datetime.fromisoformat(str(value)).timestamp()


def percentile(values, q):
    vals = sorted(float(v) for v in values if v is not None)
    if not vals:
        return None
    return vals[min(len(vals) - 1, max(0, math.ceil(len(vals) * q) - 1))]


def stats(values):
    vals = sorted(float(v) for v in values if v is not None)
    if not vals:
        return {"n": 0, "mean": None, "p50": None, "p95": None, "max": None}
    return {
        "n": len(vals),
        "mean": round(sum(vals) / len(vals), 3),
        "p50": round(percentile(vals, 0.5), 3),
        "p95": round(percentile(vals, 0.95), 3),
        "max": round(vals[-1], 3),
    }


def read_events(path):
    events = []
    for line in Path(path).open(errors="replace"):
        match = re.search(r'msg="(KHITMEE_SEASONAL_EVENT .*)" source=console', line)
        if not match:
            continue
        try:
            text = json.loads('"' + match.group(1) + '"')
            events.append(json.loads(text[len("KHITMEE_SEASONAL_EVENT "):]))
        except Exception:
            continue
    return events


def union_fraction(intervals):
    if not intervals:
        return 0.0
    spans = sorted((row["start"], row["end"]) for row in intervals)
    total = 0.0
    start, end = spans[0]
    for next_start, next_end in spans[1:]:
        if next_start > end:
            total += end - start
            start, end = next_start, next_end
        else:
            end = max(end, next_end)
    total += end - start
    first = min(row["start"] for row in intervals)
    last = max(row["end"] for row in intervals)
    return round(total / max(last - first, 0.001), 6)


def overlap_count(rows, candidates):
    count = 0
    for row in rows:
        if any(
            other is not row and other["start"] < row["end"] and other["end"] > row["start"]
            for other in candidates
        ):
            count += 1
    return count


def split_by_overlap(rows, purchases):
    with_python = []
    without_python = []
    slow_overlap = 0
    slow_total = 0
    for row in rows:
        active = any(purchase["start"] <= row["start"] <= purchase["end"] for purchase in purchases)
        (with_python if active else without_python).append(row["duration_ms"])
        if row["duration_ms"] >= row["slow_threshold_ms"]:
            slow_total += 1
            slow_overlap += int(active)
    return {
        "with_python_write": stats(with_python),
        "without_python_write": stats(without_python),
        "slow_threshold_ms": rows[0]["slow_threshold_ms"] if rows else None,
        "slow_count": slow_total,
        "slow_python_write_overlap_fraction": round(slow_overlap / slow_total, 6) if slow_total else None,
    }


def analyze(path):
    events = read_events(path)
    starts = {}
    completes = []
    searches = []
    for event in events:
        if event.get("event") == "voucher_start":
            starts[event.get("client_voucher_id")] = event
        elif event.get("event") == "voucher_complete":
            completes.append(event)
        elif event.get("event") == "search_complete":
            searches.append(event)
    intervals = []
    for complete in completes:
        start_event = starts.get(complete.get("client_voucher_id"))
        if not start_event:
            continue
        intervals.append({
            "type": complete.get("type"),
            "line_count": int(complete.get("line_count") or 0),
            "start": parse_ts(start_event["at"]),
            "end": parse_ts(complete["at"]),
            "duration_ms": float(complete.get("duration_ms") or 0),
        })
    purchases = [row for row in intervals if row["type"] in {"purchase_receipt", "purchase_invoice"}]

    def active_python(at):
        return any(row["start"] <= at <= row["end"] for row in purchases)

    classes = {}
    for voucher_type, lines, threshold in (("sale", 10, 500), ("sale", 50, 500), ("transfer", 50, 500)):
        rows = [
            {**row, "slow_threshold_ms": threshold}
            for row in intervals
            if row["type"] == voucher_type and row["line_count"] == lines
        ]
        classes[f"{voucher_type}x{lines}"] = split_by_overlap(rows, purchases)

    search_with = []
    search_without = []
    search_slow = 0
    search_slow_overlap = 0
    for event in searches:
        duration = float(event.get("duration_ms") or 0)
        start = parse_ts(event["at"]) - duration / 1000.0
        active = active_python(start)
        (search_with if active else search_without).append(duration)
        if duration >= 300:
            search_slow += 1
            search_slow_overlap += int(active)
    classes["search"] = {
        "with_python_write": stats(search_with),
        "without_python_write": stats(search_without),
        "slow_threshold_ms": 300,
        "slow_count": search_slow,
        "slow_python_write_overlap_fraction": round(search_slow_overlap / search_slow, 6) if search_slow else None,
    }

    purchase_classes = {}
    for voucher_type in ("purchase_receipt", "purchase_invoice"):
        rows = [row for row in purchases if row["type"] == voucher_type]
        overlapping = []
        isolated = []
        for row in rows:
            overlaps = any(
                other is not row and other["start"] < row["end"] and other["end"] > row["start"]
                for other in purchases
            )
            (overlapping if overlaps else isolated).append(row["duration_ms"])
        purchase_classes[voucher_type] = {"overlapping": stats(overlapping), "isolated": stats(isolated)}

    return {
        "source_k6_log": str(path),
        "voucher_completions": len(intervals),
        "purchase_write_count": len(purchases),
        "search_count": len(searches),
        "purchase_write_wall_fraction": union_fraction(purchases),
        "purchase_writes_overlapping_another_purchase": overlap_count(purchases, purchases),
        "classes": classes,
        "purchase_duration_by_overlap": purchase_classes,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("k6_log")
    parser.add_argument("out")
    args = parser.parse_args()
    result = analyze(args.k6_log)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", newline="\n")
    print(out)


if __name__ == "__main__":
    main()
