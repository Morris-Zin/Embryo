#!/usr/bin/env python3
import argparse
import csv
import json
import math
import re
import statistics
from collections import Counter, defaultdict
from datetime import datetime
from itertools import pairwise
from pathlib import Path


def parse_ts(value):
    return datetime.fromisoformat(str(value)).timestamp()


def percentile(values, q):
    vals = sorted(float(v) for v in values if v is not None)
    if not vals:
        return None
    idx = min(len(vals) - 1, max(0, math.ceil(len(vals) * q) - 1))
    return vals[idx]


def stats(values):
    vals = [float(v) for v in values if v is not None]
    if not vals:
        return {"n": 0, "p50": None, "p95": None, "max": None, "mean": None}
    return {
        "n": len(vals),
        "p50": round(statistics.median(vals), 3),
        "p95": round(percentile(vals, 0.95), 3),
        "max": round(max(vals), 3),
        "mean": round(sum(vals) / len(vals), 3),
    }


def read_events(path):
    events = []
    if not path.exists():
        return events
    for line in path.open(errors="replace"):
        match = re.search(r'msg="(KHITMEE_SEASONAL_EVENT .*)" source=console', line)
        if not match:
            continue
        try:
            text = json.loads('"' + match.group(1) + '"')
            events.append(json.loads(text[len("KHITMEE_SEASONAL_EVENT "):]))
        except Exception:
            continue
    return events


def voucher_analysis(events):
    starts = [e for e in events if e.get("event") == "voucher_start"]
    terminals = [e for e in events if e.get("event") in {"voucher_complete", "voucher_reject", "voucher_unknown"}]
    completes = [e for e in events if e.get("event") == "voucher_complete"]
    rejects = [e for e in events if e.get("event") == "voucher_reject"]
    unknown = [e for e in events if e.get("event") == "voucher_unknown"]
    groups = defaultdict(list)
    for event in completes:
        groups[(event.get("type"), int(event.get("line_count") or 0))].append(event)
    latency = {}
    for (kind, lines), rows in sorted(groups.items(), key=lambda item: (str(item[0][0]), item[0][1])):
        key = f"{kind}x{lines}"
        latency[key] = {
            "duration_ms": stats([e.get("duration_ms") for e in rows]),
            "scheduled_to_confirmation_ms": stats([e.get("scheduled_to_confirmation_ms") for e in rows]),
            "http_submit_to_confirmation_ms": stats([e.get("http_submit_to_confirmation_ms") for e in rows]),
            "server_duration_ms": stats([e.get("server_duration_ms") for e in rows]),
        }
    searches = [e for e in events if e.get("event") == "search_complete"]
    timeline = []
    max_backlog = 0
    if starts or terminals:
        events_by_time = []
        for event in starts:
            try:
                events_by_time.append((parse_ts(event["at"]), 1))
            except Exception:
                pass
        for event in terminals:
            try:
                events_by_time.append((parse_ts(event["at"]), -1))
            except Exception:
                pass
        backlog = 0
        t0 = min((t for t, _ in events_by_time), default=0)
        ordered = sorted(events_by_time)
        for t, delta in ordered:
            backlog += delta
            max_backlog = max(max_backlog, backlog)
            timeline.append({"t": round(t - t0, 3), "backlog": backlog})
        if ordered:
            end = max(t for t, _ in ordered) - t0
            cursor = 0
            running = 0
            series = []
            step = 10.0
            mark = 0.0
            while mark <= end + step:
                while cursor < len(ordered) and ordered[cursor][0] - t0 <= mark:
                    running += ordered[cursor][1]
                    cursor += 1
                series.append({"t": round(mark, 1), "backlog": running})
                mark += step
        else:
            series = []
    else:
        series = []
    span = 0.0
    try:
        all_ts = [parse_ts(e["at"]) for e in starts + terminals]
        span = max(all_ts) - min(all_ts) if all_ts else 0.0
    except Exception:
        pass
    by_type = {}
    for kind in sorted({str(e.get("type")) for e in starts}):
        by_type[kind] = {
            "started": sum(1 for e in starts if e.get("type") == kind),
            "completed": sum(1 for e in completes if e.get("type") == kind),
            "rejected": sum(1 for e in rejects if e.get("type") == kind),
            "unknown": sum(1 for e in unknown if e.get("type") == kind),
        }
    by_minute = []
    for minute in sorted({int(e.get("minute") or 0) for e in starts}):
        minute_starts = [e for e in starts if int(e.get("minute") or 0) == minute]
        minute_keys = {str(e.get("client_voucher_id") or "") for e in minute_starts}
        minute_completes = [e for e in completes if str(e.get("client_voucher_id") or "") in minute_keys]
        small = [e.get("duration_ms") for e in minute_completes if e.get("type") == "sale" and int(e.get("line_count") or 0) == 10]
        by_minute.append({
            "minute": minute,
            "started": len(minute_starts),
            "completed_for_minute": len(minute_completes),
            "sale10_duration_ms": stats(small),
        })
    return {
        "started": len(starts),
        "completed": len(completes),
        "rejected": len(rejects),
        "unknown": len(unknown),
        "by_type": by_type,
        "by_minute": by_minute,
        "latency": latency,
        "search_duration_ms": stats([e.get("duration_ms") for e in searches]),
        "search_count": len(searches),
        "max_observed_backlog": max_backlog,
        "backlog_10s": series,
        "span_seconds": round(span, 3),
    }


def read_summary(path):
    if not path.exists():
        return {}
    try:
        data = json.load(path.open())
    except Exception:
        return {}
    metrics = data.get("metrics") or {}
    return {
        "iterations": (metrics.get("iterations") or {}).get("count"),
        "dropped_iterations": (metrics.get("dropped_iterations") or {}).get("count", 0),
        "vus_max": (metrics.get("vus_max") or {}).get("max"),
    }


def container_stats(path):
    if not path.exists():
        return {}
    rows = list(csv.DictReader(path.open()))
    out = {}
    by_container = defaultdict(list)
    for row in rows:
        by_container[row["container"]].append(row)
    total_avg = 0.0
    for container, values in sorted(by_container.items()):
        values.sort(key=lambda row: parse_ts(row["timestamp"]))
        cpu_rates = []
        io_read_rates = []
        io_write_rates = []
        throttle = 0
        for before, after in pairwise(values):
            dt = parse_ts(after["timestamp"]) - parse_ts(before["timestamp"])
            if dt <= 0:
                continue
            try:
                cpu_rates.append((float(after["cgroup_cpu_usage_usec"]) - float(before["cgroup_cpu_usage_usec"])) / dt / 1e6)
                io_read_rates.append((float(after["cgroup_io_read_bytes"]) - float(before["cgroup_io_read_bytes"])) / dt)
                io_write_rates.append((float(after["cgroup_io_write_bytes"]) - float(before["cgroup_io_write_bytes"])) / dt)
                throttle = max(throttle, int(float(after.get("cgroup_cpu_nr_throttled") or 0)))
            except Exception:
                pass
        service = container.replace("khitmee-w4-throughput-", "").replace("-1", "")
        avg_cpu = sum(cpu_rates) / len(cpu_rates) if cpu_rates else 0.0
        total_avg += avg_cpu
        last = values[-1]
        out[service] = {
            "avg_cpu_cores": round(avg_cpu, 4),
            "max_cpu_cores": round(max(cpu_rates), 4) if cpu_rates else 0.0,
            "avg_io_read_bps": round(sum(io_read_rates) / len(io_read_rates), 1) if io_read_rates else 0.0,
            "avg_io_write_bps": round(sum(io_write_rates) / len(io_write_rates), 1) if io_write_rates else 0.0,
            "memory_peak_mib": round(float(last.get("cgroup_memory_peak_bytes") or 0) / 1048576, 3),
            "memory_limit_mib": round(float(last.get("cgroup_memory_max_bytes") or 0) / 1048576, 3),
            "oom_kill": int(float(last.get("cgroup_oom_kill") or 0)),
            "restart_count": int(float(last.get("restart_count") or 0)),
            "throttle_periods_end": throttle,
        }
    out["_total"] = {"avg_cpu_cores": round(total_avg, 4)}
    return out


def edge_delta(rows):
    if not rows:
        return {}
    first = rows[0].get("edge", {}).get("values", {})
    last = rows[-1].get("edge", {}).get("values", {})
    keys = ["requests_total", "handled_fastpath_total", "fallback_proxy_total", "direct_proxy_total", "errors_total", "scheduler_ticks_total"]
    delta = {key: int(last.get(key, 0) or 0) - int(first.get(key, 0) or 0) for key in keys}
    fallback_reasons = Counter()
    for key, count in (last.get("fallback_reasons") or {}).items():
        fallback_reasons[key] += int(count)
    for key, count in (first.get("fallback_reasons") or {}).items():
        fallback_reasons[key] -= int(count)
    endpoints_last = last.get("handled_endpoints") or {}
    endpoints_first = first.get("handled_endpoints") or {}
    endpoints = {key: int(endpoints_last.get(key, 0)) - int(endpoints_first.get(key, 0)) for key in sorted(set(endpoints_last) | set(endpoints_first))}
    return {
        "counters_delta": delta,
        "fallback_reasons_delta": {k: v for k, v in fallback_reasons.items() if v},
        "handled_endpoints_delta": endpoints,
        "final_in_flight": last.get("in_flight"),
        "final_avg_latency_ms": last.get("avg_latency_ms"),
    }


def db_delta(rows):
    if len(rows) < 2:
        return {}
    first = rows[0].get("db_status", {}).get("values", {})
    last = rows[-1].get("db_status", {}).get("values", {})
    elapsed = parse_ts(rows[-1]["at"]) - parse_ts(rows[0]["at"])
    numeric_keys = sorted(k for k, v in last.items() if isinstance(v, (int, float)))
    delta = {}
    for key in numeric_keys:
        if isinstance(first.get(key), (int, float)):
            delta[key] = round(last[key] - first[key], 3)
    rates = {key + "_per_s": round(value / elapsed, 4) for key, value in delta.items() if elapsed > 0}
    lock_groups = Counter()
    wait_samples = 0
    max_waiting_pairs = 0
    lock_wait_trx_max = 0
    queries = Counter()
    wait_pairs = []
    for row in rows:
        locks = row.get("db_locks", {})
        max_waiting_pairs = max(max_waiting_pairs, int(locks.get("waiting_lock_pairs") or 0))
        trx = locks.get("trx") or {}
        lock_wait_trx_max = max(lock_wait_trx_max, int(trx.get("lock_wait") or 0))
        if locks.get("waiting_lock_pairs") or trx.get("lock_wait"):
            wait_samples += 1
        for group in locks.get("groups") or []:
            ident = f"{group.get('table')} {group.get('index')} {group.get('mode')} {group.get('data')}"
            lock_groups[ident] += int(group.get("count") or 0)
        for trx_row in (row.get("db_trx") or {}).get("transactions") or []:
            query = trx_row.get("query") or ""
            if query:
                queries[query[:160]] += 1
        wait_pairs.extend((row.get("db_trx") or {}).get("waits") or [])
    return {
        "elapsed_seconds": round(elapsed, 3),
        "counter_delta": delta,
        "counter_rates": rates,
        "lock_wait_samples": wait_samples,
        "sample_count": len(rows),
        "max_waiting_lock_pairs": max_waiting_pairs,
        "max_lock_wait_trx": lock_wait_trx_max,
        "lock_groups_weighted": lock_groups.most_common(12),
        "trx_queries_seen": queries.most_common(10),
        "wait_pair_examples": wait_pairs[:5],
    }


def proc_delta(rows):
    if len(rows) < 2:
        return {}
    first = rows[0].get("proc_stat", {}).get("cpu") or {}
    last = rows[-1].get("proc_stat", {}).get("cpu") or {}
    keys = ["user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal"]
    deltas = {key: last.get(key, 0) - first.get(key, 0) for key in keys}
    total = sum(deltas.values())
    return {
        "host_cpu_share": {key: round(deltas[key] / total, 5) for key in keys if total},
        "total_jiffies": total,
    }


def analyze(run_id, repo, runs_dir):
    repo = Path(repo)
    runs_dir = Path(runs_dir)
    result_dir = repo / "perf-suite" / "results"
    events = read_events(result_dir / f"{run_id}-k6.log")
    config = next((e.get("config") for e in events if e.get("event") == "config"), {})
    engine_path = runs_dir / f"{run_id}-engine-attribution.jsonl"
    engine_rows = []
    if engine_path.exists():
        engine_rows = [json.loads(line) for line in engine_path.open() if line.strip()]
    analysis = {
        "run_id": run_id,
        "config": {
            "managers_enabled": config.get("managers_enabled"),
            "export_enabled": config.get("export_enabled"),
            "regular_vouchers_per_minute": config.get("regular_vouchers_per_minute"),
            "baseline_only": config.get("baseline_only"),
            "total_duration_seconds": config.get("total_duration_seconds"),
            "preauthenticated_actors": config.get("preauthenticated_actors"),
        },
        "vouchers": voucher_analysis(events),
        "k6_summary": read_summary(result_dir / f"{run_id}-k6-summary.json"),
        "containers": container_stats(result_dir / f"{run_id}-container-stats.csv"),
        "edge": edge_delta(engine_rows),
        "db": db_delta(engine_rows),
        "host_cpu": proc_delta(engine_rows),
    }
    out = runs_dir / f"{run_id}-analysis.json"
    out.write_text(json.dumps(analysis, indent=2, sort_keys=True) + "\n")
    print(out)
    print(json.dumps({
        "started": analysis["vouchers"]["started"],
        "completed": analysis["vouchers"]["completed"],
        "dropped": analysis["k6_summary"].get("dropped_iterations"),
        "sale10_p95": analysis["vouchers"]["latency"].get("salex10", {}).get("duration_ms", {}).get("p95"),
        "transfer_p95": analysis["vouchers"]["latency"].get("transferx50", {}).get("duration_ms", {}).get("p95"),
        "cpu_total": analysis["containers"].get("_total", {}).get("avg_cpu_cores"),
        "fallback": analysis["edge"].get("fallback_reasons_delta"),
        "row_lock_time_delta": analysis["db"].get("counter_delta", {}).get("Innodb_row_lock_time"),
        "row_lock_waits_delta": analysis["db"].get("counter_delta", {}).get("Innodb_row_lock_waits"),
    }, sort_keys=True))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("run_id")
    parser.add_argument("--repo", default="/mnt/c/Users/User/.t3/worktrees/Khitmee-ERPNext/t3-a77c299b-68e30c530b8bf360")
    parser.add_argument("--runs-dir", default="/srv/khitmee-w4-throughput/runs")
    args = parser.parse_args()
    analyze(args.run_id, args.repo, args.runs_dir)


if __name__ == "__main__":
    main()
