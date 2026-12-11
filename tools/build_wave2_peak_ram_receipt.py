#!/usr/bin/env python3
"""Build the wave-2 peak-RAM Phase-1 receipt from private probe summaries."""

import argparse
import hashlib
import json
import statistics
import subprocess
from pathlib import Path

MIB = 1024 * 1024


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def mib(value):
    return None if value is None else round(value / MIB, 3)


def phase_rows(samples, start, end):
    return [row for row in samples if start <= row["t"] < end]


def container_window(samples, containers, start, end):
    rows = phase_rows(samples, start, end)
    result = {"start": round(start, 3), "end": round(end, 3), "sample_count": len(rows), "containers": {}}
    if not rows:
        return result
    result["total_rss_median"] = mib(statistics.median(row["total_rss"] for row in rows))
    result["total_rss_max"] = mib(max(row["total_rss"] for row in rows))
    slice_values = [(row.get("slice") or {}).get("current") for row in rows]
    slice_values = [value for value in slice_values if value is not None]
    if slice_values:
        result["slice_current_median"] = mib(statistics.median(slice_values))
        result["slice_current_max"] = mib(max(slice_values))
    for name in containers:
        values = [row["containers"][name]["rss"] for row in rows if name in row["containers"]]
        if not values:
            continue
        result["containers"][name] = {
            "rss_median": mib(statistics.median(values)),
            "rss_max": mib(max(values)),
        }
    return result


def event_window(events, kind):
    matching = [event for event in events if event["kind"] == kind]
    if not matching:
        return None
    return min(event["start"] for event in matching), max(event["end"] for event in matching)


def analyze_samples(path, containers):
    data = json.loads(Path(path).read_text())
    samples = data["samples"]
    events = data["events"]
    enqueue = None
    for event in events:
        if (
            event["kind"] == "export_enqueue"
            and event.get("status_body") in {"Queued", "Running", "Completed"}
            and (enqueue is None or event["start"] < enqueue["start"])
        ):
            enqueue = event
    downloads = [event for event in events if event["kind"] == "export_download"]
    if enqueue is None:
        return {}
    admission_start = enqueue["start"]
    admission_end = enqueue["end"]
    download_start = downloads[0]["start"] if downloads else samples[-1]["t"]
    download_end = downloads[0]["end"] if downloads else samples[-1]["t"]
    duration = samples[-1]["t"]
    return {
        "export_timing": {
            "admission_start_seconds": round(admission_start, 3),
            "admission_end_seconds": round(admission_end, 3),
            "admission_duration_seconds": round(admission_end - admission_start, 3),
            "post_admission_generation_duration_seconds": round(download_start - admission_end, 3),
            "download_duration_seconds": round(download_end - download_start, 3),
        },
        "phases": {
            "pre_export": container_window(samples, containers, 3.0, admission_start),
            "export_admission": container_window(samples, containers, admission_start, admission_end),
            "export_generation": container_window(samples, containers, admission_end, download_start),
            "export_download": container_window(samples, containers, download_start, download_end),
            "post_export": container_window(samples, containers, download_end, duration),
        },
    }



def read_tsv_status(path):
    if not path or not Path(path).exists():
        return {}
    result = {}
    for line in Path(path).read_text(errors="replace").splitlines():
        parts = line.split("	")
        if len(parts) >= 2:
            try:
                result[parts[0].upper()] = float(parts[1])
            except ValueError:
                result[parts[0].upper()] = parts[1]
    return result


def status_delta(before, after):
    result = {}
    for key, after_value in after.items():
        before_value = before.get(key)
        if isinstance(before_value, float) and isinstance(after_value, float):
            result[key] = after_value - before_value
    return result


def container_attribution(summary):
    total_peak = summary["total_rss_peak"]
    peak_row = summary["top_total_rss_samples"][0]
    rows = []
    for name, item in sorted(summary["container_summary"].items()):
        peak = item["rss_peak"]
        steady = item["rss_steady_pre_median"]
        rows.append(
            {
                "container": name,
                "rss_steady_pre_median_mib": mib(steady),
                "rss_peak_mib": mib(peak),
                "rss_delta_mib": mib(None if peak is None or steady is None else peak - steady),
                "rss_peak_at_seconds": round(item["rss_peak_at"], 3),
                "share_of_total_peak_percent": round((100.0 * peak / total_peak), 2) if total_peak else None,
                "rss_at_total_peak_mib": mib(peak_row["container_rss"].get(name)),
                "active_request_classes_at_own_peak": item["active_request_classes_at_rss_peak"],
                "cgroup_current_max_sampled_mib": mib(item["cgroup_current_max_sampled"]),
                "anon_max_sampled_mib": mib(item.get("anon_max_sampled")),
                "file_cache_max_sampled_mib": mib(item.get("file_cache_max_sampled")),
                "cgroup_memory_peak_end_mib": mib(summary["run"]["cgroup_memory_peak_at_end"].get(name)),
                "processes_at_rss_peak": item.get("rss_peak_process_count"),
                "root_rss_at_peak_mib": mib(item.get("rss_peak_root")),
                "child_rss_at_peak_mib": mib(item.get("rss_peak_children")),
                "anon_at_peak_mib": mib(item.get("rss_peak_anon")),
                "file_cache_at_peak_mib": mib(item.get("rss_peak_file_cache")),
                "kernel_at_peak_mib": mib(item.get("rss_peak_kernel")),
            }
        )
    rows.sort(key=lambda row: row["rss_peak_mib"] or 0, reverse=True)
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("summaries", nargs="+", type=Path)
    parser.add_argument("--samples", type=Path)
    parser.add_argument("--db-status-before", type=Path)
    parser.add_argument("--db-status-after", type=Path)
    parser.add_argument("--commit", default=None)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--edge-binary", default="/var/tmp/khitmee-w2-peak-ram-bin/khitmee-edge-base")
    parser.add_argument("--decision", default="pending")
    parser.add_argument("--projection", default="pending")
    parser.add_argument("--database-volume", default="khitmee-w2-peak-ram-db-data")
    parser.add_argument("--note", action="append", default=[])
    args = parser.parse_args()

    runs = []
    for path in args.summaries:
        summary = json.loads(path.read_text())
        run = {
            "label": summary["run"]["run_id"],
            "summary_path": str(path),
            "summary_sha256": sha256_file(path),
            "duration_seconds": round(summary["duration_seconds"], 3),
            "sample_count": summary["sample_count"],
            "sample_interval_seconds": summary["workload"]["sample_interval_seconds"],
            "total_rss_peak_mib": mib(summary["total_rss_peak"]),
            "total_rss_peak_at_seconds": round(summary["total_rss_peak_at"], 3),
            "total_rss_steady_pre_median_mib": mib(summary["total_rss_steady_pre_median"]),
            "total_cgroup_current_max_sampled_mib": mib(summary["total_cgroup_current_max_sampled"]),
            "slice_current_max_sampled_mib": mib(summary.get("slice_current_max_sampled")),
            "slice_current_max_at_seconds": None if summary.get("slice_current_max_at") is None else round(summary["slice_current_max_at"], 3),
            "active_request_classes_at_total_rss_peak": summary["active_request_classes_at_total_rss_peak"],
            "active_request_classes_at_slice_peak": summary.get("active_request_classes_at_slice_peak"),
            "event_counts": summary["event_counts"],
            "event_errors": summary["event_errors"],
            "event_duration_median_seconds": summary["event_duration_median_seconds"],
            "event_duration_p95_seconds": summary["event_duration_p95_seconds"],
            "export": dict(summary["export"], pinned_baseline={
                "bytes": 211340076,
                "rows": 1346850,
                "sha256": "d332c8fe19ba07ada175b2d6a851ca864ead6a72581957153e22ad1236dd0a70",
                "byte_identical": summary["export"].get("bytes") == 211340076 and summary["export"].get("sha256") == "d332c8fe19ba07ada175b2d6a851ca864ead6a72581957153e22ad1236dd0a70",
            }),
            "workload": summary["workload"],
            "client_users": summary["run"]["client_users"],
            "containers": container_attribution(summary),
            "sampler_errors": summary["run"]["sampler_errors"],
            "edge_metrics_before": summary["run"].get("edge_metrics_before"),
            "edge_metrics_after": summary["run"].get("edge_metrics_after"),
        }
        runs.append(run)

    containers = [item["container"] for item in runs[0]["containers"]]
    sample_analysis = analyze_samples(args.samples, containers) if args.samples else {}
    phases = sample_analysis.get("phases", {})
    peaks = [run["total_rss_peak_mib"] for run in runs]
    steadies = [run["total_rss_steady_pre_median_mib"] for run in runs]
    edge_peaks = []
    backend_peaks = []
    for run in runs:
        for item in run["containers"]:
            if item["container"].endswith("-edge"):
                edge_peaks.append(item["rss_peak_mib"])
            if item["container"].endswith("-backend"):
                backend_peaks.append(item["rss_peak_mib"])

    if args.commit:
        commit = args.commit
    else:
        commit = subprocess.check_output(["git", "-C", str(args.repo), "rev-parse", "HEAD"], text=True).strip()
    receipt = {
        "schema": "edge-wave2-peak-ram-bottleneck-v1",
        "objective": "Reduce whole-process peak resident memory of the Rust Edge process and the whole 2 vCPU / 2 GiB stack during a concurrent mixed workload.",
        "baseline_commit": commit,
        "baseline_edge_binary_sha256": sha256_file(args.edge_binary),
        "tooling_sha256": {
            "tools/edge_memory_probe.py": sha256_file(args.repo / "tools/edge_memory_probe.py"),
            "perf-suite/scripts/wave2_peak_ram_stack.sh": sha256_file(args.repo / "perf-suite/scripts/wave2_peak_ram_stack.sh"),
            "perf-suite/scripts/wave2_peak_ram_measure.sh": sha256_file(args.repo / "perf-suite/scripts/wave2_peak_ram_measure.sh"),
        },
        "commands": [
            "flock /tmp/khitmee-wave2-heavy.lock bash perf-suite/scripts/wave2_peak_ram_measure.sh baseline khitmee-edge-base 18130",
            "python3 tools/edge_memory_probe.py --base-url http://127.0.0.1:18130 --site bench-loadtest.localhost --manifest /var/tmp/khitmee-w2-peak-ram-sites/bench-loadtest.localhost/private/files/seed_manifest.json --sample-interval 0.05",
        ],
        "fixture": {
            "site": "bench-loadtest.localhost",
            "private_database_volume": args.database_volume,
            "private_stack_prefix": "khitmee-w2-peak-ram-",
            "cgroup_parent": "khitmeew2peakram.slice",
            "cgroup_boundary": {"cpu_max": "200000 100000", "memory_max_bytes": 2147483648, "memory_swap_max_bytes": 0},
            "export_segment_cache": "private khitmee_profit_segments directory moved aside before the run so the measured full-year export is cold",
            "seasonal_actors": "fixture cashier, two summary readers, and export requester; credentials supplied from the operator actor file without recording secrets",
        },
        "runs": runs,
        "aggregate": {
            "run_count": len(runs),
            "total_rss_peak_mib_median": round(statistics.median(peaks), 3),
            "total_rss_peak_mib_min": round(min(peaks), 3),
            "total_rss_peak_mib_max": round(max(peaks), 3),
            "total_rss_steady_pre_median_mib_median": round(statistics.median(steadies), 3),
            "edge_rss_peak_mib_median": round(statistics.median(edge_peaks), 3),
            "backend_rss_peak_mib_median": round(statistics.median(backend_peaks), 3),
        },
        "phase_attribution": phases,
        "export_timing": sample_analysis.get("export_timing", {}),
        "notes": args.note,
        "database_status": {
            "before": read_tsv_status(args.db_status_before),
            "after": read_tsv_status(args.db_status_after),
            "delta": status_delta(read_tsv_status(args.db_status_before), read_tsv_status(args.db_status_after)),
        },
        "materiality": {
            "threshold": "the changed component must account for at least 15% of the objective metric under this workload, or evidence must project at least a 10% improvement",
            "decision": args.decision,
            "projection_before_implementation": args.projection,
        },
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(json.dumps({"output": str(args.output), "runs": len(runs), "total_rss_peak_mib_median": receipt["aggregate"]["total_rss_peak_mib_median"]}, sort_keys=True))


if __name__ == "__main__":
    main()
