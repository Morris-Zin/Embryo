#!/usr/bin/env python3
"""Measure exact Python fallback cost for invoice-grouped Fast Gross Profit shapes."""

from __future__ import annotations

import argparse
import gc
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import tracemalloc
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
PROJECT = os.environ.get("KHITMEE_PERF_PROJECT", "khitmee-perf")
FORBIDDEN_PROJECT = "khitmee-erpnext"
DEFAULT_SITE = "bench-loadtest.localhost"
RESULT_PREFIX = "KHITMEE_W3_WORKER_RESULT "
SCHEMA_VERSION = "edge-wave3-invoice-gp-python-cost-v1"

COMPANY = "Khit Me Distribution"
SHOP1 = "Shop 1 - KMD"
DATE_TO = "2026-11-26"
DATE_1D = "2026-11-26"
DATE_30D = "2026-10-27"


def filters(from_date: str, include_returned: int, *, invoice_page: int | None = None) -> dict[str, Any]:
    out: dict[str, Any] = {
        "company": COMPANY,
        "from_date": from_date,
        "to_date": DATE_TO,
        "warehouse": SHOP1,
        "group_by": "Invoice",
        "include_returned_invoices": include_returned,
    }
    if invoice_page is not None:
        out["invoice_page"] = invoice_page
    return out


CASES: dict[str, dict[str, Any]] = {
    "fastgp_invoice_1d_shop1_ret0": {
        "target": True,
        "report_name": "Fast Gross Profit",
        "filters": filters(DATE_1D, 0),
    },
    "fastgp_invoice_1d_shop1_ret1": {
        "target": True,
        "report_name": "Fast Gross Profit",
        "filters": filters(DATE_1D, 1),
    },
    "fastgp_invoice_30d_shop1_ret1": {
        "target": False,
        "report_name": "Fast Gross Profit",
        "filters": filters(DATE_30D, 1),
    },
    "fastgp_invoice_1d_shop1_page1_ret1_control": {
        "target": False,
        "report_name": "Fast Gross Profit",
        "filters": filters(DATE_1D, 1, invoice_page=1),
    },
}
DEFAULT_CASES = list(CASES)


def validate_target_site(site: str) -> str:
    value = str(site or "").strip()
    lowered = value.lower()
    if not value or lowered == "khitmee.localhost" or lowered.endswith(".khitmee.localhost"):
        raise RuntimeError(f"refusing live-stack site {value!r}")
    return value


def connect_frappe(site: str):
    import frappe

    site = validate_target_site(site)
    frappe.init(site=site, sites_path=str(Path.cwd()))
    frappe.connect()
    if getattr(frappe.conf, "db_host", None) != "db":
        frappe.destroy()
        raise RuntimeError("refusing non-isolated database host; expected service name 'db'")
    frappe.set_user("Administrator")
    return frappe, site


def proc_status_bytes() -> dict[str, int]:
    out = {"vmrss": 0, "vmhwm": 0}
    try:
        for line in Path("/proc/self/status").read_text(encoding="ascii").splitlines():
            if line.startswith("VmRSS:"):
                out["vmrss"] = int(line.split()[1]) * 1024
            elif line.startswith("VmHWM:"):
                out["vmhwm"] = int(line.split()[1]) * 1024
    except (OSError, ValueError, IndexError):
        pass
    return out


def clear_frappe_caches(frappe) -> None:
    cache = getattr(getattr(frappe, "local", None), "document_cache", None)
    if hasattr(cache, "clear"):
        cache.clear()
    frappe.db.rollback()


def execute_report(frappe, case: dict[str, Any]) -> tuple[dict[str, Any], str]:
    result = frappe.get_attr("frappe.desk.query_report.run")(
        case["report_name"],
        filters=case["filters"],
        ignore_prepared_report=True,
        are_default_filters=False,
    )
    serialized = frappe.as_json(result)
    return result, serialized


def measure_latency_iteration(frappe, case: dict[str, Any]) -> dict[str, Any]:
    before = proc_status_bytes()
    started = time.perf_counter()
    error = None
    result = None
    serialized = ""
    run_end = started
    try:
        result = frappe.get_attr("frappe.desk.query_report.run")(
            case["report_name"],
            filters=case["filters"],
            ignore_prepared_report=True,
            are_default_filters=False,
        )
        run_end = time.perf_counter()
        serialized = frappe.as_json(result)
    except Exception as exc:  # noqa: BLE001 - measurement records the exact exception boundary.
        run_end = time.perf_counter()
        error = {"type": type(exc).__name__, "message": str(exc)[:500]}
    ended = time.perf_counter()
    after = proc_status_bytes()
    rows = result.get("result") if isinstance(result, dict) else None
    row = {
        "status": "error" if error else "ok",
        "error": error,
        "run_ms": round((run_end - started) * 1000.0, 3),
        "serialize_ms": round((ended - run_end) * 1000.0, 3),
        "total_ms": round((ended - started) * 1000.0, 3),
        "row_count": len(rows) if isinstance(rows, list) else None,
        "serialized_bytes": len(serialized.encode("utf-8")),
        "vmrss_before_bytes": before["vmrss"],
        "vmrss_after_bytes": after["vmrss"],
        "vmhwm_before_bytes": before["vmhwm"],
        "vmhwm_after_bytes": after["vmhwm"],
    }
    del result, serialized
    clear_frappe_caches(frappe)
    gc.collect()
    row["vmrss_after_gc_bytes"] = proc_status_bytes()["vmrss"]
    return row


def measure_memory_iteration(frappe, case: dict[str, Any]) -> dict[str, Any]:
    gc.collect()
    before = proc_status_bytes()
    tracemalloc.start()
    started = time.perf_counter()
    error = None
    result = None
    serialized = ""
    try:
        result, serialized = execute_report(frappe, case)
    except Exception as exc:  # noqa: BLE001 - measurement records the exact exception boundary.
        error = {"type": type(exc).__name__, "message": str(exc)[:500]}
    ended = time.perf_counter()
    current, peak = tracemalloc.get_traced_memory()
    tracemalloc.stop()
    rows = result.get("result") if isinstance(result, dict) else None
    row = {
        "status": "error" if error else "ok",
        "error": error,
        "traced_total_ms": round((ended - started) * 1000.0, 3),
        "python_current_bytes": current,
        "python_peak_bytes": peak,
        "row_count": len(rows) if isinstance(rows, list) else None,
        "serialized_bytes": len(serialized.encode("utf-8")),
        "vmrss_before_bytes": before["vmrss"],
        "vmrss_after_bytes": proc_status_bytes()["vmrss"],
        "vmhwm_after_bytes": proc_status_bytes()["vmhwm"],
    }
    del result, serialized
    clear_frappe_caches(frappe)
    gc.collect()
    row["vmrss_after_gc_bytes"] = proc_status_bytes()["vmrss"]
    return row


def percentile(sorted_values: list[float], pct: float) -> float:
    if not sorted_values:
        return 0.0
    if len(sorted_values) == 1:
        return sorted_values[0]
    rank = (pct / 100.0) * (len(sorted_values) - 1)
    low = math.floor(rank)
    high = math.ceil(rank)
    if low == high:
        return sorted_values[low]
    fraction = rank - low
    return sorted_values[low] + (sorted_values[high] - sorted_values[low]) * fraction


def numeric_stats(values: list[float]) -> dict[str, float | int]:
    ordered = sorted(float(value) for value in values)
    if not ordered:
        return {"n": 0}
    return {
        "n": len(ordered),
        "min": round(ordered[0], 3),
        "p50": round(percentile(ordered, 50.0), 3),
        "p95": round(percentile(ordered, 95.0), 3),
        "max": round(ordered[-1], 3),
        "mean": round(sum(ordered) / len(ordered), 3),
    }


def aggregate_worker_result(raw: dict[str, Any]) -> dict[str, Any]:
    latency = [row for row in raw.get("latency_iterations", []) if row.get("status") == "ok"]
    memory = [row for row in raw.get("memory_iterations", []) if row.get("status") == "ok"]
    errors = [row.get("error") for row in raw.get("latency_iterations", []) if row.get("status") == "error"]
    first_warmup = (raw.get("warmup_iterations") or [{}])[0]
    out = {
        "case": raw.get("case"),
        "target": raw.get("target"),
        "filters": raw.get("filters"),
        "status": "ok" if latency else "error",
        "errors": errors[:3],
        "row_counts": sorted({row.get("row_count") for row in latency if row.get("row_count") is not None}),
        "serialized_bytes": sorted({row.get("serialized_bytes") for row in latency if row.get("serialized_bytes") is not None}),
        "latency_total_ms": numeric_stats([row["total_ms"] for row in latency]),
        "latency_run_ms": numeric_stats([row["run_ms"] for row in latency]),
        "latency_serialize_ms": numeric_stats([row["serialize_ms"] for row in latency]),
        "python_peak_bytes": numeric_stats([row["python_peak_bytes"] for row in memory]),
        "python_current_bytes": numeric_stats([row["python_current_bytes"] for row in memory]),
        "traced_total_ms": numeric_stats([row["traced_total_ms"] for row in memory]),
        "cold_first_iteration": {
            "total_ms": first_warmup.get("total_ms"),
            "vmrss_delta_bytes": (first_warmup.get("vmrss_after_bytes") or 0) - (first_warmup.get("vmrss_before_bytes") or 0),
            "vmhwm_delta_bytes": (first_warmup.get("vmhwm_after_bytes") or 0) - (first_warmup.get("vmhwm_before_bytes") or 0),
            "vmrss_after_gc_bytes": first_warmup.get("vmrss_after_gc_bytes"),
        },
        "sample_iterations": raw.get("latency_iterations", []),
        "memory_iterations": raw.get("memory_iterations", []),
    }
    return out


def run_worker(args: argparse.Namespace) -> int:
    case = CASES[args.worker_case]
    frappe = None
    try:
        os.environ.pop("KHITMEE_EDGE_URL", None)
        frappe, site = connect_frappe(args.site)
        gc.collect()
        warmup_iterations = []
        for _ in range(args.warmups):
            warmup_iterations.append(measure_latency_iteration(frappe, case))
        latency_iterations = [measure_latency_iteration(frappe, case) for _ in range(args.samples)]
        memory_iterations = [measure_memory_iteration(frappe, case) for _ in range(args.memory_samples)]
        payload = {
            "case": args.worker_case,
            "target": case["target"],
            "site": site,
            "filters": case["filters"],
            "report_name": case["report_name"],
            "warmup_iterations": warmup_iterations,
            "latency_iterations": latency_iterations,
            "memory_iterations": memory_iterations,
        }
        print(RESULT_PREFIX + json.dumps(payload, separators=(",", ":"), default=str))
        return 0
    except Exception as exc:  # noqa: BLE001 - the parent needs the exact worker failure.
        payload = {
            "case": args.worker_case,
            "target": case["target"],
            "filters": case["filters"],
            "report_name": case["report_name"],
            "fatal_error": {"type": type(exc).__name__, "message": str(exc)[:1000]},
        }
        print(RESULT_PREFIX + json.dumps(payload, separators=(",", ":"), default=str))
        return 2
    finally:
        if frappe is not None:
            frappe.destroy()


def _to_wsl_path(path: Path) -> str:
    text = str(path.resolve()).replace("\\", "/")
    if re.match(r"^[A-Za-z]:/", text):
        return f"/mnt/{text[0].lower()}/{text[3:]}"
    return text


def launch_in_sidecar(args: argparse.Namespace) -> int:
    inner_args = [
        "--inside-container",
        "--site",
        args.site,
        "--samples",
        str(args.samples),
        "--memory-samples",
        str(args.memory_samples),
        "--warmups",
        str(args.warmups),
        "--cases",
        *args.cases,
    ]
    repo_wsl = _to_wsl_path(ROOT)
    tools_mount = f"{repo_wsl}/tools:/opt/khitmee-tools:ro"
    app_mount = f"{repo_wsl}/apps/khitmee_ops:/opt/khitmee-app:ro"
    extra_mounts: list[str] = []
    if args.json_out:
        out_path = Path(args.json_out).expanduser().resolve()
        out_path.parent.mkdir(parents=True, exist_ok=True)
        extra_mounts.extend(["-v", f"{_to_wsl_path(out_path.parent)}:/opt/khitmee-out:rw"])
        inner_args.extend(["--json-out", f"/opt/khitmee-out/{out_path.name}"])

    backend_container = f"{PROJECT}-backend-1"
    docker_cmd = [
        "docker",
        "run",
        "--rm",
        "-i",
        "--network",
        f"{PROJECT}_default",
        "--volumes-from",
        backend_container,
        "-v",
        tools_mount,
        "-v",
        app_mount,
        *extra_mounts,
        "--memory",
        "768m",
        "--memory-swap",
        "768m",
        "-w",
        "/home/frappe/frappe-bench/sites",
        "-e",
        "PYTHONDONTWRITEBYTECODE=1",
        "-e",
        "PYTHONPATH=/opt/khitmee-app:/home/frappe/frappe-bench/apps/khitmee_ops:/opt/khitmee-tools",
        "-e",
        "KHITMEE_EDGE_URL=",
        "--entrypoint",
        "/home/frappe/frappe-bench/env/bin/python",
        "frappe/erpnext:v16.60.0",
        "/opt/khitmee-tools/khitmee_w3_phase1_probe.py",
        *inner_args,
    ]
    if os.name == "nt":
        cmd = ["wsl.exe", "-d", "KhitmeeERPNext", "--", *docker_cmd]
    else:
        cmd = docker_cmd
    return int(subprocess.run(cmd, check=False).returncode)


def run_inside_container(args: argparse.Namespace) -> int:
    measurements: dict[str, Any] = {}
    failed = False
    for case_name in args.cases:
        cmd = [
            sys.executable,
            str(Path(__file__).resolve()),
            "--inside-container",
            "--worker-case",
            case_name,
            "--site",
            args.site,
            "--samples",
            str(args.samples),
            "--memory-samples",
            str(args.memory_samples),
            "--warmups",
            str(args.warmups),
        ]
        proc = subprocess.run(cmd, check=False, capture_output=True, text=True, timeout=args.worker_timeout_seconds)
        worker_payload = None
        for line in proc.stdout.splitlines():
            if line.startswith(RESULT_PREFIX):
                worker_payload = json.loads(line[len(RESULT_PREFIX):])
        if worker_payload is None:
            measurements[case_name] = {
                "case": case_name,
                "status": "worker_failed",
                "returncode": proc.returncode,
                "stdout_tail": proc.stdout[-2000:],
                "stderr_tail": proc.stderr[-2000:],
            }
            failed = True
            continue
        if worker_payload.get("fatal_error"):
            failed = True
        measurements[case_name] = aggregate_worker_result(worker_payload)
        if worker_payload.get("fatal_error"):
            measurements[case_name]["fatal_error"] = worker_payload["fatal_error"]
        if measurements[case_name].get("status") != "ok":
            failed = True

    payload = {
        "schema_version": SCHEMA_VERSION,
        "created_epoch": int(time.time()),
        "project": PROJECT,
        "site": args.site,
        "case_order": args.cases,
        "samples_per_case": args.samples,
        "memory_samples_per_case": args.memory_samples,
        "warmups_per_worker": args.warmups,
        "measurements": measurements,
        "passed": not failed,
    }
    if args.json_out:
        out = Path(args.json_out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(payload, indent=2, default=str) + "\n", encoding="utf-8")
    print(json.dumps({case: {
        "status": value.get("status"),
        "rows": value.get("row_counts"),
        "p50_ms": (value.get("latency_total_ms") or {}).get("p50"),
        "python_peak_mib": round(((value.get("python_peak_bytes") or {}).get("p50") or 0) / 1024 / 1024, 3),
    } for case, value in measurements.items()}, indent=2))
    return 1 if failed else 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--site", default=DEFAULT_SITE)
    parser.add_argument("--samples", type=int, default=7)
    parser.add_argument("--memory-samples", type=int, default=3)
    parser.add_argument("--warmups", type=int, default=1)
    parser.add_argument("--cases", nargs="+", choices=list(CASES), default=DEFAULT_CASES)
    parser.add_argument("--worker-timeout-seconds", type=float, default=180.0)
    parser.add_argument("--json-out", default="")
    parser.add_argument("--inside-container", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--worker-case", choices=list(CASES), default="", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    if args.samples < 1 or args.memory_samples < 1:
        parser.error("sample counts must be positive")
    return args


def main(argv: list[str] | None = None) -> int:
    if os.environ.get("COMPOSE_PROJECT_NAME", PROJECT) == FORBIDDEN_PROJECT:
        raise SystemExit(f"Refusing to run against protected live project {FORBIDDEN_PROJECT}")
    args = parse_args(argv)
    if args.inside_container:
        if args.worker_case:
            return run_worker(args)
        return run_inside_container(args)
    return launch_in_sidecar(args)


if __name__ == "__main__":
    sys.exit(main())
