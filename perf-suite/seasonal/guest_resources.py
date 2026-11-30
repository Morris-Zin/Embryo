"""Measure aggregate CPU and memory in the capped workload's parent cgroup."""

import argparse
from datetime import datetime
import json
from pathlib import Path
import signal
import time


MAX_GAP_SECONDS = 5
COUNTERS = ("cpu_usec", "oom", "oom_kill")
INTEGER_FIELDS = ("memory_bytes", "swap_bytes", *COUNTERS)


def read_int(path):
    return int(path.read_text(encoding="ascii").strip())


def read_counters(path):
    return {key: int(value) for key, value in
            (line.split() for line in path.read_text(encoding="ascii").splitlines())}


def sample(parent):
    events = read_counters(parent / "memory.events")
    return {
        "at": time.time(),
        "memory_bytes": read_int(parent / "memory.current"),
        "swap_bytes": read_int(parent / "memory.swap.current"),
        "cpu_usec": read_counters(parent / "cpu.stat")["usage_usec"],
        "oom": events["oom"],
        "oom_kill": events["oom_kill"],
    }


def summarize(path, events):
    """Use the samples bracketing the k6 window, including workload drain."""
    start = event_time(events, "measured_window_start")
    end = event_time(events, "measured_window_end")
    if start >= end:
        raise ValueError("k6 measured window must have positive duration")
    with path.open(encoding="utf-8") as handle:
        samples = []
        for line_number, line in enumerate(handle, 1):
            row = json.loads(line)
            if not isinstance(row, dict):
                raise ValueError(f"parent cgroup sample {line_number} is not a JSON object")
            at = row.get("at")
            if type(at) not in (int, float) or not 0 <= at < 2**64:
                raise ValueError(f"invalid at timestamp in parent cgroup sample {line_number}")
            for field in INTEGER_FIELDS:
                value = row.get(field)
                if type(value) is not int or not 0 <= value < 2**64:
                    raise ValueError(f"invalid {field} in parent cgroup sample {line_number}")
            samples.append(row)
    if any(new["at"] <= old["at"] for old, new in zip(samples, samples[1:])):
        raise ValueError("parent cgroup sample timestamps are out of order")
    first = next((index for index in reversed(range(len(samples))) if samples[index]["at"] <= start), None)
    last = next((index for index, row in enumerate(samples) if row["at"] >= end), None)
    if first is None or last is None:
        raise ValueError("parent cgroup samples do not cover the k6 measured window")
    window = samples[first:last + 1]
    for old, new in zip(window, window[1:]):
        if new["at"] - old["at"] > MAX_GAP_SECONDS:
            raise ValueError("parent cgroup sample gap exceeds five seconds")
        if any(new[counter] < old[counter] for counter in COUNTERS):
            raise ValueError("parent cgroup counters reset during the measured window")
    earliest, latest = window[0], window[-1]
    return {
        "sample_count": len(window),
        "sample_window_seconds": latest["at"] - earliest["at"],
        "cpu_seconds": (latest["cpu_usec"] - earliest["cpu_usec"]) / 1_000_000,
        "sampled_peak_memory_bytes": max(row["memory_bytes"] for row in window),
        "peak_swap_bytes": max(row["swap_bytes"] for row in window),
        "oom_events": latest["oom"] - earliest["oom"],
        "oom_kills": latest["oom_kill"] - earliest["oom_kill"],
    }


def event_time(events, name):
    matches = [event for event in events if event.get("event") == name]
    if len(matches) != 1:
        raise ValueError(f"expected one {name} event")
    at = datetime.fromisoformat(matches[0]["at"].replace("Z", "+00:00"))
    if at.tzinfo is None:
        raise ValueError(f"{name} lacks a timezone")
    return at.timestamp()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--parent", type=Path, required=True)
    args = parser.parse_args()

    running = True

    def stop(_signum, _frame):
        nonlocal running
        running = False

    signal.signal(signal.SIGTERM, stop)
    while running:
        print(json.dumps(sample(args.parent)), flush=True)
        time.sleep(1)
    print(json.dumps(sample(args.parent)), flush=True)


if __name__ == "__main__":
    main()
