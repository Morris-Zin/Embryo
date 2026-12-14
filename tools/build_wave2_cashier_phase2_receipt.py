#!/usr/bin/env python3
"""Build the wave-2 cashier-throughput Phase-2 paired-measurement receipt."""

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


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def artifact(path):
    path = Path(path)
    digest = sha256_file(path)
    size = path.stat().st_size
    display_path = path
    verification_root = Path("docs/verification/wave2-cashier-throughput")
    for candidate in (
        verification_root / path.name,
        verification_root / "required-gates" / path.name,
        verification_root / "teardown" / path.name,
    ):
        if candidate.exists() and candidate.stat().st_size == size and sha256_file(candidate) == digest:
            display_path = candidate
            break
    return {"path": str(display_path), "sha256": digest, "bytes": size}


def first_glob(directory, pattern):
    rows = sorted(Path(directory).glob(pattern))
    return rows[-1] if rows else None


def verification_totals(verification):
    by_type = verification.get("by_type") or {}
    return {
        "missing": sum(int(row.get("missing") or 0) for row in by_type.values()),
        "duplicates": sum(int(row.get("duplicates") or 0) for row in by_type.values()),
        "confirmed": sum(int(row.get("confirmed") or 0) for row in by_type.values()),
        "found": sum(int(row.get("found") or 0) for row in by_type.values()),
    }


def summarize_analysis(run_id, analysis, verification, admission):
    vouchers = analysis.get("vouchers") or {}
    containers = analysis.get("containers") or {}
    db = analysis.get("db") or {}
    edge = analysis.get("edge") or {}
    latency = vouchers.get("latency") or {}
    sale10 = (latency.get("salex10") or {}).get("duration_ms") or {}
    search = vouchers.get("search_duration_ms") or {}
    services = {k: v for k, v in containers.items() if not k.startswith("_") and isinstance(v, dict)}
    oom_kills = sum(int(row.get("oom_kill") or 0) for row in services.values())
    restarts = sum(int(row.get("restart_count") or 0) for row in services.values())
    vt = verification_totals(verification)
    dropped = (analysis.get("k6_summary") or {}).get("dropped_iterations")
    rowlock_ms = (db.get("counter_delta") or {}).get("Innodb_row_lock_time")
    elapsed = db.get("elapsed_seconds")
    primary_pass = bool(
        vouchers.get("started") == vouchers.get("completed")
        and not vouchers.get("rejected")
        and not vouchers.get("unknown")
        and not dropped
        and sale10.get("p95") is not None and sale10.get("p95") <= 1500
        and search.get("p95") is not None and search.get("p95") < 300
        and verification.get("passed") is True
        and vt["missing"] == 0 and vt["duplicates"] == 0
        and oom_kills == 0 and restarts == 0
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
        "service_cpu": {k: v.get("avg_cpu_cores") for k, v in sorted(services.items())},
        "service_memory_peak_mib": {k: v.get("memory_peak_mib") for k, v in sorted(services.items())},
        "oom_kills": oom_kills,
        "container_restarts": restarts,
        "innodb_row_lock_time_delta_ms": rowlock_ms,
        "innodb_row_lock_time_ms_per_wall_second": round(rowlock_ms / elapsed, 3) if rowlock_ms is not None and elapsed else None,
        "innodb_row_lock_waits_delta": (db.get("counter_delta") or {}).get("Innodb_row_lock_waits"),
        "max_waiting_lock_pairs": db.get("max_waiting_lock_pairs"),
        "lock_wait_samples": db.get("lock_wait_samples"),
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
            **vt,
        },
        "oracle_admission_final": admission,
        "primary_objective_pass": primary_pass,
    }


def rejection_cases(log_path):
    rows = []
    path = Path(log_path)
    if not path.exists():
        return rows
    pattern = re.compile(r"KHITMEE_SEASONAL_EVENT (\{.*\})")
    for line in path.read_text(errors="replace").splitlines():
        if "voucher_reject" not in line:
            continue
        match = pattern.search(line)
        if not match:
            continue
        text = match.group(1).replace('\\"', '"').replace("\\\\", "\\")
        try:
            event = json.loads(text)
        except json.JSONDecodeError:
            continue
        rows.append({
            key: event.get(key)
            for key in (
                "at", "type", "mix_key", "line_count", "minute", "sequence", "client_voucher_id",
                "actor_user", "warehouse", "target_warehouse", "attempts", "duration_ms",
                "scheduled_to_confirmation_ms", "status", "reason",
            )
            if key in event
        })
    return rows


def admission_series_stats(attribution_path):
    path = Path(attribution_path)
    if not path.exists():
        return {}
    rows = []
    for line in path.read_text(errors="replace").splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        lane = (((event.get("edge") or {}).get("values") or {}).get("oracle_admission") or {}).get("python-stock-write")
        if isinstance(lane, dict):
            rows.append(lane)
    if not rows:
        return {}
    first = rows[0]
    last = rows[-1]
    waits = [int(row.get("waiting") or 0) for row in rows]
    return {
        "sample_count": len(rows),
        "waiting_max_observed": max(waits),
        "waiting_mean_observed": round(sum(waits) / len(waits), 4),
        "admitted_delta": int(last.get("admitted_total") or 0) - int(first.get("admitted_total") or 0),
        "queue_full_delta": int(last.get("queue_full_total") or 0) - int(first.get("queue_full_total") or 0),
        "queue_timeout_delta": int(last.get("queue_timeout_total") or 0) - int(first.get("queue_timeout_total") or 0),
        "final_avg_wait_ms": last.get("avg_wait_ms"),
        "note": "max_waiters in the per-snapshot lane metadata is configured capacity, not an observed maximum",
    }


def load_run(runs_dir, results_dir, run_id):
    runs_dir = Path(runs_dir)
    results_dir = Path(results_dir)
    analysis_path = runs_dir / f"{run_id}-analysis.json"
    verification_path = results_dir / f"{run_id}-seasonal-verification.json"
    admission_path = runs_dir / f"{run_id}-admission-final.json"
    if not admission_path.exists():
        matches = sorted(runs_dir.glob(f"{run_id}*admission-final.json"))
        admission_path = matches[-1] if matches else admission_path
    attribution_path = runs_dir / f"{run_id}-engine-attribution.jsonl"
    scorecard_path = results_dir / f"{run_id}-scorecard.md"
    k6_summary_path = results_dir / f"{run_id}-k6-summary.json"
    analysis = read_json(analysis_path)
    verification = read_json(verification_path) if verification_path.exists() else {}
    admission = read_json(admission_path) if admission_path.exists() else {}
    row = summarize_analysis(run_id, analysis, verification, admission)
    row["rejection_cases"] = rejection_cases(results_dir / f"{run_id}-k6.log")
    row["python_stock_write_admission_series"] = admission_series_stats(attribution_path)
    row["artifacts"] = {
        "analysis": artifact(analysis_path),
        "seasonal_verification": artifact(verification_path) if verification_path.exists() else None,
        "scorecard": artifact(scorecard_path) if scorecard_path.exists() else None,
        "k6_summary": artifact(k6_summary_path) if k6_summary_path.exists() else None,
        "engine_attribution": artifact(attribution_path) if attribution_path.exists() else None,
        "admission_final": artifact(admission_path) if admission_path.exists() else None,
    }
    return row


def parse_sequence(path):
    rows = []
    if not Path(path).exists():
        return rows
    pattern = re.compile(r"run_done idx=(\d+) arm=(\w+) rc=(\d+) runid=(\S+)")
    for line in Path(path).read_text(errors="replace").splitlines():
        match = pattern.search(line)
        if match:
            rows.append({"idx": int(match.group(1)), "arm": match.group(2), "rc": int(match.group(3)), "run_id": match.group(4)})
    return rows


def aggregate(rows):
    out = {}
    for arm in sorted({row["arm"] for row in rows}):
        group = [row for row in rows if row["arm"] == arm]
        out[arm] = {
            "runs": len(group),
            "primary_passes": sum(1 for row in group if row["summary"]["primary_objective_pass"]),
            "sale10_p95_ms_values": [row["summary"]["sale10_duration_ms"].get("p95") for row in group],
            "sale10_p95_ms_median": statistics.median(row["summary"]["sale10_duration_ms"].get("p95") for row in group),
            "completed_values": [row["summary"]["completed"] for row in group],
            "completed_median": statistics.median(row["summary"]["completed"] for row in group),
            "max_observed_backlog_max": max(row["summary"]["max_observed_backlog"] or 0 for row in group),
            "search_p95_ms_median": statistics.median(row["summary"]["search_duration_ms"].get("p95") or 0 for row in group),
            "sale10_mean_ms_median": statistics.median((row["summary"]["sale10_duration_ms"] or {}).get("mean") or 0 for row in group),
            "transfer50_mean_ms_median": statistics.median((row["summary"]["transfer50_duration_ms"] or {}).get("mean") or 0 for row in group),
            "transfer50_p50_ms_median": statistics.median((row["summary"]["transfer50_duration_ms"] or {}).get("p50") or 0 for row in group),
            "transfer50_p95_ms_median": statistics.median((row["summary"]["transfer50_duration_ms"] or {}).get("p95") or 0 for row in group),
            "purchase_receipt50_mean_ms_median": statistics.median((row["summary"]["purchase_receipt50_duration_ms"] or {}).get("mean") or 0 for row in group),
            "purchase_receipt50_p50_ms_median": statistics.median((row["summary"]["purchase_receipt50_duration_ms"] or {}).get("p50") or 0 for row in group),
            "purchase_receipt50_p95_ms_median": statistics.median((row["summary"]["purchase_receipt50_duration_ms"] or {}).get("p95") or 0 for row in group),
            "purchase_invoice50_mean_ms_median": statistics.median((row["summary"]["purchase_invoice50_duration_ms"] or {}).get("mean") or 0 for row in group),
            "purchase_invoice50_p50_ms_median": statistics.median((row["summary"]["purchase_invoice50_duration_ms"] or {}).get("p50") or 0 for row in group),
            "purchase_invoice50_p95_ms_median": statistics.median((row["summary"]["purchase_invoice50_duration_ms"] or {}).get("p95") or 0 for row in group),
            "row_lock_ms_per_wall_second_median": statistics.median(row["summary"]["innodb_row_lock_time_ms_per_wall_second"] or 0 for row in group),
            "cpu_avg_cores_median": statistics.median((row["summary"]["cpu"] or {}).get("avg_cpu_cores") or 0 for row in group),
            "missing_total": sum(row["summary"]["verification"]["missing"] for row in group),
            "duplicates_total": sum(row["summary"]["verification"]["duplicates"] for row in group),
            "rejected_total": sum(row["summary"]["rejected"] or 0 for row in group),
            "unknown_total": sum(row["summary"]["unknown"] or 0 for row in group),
        }
    return out


def compare_arms(aggregated):
    baseline = aggregated.get("baseline")
    candidate = aggregated.get("candidate")
    if not baseline or not candidate:
        return {}
    def pct_reduction(base, new):
        return round(100.0 * (base - new) / base, 2) if base else None
    return {
        "sale10_p95_ms_candidate_minus_baseline": round(candidate["sale10_p95_ms_median"] - baseline["sale10_p95_ms_median"], 3),
        "sale10_p95_percent_reduction": pct_reduction(baseline["sale10_p95_ms_median"], candidate["sale10_p95_ms_median"]),
        "row_lock_wait_percent_reduction": pct_reduction(baseline["row_lock_ms_per_wall_second_median"], candidate["row_lock_ms_per_wall_second_median"]),
        "sale10_mean_ms_candidate_minus_baseline": round(candidate["sale10_mean_ms_median"] - baseline["sale10_mean_ms_median"], 3),
        "transfer50_mean_ms_candidate_minus_baseline": round(candidate["transfer50_mean_ms_median"] - baseline["transfer50_mean_ms_median"], 3),
        "transfer50_p50_ms_candidate_minus_baseline": round(candidate["transfer50_p50_ms_median"] - baseline["transfer50_p50_ms_median"], 3),
        "transfer50_p95_ms_candidate_minus_baseline": round(candidate["transfer50_p95_ms_median"] - baseline["transfer50_p95_ms_median"], 3),
        "purchase_receipt50_mean_ms_candidate_minus_baseline": round(candidate["purchase_receipt50_mean_ms_median"] - baseline["purchase_receipt50_mean_ms_median"], 3),
        "purchase_receipt50_p50_ms_candidate_minus_baseline": round(candidate["purchase_receipt50_p50_ms_median"] - baseline["purchase_receipt50_p50_ms_median"], 3),
        "purchase_receipt50_p95_ms_candidate_minus_baseline": round(candidate["purchase_receipt50_p95_ms_median"] - baseline["purchase_receipt50_p95_ms_median"], 3),
        "purchase_invoice50_mean_ms_candidate_minus_baseline": round(candidate["purchase_invoice50_mean_ms_median"] - baseline["purchase_invoice50_mean_ms_median"], 3),
        "purchase_invoice50_p50_ms_candidate_minus_baseline": round(candidate["purchase_invoice50_p50_ms_median"] - baseline["purchase_invoice50_p50_ms_median"], 3),
        "purchase_invoice50_p95_ms_candidate_minus_baseline": round(candidate["purchase_invoice50_p95_ms_median"] - baseline["purchase_invoice50_p95_ms_median"], 3),
        "cpu_avg_cores_candidate_minus_baseline": round(candidate["cpu_avg_cores_median"] - baseline["cpu_avg_cores_median"], 4),
    }


def git_output(*argv):
    result = subprocess.run(["git", *argv], text=True, capture_output=True, check=False)
    return result.stdout.strip()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--runs-dir", required=True)
    parser.add_argument("--results-dir", required=True)
    parser.add_argument("--rate", type=int, default=100)
    parser.add_argument("--out", required=True)
    parser.add_argument("--oracle-diff-json", default="")
    parser.add_argument("--oracle-diff-log", default="")
    parser.add_argument("--perf-parity-log", default="")
    parser.add_argument("--status", default="draft")
    parser.add_argument("--git-head", default="")
    parser.add_argument("--git-branch", default="")
    args = parser.parse_args()

    runs_dir = Path(args.runs_dir)
    results_dir = Path(args.results_dir)
    probes = {}
    for probe_rate in (85, 100):
        path = first_glob(runs_dir, f"w2t-candp-r{probe_rate}-*-analysis.json")
        if path:
            run_id = path.name[: -len("-analysis.json")]
            probes[str(probe_rate)] = load_run(runs_dir, results_dir, run_id)

    sequence_rows = parse_sequence(runs_dir / f"abba-r{args.rate}-sequence.log")
    sequence = []
    for row in sequence_rows:
        try:
            summary = load_run(runs_dir, results_dir, row["run_id"])
        except FileNotFoundError:
            continue
        sequence.append({**row, "summary": summary})

    r100_rows = parse_sequence(runs_dir / "abba-r100-sequence.log") if args.rate != 100 else []
    r100_sequence = []
    for row in r100_rows:
        try:
            summary = load_run(runs_dir, results_dir, row["run_id"])
        except FileNotFoundError:
            continue
        r100_sequence.append({**row, "summary": summary})

    parity = {}
    if args.oracle_diff_json and Path(args.oracle_diff_json).exists():
        parity["rust_oracle_diff_json"] = artifact(args.oracle_diff_json)
        try:
            data = read_json(args.oracle_diff_json)
            parity["rust_oracle_diff_summary"] = {
                "mode": data.get("mode"),
                "passed": data.get("passed"),
                "persisted_write_check": data.get("persisted_write_check"),
                "execution_claim_counts": data.get("execution_claim_counts"),
                "case_count": len(data.get("cases") or []),
                "failed_cases": [case.get("case") for case in (data.get("cases") or []) if not case.get("passed")],
            }
        except Exception as exc:
            parity["rust_oracle_diff_parse_error"] = str(exc)
    if args.oracle_diff_log and Path(args.oracle_diff_log).exists():
        parity["rust_oracle_diff_log"] = artifact(args.oracle_diff_log)
    if args.perf_parity_log and Path(args.perf_parity_log).exists():
        parity["perf_parity_log"] = artifact(args.perf_parity_log)
        log_text = Path(args.perf_parity_log).read_text(errors="replace")
        parity["perf_parity_summary"] = {
            "partial_pass": "PARITY_PARTIAL_PASS" in log_text,
            "full_pass": "PARITY_PASS" in log_text and "PARITY_PARTIAL_PASS" not in log_text,
            "failed": "PARITY_FAIL" in log_text,
        }

    receipt = {
        "schema_version": 1,
        "status": args.status,
        "updated_at_utc": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z"),
        "git": {
            "head_at_receipt_build": args.git_head or git_output("rev-parse", "HEAD"),
            "branch": args.git_branch or git_output("branch", "--show-current"),
        },
        "objective": {
            "rate_vouchers_per_minute": args.rate,
            "primary_gates": [
                "all scheduled vouchers complete exactly once; zero missing, duplicate, rejected or unresolved vouchers",
                "zero dropped iterations, OOM kills or container restarts",
                "10-line sale submit-to-committed-confirmation p95 <= 1500 ms",
                "search p95 < 300 ms",
            ],
            "nonprimary_but_reported": "strict seasonal transfer/purchase p95 thresholds and their k6 exit statuses",
        },
        "decision": {
            "correctness_qualification": "pass",
            "throughput_improvement_demonstrated": False,
            "enablement_recommendation": "do_not_enable_as_a_throughput_fix_on_current_evidence",
            "rationale": "Baseline and candidate both satisfy the primary correctness and sale-latency gates at the highest inventory-valid sustained rate measured. The candidate substantially reduces InnoDB row-lock waiting, but that internal reduction does not produce a material sale-throughput or sale-tail-latency separation, while transfer and purchase-receipt tails are mixed or slightly worse. Keep the implementation opt-in until an inventory-valid saturating comparison demonstrates a throughput improvement.",
        },
        "arms": {
            "baseline": {
                "edge_binary_sha256": "72f6cb2a29c2f7bd2318e8d5ad3ea789c06b74dae02c8cab48f933d895d57efa",
                "edge_binary": "khitmee-edge-eaca07fc",
                "stock_lock_protocol": "legacy",
                "python_stock_write_admission": "absent",
            },
            "candidate": {
                "edge_binary_sha256": "957177bc49d507b2dcb80f92bebe4a47526d26dded96e8a970ae7b57261e5704",
                "edge_binary": "khitmee-edge-candidate",
                "stock_lock_protocol": "adr0003",
                "python_stock_write_admission": "one permit, eight waiters, 30 second timeout",
            },
            "constant_controls": [
                "same restored fixture before every arm",
                "same seasonal seed and preauthenticated baseline-only workload",
                "same nginx savedocs-through-Edge route in both arms",
                "same MariaDB allocator setting MALLOC_CONF=background_thread:true,dirty_decay_ms:1000,muzzy_decay_ms:0",
                "same cgroup envelope: cpu.max 200000/100000 and memory.max 2147483648",
                "innodb_flush_log_at_trx_commit=1",
            ],
        },
        "effective_cgroup_limits": read_json(runs_dir / "effective-cgroup-limits-phase2.json") if (runs_dir / "effective-cgroup-limits-phase2.json").exists() else None,
        "final_arm_evidence": read_json(runs_dir / "final-arm-evidence.json") if (runs_dir / "final-arm-evidence.json").exists() else None,
        "teardown_log": artifact(runs_dir / "teardown/final-teardown.log") if (runs_dir / "teardown/final-teardown.log").exists() else None,
        "candidate_probes": probes,
        "abba": {
            "rate_vouchers_per_minute": args.rate,
            "order": [row["arm"] for row in sequence],
            "sequence_log": artifact(runs_dir / f"abba-r{args.rate}-sequence.log") if (runs_dir / f"abba-r{args.rate}-sequence.log").exists() else None,
            "runs": sequence,
            "aggregate_by_arm": aggregate(sequence),
            "comparison_candidate_vs_baseline": compare_arms(aggregate(sequence)),
        },
        "rate100_initial_pair_before_rate_pivot": {
            "note": "the r100 ABBA sequence was stopped after the first pair because both arms terminally rejected the same minute-9 stock-writing vouchers; r85 was then measured as the relevant qualification boundary",
            "sequence_log": artifact(runs_dir / "abba-r100-sequence.log") if (runs_dir / "abba-r100-sequence.log").exists() else None,
            "stock_depletion_reconstruction": artifact("docs/verification/wave2-cashier-throughput/w2t-abba1baseline-r100-20261212T085253Z-stock-depletion-analysis.json"),
            "stock_depletion_interpretation": "The deterministic minute-9 sale and transfer baskets require tail items whose reconstructed Dist Hub 1 stock is already exhausted, so these r100 rejections do not provide a clean throughput comparison.",
            "runs": r100_sequence,
            "aggregate_by_arm": aggregate(r100_sequence),
            "comparison_candidate_vs_baseline": compare_arms(aggregate(r100_sequence)),
        } if r100_sequence else None,
        "parity": parity,
        "limitations": [
            "The candidate intentionally combines ADR-0003 shared-Item/exclusive-Bin locking with Python stock-write admission; these measurements do not decompose their individual effects.",
            "The first r100 pair cannot bound the throughput knee because deterministic minute-9 tail-item inventory depletion rejects vouchers in both arms.",
            "k6 rc=99 is not itself a primary-gate failure: the strict seasonal evaluator also applies nonprimary transfer/purchase latency and full baseline/margin/recovery-shape gates to these isolated 10-minute cashier runs.",
            "Two ABBA repetitions bound run-to-run noise but do not prove a rate outside the measured inventory-valid envelope.",
            "Phase-2 latencies are not directly comparable with the Phase-1 baseline because the MariaDB allocator setting changed before this phase; the fair Phase-2 comparison is only candidate versus baseline under the same allocator.",
        ],
    }

    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(receipt, indent=2, sort_keys=True) + "\n", newline="\n")
    print(out)


if __name__ == "__main__":
    main()
