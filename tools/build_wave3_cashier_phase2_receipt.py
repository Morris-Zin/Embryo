#!/usr/bin/env python3
import argparse
import hashlib
import json
import re
import statistics
import subprocess
from datetime import datetime, timezone
from pathlib import Path


def read_json(path):
    return json.loads(Path(path).read_text())


def artifact(path):
    path = Path(path)
    if not path.exists():
        return None
    return {
        "path": str(path).replace("\\", "/"),
        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "bytes": path.stat().st_size,
    }


def git_output(*args):
    return subprocess.run(["git", *args], text=True, capture_output=True, check=False).stdout.strip()


def service_rows(containers):
    return {key: value for key, value in containers.items() if not key.startswith("_") and isinstance(value, dict)}


def verification_totals(verification):
    by_type = verification.get("by_type") or {}
    return {
        "missing": sum(int(row.get("missing") or 0) for row in by_type.values()),
        "duplicates": sum(int(row.get("duplicates") or 0) for row in by_type.values()),
        "confirmed": sum(int(row.get("confirmed") or 0) for row in by_type.values()),
        "found": sum(int(row.get("found") or 0) for row in by_type.values()),
    }


def summarize_run(run_id, analysis, verification):
    vouchers = analysis.get("vouchers") or {}
    latency = vouchers.get("latency") or {}
    containers = analysis.get("containers") or {}
    db = analysis.get("db") or {}
    edge = analysis.get("edge") or {}
    sale10 = (latency.get("salex10") or {}).get("duration_ms") or {}
    search = vouchers.get("search_duration_ms") or {}
    services = service_rows(containers)
    oom_kills = sum(int(row.get("oom_kill") or 0) for row in services.values())
    restarts = sum(int(row.get("restart_count") or 0) for row in services.values())
    totals = verification_totals(verification)
    dropped = (analysis.get("k6_summary") or {}).get("dropped_iterations")
    rowlock_ms = (db.get("counter_delta") or {}).get("Innodb_row_lock_time")
    elapsed = db.get("elapsed_seconds")
    primary_pass = bool(
        vouchers.get("started") == vouchers.get("completed")
        and not vouchers.get("rejected")
        and not vouchers.get("unknown")
        and not dropped
        and sale10.get("p95") is not None
        and sale10.get("p95") < 1500
        and search.get("p95") is not None
        and search.get("p95") < 300
        and verification.get("passed") is True
        and totals["missing"] == 0
        and totals["duplicates"] == 0
        and oom_kills == 0
        and restarts == 0
    )
    return {
        "run_id": run_id,
        "started": vouchers.get("started"),
        "completed": vouchers.get("completed"),
        "rejected": vouchers.get("rejected"),
        "unknown": vouchers.get("unknown"),
        "dropped_iterations": dropped,
        "max_observed_backlog": vouchers.get("max_observed_backlog"),
        "sale10_duration_ms": sale10,
        "sale50_duration_ms": (latency.get("salex50") or {}).get("duration_ms"),
        "sale200_duration_ms": (latency.get("salex200") or {}).get("duration_ms"),
        "transfer50_duration_ms": (latency.get("transferx50") or {}).get("duration_ms"),
        "purchase_receipt50_duration_ms": (latency.get("purchase_receiptx50") or {}).get("duration_ms"),
        "purchase_invoice50_duration_ms": (latency.get("purchase_invoicex50") or {}).get("duration_ms"),
        "search_duration_ms": search,
        "search_count": vouchers.get("search_count"),
        "cpu": containers.get("_total"),
        "service_cpu": {key: row.get("avg_cpu_cores") for key, row in sorted(services.items())},
        "service_memory_peak_mib": {key: row.get("memory_peak_mib") for key, row in sorted(services.items())},
        "oom_kills": oom_kills,
        "container_restarts": restarts,
        "innodb_row_lock_time_delta_ms": rowlock_ms,
        "innodb_row_lock_time_ms_per_wall_second": round(rowlock_ms / elapsed, 3) if rowlock_ms is not None and elapsed else None,
        "innodb_row_lock_waits_delta": (db.get("counter_delta") or {}).get("Innodb_row_lock_waits"),
        "lock_groups_weighted": db.get("lock_groups_weighted"),
        "edge_counters_delta": edge.get("counters_delta"),
        "fallback_reasons_delta": edge.get("fallback_reasons_delta"),
        "verification": {
            "passed": verification.get("passed"),
            "verifier": verification.get("verifier"),
            "defects": len(verification.get("defects") or []),
            "warnings": verification.get("warnings") or [],
            "retried_completed": verification.get("retried_completed"),
            "reconciled_completed": verification.get("reconciled_completed"),
            **totals,
        },
        "primary_objective_pass": primary_pass,
    }


def load_run(artifact_dir, run_id, results_dir):
    artifact_dir = Path(artifact_dir)
    results_dir = Path(results_dir)
    analysis_path = artifact_dir / f"{run_id}-analysis.json"
    attribution_path = artifact_dir / f"{run_id}-engine-attribution.jsonl"
    verification_path = artifact_dir / f"{run_id}-seasonal-verification.json"
    if not verification_path.exists():
        verification_path = results_dir / f"{run_id}-seasonal-verification.json"
    scorecard_path = artifact_dir / f"{run_id}-scorecard.md"
    if not scorecard_path.exists():
        scorecard_path = results_dir / f"{run_id}-scorecard.md"
    k6_summary_path = artifact_dir / f"{run_id}-k6-summary.json"
    if not k6_summary_path.exists():
        k6_summary_path = results_dir / f"{run_id}-k6-summary.json"
    analysis = read_json(analysis_path)
    verification = read_json(verification_path) if verification_path.exists() else {}
    row = summarize_run(run_id, analysis, verification)
    edge_log_path = artifact_dir / f"{run_id}-edge.log"
    if edge_log_path.exists():
        edge_log_text = edge_log_path.read_text(errors="replace")
        row["edge_log_evidence"] = {
            "pool_timeout_lines": edge_log_text.count("pool timed out"),
            "scheduler_tick_failure_lines": edge_log_text.count("scheduler dirty-rebuilder tick failed"),
        }
    early_abort_path = artifact_dir / f"{run_id}-early-abort-proof.json"
    if early_abort_path.exists():
        early = read_json(early_abort_path)
        row["early_abort_proof"] = {
            key: early.get(key)
            for key in ("result", "reason", "nearest_rank_failure_thresholds", "observed_when_stopped", "full_duration_schedule_counts")
        }
    row["artifacts"] = {
        "analysis": artifact(analysis_path),
        "engine_attribution": artifact(attribution_path),
        "seasonal_verification": artifact(verification_path),
        "scorecard": artifact(scorecard_path),
        "k6_summary": artifact(k6_summary_path),
        "edge_log": artifact(artifact_dir / f"{run_id}-edge.log"),
        "scheduler_log": artifact(artifact_dir / f"{run_id}-scheduler.log"),
        "scheduler_service_state": artifact(artifact_dir / f"{run_id}-scheduler-service-state.json"),
        "edge_inspect": artifact(artifact_dir / f"{run_id}-edge-inspect.json"),
        "scheduler_inspect": artifact(artifact_dir / f"{run_id}-scheduler-inspect.json"),
        "early_abort_proof": artifact(artifact_dir / f"{run_id}-early-abort-proof.json"),
    }
    return row


def parse_sequence(path):
    rows = []
    if not Path(path).exists():
        return rows
    pattern = re.compile(r"(?:run_done|arm_done) idx=(\d+) arm=(\w+) rc=(\d+) runid=(\S+)")
    for line in Path(path).read_text(errors="replace").splitlines():
        match = pattern.search(line)
        if match:
            rows.append({"idx": int(match.group(1)), "arm": match.group(2), "rc": int(match.group(3)), "run_id": match.group(4)})
    return rows


def median(values):
    values = list(values)
    return statistics.median(values) if values else None


def aggregate(rows):
    out = {}
    for arm in sorted({row["arm"] for row in rows}):
        group = [row for row in rows if row["arm"] == arm]
        summaries = [row["summary"] for row in group]
        out[arm] = {
            "runs": len(group),
            "primary_passes": sum(1 for row in summaries if row["primary_objective_pass"]),
            "sale10_p95_ms_values": [(row["sale10_duration_ms"] or {}).get("p95") for row in summaries],
            "sale10_p95_ms_median": median((row["sale10_duration_ms"] or {}).get("p95") for row in summaries),
            "sale10_mean_ms_median": median((row["sale10_duration_ms"] or {}).get("mean") for row in summaries),
            "search_p95_ms_values": [(row["search_duration_ms"] or {}).get("p95") for row in summaries],
            "search_p95_ms_median": median((row["search_duration_ms"] or {}).get("p95") for row in summaries),
            "completed_median": median(row["completed"] for row in summaries),
            "max_observed_backlog_max": max(row["max_observed_backlog"] or 0 for row in summaries),
            "row_lock_ms_per_wall_second_median": median(row["innodb_row_lock_time_ms_per_wall_second"] or 0 for row in summaries),
            "cpu_avg_cores_median": median((row["cpu"] or {}).get("avg_cpu_cores") or 0 for row in summaries),
            "missing_total": sum(row["verification"]["missing"] for row in summaries),
            "duplicates_total": sum(row["verification"]["duplicates"] for row in summaries),
            "rejected_total": sum(row["rejected"] or 0 for row in summaries),
            "unknown_total": sum(row["unknown"] or 0 for row in summaries),
            "foreground_scheduler_ticks_total": sum((((row["edge_counters_delta"] or {}).get("scheduler_ticks_total")) or 0) for row in summaries),
        }
    return out


def compare_arms(aggregated):
    baseline = aggregated.get("baseline")
    candidate = aggregated.get("candidate")
    if not baseline or not candidate:
        return {}

    def delta(key):
        if baseline.get(key) is None or candidate.get(key) is None:
            return None
        return round(candidate[key] - baseline[key], 4)

    def reduction(key):
        base = baseline.get(key)
        new = candidate.get(key)
        return round(100.0 * (base - new) / base, 2) if base else None

    return {
        "sale10_p95_ms_candidate_minus_baseline": delta("sale10_p95_ms_median"),
        "sale10_p95_percent_reduction": reduction("sale10_p95_ms_median"),
        "search_p95_ms_candidate_minus_baseline": delta("search_p95_ms_median"),
        "search_p95_percent_reduction": reduction("search_p95_ms_median"),
        "sale10_mean_ms_candidate_minus_baseline": delta("sale10_mean_ms_median"),
        "row_lock_wait_percent_reduction": reduction("row_lock_ms_per_wall_second_median"),
        "cpu_avg_cores_candidate_minus_baseline": delta("cpu_avg_cores_median"),
    }


def parity_summary(args):
    parity = {}
    if args.oracle_diff_json and Path(args.oracle_diff_json).exists():
        parity["rust_oracle_diff_json"] = artifact(args.oracle_diff_json)
        data = read_json(args.oracle_diff_json)
        parity["rust_oracle_diff_summary"] = {
            "mode": data.get("mode"),
            "passed": data.get("passed"),
            "persisted_write_check": data.get("persisted_write_check"),
            "execution_claim_counts": data.get("execution_claim_counts"),
            "case_count": len(data.get("cases") or []),
            "failed_cases": [case.get("case") for case in (data.get("cases") or []) if not case.get("passed")],
        }
    if args.oracle_diff_log and Path(args.oracle_diff_log).exists():
        parity["rust_oracle_diff_log"] = artifact(args.oracle_diff_log)
    if args.perf_parity_log and Path(args.perf_parity_log).exists():
        parity["perf_parity_log"] = artifact(args.perf_parity_log)
        text = Path(args.perf_parity_log).read_text(errors="replace")
        parity["perf_parity_summary"] = {
            "partial_pass": "PARITY_PARTIAL_PASS" in text,
            "full_pass": "PARITY_PASS" in text and "PARITY_PARTIAL_PASS" not in text,
            "failed": "PARITY_FAIL" in text,
            "persisted_writes_zero": "PARITY_PERSISTED_WRITE_CHECK" in text and '"persisted_writes": 0' in text,
        }
    if args.fast_check_log and Path(args.fast_check_log).exists():
        parity["fast_check_log"] = artifact(args.fast_check_log)
        parity["fast_check_pass"] = "FAIL" not in Path(args.fast_check_log).read_text(errors="replace")
    if args.cargo_test_log and Path(args.cargo_test_log).exists():
        parity["cargo_test_log"] = artifact(args.cargo_test_log)
        text = Path(args.cargo_test_log).read_text(errors="replace")
        parity["cargo_test_failed_markers"] = "test result: FAILED" in text or "error[E" in text
    return parity


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--artifact-dir", required=True)
    parser.add_argument("--results-dir", required=True)
    parser.add_argument("--sequence-log", required=True)
    parser.add_argument("--rate", type=int, required=True)
    parser.add_argument("--baseline-sha256", required=True)
    parser.add_argument("--candidate-sha256", required=True)
    parser.add_argument("--phase1-receipt", required=True)
    parser.add_argument("--oracle-diff-json", default="")
    parser.add_argument("--oracle-diff-log", default="")
    parser.add_argument("--perf-parity-log", default="")
    parser.add_argument("--fast-check-log", default="")
    parser.add_argument("--cargo-test-log", default="")
    parser.add_argument("--status", default="phase2_complete")
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    sequence_rows = parse_sequence(args.sequence_log)
    sequence = []
    for row in sequence_rows:
        try:
            summary = load_run(args.artifact_dir, row["run_id"], args.results_dir)
        except FileNotFoundError:
            continue
        sequence.append({**row, "summary": summary})
    aggregated = aggregate(sequence)
    comparison = compare_arms(aggregated)
    parity = parity_summary(args)

    candidate = aggregated.get("candidate") or {}
    baseline = aggregated.get("baseline") or {}
    candidate_passes = candidate.get("primary_passes") or 0
    baseline_passes = baseline.get("primary_passes") or 0
    candidate_runs = candidate.get("runs") or 0
    improvement = bool(candidate_runs and candidate_passes == candidate_runs and baseline_passes == 0)
    parity_ok = bool(
        (parity.get("rust_oracle_diff_summary") or {}).get("passed")
        and ((parity.get("rust_oracle_diff_summary") or {}).get("persisted_write_check") or {}).get("persisted_writes") == 0
        and (parity.get("perf_parity_summary") or {}).get("partial_pass")
        and (parity.get("perf_parity_summary") or {}).get("persisted_writes_zero")
        and parity.get("fast_check_pass") is True
        and parity.get("cargo_test_failed_markers") is False
    )
    if improvement and parity_ok:
        recommendation = "enable_candidate_for_wave3_cashier_throughput"
        rationale = "both candidate arms pass the primary inventory-valid throughput gates at the baseline-failing rate while both paired baseline arms fail, and all rollback/live parity gates pass with zero persisted writes"
    elif candidate_passes > baseline_passes:
        recommendation = "inconclusive_partial_improvement"
        rationale = "candidate passes more paired arms than baseline, but not every candidate arm passes or parity evidence is incomplete"
    else:
        recommendation = "do_not_enable_as_a_throughput_fix_on_current_evidence"
        rationale = "the candidate does not convert the baseline-failing rate into consistent primary-gate passes"

    receipt = {
        "schema_version": 1,
        "status": args.status,
        "updated_at_utc": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
        "git": {"branch": git_output("branch", "--show-current"), "head_at_receipt_build": git_output("rev-parse", "HEAD")},
        "phase1_receipt": artifact(args.phase1_receipt),
        "environment_evidence": {
            "effective_cgroup_limits": artifact(Path(args.artifact_dir) / "effective-cgroup-limits-phase2.json"),
            "edge_binary_sha256": artifact(Path(args.artifact_dir) / "edge-binary-sha256.json"),
        },
        "objective": {
            "rate_vouchers_per_minute": args.rate,
            "primary_gates": [
                "all scheduled vouchers complete exactly once; zero missing, duplicate, rejected or unresolved vouchers",
                "zero dropped iterations, OOM kills or container restarts",
                "10-line sale submit-to-committed-confirmation p95 < 1500 ms",
                "search p95 < 300 ms",
            ],
        },
        "change": {
            "adr": "docs/adr/0021-isolated-scheduler-database-pool.md",
            "summary": "separate the dirty-range scheduler into a low-priority scheduler-only process with its own bounded database pool while the foreground Edge process keeps a two-connection HTTP pool",
        },
        "arms": {
            "baseline": {"edge_binary_sha256": args.baseline_sha256, "embedded_scheduler": "enabled", "scheduler_service": "inactive sleep shim"},
            "candidate": {"edge_binary_sha256": args.candidate_sha256, "embedded_scheduler": "disabled", "scheduler_service": "scheduler-only Rust process, pool max 3, memory limit 32 MiB"},
            "constant_controls": [
                "same inventory-valid pristine private fixture restored before every arm",
                "same seasonal seed w2-cashier-throughput-v1 and baseline-only workload",
                "foreground KHITMEE_DB_POOL_MAX=2",
                "same private cgroup envelope on CPUs 9,11 with 2 GiB memory",
                "innodb_flush_log_at_trx_commit=1",
            ],
        },
        "decision": {
            "correctness_and_parity_qualification": "pass" if parity_ok else "fail_or_incomplete",
            "throughput_improvement_demonstrated": improvement,
            "enablement_recommendation": recommendation,
            "rationale": rationale,
        },
        "abba": {
            "rate_vouchers_per_minute": args.rate,
            "order": [row["arm"] for row in sequence],
            "sequence_log": artifact(args.sequence_log),
            "runs": sequence,
            "aggregate_by_arm": aggregated,
            "comparison_candidate_vs_baseline": comparison,
        },
        "parity": parity,
        "teardown_log": artifact(Path(args.artifact_dir) / "teardown" / "final-teardown.log"),
        "limitations": [
            "two repetitions per arm bound run-to-run noise at this rate but do not prove unmeasured rates",
            "Python purchase savedocs do not consume the Edge pool in this topology",
            "the candidate relocates existing scheduler work into a 32 MiB service inside the unchanged 2 vCPU/2 GiB cgroup envelope; it does not receive unrestricted extra resources",
            "k6 nonzero exit status may include nonprimary seasonal thresholds; the decision uses the explicit primary gates above",
            "baseline arm 2 was stopped early only after nearest-rank primary-gate failure was mathematically certain; its early-abort artifact records the count bound and observed excess",
        ],
    }

    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", newline="\n")
    print(out)


if __name__ == "__main__":
    main()
