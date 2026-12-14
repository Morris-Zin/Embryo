#!/usr/bin/env python3
"""Rollback-only latency attribution for native and fallback direct Material Transfers."""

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


def pct(values: list[float], fraction: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    idx = min(len(ordered) - 1, max(0, round((len(ordered) - 1) * fraction)))
    return ordered[idx]


def post_json(url: str, site: str, payload: dict[str, Any], token: str, timeout: float) -> tuple[float, int, dict[str, Any], dict[str, str]]:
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


def proxy_post(url: str, site: str, payload: dict[str, Any], timeout: float) -> tuple[float, int, int]:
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
            raw = resp.read()
            status = resp.status
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = exc.code
    except Exception:
        raw = b""
        status = 0
    return (time.monotonic() - t0) * 1000.0, status, len(data) + len(raw)


def measure(args: argparse.Namespace) -> dict[str, Any]:
    frappe, site = perf_parity.connect_frappe(args.site)
    from khitmee_ops.api import vouchers as vouchers_mod

    source = perf_parity.resolve_warehouse(frappe, args.source)
    target = perf_parity.resolve_warehouse(frappe, args.target)
    before_counts = perf_parity.persisted_table_counts(frappe)
    samples: list[dict[str, Any]] = []
    proxy_samples: list[dict[str, Any]] = []
    orders = [
        ("guard", "native", "oracle"),
        ("native", "oracle", "guard"),
        ("oracle", "guard", "native"),
        ("guard", "oracle", "native"),
    ]

    for line_count, seed in zip(args.line_counts, args.seeds, strict=True):
        transfer_items = perf_parity.choose_sale_inputs(frappe, source, seed + 200, lines=line_count, override=False)["items"]
        transfer_inputs = {"source": source, "target": target, "items": transfer_items}
        req = {
            "client_voucher_id": f"measure-transfer-fallback-{seed}-{line_count}L",
            "source_warehouse": source,
            "target_warehouse": target,
            "transfer_mode": "direct",
            "items": transfer_items,
            "printer_type": "voucher",
        }
        for warmup in range(args.warmups):
            body = {"user": args.user, "rollback": True, "payload": req}
            post_json(args.guard_edge_url.rstrip("/") + "/internal/parity/submit_transfer", site, body, args.parity_token, args.timeout)
            post_json(args.native_edge_url.rstrip("/") + "/internal/parity/submit_transfer", site, body, args.parity_token, args.timeout)
            frappe.db.rollback()
            perf_parity.clear_document_cache(frappe)
            try:
                perf_parity.build_new_transfer(frappe, vouchers_mod, transfer_inputs, req["client_voucher_id"] + f"-w{warmup}")()
            finally:
                frappe.db.rollback()
                perf_parity.clear_document_cache(frappe)

        for iteration in range(args.iterations):
            result: dict[str, Any] = {"line_count": line_count, "seed": seed, "iteration": iteration, "order": orders[iteration % len(orders)]}
            for arm in orders[iteration % len(orders)]:
                if arm in {"guard", "native"}:
                    edge_url = args.guard_edge_url if arm == "guard" else args.native_edge_url
                    body = {"user": args.user, "rollback": True, "payload": req}
                    ms, status, response, headers = post_json(
                        edge_url.rstrip("/") + "/internal/parity/submit_transfer", site, body, args.parity_token, args.timeout
                    )
                    result[f"{arm}_ms"] = ms
                    result[f"{arm}_status"] = status
                    result[f"{arm}_handled_by"] = response.get("handled_by") or headers.get("x-khitmee-edge-handler")
                    result[f"{arm}_fallback_reason"] = response.get("fallback_reason") or headers.get("x-khitmee-edge-fallback-reason")
                    result[f"{arm}_table_keys"] = sorted((response.get("tables") or {}).keys()) if isinstance(response.get("tables"), dict) else []
                else:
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
                        perf_parity.build_new_transfer(
                            frappe, vouchers_mod, transfer_inputs, req["client_voucher_id"] + f"-i{iteration}"
                        )()
                    except Exception as exc:
                        error = f"{type(exc).__name__}: {exc}"
                    finally:
                        frappe.db.sql = original_sql
                    result["oracle_ms"] = (time.monotonic() - t0) * 1000.0
                    result["oracle_sql_count"] = sql_count
                    result["oracle_sql_time_ms"] = sql_time_ms
                    result["oracle_python_plus_ms"] = result["oracle_ms"] - sql_time_ms
                    result["oracle_error"] = error
                    frappe.db.rollback()
                    perf_parity.clear_document_cache(frappe)
            samples.append(result)

        for iteration in range(args.proxy_iterations):
            payload = {"padding": "x" * max(0, len(json.dumps(req)) - 20), "items": req["items"]}
            direct_ms, direct_status, direct_bytes = proxy_post(
                args.backend_url.rstrip("/") + "/api/method/frappe.ping", site, payload, args.timeout
            )
            edge_ms, edge_status, edge_bytes = proxy_post(
                args.guard_edge_url.rstrip("/") + "/api/method/frappe.ping", site, payload, args.timeout
            )
            proxy_samples.append({
                "line_count": line_count,
                "iteration": iteration,
                "backend_direct_ms": direct_ms,
                "edge_proxy_ms": edge_ms,
                "proxy_overhead_ms": edge_ms - direct_ms,
                "backend_status": direct_status,
                "edge_status": edge_status,
                "approx_bytes": direct_bytes,
            })

    after_counts = perf_parity.persisted_table_counts(frappe)
    count_delta = {k: after_counts.get(k, 0) - before_counts.get(k, 0) for k in sorted(set(before_counts) | set(after_counts))}
    groups: dict[str, dict[str, Any]] = {}
    for line_count in args.line_counts:
        rows = [r for r in samples if r["line_count"] == line_count]
        proxy_rows = [r for r in proxy_samples if r["line_count"] == line_count]
        out: dict[str, Any] = {"n": len(rows)}
        for field in (
            "guard_ms", "native_ms", "oracle_ms", "oracle_sql_time_ms", "oracle_python_plus_ms",
        ):
            vals = [float(r[field]) for r in rows if r.get(field) is not None]
            out[field + "_median"] = median(vals)
            out[field + "_min"] = min(vals) if vals else None
            out[field + "_max"] = max(vals) if vals else None
            out[field + "_p75"] = pct(vals, 0.75)
        sql_counts = [int(r["oracle_sql_count"]) for r in rows if r.get("oracle_sql_count") is not None]
        out["oracle_sql_count_median"] = median([float(x) for x in sql_counts])
        out["guard_fallbacks"] = sum(1 for r in rows if r.get("guard_fallback_reason"))
        out["guard_fallback_reasons"] = sorted({str(r.get("guard_fallback_reason")) for r in rows if r.get("guard_fallback_reason")})
        out["native_errors"] = sum(1 for r in rows if r.get("native_status") != 200)
        if proxy_rows:
            for field in ("backend_direct_ms", "edge_proxy_ms", "proxy_overhead_ms"):
                vals = [float(r[field]) for r in proxy_rows]
                out[field + "_median"] = median(vals)
                out[field + "_min"] = min(vals)
                out[field + "_max"] = max(vals)
            out["proxy_n"] = len(proxy_rows)
            out["proxy_statuses"] = sorted({(r["backend_status"], r["edge_status"]) for r in proxy_rows})
        guard = out.get("guard_ms_median") or 0.0
        oracle = out.get("oracle_ms_median") or 0.0
        proxy = out.get("proxy_overhead_ms_median") or 0.0
        native = out.get("native_ms_median") or 0.0
        out["estimated_fallback_total_ms"] = guard + oracle + proxy
        out["estimated_fallback_guard_share"] = guard / (guard + oracle + proxy) if guard + oracle + proxy else None
        out["estimated_fallback_oracle_share"] = oracle / (guard + oracle + proxy) if guard + oracle + proxy else None
        out["estimated_native_speedup_vs_fallback"] = (guard + oracle + proxy) / native if native else None
        groups[str(line_count)] = out

    result = {
        "schema": "edge-wave2-transfer-fallback-cost-v1",
        "site": site,
        "source": source,
        "target": target,
        "guard_edge_url": args.guard_edge_url,
        "native_edge_url": args.native_edge_url,
        "backend_url": args.backend_url,
        "samples": samples,
        "proxy_samples": proxy_samples,
        "groups_by_line_count": groups,
        "persisted_table_count_delta": count_delta,
        "persisted_writes": sum(max(0, int(v)) for v in count_delta.values()),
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
    parser.add_argument("--iterations", type=int, default=8)
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--proxy-iterations", type=int, default=8)
    parser.add_argument("--guard-edge-url", default="http://w2-large-transfer-guard:8088")
    parser.add_argument("--native-edge-url", default="http://w2-large-transfer-native:8088")
    parser.add_argument("--backend-url", default="http://backend:8000")
    parser.add_argument("--parity-token", default="khitmee-local-parity")
    parser.add_argument("--user", default="Administrator")
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--json-out", default="")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    if len(args.seeds) != len(args.line_counts):
        raise SystemExit("--seeds and --line-counts must have the same length")
    result = measure(args)
    text = json.dumps(result, indent=2, sort_keys=True)
    if args.json_out:
        Path(args.json_out).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
