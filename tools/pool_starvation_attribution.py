#!/usr/bin/env python3
import argparse
import json
from datetime import datetime
from pathlib import Path


def parse_time(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def seasonal_events(path):
    import re

    pattern = re.compile(r"KHITMEE_SEASONAL_EVENT (\{.*\})")
    for line in Path(path).read_text(errors="replace").splitlines():
        match = pattern.search(line)
        if not match:
            continue
        text = match.group(1).replace('\\"', '"').replace("\\\\", "\\")
        try:
            yield json.loads(text)
        except json.JSONDecodeError:
            continue


def percentile(values, pct):
    if not values:
        return None
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, int((len(ordered) * pct + 99) // 100) - 1))
    return ordered[index]


def analyze(path):
    starts = {}
    writes = []
    searches = []
    vouchers_completed = 0
    for event in seasonal_events(path):
        kind = event.get("event")
        if kind == "voucher_start":
            starts[event.get("client_voucher_id")] = event
        elif kind == "voucher_complete":
            vouchers_completed += 1
            start = starts.get(event.get("client_voucher_id"), {})
            if start.get("at") and event.get("at"):
                writes.append({
                    "start": parse_time(start["at"]),
                    "end": parse_time(event["at"]),
                    "type": event.get("type"),
                    "mix_key": event.get("mix_key"),
                    "line_count": event.get("line_count"),
                    "minute": event.get("minute"),
                    "sequence": event.get("sequence"),
                    "duration_ms": event.get("duration_ms"),
                    "client_voucher_id": event.get("client_voucher_id"),
                })
        elif kind == "search_complete" and event.get("at"):
            end = parse_time(event["at"])
            duration_ms = event.get("duration_ms") or 0
            searches.append({
                "start": end - duration_ms / 1000.0,
                "end": end,
                "duration_ms": duration_ms,
                "exact": event.get("exact"),
                "term_length": event.get("term_length"),
                "result_count": event.get("result_count"),
                "arrival_index": event.get("arrival_index"),
                "warehouse": event.get("warehouse"),
            })

    native_writes = [row for row in writes if row["type"] in {"sale", "transfer"}]

    def concurrent_writes(moment, rows=None):
        return sum(1 for row in (writes if rows is None else rows) if row["start"] <= moment <= row["end"])

    event_points = sorted({write["start"] for write in writes} | {write["end"] for write in writes})
    write_busy_seconds = 0.0
    multi_write_busy_seconds = 0.0
    native_write_busy_seconds = 0.0
    multi_native_write_busy_seconds = 0.0
    for left, right in zip(event_points, event_points[1:]):
        if right <= left:
            continue
        mid = (left + right) / 2.0
        count = concurrent_writes(mid)
        native_count = concurrent_writes(mid, native_writes)
        write_busy_seconds += (right - left) if count >= 1 else 0.0
        multi_write_busy_seconds += (right - left) if count >= 2 else 0.0
        native_write_busy_seconds += (right - left) if native_count >= 1 else 0.0
        multi_native_write_busy_seconds += (right - left) if native_count >= 2 else 0.0
    if writes and searches:
        window_start = min(min(write["start"] for write in writes), min(row["start"] for row in searches))
        window_end = max(max(write["end"] for write in writes), max(row["end"] for row in searches))
        event_window_seconds = max(0.0, window_end - window_start)
    else:
        event_window_seconds = 0.0
    durations_by_class = {}
    for write in writes:
        key = f'{write["type"]}x{write["line_count"]}'
        durations_by_class.setdefault(key, []).append(write["duration_ms"] or 0)

    slow_examples = []
    slow_durations = []
    completion_delta_ms = []
    majority_one = 0
    majority_two = 0
    majority_two_native = 0
    native_completion_delta_ms = []
    for row in searches:
        if row["duration_ms"] < 300:
            continue
        duration_ms = row["duration_ms"]
        slow_durations.append(duration_ms)
        nearest_ms = min((abs(write["end"] - row["end"]) * 1000.0 for write in writes), default=None)
        if nearest_ms is not None:
            completion_delta_ms.append(nearest_ms)
        nearest_native_ms = min((abs(write["end"] - row["end"]) * 1000.0 for write in native_writes), default=None)
        if nearest_native_ms is not None:
            native_completion_delta_ms.append(nearest_native_ms)
        samples = max(1, int(duration_ms / 100.0))
        one_count = 0
        two_count = 0
        for index in range(samples + 1):
            moment = row["start"] + (row["end"] - row["start"]) * index / samples
            count = concurrent_writes(moment)
            one_count += int(count >= 1)
            two_count += int(count >= 2)
        native_two_count = 0
        for index in range(samples + 1):
            moment = row["start"] + (row["end"] - row["start"]) * index / samples
            native_two_count += int(concurrent_writes(moment, native_writes) >= 2)
        fraction_one = one_count / (samples + 1)
        fraction_two = two_count / (samples + 1)
        fraction_two_native = native_two_count / (samples + 1)
        majority_one += int(fraction_one >= 0.5)
        majority_two += int(fraction_two >= 0.5)
        majority_two_native += int(fraction_two_native >= 0.5)
        if len(slow_examples) < 10:
            overlapping = [write for write in writes if write["start"] <= row["end"] and write["end"] >= row["start"]]
            slow_examples.append({
                "search": {key: row[key] for key in ("duration_ms", "exact", "term_length", "result_count", "arrival_index", "warehouse")},
                "overlapping_write_count": len(overlapping),
                "fraction_interval_with_2plus_writes": round(fraction_two, 4),
                "nearest_write_completion_ms": round(nearest_ms, 3) if nearest_ms is not None else None,
                "overlapping_writes": [
                    {key: write[key] for key in ("type", "mix_key", "line_count", "minute", "sequence", "duration_ms")}
                    for write in overlapping[:8]
                ],
            })

    slow_count = len(slow_durations)
    return {
        "method": "offline seasonal-event correlation; write intervals are voucher_start to voucher_complete, so they are an upper-bound approximation of database connection occupancy",
        "vouchers_completed": vouchers_completed,
        "write_intervals": len(writes),
        "event_window_seconds": round(event_window_seconds, 3),
        "write_busy_seconds_upper_bound": round(write_busy_seconds, 3),
        "write_busy_fraction_of_event_window_upper_bound": round(write_busy_seconds / event_window_seconds, 6) if event_window_seconds else None,
        "multi_write_busy_seconds_upper_bound": round(multi_write_busy_seconds, 3),
        "multi_write_busy_fraction_of_event_window_upper_bound": round(multi_write_busy_seconds / event_window_seconds, 6) if event_window_seconds else None,
        "native_write_busy_seconds_upper_bound": round(native_write_busy_seconds, 3),
        "native_write_busy_fraction_of_event_window_upper_bound": round(native_write_busy_seconds / event_window_seconds, 6) if event_window_seconds else None,
        "multi_native_write_busy_seconds_upper_bound": round(multi_native_write_busy_seconds, 3),
        "multi_native_write_busy_fraction_of_event_window_upper_bound": round(multi_native_write_busy_seconds / event_window_seconds, 6) if event_window_seconds else None,
        "write_duration_ms_by_class": {
            key: {"n": len(values), "p50": percentile(values, 50), "p95": percentile(values, 95), "max": max(values)}
            for key, values in sorted(durations_by_class.items())
        },
        "search_count": len(searches),
        "slow_search_count_ge_300ms": slow_count,
        "slow_search_fraction": round(slow_count / len(searches), 6) if searches else None,
        "slow_search_duration_ms": {
            "p50": percentile(slow_durations, 50),
            "p95": percentile(slow_durations, 95),
            "max": max(slow_durations, default=None),
        },
        "slow_completion_within_500ms_of_write_completion": sum(1 for value in completion_delta_ms if value <= 500),
        "slow_completion_within_500ms_fraction": round(sum(1 for value in completion_delta_ms if value <= 500) / slow_count, 6) if slow_count else None,
        "slow_with_1plus_write_majority_interval": majority_one,
        "slow_with_2plus_write_majority_interval": majority_two,
        "slow_with_2plus_write_majority_fraction": round(majority_two / slow_count, 6) if slow_count else None,
        "slow_with_2plus_native_write_majority_interval": majority_two_native,
        "slow_with_2plus_native_write_majority_fraction": round(majority_two_native / slow_count, 6) if slow_count else None,
        "slow_completion_within_500ms_of_native_write_completion": sum(1 for value in native_completion_delta_ms if value <= 500),
        "slow_completion_within_500ms_of_native_write_fraction": round(sum(1 for value in native_completion_delta_ms if value <= 500) / slow_count, 6) if slow_count else None,
        "nearest_write_completion_ms_distribution": {
            "p50": percentile(completion_delta_ms, 50),
            "p95": percentile(completion_delta_ms, 95),
            "max": max(completion_delta_ms, default=None),
        },
        "examples": slow_examples,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("log")
    parser.add_argument("--out")
    args = parser.parse_args()
    result = analyze(args.log)
    text = json.dumps(result, indent=2, sort_keys=True) + "\n"
    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(text, newline="\n")
    print(text, end="")


if __name__ == "__main__":
    main()
