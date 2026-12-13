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
    gate_failures = []
    if vouchers.get("started") is None or vouchers.get("started") != vouchers.get("completed"):
        gate_failures.append("started_completed_mismatch")
    if vouchers.get("rejected") != 0:
        gate_failures.append("rejected_vouchers")
    if vouchers.get("unknown") != 0:
        gate_failures.append("unknown_vouchers")
    if (dropped or 0) != 0:
        gate_failures.append("dropped_iterations")
    if sale10.get("p95") is None or sale10.get("p95") >= 1500:
        gate_failures.append("sale10_p95")
    if search.get("p95") is None or search.get("p95") >= 300:
        gate_failures.append("search_p95")
    if verification.get("passed") is not True or totals["missing"] != 0 or totals["duplicates"] != 0:
        gate_failures.append("independent_exact_once_verification")
    if oom_kills != 0:
        gate_failures.append("oom_kills")
    if restarts != 0:
        gate_failures.append("container_restarts")
    primary_pass = not gate_failures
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
        "primary_gate_failures": gate_failures,
    }


def lock_family(table):
    if "tabItem" in table:
        return "item"
    if "tabSeries" in table:
        return "series"
    if "tabStock Ledger Entry" in table:
        return "stock_ledger_entry"
    if "tabBin" in table:
        return "bin"
    return "other"


def endpoint_kind(host):
    if host == "localhost":
        return "edge"
    if host:
        return "python"
    return "unknown"


def lock_family_pair_counts(attribution_path):
    counts = {}
    path = Path(attribution_path)
    if not path.exists():
        return counts
    for line in path.read_text(errors="replace").splitlines():
        try:
            sample = json.loads(line)
        except json.JSONDecodeError:
            continue
        for wait in ((sample.get("db_trx") or {}).get("waits") or []):
            pair = endpoint_kind(wait.get("requesting_host") or "") + "->" + endpoint_kind(wait.get("blocking_host") or "")
            key = lock_family(wait.get("lock_table") or "") + "|" + pair
            counts[key] = counts.get(key, 0) + 1
    return counts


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
    row["lock_wait_family_pair_rows"] = lock_family_pair_counts(attribution_path)
    admission_path = artifact_dir / f"{run_id}-admission-final.json"
    if admission_path.exists():
        row["oracle_admission_final"] = read_json(admission_path)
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
        "admission_final": artifact(artifact_dir / f"{run_id}-admission-final.json"),
        "purchase_overlap_analysis": artifact(artifact_dir / f"{run_id}-purchase-overlap-analysis.json"),
        "python_lock_analysis": artifact(artifact_dir / f"{run_id}-python-lock-analysis.json"),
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

    def stock_lane(summary):
        return (summary.get("oracle_admission_final") or {}).get("python-stock-write") or {}

    for arm in sorted({row["arm"] for row in rows}):
        group = [row for row in rows if row["arm"] == arm]
        summaries = [row["summary"] for row in group]
        gate_failure_counts = {}
        lock_family_pair_totals = {}
        edge_python_lock_family_rows = {}
        sampled_wait_rows = 0
        for row in summaries:
            for failure in row.get("primary_gate_failures") or []:
                gate_failure_counts[failure] = gate_failure_counts.get(failure, 0) + 1
            for key, count in (row.get("lock_wait_family_pair_rows") or {}).items():
                lock_family_pair_totals[key] = lock_family_pair_totals.get(key, 0) + count
                sampled_wait_rows += count
                family, pair = key.split("|", 1)
                if pair == "edge->python":
                    edge_python_lock_family_rows[family] = edge_python_lock_family_rows.get(family, 0) + count
        out[arm] = {
            "lock_wait_family_pair_rows": lock_family_pair_totals,
            "edge_python_lock_family_rows": edge_python_lock_family_rows,
            "sampled_wait_rows": sampled_wait_rows,
            "primary_gate_failure_counts": gate_failure_counts,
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
            "dropped_iterations_total": sum(row["dropped_iterations"] or 0 for row in summaries),
            "unknown_total": sum(row["unknown"] or 0 for row in summaries),
            "foreground_scheduler_ticks_total": sum((((row["edge_counters_delta"] or {}).get("scheduler_ticks_total")) or 0) for row in summaries),
            "edge_errors_total": sum((((row["edge_counters_delta"] or {}).get("errors_total")) or 0) for row in summaries),
            "fallback_proxy_total": sum((((row["edge_counters_delta"] or {}).get("fallback_proxy_total")) or 0) for row in summaries),
            "direct_proxy_total": sum((((row["edge_counters_delta"] or {}).get("direct_proxy_total")) or 0) for row in summaries),
            "transfer_p95_ms_median": median((row["transfer50_duration_ms"] or {}).get("p95") for row in summaries),
            "purchase_receipt_p95_ms_median": median((row["purchase_receipt50_duration_ms"] or {}).get("p95") for row in summaries),
            "purchase_invoice_p95_ms_median": median((row["purchase_invoice50_duration_ms"] or {}).get("p95") for row in summaries),
            "python_stock_write_admitted_total": sum(int(stock_lane(row).get("admitted_total") or 0) for row in summaries),
            "python_stock_write_queue_full_total": sum(int(stock_lane(row).get("queue_full_total") or 0) for row in summaries),
            "python_stock_write_queue_timeout_total": sum(int(stock_lane(row).get("queue_timeout_total") or 0) for row in summaries),
            "python_stock_write_avg_wait_ms_median": median(float(stock_lane(row).get("avg_wait_ms") or 0.0) for row in summaries),
            "python_stock_write_waiting_final_max": max(int(stock_lane(row).get("waiting") or 0) for row in summaries),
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
        "fallback_proxy_percent_reduction": reduction("fallback_proxy_total"),
        "edge_errors_candidate_minus_baseline": (candidate.get("edge_errors_total") or 0) - (baseline.get("edge_errors_total") or 0),
        "cpu_avg_cores_candidate_minus_baseline": delta("cpu_avg_cores_median"),
        "transfer_p95_percent_reduction": reduction("transfer_p95_ms_median"),
        "purchase_receipt_p95_percent_reduction": reduction("purchase_receipt_p95_ms_median"),
        "purchase_invoice_p95_percent_reduction": reduction("purchase_invoice_p95_ms_median"),
    }


def parity_summary(args):
    parity = {}
    if args.gate_environment and Path(args.gate_environment).exists():
        parity["gate_environment"] = artifact(args.gate_environment)
        parity["gate_environment_values"] = read_json(args.gate_environment)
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
        log_text = Path(args.fast_check_log).read_text(errors="replace")
        rc = Path(args.fast_check_rc).read_text().strip() if args.fast_check_rc and Path(args.fast_check_rc).exists() else None
        parity["fast_check_rc"] = int(rc) if rc is not None and rc.isdigit() else None
        parity["fast_check_rc_file"] = artifact(args.fast_check_rc) if args.fast_check_rc else None
        parity["fast_check_pass"] = parity["fast_check_rc"] == 0 and "FAIL" not in log_text
    if args.cargo_test_log and Path(args.cargo_test_log).exists():
        parity["cargo_test_log"] = artifact(args.cargo_test_log)
        text = Path(args.cargo_test_log).read_text(errors="replace")
        rc = Path(args.cargo_test_rc).read_text().strip() if args.cargo_test_rc and Path(args.cargo_test_rc).exists() else None
        parity["cargo_test_rc"] = int(rc) if rc is not None and rc.isdigit() else None
        parity["cargo_test_rc_file"] = artifact(args.cargo_test_rc) if args.cargo_test_rc else None
        parity["cargo_test_failed_markers"] = parity["cargo_test_rc"] != 0 or "test result: FAILED" in text or "error[E" in text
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
    parser.add_argument("--source-commit", required=True)
    parser.add_argument("--harness-commit", default="")
    parser.add_argument("--gate-environment", default="")
    parser.add_argument("--oracle-diff-json", default="")
    parser.add_argument("--oracle-diff-log", default="")
    parser.add_argument("--perf-parity-log", default="")
    parser.add_argument("--fast-check-log", default="")
    parser.add_argument("--fast-check-rc", default="")
    parser.add_argument("--cargo-test-log", default="")
    parser.add_argument("--cargo-test-rc", default="")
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
    baseline_runs = baseline.get("runs") or 0
    baseline_failures = baseline_runs - baseline_passes
    repetition_rule_complete = candidate_runs == 4 and baseline_runs == 4
    repetition_rule_candidate_pass = candidate_passes >= 3
    repetition_rule_baseline_fails = baseline_failures >= 3
    parity_ok = bool(
        (parity.get("rust_oracle_diff_summary") or {}).get("passed")
        and ((parity.get("rust_oracle_diff_summary") or {}).get("persisted_write_check") or {}).get("persisted_writes") == 0
        and (parity.get("perf_parity_summary") or {}).get("partial_pass")
        and (parity.get("perf_parity_summary") or {}).get("persisted_writes_zero")
        and parity.get("fast_check_pass") is True
        and parity.get("cargo_test_failed_markers") is False
    )
    row_lock_reduction = (comparison.get("row_lock_wait_percent_reduction") or 0) if comparison else 0
    sale_reduction = (comparison.get("sale10_p95_percent_reduction") or 0) if comparison else 0
    search_reduction = (comparison.get("search_p95_percent_reduction") or 0) if comparison else 0
    material_improvement = row_lock_reduction >= 15 or sale_reduction >= 15 or search_reduction >= 15
    repetition_rule_adopt = bool(
        repetition_rule_complete
        and repetition_rule_candidate_pass
        and repetition_rule_baseline_fails
        and parity_ok
        and material_improvement
    )
    if repetition_rule_adopt:
        recommendation = "adopt_default_off_opt_in_bin_first_mode_at_200_vouchers_per_minute"
        rationale = "the pre-stated repetition rule passes: at least 3 of 4 candidate repetitions pass every primary gate, at least 3 of 4 baseline repetitions fail, exact rollback/live parity passes with zero persisted writes, and the candidate materially reduces the measured bottleneck family"
    elif repetition_rule_complete and material_improvement and candidate_passes > baseline_passes:
        recommendation = "defer_bin_first_mode_pending_reliability_or_necessity_evidence"
        rationale = "the candidate materially improves the measured bottleneck but does not satisfy the pre-stated 3-of-4 candidate-pass and 3-of-4 baseline-failure adoption rule"
    elif repetition_rule_complete:
        recommendation = "reject_bin_first_mode_as_a_200_vouchers_per_minute_throughput_fix"
        rationale = "the completed four-repetition comparison does not satisfy the pre-stated adoption rule and does not show sufficient paired benefit"
    else:
        recommendation = "defer_bin_first_mode_repetition_evidence_incomplete"
        rationale = "the four-candidate/four-baseline repetition set required by the pre-stated decision rule is incomplete"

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
            "adr": "docs/adr/0023-fastpath-bin-first-stock-locks.md",
            "summary": "default-off Rust fast-path Bin-first locking with nonlocking Item metadata reads, measured on the evidence-selected one-permit Python stock-write admission lane",
            "product_source_commit": args.source_commit,
            "measurement_harness_commit": args.harness_commit,
        },
        "arms": {
            "baseline": {"edge_binary_sha256": args.baseline_sha256, "stock_write_admission": "one executing permit, queue 8, queue timeout 30 s", "fastpath_bin_first": False, "stock_lock_protocol": "legacy"},
            "candidate": {"edge_binary_sha256": args.candidate_sha256, "stock_write_admission": "one executing permit, queue 8, queue timeout 30 s", "fastpath_bin_first": True, "stock_lock_protocol": "bin_first_stock_rows_with_nonlocking_item_metadata"},
            "constant_controls": [
                "same inventory-valid pristine private fixture restored before every arm",
                "same seasonal seed w2-cashier-throughput-v1 and baseline-only workload",
                "foreground KHITMEE_DB_POOL_MAX=2",
                "embedded foreground scheduler disabled; wave-3 isolated scheduler service active in both arms",
                "same nginx savedocs routing through Edge in both arms",
                "same private cgroup envelope on CPUs 9,11 with 2 GiB memory",
                "innodb_flush_log_at_trx_commit=1",
            ],
        },
        "decision": {
            "correctness_and_parity_qualification": "pass" if parity_ok else "fail_or_incomplete",
            "candidate_primary_passes": candidate_passes,
            "baseline_primary_passes": baseline_passes,
            "candidate_repetitions": candidate_runs,
            "baseline_repetitions": baseline_runs,
            "baseline_primary_failures": baseline_failures,
            "pre_stated_repetition_rule": "adopt only if at least 3 of 4 candidate repetitions pass every primary gate and at least 3 of 4 baseline repetitions fail",
            "pre_stated_repetition_rule_complete": repetition_rule_complete,
            "pre_stated_repetition_rule_candidate_pass": repetition_rule_candidate_pass,
            "pre_stated_repetition_rule_baseline_fails": repetition_rule_baseline_fails,
            "ceiling_200_candidate_proven": repetition_rule_adopt,
            "material_paired_improvement": material_improvement,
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
        "source_commit": args.source_commit,
        "teardown_log": artifact(Path(args.artifact_dir) / "teardown" / "final-teardown.log"),
        "limitations": [
            "two candidate and two baseline 10-minute repetitions bound run-to-run noise at 200 vouchers/min but do not prove unmeasured rates or longer endurance windows",
            "the baseline is the evidence-selected one-permit Python stock-write admission lane with legacy hooks, not the lock-only or two-permit decomposition arms",
            "latency gates use the workload's canonical duration_ms submit-to-committed-confirmation measure, which includes the configured simulated Singapore RTT; server_duration_ms and scheduled_to_confirmation_ms remain separate diagnostic fields",
            "the candidate removes Rust fast-path Item lock waits only; sales-series serialization and Stock Ledger Entry insertion/repost contention are intentionally unchanged",
            "concurrent Item-master mutations and nonparticipating writers remain outside the certified stable-master/cooperative-writer envelope",
            "k6 nonzero exit status may include nonprimary seasonal purchase/search thresholds; the decision uses the explicit primary gates above",
        ],
    }

    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", newline="\n")
    print(out)


if __name__ == "__main__":
    main()
