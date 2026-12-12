#!/usr/bin/env python3
"""Paired ABBA rollback latency for wave-2 fallback and wave-3 native transfers."""

from __future__ import annotations

import argparse
import json
import statistics
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import perf_parity


def median(values: list[float]) -> float | None:
    return statistics.median(values) if values else None


def post_parity(url: str, site: str, payload: dict[str, Any], token: str, timeout: float) -> tuple[float, int, dict[str, Any], dict[str, str]]:
    data = json.dumps(payload, separators=(",", ":")).encode()
    req = urllib.request.Request(
        url,
        data=data,
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Host": site,
            "X-Frappe-Site-Name": site,
            "X-Khitmee-Parity-Token": token,
            "X-Khitmee-Parity-Rollback": "1",
        },
    )
    t0 = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read()
            status = resp.status
            headers = {k.lower(): v for k, v in resp.headers.items()}
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = exc.code
        headers = {k.lower(): v for k, v in exc.headers.items()}
    elapsed_ms = (time.monotonic() - t0) * 1000.0
    try:
        body = json.loads(raw.decode())
    except Exception:
        body = {"raw": raw[:500].decode(errors="replace")}
    return elapsed_ms, status, body, headers


def proxy_post(url: str, site: str, payload: dict[str, Any], timeout: float) -> tuple[float, int]:
    data = json.dumps(payload, separators=(",", ":")).encode()
    req = urllib.request.Request(
        url,
        data=data,
        method="POST",
        headers={"Content-Type": "application/json", "Host": site, "X-Frappe-Site-Name": site},
    )
    t0 = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            resp.read()
            status = resp.status
    except urllib.error.HTTPError as exc:
        exc.read()
        status = exc.code
    except Exception:
        status = 0
    return (time.monotonic() - t0) * 1000.0, status


def measure(args: argparse.Namespace) -> dict[str, Any]:
    frappe, site = perf_parity.connect_frappe(args.site)
    from khitmee_ops.api import vouchers as vouchers_mod

    source = perf_parity.resolve_warehouse(frappe, args.source)
    target = perf_parity.resolve_warehouse(frappe, args.target)
    before_counts = perf_parity.persisted_table_counts(frappe)
    samples: list[dict[str, Any]] = []
    proxy_samples: list[dict[str, Any]] = []

    def measure_candidate(edge_url: str, req: dict[str, Any], line_count: int, iteration: int, position: int) -> dict[str, Any]:
        body = {"user": args.user, "rollback": True, "payload": req}
        ms, status, response, headers = post_parity(
            edge_url.rstrip("/") + "/internal/parity/submit_transfer", site, body, args.parity_token, args.timeout
        )
        return {
            "arm": "candidate_native",
            "line_count": line_count,
            "iteration": iteration,
            "position": position,
            "edge_ms": ms,
            "status": status,
            "handled_by": response.get("handled_by") or headers.get("x-khitmee-edge-handler"),
            "fallback_reason": response.get("fallback_reason") or headers.get("x-khitmee-edge-fallback-reason"),
        }

    def measure_baseline(edge_url: str, req: dict[str, Any], transfer_inputs: dict[str, Any], line_count: int, iteration: int, position: int) -> dict[str, Any]:
        body = {"user": args.user, "rollback": True, "payload": req}
        guard_ms, guard_status, guard_response, guard_headers = post_parity(
            edge_url.rstrip("/") + "/internal/parity/submit_transfer", site, body, args.parity_token, args.timeout
        )
        frappe.db.rollback()
        perf_parity.clear_document_cache(frappe)
        original_sql = frappe.db.sql
        sql_count = 0
        sql_time_ms = 0.0

        def timed_sql(*sql_args, **sql_kwargs):
            nonlocal sql_count, sql_time_ms
            sql_count += 1
            tsql = time.monotonic()
            try:
                return original_sql(*sql_args, **sql_kwargs)
            finally:
                sql_time_ms += (time.monotonic() - tsql) * 1000.0

        frappe.db.sql = timed_sql
        t0 = time.monotonic()
        error = None
        try:
            perf_parity.build_new_transfer(frappe, vouchers_mod, transfer_inputs, req["client_voucher_id"])()
        except Exception as exc:
            error = f"{type(exc).__name__}: {exc}"
        finally:
            frappe.db.sql = original_sql
        oracle_ms = (time.monotonic() - t0) * 1000.0
        frappe.db.rollback()
        perf_parity.clear_document_cache(frappe)
        return {
            "arm": "wave2_fallback_composite",
            "line_count": line_count,
            "iteration": iteration,
            "position": position,
            "guard_ms": guard_ms,
            "guard_status": guard_status,
            "guard_handled_by": guard_response.get("handled_by") or guard_headers.get("x-khitmee-edge-handler"),
            "guard_fallback_reason": guard_response.get("fallback_reason") or guard_headers.get("x-khitmee-edge-fallback-reason"),
            "oracle_ms": oracle_ms,
            "oracle_sql_count": sql_count,
            "oracle_sql_time_ms": sql_time_ms,
            "oracle_error": error,
            "fallback_no_proxy_ms": guard_ms + oracle_ms,
        }

    for line_count, seed in zip(args.line_counts, args.seeds, strict=True):
        transfer_items = perf_parity.choose_sale_inputs(frappe, source, seed + 200, lines=line_count, override=False)["items"]
        transfer_inputs = {"source": source, "target": target, "items": transfer_items}
        req = {
            "client_voucher_id": f"abba-transfer-w3-{seed}-{line_count}L",
            "source_warehouse": source,
            "target_warehouse": target,
            "transfer_mode": "direct",
            "items": transfer_items,
            "printer_type": "voucher",
        }

        for warmup in range(args.warmups):
            measure_candidate(args.candidate_edge_url, req, line_count, -warmup - 1, 0)
            measure_baseline(args.baseline_edge_url, req, transfer_inputs, line_count, -warmup - 1, 1)

        for iteration in range(args.iterations):
            first, second = ("baseline", "candidate") if iteration % 2 == 0 else ("candidate", "baseline")
            sequence = [first, second, second, first]
            for position, arm in enumerate(sequence):
                if arm == "candidate":
                    samples.append(measure_candidate(args.candidate_edge_url, req, line_count, iteration, position))
                else:
                    samples.append(measure_baseline(args.baseline_edge_url, req, transfer_inputs, line_count, iteration, position))

        for iteration in range(args.proxy_iterations):
            payload = {"padding": "x" * max(0, len(json.dumps(req)) - 20), "items": req["items"]}
            backend_ms, backend_status = proxy_post(args.backend_url.rstrip("/") + "/api/method/frappe.ping", site, payload, args.timeout)
            edge_ms, edge_status = proxy_post(args.baseline_edge_url.rstrip("/") + "/api/method/frappe.ping", site, payload, args.timeout)
            proxy_samples.append({
                "line_count": line_count,
                "iteration": iteration,
                "backend_direct_ms": backend_ms,
                "edge_proxy_ms": edge_ms,
                "proxy_overhead_ms": edge_ms - backend_ms,
                "backend_status": backend_status,
                "edge_status": edge_status,
            })

    after_counts = perf_parity.persisted_table_counts(frappe)
    count_delta = {k: after_counts.get(k, 0) - before_counts.get(k, 0) for k in sorted(set(before_counts) | set(after_counts))}
    groups: dict[str, Any] = {}
    failures: list[dict[str, Any]] = []
    for line_count in args.line_counts:
        rows = [r for r in samples if r["line_count"] == line_count]
        candidates = [r for r in rows if r["arm"] == "candidate_native"]
        baselines = [r for r in rows if r["arm"] == "wave2_fallback_composite"]
        proxy_rows = [r for r in proxy_samples if r["line_count"] == line_count]
        proxy_median = median([float(r["proxy_overhead_ms"]) for r in proxy_rows]) or 0.0
        candidate_values = [float(r["edge_ms"]) for r in candidates]
        baseline_values = [float(r["fallback_no_proxy_ms"]) + proxy_median for r in baselines]
        group = {
            "n_per_arm": len(candidates),
            "abba_positions": [r["position"] for r in rows[:8]],
            "candidate_native_ms_median": median(candidate_values),
            "candidate_native_ms_min": min(candidate_values) if candidate_values else None,
            "candidate_native_ms_max": max(candidate_values) if candidate_values else None,
            "wave2_guard_ms_median": median([float(r["guard_ms"]) for r in baselines]),
            "oracle_ms_median": median([float(r["oracle_ms"]) for r in baselines]),
            "proxy_overhead_ms_median": proxy_median,
            "wave2_fallback_estimated_ms_median": median(baseline_values),
            "wave2_fallback_estimated_ms_min": min(baseline_values) if baseline_values else None,
            "wave2_fallback_estimated_ms_max": max(baseline_values) if baseline_values else None,
            "speedup_vs_wave2_fallback": (median(baseline_values) / median(candidate_values)) if candidate_values and baseline_values and median(candidate_values) else None,
            "oracle_sql_count_median": median([float(r["oracle_sql_count"]) for r in baselines]),
            "candidate_native_count": sum(1 for r in candidates if r.get("handled_by") == "rust" and not r.get("fallback_reason") and r.get("status") == 200),
            "baseline_fallback_count": sum(1 for r in baselines if r.get("guard_fallback_reason") == "transfer_adjustment_account_order"),
        }
        groups[str(line_count)] = group
        for row in candidates:
            if row.get("status") != 200 or row.get("handled_by") != "rust" or row.get("fallback_reason"):
                failures.append({"line_count": line_count, "arm": "candidate", "row": row})
        for row in baselines:
            if row.get("guard_fallback_reason") != "transfer_adjustment_account_order" or row.get("oracle_error"):
                failures.append({"line_count": line_count, "arm": "baseline", "row": row})

    persisted_writes = sum(max(0, int(v)) for v in count_delta.values())
    result = {
        "schema": "edge-wave3-transfer-abba-v1",
        "site": site,
        "source": source,
        "target": target,
        "candidate_edge_url": args.candidate_edge_url,
        "baseline_edge_url": args.baseline_edge_url,
        "pattern": "iteration-even ABBA, iteration-odd BAAB; each arm measured twice per iteration",
        "fallback_latency_model": "wave2 guard prework + same-payload ERPNext rollback posting + median measured Edge proxy overhead",
        "candidate_latency_model": "/internal/parity/submit_transfer native rollback including table snapshot serialization; an upper bound on production latency",
        "samples": samples,
        "proxy_samples": proxy_samples,
        "groups_by_line_count": groups,
        "failures": failures,
        "persisted_table_count_delta": count_delta,
        "persisted_writes": persisted_writes,
    }
    frappe.destroy()
    return result


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--site", default="bench-loadtest.localhost")
    parser.add_argument("--source", default="Dist Hub 1")
    parser.add_argument("--target", default="Shop 2")
    parser.add_argument("--seeds", type=int, nargs="+", default=[43, 42])
    parser.add_argument("--line-counts", type=int, nargs="+", default=[20, 200])
    parser.add_argument("--iterations", type=int, default=4)
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--proxy-iterations", type=int, default=8)
    parser.add_argument("--baseline-edge-url", default="http://w3-transfer-wave2:8088")
    parser.add_argument("--candidate-edge-url", default="http://w3-transfer-candidate:8088")
    parser.add_argument("--backend-url", default="http://backend:8000")
    parser.add_argument("--parity-token", default="khitmee-local-parity")
    parser.add_argument("--user", default="Administrator")
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--json-out", default="")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    result = measure(args)
    text = json.dumps(result, indent=2, sort_keys=True)
    if args.json_out:
        Path(args.json_out).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 1 if result["failures"] or result["persisted_writes"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
