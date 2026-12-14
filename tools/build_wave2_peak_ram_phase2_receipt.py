#!/usr/bin/env python3
"""Build the wave-2 peak-RAM Phase-2 receipt from paired private probe artifacts."""

import argparse
import hashlib
import json
import statistics
import subprocess
from collections import Counter, defaultdict
from pathlib import Path

MIB = 1024 * 1024
EXPORT_BYTES = 211340076
EXPORT_SHA256 = "d332c8fe19ba07ada175b2d6a851ca864ead6a72581957153e22ad1236dd0a70"
PYTHON_REPORT_KINDS = ("gp_summary", "gp_invoice", "stock_balance")


def mib(value):
    return None if value is None else round(value / MIB, 3)


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def read_json(path):
    return json.loads(Path(path).read_text())


def read_key_values(path):
    path = Path(path)
    if not path.exists():
        return {}
    result = {}
    for line in path.read_text(errors="replace").splitlines():
        parts = line.split("\t")
        if len(parts) >= 2:
            try:
                result[parts[0]] = float(parts[1])
            except ValueError:
                result[parts[0]] = parts[1]
        else:
            bits = parts[0].split()
            if len(bits) == 2:
                try:
                    result[bits[0]] = float(bits[1])
                except ValueError:
                    result[bits[0]] = bits[1]
    return result


def numeric_delta(before, after):
    result = {}
    for key, after_value in after.items():
        before_value = before.get(key)
        if isinstance(before_value, (int, float)) and isinstance(after_value, (int, float)):
            result[key] = after_value - before_value
    return result


def status_counts(events, kind):
    kinds = {kind} if isinstance(kind, str) else set(kind)
    rows = [event for event in events if event.get("kind") in kinds]
    counts = Counter(
        (
            str(event.get("status")),
            event.get("admission_rejection") or "upstream_or_success",
            str(event.get("ok")),
        )
        for event in rows
    )
    return [
        {"status": status, "admission_rejection": rejection, "ok": ok == "True", "count": count}
        for (status, rejection, ok), count in sorted(counts.items(), key=lambda item: (-item[1], item[0]))
    ]


def fairness_counts(events, kind):
    kinds = {kind} if isinstance(kind, str) else set(kind)
    rows = [event for event in events if event.get("kind") in kinds]
    counts = Counter(
        (
            event.get("worker") or "unknown",
            str(event.get("status")),
            event.get("admission_rejection") or "upstream_or_success",
        )
        for event in rows
    )
    return [
        {"worker": worker, "status": status, "admission_rejection": rejection, "count": count}
        for (worker, status, rejection), count in sorted(counts.items())
    ]


def percentile(values, fraction):
    if not values:
        return None
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, round((len(ordered) - 1) * fraction)))
    return ordered[index]


def sale_line_class_stats(events):
    rows = [event for event in events if event.get("kind") == "sale" and event.get("line_count") is not None]
    by_line_count = defaultdict(list)
    for event in rows:
        by_line_count[int(event["line_count"])].append(event)
    result = {}
    for line_count, group in sorted(by_line_count.items()):
        durations = [event["end"] - event["start"] for event in group]
        errors = sum(1 for event in group if not event.get("ok"))
        infrastructure_errors = sum(1 for event in group if not event.get("ok") and str(event.get("status")) != "417")
        result[str(line_count)] = {
            "count": len(group),
            "error_count": errors,
            "infrastructure_error_count": infrastructure_errors,
            "median_seconds": round(statistics.median(durations), 6),
            "p95_seconds": round(percentile(durations, 0.95), 6),
        }
    return result


def summarize_run(results_dir, label):
    summary_path = Path(results_dir) / f"{label}-summary.json"
    samples_path = Path(results_dir) / f"{label}-samples.json"
    summary = read_json(summary_path)
    samples = read_json(samples_path)
    containers = {}
    total_peak = summary["total_rss_peak"]
    for name, item in summary["container_summary"].items():
        containers[name] = {
            "rss_steady_pre_median_mib": mib(item.get("rss_steady_pre_median")),
            "rss_peak_mib": mib(item.get("rss_peak")),
            "rss_peak_at_seconds": round(item.get("rss_peak_at") or 0, 3),
            "share_of_total_peak_percent": round(100.0 * (item.get("rss_peak") or 0) / total_peak, 2) if total_peak else None,
            "anon_max_sampled_mib": mib(item.get("anon_max_sampled")),
            "file_cache_max_sampled_mib": mib(item.get("file_cache_max_sampled")),
            "cgroup_current_max_sampled_mib": mib(item.get("cgroup_current_max_sampled")),
        }
    export = dict(summary["export"])
    export["byte_identical_to_pinned_baseline"] = export.get("bytes") == EXPORT_BYTES and export.get("sha256") == EXPORT_SHA256
    return {
        "label": label,
        "summary_path": str(summary_path),
        "samples_path": str(samples_path),
        "summary_sha256": sha256_file(summary_path),
        "samples_sha256": sha256_file(samples_path),
        "duration_seconds": round(summary["duration_seconds"], 3),
        "sample_count": summary["sample_count"],
        "total_rss_peak_mib": mib(summary["total_rss_peak"]),
        "total_rss_peak_at_seconds": round(summary["total_rss_peak_at"], 3),
        "total_rss_steady_pre_median_mib": mib(summary["total_rss_steady_pre_median"]),
        "total_cgroup_current_max_sampled_mib": mib(summary["total_cgroup_current_max_sampled"]),
        "slice_current_max_sampled_mib": mib(summary.get("slice_current_max_sampled")),
        "event_counts": summary["event_counts"],
        "event_errors": summary["event_errors"],
        "event_duration_median_seconds": summary["event_duration_median_seconds"],
        "event_duration_p95_seconds": summary["event_duration_p95_seconds"],
        "export": export,
        "containers": containers,
        "edge_metrics_before": summary["run"].get("edge_metrics_before"),
        "edge_metrics_after": summary["run"].get("edge_metrics_after"),
        "python_report_status_counts": status_counts(samples["events"], PYTHON_REPORT_KINDS),
        "python_report_worker_fairness": fairness_counts(samples["events"], PYTHON_REPORT_KINDS),
        "sale_status_counts": status_counts(samples["events"], "sale"),
        "sale_line_class": sale_line_class_stats(samples["events"]),
        "customer_search_status_counts": status_counts(samples["events"], "customer_search"),
    }


def window_stats(samples_path, end_seconds):
    data = read_json(samples_path)
    rows = [row for row in data["samples"] if row["t"] <= end_seconds]
    if not rows:
        return {"end_seconds": end_seconds, "sample_count": 0}
    window_events = [event for event in data["events"] if event["start"] < end_seconds]
    event_counts = Counter(event["kind"] for event in window_events)
    event_errors = Counter(event["kind"] for event in window_events if not event.get("ok"))
    result = {
        "end_seconds": end_seconds,
        "sample_count": len(rows),
        "event_counts": dict(sorted(event_counts.items())),
        "event_errors": dict(sorted(event_errors.items())),
    }
    for suffix in ("db", "backend", "edge"):
        name = next((name for name in rows[-1]["containers"] if name.endswith("-" + suffix)), None)
        if not name:
            continue
        vals = [row["containers"][name] for row in rows if name in row["containers"]]
        result[suffix] = {
            "rss_median_mib": mib(statistics.median(row["rss"] for row in vals)),
            "rss_max_mib": mib(max(row["rss"] for row in vals)),
            "anon_max_mib": mib(max(row["anon"] for row in vals)),
            "cgroup_current_max_mib": mib(max(row["cgroup_current"] for row in vals)),
        }
    result["total_rss_max_mib"] = mib(max(row["total_rss"] for row in rows))
    result["total_rss_median_mib"] = mib(statistics.median(row["total_rss"] for row in rows))
    return result


def memory_events(results_dir, label, component):
    before = read_key_values(Path(results_dir) / f"{label}-memory-events-{component}-before.txt")
    after = read_key_values(Path(results_dir) / f"{label}-memory-events-{component}-after.txt")
    return {"before": before, "after": after, "delta": numeric_delta(before, after)}


def db_status(results_dir, label):
    before = read_key_values(Path(results_dir) / f"{label}-db-status-before.tsv")
    after = read_key_values(Path(results_dir) / f"{label}-db-status-after.tsv")
    keys = [
        "MEMORY_USED",
        "MEMORY_USED_INITIAL",
        "INNODB_BUFFER_POOL_PAGES_TOTAL",
        "INNODB_BUFFER_POOL_PAGES_DATA",
        "INNODB_BUFFER_POOL_PAGES_FREE",
        "INNODB_BUFFER_POOL_READS",
        "INNODB_BUFFER_POOL_READ_REQUESTS",
        "THREADS_CONNECTED",
        "MAX_USED_CONNECTIONS",
        "THREADS_RUNNING",
        "CREATED_TMP_TABLES",
        "CREATED_TMP_DISK_TABLES",
        "INNODB_ROW_LOCK_WAITS",
        "INNODB_ROW_LOCK_TIME",
        "SLOW_QUERIES",
        "QUESTIONS",
    ]
    deltas = numeric_delta(before, after)
    return {
        "before": {key: before.get(key) for key in keys if key in before},
        "after": {key: after.get(key) for key in keys if key in after},
        "delta": {key: deltas[key] for key in keys if key in deltas},
    }


def db_variables(results_dir, label):
    values = read_key_values(Path(results_dir) / f"{label}-db-variables.tsv")
    keys = [
        "INNODB_BUFFER_POOL_SIZE",
        "TMP_TABLE_SIZE",
        "MAX_HEAP_TABLE_SIZE",
        "SORT_BUFFER_SIZE",
        "JOIN_BUFFER_SIZE",
        "MAX_CONNECTIONS",
        "THREAD_CACHE_SIZE",
        "TABLE_OPEN_CACHE",
        "TABLE_DEFINITION_CACHE",
        "PERFORMANCE_SCHEMA",
    ]
    return {key: values.get(key) for key in keys if key in values}


def enriched_run(results_dir, label):
    run = summarize_run(results_dir, label)
    run["memory_events"] = {component: memory_events(results_dir, label, component) for component in ("db", "backend", "edge")}
    run["db_status"] = db_status(results_dir, label)
    run["db_variables"] = db_variables(results_dir, label)
    return run


def component_container(run, suffix):
    return next((item for name, item in run["containers"].items() if name.endswith("-" + suffix)), {})


def median(values):
    values = [value for value in values if value is not None]
    return None if not values else round(statistics.median(values), 3)


def merged_status_counts(runs, key):
    counts = Counter()
    for run in runs:
        for row in run[key]:
            counts[(row["status"], row["admission_rejection"], row["ok"])] += row["count"]
    return [
        {"status": status, "admission_rejection": rejection, "ok": ok, "count": count}
        for (status, rejection, ok), count in sorted(counts.items(), key=lambda item: (-item[1], item[0]))
    ]


def admission_deltas(run):
    before = ((run.get("edge_metrics_before") or {}).get("oracle_admission") or {}).get("python-report") or {}
    after = ((run.get("edge_metrics_after") or {}).get("oracle_admission") or {}).get("python-report") or {}
    return {
        key: int(after.get(key, 0) - before.get(key, 0))
        for key in ("admitted_total", "queue_full_total", "queue_timeout_total")
    }


def abba_side_analysis(runs):
    report_events = {kind: median([run["event_counts"].get(kind, 0) for run in runs]) for kind in PYTHON_REPORT_KINDS}

    def per_minute(kind):
        return median([
            run["event_counts"].get(kind, 0) / (run["duration_seconds"] / 60.0) if run["duration_seconds"] else None
            for run in runs
        ])

    def error_rate(kind):
        return median([
            100.0 * run["event_errors"].get(kind, 0) / run["event_counts"][kind]
            for run in runs
            if run["event_counts"].get(kind)
        ])

    def infrastructure_errors(kind):
        values = []
        for run in runs:
            count = sum(
                row["count"]
                for row in run[f"{kind}_status_counts"]
                if not row["ok"] and row["status"] not in {"417"}
            )
            values.append(count)
        return median(values)

    def infrastructure_error_rate(kind):
        values = []
        for run in runs:
            count = sum(
                row["count"]
                for row in run[f"{kind}_status_counts"]
                if not row["ok"] and row["status"] not in {"417"}
            )
            if run["event_counts"].get(kind):
                values.append(100.0 * count / run["event_counts"][kind])
        return median(values)

    line_class = {}
    for line_count in sorted({key for run in runs for key in run["sale_line_class"]}, key=int):
        rows = [run["sale_line_class"][line_count] for run in runs if line_count in run["sale_line_class"]]
        line_class[line_count] = {
            key: median([row[key] for row in rows])
            for key in ("count", "error_count", "infrastructure_error_count", "median_seconds", "p95_seconds")
        }

    return {
        "run_count": len(runs),
        "total_rss_peak_mib_median": median([run["total_rss_peak_mib"] for run in runs]),
        "total_cgroup_current_max_sampled_mib_median": median([run["total_cgroup_current_max_sampled_mib"] for run in runs]),
        "slice_current_max_sampled_mib_median": median([run["slice_current_max_sampled_mib"] for run in runs]),
        "total_rss_steady_pre_median_mib_median": median([run["total_rss_steady_pre_median_mib"] for run in runs]),
        "db_rss_peak_mib_median": median([component_container(run, "db").get("rss_peak_mib") for run in runs]),
        "backend_rss_peak_mib_median": median([component_container(run, "backend").get("rss_peak_mib") for run in runs]),
        "edge_rss_peak_mib_median": median([component_container(run, "edge").get("rss_peak_mib") for run in runs]),
        "backend_oom_kill_count_median": median([run["memory_events"]["backend"]["delta"].get("oom_kill") for run in runs]),
        "db_oom_kill_count_median": median([run["memory_events"]["db"]["delta"].get("oom_kill") for run in runs]),
        "sale_count_median": median([run["event_counts"].get("sale", 0) for run in runs]),
        "sale_error_count_median": median([run["event_errors"].get("sale", 0) for run in runs]),
        "sale_per_minute_median": per_minute("sale"),
        "sale_error_rate_percent_median": error_rate("sale"),
        "sale_infrastructure_error_count_median": infrastructure_errors("sale"),
        "sale_infrastructure_error_rate_percent_median": infrastructure_error_rate("sale"),
        "sale_status_counts_merged": merged_status_counts(runs, "sale_status_counts"),
        "sale_line_class_median": line_class,
        "sale_p95_seconds_median": median([run["event_duration_p95_seconds"].get("sale") for run in runs]),
        "customer_search_count_median": median([run["event_counts"].get("customer_search", 0) for run in runs]),
        "customer_search_error_count_median": median([run["event_errors"].get("customer_search", 0) for run in runs]),
        "customer_search_per_minute_median": per_minute("customer_search"),
        "customer_search_error_rate_percent_median": error_rate("customer_search"),
        "python_report_counts_median": report_events,
        "python_report_status_counts_merged": merged_status_counts(runs, "python_report_status_counts"),
        "admission_deltas": [admission_deltas(run) for run in runs],
        "admission_counter_note": "admitted_total deltas include the two serial warmup report admissions in each run; queue-timeout deltas do not. Measurement-period upstream admissions are represented by the upstream 502 report rows.",
        "export_duration_seconds_median": median([(run["export"].get("duration") or 0) or None for run in runs]),
        "export_admission_seconds_median": median([(run["export"].get("admission_duration") or 0) or None for run in runs]),
        "export_generation_seconds_median": median([(run["export"].get("generation_duration") or 0) or None for run in runs]),
        "export_byte_identical_all": all(run["export"].get("byte_identical_to_pinned_baseline") for run in runs),
    }


def percent_change(candidate, baseline):
    if candidate is None or baseline in (None, 0):
        return None
    return round(100.0 * (candidate - baseline) / baseline, 2)


def abba_analysis(baseline_runs, candidate_runs):
    baseline = abba_side_analysis(baseline_runs)
    candidate = abba_side_analysis(candidate_runs)
    comparisons = {}
    for key in (
        "total_rss_peak_mib_median",
        "total_cgroup_current_max_sampled_mib_median",
        "slice_current_max_sampled_mib_median",
        "total_rss_steady_pre_median_mib_median",
        "db_rss_peak_mib_median",
        "backend_rss_peak_mib_median",
        "edge_rss_peak_mib_median",
        "backend_oom_kill_count_median",
        "sale_p95_seconds_median",
        "sale_per_minute_median",
        "sale_error_rate_percent_median",
        "sale_infrastructure_error_count_median",
        "sale_infrastructure_error_rate_percent_median",
        "customer_search_per_minute_median",
        "customer_search_error_rate_percent_median",
    ):
        comparisons[key] = {
            "baseline": baseline[key],
            "candidate": candidate[key],
            "percent_change": percent_change(candidate[key], baseline[key]),
        }
    return {
        "order": ["baseline", "candidate", "candidate", "baseline"],
        "baseline_runs": baseline_runs,
        "candidate_runs": candidate_runs,
        "baseline_analysis": baseline,
        "candidate_analysis": candidate,
        "comparisons": comparisons,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results-dir", default="/var/tmp/khitmee-w2-peak-ram-results")
    parser.add_argument("--baseline-label", default="")
    parser.add_argument("--candidate-label", default="")
    parser.add_argument("--combined-label", default="")
    parser.add_argument("--abba-baseline-label", action="append", default=[])
    parser.add_argument("--abba-candidate-label", action="append", default=[])
    parser.add_argument("--allocator-arm", action="append", default=[])
    parser.add_argument("--window-seconds", type=float, default=180.0)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--commit", default="")
    parser.add_argument("--candidate-binary", default="/var/tmp/khitmee-w2-peak-ram-bin/khitmee-edge-admission")
    parser.add_argument("--baseline-binary", default="/var/tmp/khitmee-w2-peak-ram-bin/khitmee-edge-base")
    parser.add_argument("--admission-decision", required=True)
    parser.add_argument("--mariadb-decision", required=True)
    parser.add_argument("--edge-decision", required=True)
    args = parser.parse_args()

    results_dir = Path(args.results_dir)
    baseline = summarize_run(results_dir, args.baseline_label) if args.baseline_label else None
    candidate = summarize_run(results_dir, args.candidate_label) if args.candidate_label else None
    arms = []
    for label in args.allocator_arm:
        arm = summarize_run(results_dir, label)
        arm["first_window"] = window_stats(results_dir / f"{label}-samples.json", args.window_seconds)
        arm["db_status"] = db_status(results_dir, label)
        arm["db_variables"] = db_variables(results_dir, label)
        arm["memory_events"] = {
            component: memory_events(results_dir, label, component) for component in ("db", "backend", "edge")
        }
        arms.append(arm)

    abba = None
    if args.abba_baseline_label and args.abba_candidate_label:
        abba = abba_analysis(
            [enriched_run(results_dir, label) for label in args.abba_baseline_label],
            [enriched_run(results_dir, label) for label in args.abba_candidate_label],
        )

    runs = {}
    if baseline:
        runs["baseline"] = baseline
    if candidate:
        runs["candidate_admission"] = candidate
    combined = None
    if args.combined_label:
        combined = summarize_run(results_dir, args.combined_label)
        runs["candidate_combined"] = combined

    commit = args.commit or subprocess.check_output(["git", "-C", str(args.repo), "rev-parse", "HEAD"], text=True).strip()
    receipt = {
        "schema": "edge-wave2-peak-ram-phase2-v1",
        "objective": "Validate bounded admission for memory-heavy Python fallback reports and assess the MariaDB and Edge memory envelopes under the radical 2 GiB profile.",
        "receipt_commit": commit,
        "implementation": {
            "commits": {
                "admission": ["9af2732c", "841c3c9e"],
                "measurement_harness": ["c2da3d0c", "4d131b3f", "7f680a79"],
                "mariadb_decay": ["a0b4cad7"],
                "decision_records": ["e8291ca7", "261ea816"],
            },
            "adr": "docs/adr/0015-oracle-fallback-report-admission.md",
            "module": "backend-rust/crates/khitmee-edge/src/oracle_admission.rs",
            "baseline_edge_binary_sha256": sha256_file(args.baseline_binary),
            "candidate_edge_binary_sha256": sha256_file(args.candidate_binary),
            "config_defaults": {
                "KHITMEE_ORACLE_REPORT_PERMITS": 1,
                "KHITMEE_ORACLE_REPORT_QUEUE": 1,
                "KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS": 30,
                "KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS": 5,
            },
            "mariadb_malloc_conf": "background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:0",
        },
        "pinned_export_oracle": {"bytes": EXPORT_BYTES, "sha256": EXPORT_SHA256},
        "runs": runs,
        "abba": abba,
        "candidate_memory_events": (
            {component: memory_events(results_dir, args.candidate_label, component) for component in ("db", "backend", "edge")}
            if candidate
            else None
        ),
        "combined_memory_events": (
            {component: memory_events(results_dir, args.combined_label, component) for component in ("db", "backend", "edge")}
            if combined
            else None
        ),
        "mariadb": {
            "candidate_status": db_status(results_dir, args.candidate_label) if candidate else None,
            "candidate_variables": db_variables(results_dir, args.candidate_label) if candidate else None,
            "candidate_first_window": (
                window_stats(results_dir / f"{args.candidate_label}-samples.json", args.window_seconds) if candidate else None
            ),
            "combined_status": db_status(results_dir, args.combined_label) if combined else None,
            "combined_variables": db_variables(results_dir, args.combined_label) if combined else None,
            "combined_first_window": (
                window_stats(results_dir / f"{args.combined_label}-samples.json", args.window_seconds) if combined else None
            ),
            "allocator_arms": arms,
            "allocator_arm_protocol": "Allocator arms were short workload-normalized runs with an intentional 30 second export cutoff; compare their fixed first-window statistics, not their full-run duration or export success.",
            "allocator_arm_configs": {
                "candidate-admission": {
                    "LD_PRELOAD": "/usr/lib/x86_64-linux-gnu/libjemalloc.so.2",
                    "MALLOC_CONF": "(MariaDB default)",
                },
                "db-nojemalloc": {"LD_PRELOAD": ""},
                "db-jemalloc-decay": {
                    "LD_PRELOAD": "/usr/lib/x86_64-linux-gnu/libjemalloc.so.2",
                    "MALLOC_CONF": "background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:0",
                },
            },
        },
        "decisions": {
            "python_fallback_report_admission": args.admission_decision,
            "mariadb_384_mib_envelope": args.mariadb_decision,
            "edge_memory_materiality": args.edge_decision,
        },
        "materiality_rule": "A changed component must account for at least 15 percent of the objective metric, or evidence must project at least 10 percent improvement.",
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    print(args.output)


if __name__ == "__main__":
    main()
