import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

import reset_lane
from bench import LANE, Log

LEVELS = (1, 5, 10, 20, 30)


def load_json(path):
    return json.loads(Path(path).read_text())


def resource_peak(samples):
    memory = [row.get("memory") for row in samples if isinstance(row.get("memory"), int)]
    usage = [row.get("usage_usec") for row in samples if isinstance(row.get("usage_usec"), int)]
    result = {}
    if memory:
        result["memory_bytes_max"] = max(memory)
    if usage:
        result["cpu_usage_usec_delta_max"] = max(usage) - min(usage)
    available = [
        row.get("available_kib") for row in samples if isinstance(row.get("available_kib"), int)
    ]
    loads = [
        float(row["load"][0])
        for row in samples
        if isinstance(row.get("load"), list) and row["load"]
    ]
    if available:
        result["memory_available_kib_min"] = min(available)
    if loads:
        result["load1_max"] = max(loads)
    return result


def collect(output):
    audit_path = output / "audit.json"
    wave_path = output / "wave-0.json"
    result = {"output": str(output)}
    if audit_path.exists():
        audit = load_json(audit_path)
        result.update(
            planned=audit["planned"],
            acknowledged=audit["acknowledged"],
            distinct=audit["distinct"],
            missing=len(audit["missing"]),
            invariant_errors=len(audit["errors"]),
            duplicate_acknowledgments=audit["acknowledged"] - audit["distinct"],
        )
    reports_path = output / "reports.json"
    if reports_path.exists():
        reports = load_json(reports_path)
        result.update(
            report_complete=reports.get("complete"),
            report_failed=reports.get("failed"),
        )
    if wave_path.exists():
        wave = load_json(wave_path)
        result.update(
            elapsed=wave["elapsed"],
            completed=wave["completed"],
            latency_ms=wave["ms"],
            scheduled_ms=wave["scheduled_ms"],
            search_ms=wave["searches"],
            failures=len(wave["failures"]),
            resources=resource_peak(wave.get("resources", [])),
        )
    return result


def run_level(output, seed, count, users, rate, single, reports):
    command = [
        sys.executable,
        str(Path(__file__).with_name("load.py")),
        str(output),
        str(seed),
        str(count),
        str(rate),
        "--users",
        str(users),
    ]
    if single:
        command.append("--single")
    if reports:
        command.extend(["--reports", "--report-interval", "0.2"])
    started = time.time()
    env = dict(os.environ)
    if LANE:
        env["RELIABILITY_LANE"] = str(LANE)
    proc = subprocess.run(command, check=False, cwd=Path(__file__).parent, env=env)
    result = collect(output)
    exactly_once = bool(
        result.get("planned") is not None
        and not result.get("missing")
        and not result.get("invariant_errors")
        and not result.get("duplicate_acknowledgments")
        and result.get("distinct") == count
    )
    invariant_exit = int(not exactly_once)
    result.update(
        users=users,
        seed=seed,
        exactly_once=exactly_once,
        load_exit=proc.returncode,
        exit=int(bool(proc.returncode or invariant_exit)),
        wall_time=time.time() - started,
    )
    return result


def run(log, seed, count, levels, rate, single, reports, reset=True):
    if not LANE:
        raise RuntimeError("requires a disposable reliability lane")
    rows = []
    for index, users in enumerate(levels):
        if reset:
            reset_lane.reset_pair(LANE)
        level_seed = seed if reset else seed + index * 1000
        output = log.root / f"users-{users}"
        rows.append(run_level(output, level_seed, count, users, rate, single, reports))
        log.save("matrix", {"levels": rows})
    failures = [
        row["users"]
        for row in rows
        if row.get("exit")
        or row.get("missing")
        or row.get("invariant_errors")
        or row.get("duplicate_acknowledgments")
        or row.get("distinct") != count
    ]
    latency_rows = {
        str(row["users"]): row.get("latency_ms") for row in rows if row.get("latency_ms")
    }
    log.save(
        "summary",
        {
            "seed": seed,
            "lane": LANE,
            "count_per_level": count,
            "reset_per_level": reset,
            "levels": rows,
            "latency_ms": latency_rows,
            "failures": failures,
        },
    )
    return int(bool(failures))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("output")
    parser.add_argument("seed", type=int)
    parser.add_argument("count", type=int)
    parser.add_argument("--levels", type=int, nargs="+", default=list(LEVELS), choices=LEVELS)
    parser.add_argument("--rate", type=int, default=0)
    parser.add_argument("--single", action="store_true")
    parser.add_argument("--reports", action="store_true")
    parser.add_argument("--no-reset", action="store_true")
    args = parser.parse_args()
    if args.count < 1 or len(set(args.levels)) != len(args.levels):
        parser.error("positive count and unique levels required")
    if args.count < max(args.levels):
        parser.error("count must be at least the largest requested session level")
    raise SystemExit(
        run(
            Log(args.output),
            args.seed,
            args.count,
            sorted(args.levels),
            args.rate,
            args.single,
            args.reports,
            not args.no_reset,
        )
    )
