#!/usr/bin/env python3
"""Measure browser-path report delivery timing and transfer shape."""

from __future__ import annotations

import argparse
import gzip
import hashlib
import http.client
import json
import os
import re
import statistics
import subprocess
import sys
import time
import urllib.parse
from http.cookies import SimpleCookie
from pathlib import Path
from typing import Any

COMPANY = "Khit Me Distribution"
DATE_1Y_FROM = "2025-11-27"
DATE_30D_FROM = "2026-10-27"
DATE_1D = "2026-11-26"
DATE_TO = "2026-11-26"
SHOP1 = "Shop 1 - KMD"


def parse_env_file(path: Path) -> dict[str, str]:
    entries: dict[str, str] = {}
    for line in path.read_text().splitlines():
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        entries[key] = value.strip().strip("'\"")
    return entries


def median(values: list[float]) -> float:
    return statistics.median(values) if values else 0.0


def summarize(samples: list[dict[str, Any]], field: str) -> dict[str, float | int]:
    vals = sorted(float(row[field]) for row in samples)
    if not vals:
        return {"n": 0}
    mid = len(vals) // 2
    p25 = vals[len(vals) // 4]
    p75 = vals[(len(vals) * 3) // 4]
    return {
        "n": len(vals),
        "median": median(vals),
        "p25": p25,
        "p75": p75,
        "min": vals[0],
        "max": vals[-1],
        "middle_half_low": vals[max(0, mid - max(1, len(vals) // 4))],
        "middle_half_high": vals[min(len(vals) - 1, mid + max(1, len(vals) // 4))],
    }


def header_value(key: str, value: str) -> str:
    return "<redacted>" if key.lower() in {"set-cookie", "cookie", "authorization"} else value


def json_safe_headers(headers: list[tuple[str, str]]) -> dict[str, str]:
    out: dict[str, str] = {}
    for key, value in headers:
        lk = key.lower()
        safe = header_value(key, value)
        if lk in out:
            out[lk] = out[lk] + "," + safe
        else:
            out[lk] = safe
    return out


def raw_safe_headers(headers: list[tuple[str, str]]) -> list[list[str]]:
    return [[key, header_value(key, value)] for key, value in headers]


class ProbeHttp:
    def __init__(self, base_url: str, timeout: float = 240.0):
        parsed = urllib.parse.urlsplit(base_url)
        if parsed.scheme != "http" or not parsed.hostname:
            raise ValueError("probe expects a plain http://host[:port] URL")
        self.host = parsed.hostname
        self.port = parsed.port or 80
        self.timeout = timeout
        self.conn: http.client.HTTPConnection | None = None

    def connect(self) -> None:
        if self.conn is None:
            self.conn = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)

    def close(self) -> None:
        if self.conn is not None:
            self.conn.close()
        self.conn = None

    def request(
        self,
        method: str,
        path: str,
        *,
        body: bytes | str | None = None,
        headers: dict[str, str] | None = None,
        request_id: str = "",
        keep_body: bool = False,
    ) -> dict[str, Any]:
        if request_id:
            sep = "&" if "?" in path else "?"
            path = f"{path}{sep}_probe={urllib.parse.quote(request_id)}"
        hdrs = dict(headers or {})
        hdrs.setdefault("X-K6-Request-Id", request_id)
        hdrs.setdefault("X-K6-Endpoint-Class", "report-delivery-probe")
        for attempt in (0, 1):
            try:
                self.connect()
                assert self.conn is not None
                start = time.monotonic_ns()
                self.conn.request(method, path, body=body, headers=hdrs)
                response = self.conn.getresponse()
                first = time.monotonic_ns()
                response_headers = response.getheaders()
                wire_sha = hashlib.sha256()
                payload_sha = hashlib.sha256()
                wire_size = 0
                payload_size = 0
                first_body_ns: int | None = None
                chunk_count = 0
                compressed_parts: list[bytes] = []
                gzip_encoded = any(
                    key.lower() == "content-encoding" and "gzip" in value.lower()
                    for key, value in response_headers
                )
                saved = bytearray()
                while True:
                    chunk = response.read(65536)
                    if not chunk:
                        break
                    if first_body_ns is None:
                        first_body_ns = time.monotonic_ns()
                    chunk_count += 1
                    wire_size += len(chunk)
                    wire_sha.update(chunk)
                    if gzip_encoded:
                        compressed_parts.append(chunk)
                    else:
                        payload_size += len(chunk)
                        payload_sha.update(chunk)
                    if keep_body and len(saved) < 4 * 1024 * 1024:
                        saved.extend(chunk)
                end = time.monotonic_ns()
                payload = b""
                if gzip_encoded:
                    try:
                        payload = gzip.decompress(b"".join(compressed_parts))
                    except (EOFError, OSError) as exc:
                        raise RuntimeError(f"could not decompress gzip response: {exc}") from exc
                    payload_size = len(payload)
                    payload_sha.update(payload)
                    if keep_body:
                        saved = bytearray(payload[: 4 * 1024 * 1024])
                elif keep_body:
                    payload = bytes(saved)
                first_data_ns = first_body_ns if first_body_ns is not None else first
                return {
                    "status": response.status,
                    "reason": response.reason,
                    "headers": json_safe_headers(response_headers),
                    "header_ms": (first - start) / 1e6,
                    "ttfb_ms": (first_data_ns - start) / 1e6,
                    "total_ms": (end - start) / 1e6,
                    "bytes": wire_size,
                    "wire_bytes": wire_size,
                    "payload_bytes": payload_size,
                    "sha256": payload_sha.hexdigest(),
                    "wire_sha256": wire_sha.hexdigest(),
                    "chunk_count": chunk_count,
                    "body": payload if keep_body else b"",
                    "request_id": request_id,
                    "raw_headers": response_headers,
                    "start_monotonic_ns": start,
                    "first_byte_monotonic_ns": first_data_ns,
                    "end_monotonic_ns": end,
                }
            except (http.client.HTTPException, OSError):
                self.close()
                if attempt:
                    raise


def login_and_csrf(client: ProbeHttp, user: str, password: str) -> tuple[str, str, dict[str, Any]]:
    form = urllib.parse.urlencode({"usr": user, "pwd": password})
    login = client.request(
        "POST",
        "/api/method/login",
        body=form,
        headers={"Content-Type": "application/x-www-form-urlencoded"},
        request_id="probe-login",
        keep_body=True,
    )
    cookies = SimpleCookie()
    for key, value in login.get("raw_headers", []):
        if key.lower() == "set-cookie":
            cookies.load(value)
    login_body = login["body"].decode("utf-8", "replace")
    if login["status"] != 200 or "Logged In" not in login_body:
        raise RuntimeError(f"login failed: HTTP {login['status']} {login_body[:200]}")

    if "sid" not in cookies:
        raise RuntimeError("login did not return a sid cookie")
    cookie_header = "; ".join(f"{key}={morsel.value}" for key, morsel in cookies.items())

    desk = client.request(
        "GET",
        "/desk",
        headers={"Cookie": cookie_header},
        request_id="probe-desk-bootstrap",
        keep_body=True,
    )
    text = desk["body"].decode("utf-8", "replace")
    match = re.search(r"frappe\.csrf_token\s*=\s*\"([0-9a-f]+)\"", text)
    if desk["status"] != 200 or not match:
        raise RuntimeError(f"desk bootstrap did not expose csrf token: HTTP {desk['status']}")
    login_out = {k: v for k, v in login.items() if k != "body"}
    desk_out = {k: v for k, v in desk.items() if k != "body"}
    login_out["raw_headers"] = raw_safe_headers(login.get("raw_headers", []))
    desk_out["raw_headers"] = raw_safe_headers(desk.get("raw_headers", []))
    return cookie_header, match.group(1), {
        "login": login_out,
        "desk_bootstrap": desk_out,
        "note": "session bootstrap is measured separately and excluded from report samples",
    }


def report_workloads() -> dict[str, dict[str, Any]]:
    def gp(group_by: str, start: str, returned: int, extra: dict[str, Any] | None = None) -> dict[str, Any]:
        filters: dict[str, Any] = {
            "company": COMPANY,
            "from_date": start,
            "to_date": DATE_TO,
            "group_by": group_by,
            "include_returned_invoices": returned,
        }
        if extra:
            filters.update(extra)
        return {
            "kind": "query_report",
            "report_name": "Fast Gross Profit",
            "filters": filters,
        }

    return {
        "gp_warehouse_30d_ret0": gp("Warehouse", DATE_30D_FROM, 0),
        "gp_warehouse_30d_ret1": gp("Warehouse", DATE_30D_FROM, 1),
        "gp_monthly_30d_ret0": gp("Monthly", DATE_30D_FROM, 0),
        "gp_monthly_30d_ret1": gp("Monthly", DATE_30D_FROM, 1),
        "gp_warehouse_1y_ret0": gp("Warehouse", DATE_1Y_FROM, 0),
        "gp_warehouse_1y_ret1": gp("Warehouse", DATE_1Y_FROM, 1),
        "gp_monthly_1y_ret0": gp("Monthly", DATE_1Y_FROM, 0),
        "gp_monthly_1y_ret1": gp("Monthly", DATE_1Y_FROM, 1),
        "gp_invoice_1d_page1_ret1": gp("Invoice", DATE_1D, 1, {"warehouse": SHOP1, "invoice_page": 1}),
        "gp_invoice_1y_page1_ret1": gp("Invoice", DATE_1Y_FROM, 1, {"invoice_page": 1}),
        "stock_balance_30d_shop1": {
            "kind": "query_report",
            "report_name": "Stock Balance",
            "filters": {
                "company": COMPANY,
                "warehouse": SHOP1,
                "from_date": DATE_30D_FROM,
                "to_date": DATE_TO,
            },
        },
    }


def measure_query_report(client: ProbeHttp, cookie: str, csrf: str, workload: dict[str, Any], request_id: str, accept_encoding: str) -> dict[str, Any]:
    fields = {
        "report_name": workload["report_name"],
        "filters": json.dumps(workload["filters"], separators=(",", ":")),
        "ignore_prepared_report": "1",
        "are_default_filters": "0",
    }
    query = urllib.parse.urlencode(fields)
    result = client.request(
        "GET",
        "/api/method/frappe.desk.query_report.run?" + query,
        headers={
            "Cookie": cookie,
            "X-Frappe-CSRF-Token": csrf,
            "Accept-Encoding": accept_encoding,
        },
        request_id=request_id,
        keep_body=True,
    )
    rows = None
    prepared = None
    if result["status"] == 200:
        try:
            message = json.loads(result["body"]).get("message") or {}
            rows = len(message.get("result") or []) if isinstance(message, dict) else None
            prepared = message.get("prepared_report") if isinstance(message, dict) else None
        except (TypeError, ValueError):
            rows = None
    result.pop("body", None)
    result["rows"] = rows
    result["prepared_report"] = prepared
    return result


def measure_export_flow(
    client: ProbeHttp,
    cookie: str,
    csrf: str,
    filters: dict[str, Any],
    run_id: str,
    poll_seconds: float,
    timeout_seconds: float,
) -> dict[str, Any]:
    overall_start = time.monotonic()
    enqueue_body = json.dumps({"filters": filters}, separators=(",", ":"))
    enqueue = client.request(
        "POST",
        "/api/method/khitmee_ops.api.profit_export.enqueue_export",
        body=enqueue_body,
        headers={
            "Content-Type": "application/json",
            "Cookie": cookie,
            "X-Frappe-CSRF-Token": csrf,
            "Accept-Encoding": "gzip",
        },
        request_id=f"{run_id}-enqueue",
        keep_body=True,
    )
    enqueue_payload: dict[str, Any] = {}
    try:
        enqueue_payload = json.loads(enqueue["body"]).get("message") or {}
    except (TypeError, ValueError):
        enqueue_payload = {}
    export_log_name = str(enqueue_payload.get("export_log_name") or "")
    enqueue.pop("body", None)
    if enqueue["status"] != 200 or not export_log_name:
        return {"error": "enqueue failed", "enqueue": enqueue, "payload": enqueue_payload}

    polls: list[dict[str, Any]] = []
    download: dict[str, Any] | None = None
    ready_monotonic = None
    deadline = overall_start + timeout_seconds
    while time.monotonic() < deadline:
        req_id = f"{run_id}-download-{len(polls)}"
        current = client.request(
            "GET",
            "/api/method/khitmee_ops.api.profit_export.download_export?" + urllib.parse.urlencode({"export_log_name": export_log_name}),
            headers={"Cookie": cookie, "Accept-Encoding": "gzip"},
            request_id=req_id,
            keep_body=False,
        )
        if current["status"] == 200:
            download = current
            ready_monotonic = float(current["first_byte_monotonic_ns"]) / 1e9
            break
        polls.append({k: v for k, v in current.items() if k != "body"})
        time.sleep(poll_seconds)

    if download is None:
        return {
            "error": "export was not ready before deadline",
            "enqueue": enqueue,
            "export_log_name": export_log_name,
            "polls": polls,
        }

    end_to_end_ms = (float(download["end_monotonic_ns"]) - float(enqueue["start_monotonic_ns"])) / 1e6
    observed_ready_ms = (float(download["first_byte_monotonic_ns"]) - float(enqueue["start_monotonic_ns"])) / 1e6
    return {
        "enqueue": enqueue,
        "export_log_name": export_log_name,
        "poll_count_before_ready": len(polls),
        "polls": polls,
        "download": download,
        "end_to_end_ms": end_to_end_ms,
        "enqueue_to_first_download_byte_ms": observed_ready_ms,
        "download_transfer_ms": download["total_ms"],
        "download_ttfb_ms": download["ttfb_ms"],
    }


def docker_json(*args: str) -> Any:
    out = subprocess.check_output(["docker", *args], text=True)
    return json.loads(out)


def container_id(name: str) -> str:
    return subprocess.check_output(["docker", "inspect", "-f", "{{.Id}}", name], text=True).strip()


def cgroup_memory(name: str) -> dict[str, int | str]:
    cid = container_id(name)
    candidates = [
        Path(f"/sys/fs/cgroup/system.slice/docker-{cid}.scope"),
        Path(f"/sys/fs/cgroup/khitmeeperf.slice/docker-{cid}.scope"),
        Path(f"/sys/fs/cgroup/docker/{cid}"),
    ]
    for directory in candidates:
        current = directory / "memory.current"
        if current.is_file():
            result: dict[str, int | str] = {"path": str(directory)}
            for field in ("memory.current", "memory.peak", "memory.max", "memory.swap.current", "memory.swap.peak"):
                path = directory / field
                if path.is_file():
                    try:
                        result[field.replace(".", "_")] = int(path.read_text().strip())
                    except ValueError:
                        pass
            cpu_stat = directory / "cpu.stat"
            if cpu_stat.is_file():
                for line in cpu_stat.read_text().splitlines():
                    parts = line.split()
                    if len(parts) == 2 and parts[0] in {"usage_usec", "user_usec", "system_usec", "nr_throttled", "throttled_usec"}:
                        try:
                            result["cpu_" + parts[0]] = int(parts[1])
                        except ValueError:
                            pass
            return result
    return {"path": "", "error": 1}


def collect_container_memory(names: list[str]) -> dict[str, Any]:
    result = {}
    for name in names:
        try:
            result[name] = cgroup_memory(name)
        except (subprocess.CalledProcessError, OSError) as exc:
            result[name] = {"error": str(exc)}
    return result


def collect_logs(frontend: str, edge: str, since_epoch: int) -> dict[str, list[str]]:
    logs: dict[str, list[str]] = {"frontend": [], "edge": []}
    for key, container in (("frontend", frontend), ("edge", edge)):
        if not container:
            continue
        try:
            text = subprocess.check_output(
                ["docker", "logs", "--since", str(since_epoch), container],
                text=True,
                stderr=subprocess.STDOUT,
            )
            logs[key] = text.splitlines()
        except subprocess.CalledProcessError as exc:
            logs[key] = [f"log collection failed: {exc}"]
    return logs


def correlate_logs(samples: list[dict[str, Any]], logs: dict[str, list[str]]) -> dict[str, dict[str, Any]]:
    nginx_by_probe: dict[str, dict[str, Any]] = {}
    nginx_re = re.compile(
        r"^\S+ .*?\[(?P<time>[^\]]+)\] \"(?P<request>[^\"]+)\" status=(?P<status>\d+) rt=(?P<rt>[\d.]+) "
        r"uct=(?P<uct>[\d.-]+) uht=(?P<uht>[\d.-]+) urt=(?P<urt>[\d.-]+) .*?bytes=(?P<bytes>\d+)"
    )
    for line in logs.get("frontend", []):
        match = nginx_re.search(line)
        if not match or "_probe=" not in line:
            continue
        probe = line.split("_probe=", 1)[1].split("&", 1)[0].split(" ", 1)[0]
        nginx_by_probe[probe] = {
            "status": int(match.group("status")),
            "request_time_s": float(match.group("rt")),
            "upstream_connect_time_s": None if match.group("uct") == "-" else float(match.group("uct")),
            "upstream_header_time_s": None if match.group("uht") == "-" else float(match.group("uht")),
            "upstream_response_time_s": None if match.group("urt") == "-" else float(match.group("urt")),
            "body_bytes_sent": int(match.group("bytes")),
            "raw": line,
        }

    edge_by_probe: dict[str, dict[str, Any]] = {}
    for line in logs.get("edge", []):
        if "request_complete" not in line:
            continue
        try:
            event = json.loads(line)
        except ValueError:
            continue
        fields = event.get("fields") or {}
        probe = str(fields.get("request_id") or "")
        if not probe:
            continue
        edge_by_probe[probe] = {
            "timestamp": event.get("timestamp"),
            "duration_ms": fields.get("duration_ms"),
            "status": fields.get("status"),
            "handled_by": fields.get("handled_by"),
            "fallback_reason": fields.get("fallback_reason"),
            "path": fields.get("path"),
        }

    correlated: dict[str, dict[str, Any]] = {}
    for sample in samples:
        probe = sample.get("request_id") or ""
        if probe:
            correlated[probe] = {"nginx": nginx_by_probe.get(probe), "edge": edge_by_probe.get(probe)}
    return correlated


def flatten_export_samples(export_results: list[dict[str, Any]]) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for result in export_results:
        if "enqueue" in result:
            rows.append(result["enqueue"])
        rows.extend(result.get("polls") or [])
        if "download" in result:
            rows.append(result["download"])
    return rows


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--env-file", type=Path, required=True)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--user", default="Administrator")
    parser.add_argument("--password", default="")
    parser.add_argument("--samples", type=int, default=7)
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--workloads", default="reports")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--label", required=True)
    parser.add_argument("--frontend-container", default="")
    parser.add_argument("--edge-container", default="")
    parser.add_argument("--memory-containers", default="")
    parser.add_argument("--export-mode", choices=("none", "warm", "cold", "both"), default="none")
    parser.add_argument("--export-download-samples", type=int, default=3)
    parser.add_argument("--poll-seconds", type=float, default=0.25)
    parser.add_argument("--export-timeout-seconds", type=float, default=900.0)
    parser.add_argument("--accept-encoding", default="gzip")
    args = parser.parse_args()

    env = parse_env_file(args.env_file)
    password = args.password or env.get("ADMIN_PASSWORD", "")
    if not password:
        raise SystemExit("missing password")

    started_epoch = int(time.time())
    client = ProbeHttp(args.base_url)
    cookie, csrf, bootstrap = login_and_csrf(client, args.user, password)

    all_report_samples: list[dict[str, Any]] = []
    workload_defs = report_workloads()
    selected = list(workload_defs) if args.workloads == "reports" else [x for x in args.workloads.split(",") if x]
    for warmup in range(args.warmups):
        for name in selected:
            measure_query_report(client, cookie, csrf, workload_defs[name], f"{args.label}-{name}-w{warmup}", args.accept_encoding)
    for sample_index in range(args.samples):
        for name in selected:
            request_id = f"{args.label}-{name}-s{sample_index}"
            row = measure_query_report(client, cookie, csrf, workload_defs[name], request_id, args.accept_encoding)
            row["workload"] = name
            row["sample_index"] = sample_index
            row["filters"] = workload_defs[name]["filters"]
            all_report_samples.append(row)

    memory_names = [x for x in args.memory_containers.split(",") if x]
    memory_before_exports = collect_container_memory(memory_names) if memory_names else {}
    export_results: list[dict[str, Any]] = []
    export_filters = {"company": COMPANY, "from_date": DATE_1Y_FROM, "to_date": DATE_TO, "group_by": "Invoice"}
    export_modes = [] if args.export_mode == "none" else ["warm", "cold"] if args.export_mode == "both" else [args.export_mode]
    for mode in export_modes:
        result = measure_export_flow(
            client,
            cookie,
            csrf,
            export_filters,
            f"{args.label}-{mode}-export",
            args.poll_seconds,
            args.export_timeout_seconds,
        )
        result["mode"] = mode
        export_results.append(result)
        if "download" in result:
            for index in range(1, args.export_download_samples):
                req = f"{args.label}-{mode}-redownload-{index}"
                row = client.request(
                    "GET",
                    "/api/method/khitmee_ops.api.profit_export.download_export?" + urllib.parse.urlencode({"export_log_name": result["export_log_name"]}),
                    headers={"Cookie": cookie, "Accept-Encoding": "gzip"},
                    request_id=req,
                    keep_body=False,
                )
                row["workload"] = f"{mode}_export_redownload"
                row["sample_index"] = index
                result.setdefault("redownloads", []).append(row)
    memory_after_exports = collect_container_memory(memory_names) if memory_names else {}
    client.close()

    logs = collect_logs(args.frontend_container, args.edge_container, started_epoch) if args.frontend_container or args.edge_container else {"frontend": [], "edge": []}
    log_samples = list(all_report_samples) + flatten_export_samples(export_results)
    for result in export_results:
        log_samples.extend(result.get("redownloads") or [])
    correlations = correlate_logs(log_samples, logs)

    grouped: dict[str, list[dict[str, Any]]] = {}
    for row in all_report_samples:
        grouped.setdefault(str(row["workload"]), []).append(row)
    report_summary: dict[str, Any] = {}
    for name, rows in grouped.items():
        nginx_rows = [(correlations.get(row["request_id"]) or {}).get("nginx") or {} for row in rows]
        edge_rows = [(correlations.get(row["request_id"]) or {}).get("edge") or {} for row in rows]
        for row, nginx, edge in zip(rows, nginx_rows, edge_rows):
            row["nginx_rt_ms"] = 1000.0 * float(nginx.get("request_time_s", 0.0) or 0.0)
            row["nginx_uht_ms"] = 1000.0 * float(nginx.get("upstream_header_time_s", 0.0) or 0.0)
            row["nginx_urt_ms"] = 1000.0 * float(nginx.get("upstream_response_time_s", 0.0) or 0.0)
            row["edge_handler_ms"] = float(edge.get("duration_ms") or 0.0)
            row["edge_handled_by"] = edge.get("handled_by") or row["headers"].get("x-khitmee-handled-by", "")
            row["fallback_reason"] = edge.get("fallback_reason") or ""
            row["nginx_to_client_overhead_ms"] = row["total_ms"] - row["nginx_rt_ms"]
            row["edge_preheader_share_of_total"] = row["edge_handler_ms"] / row["total_ms"] if row["total_ms"] else 0.0
        report_summary[name] = {
            "ttfb_ms": summarize(rows, "ttfb_ms"),
            "total_ms": summarize(rows, "total_ms"),
            "bytes": summarize(rows, "bytes"),
            "nginx_rt_ms": summarize(rows, "nginx_rt_ms"),
            "nginx_uht_ms": summarize(rows, "nginx_uht_ms"),
            "nginx_urt_ms": summarize(rows, "nginx_urt_ms"),
            "edge_handler_ms": summarize(rows, "edge_handler_ms"),
            "nginx_to_client_overhead_ms": summarize(rows, "nginx_to_client_overhead_ms"),
            "statuses": sorted({str(row["status"]) for row in rows}),
            "handled_by": sorted({str(row.get("edge_handled_by") or "") for row in rows}),
            "fallback_reasons": sorted({str(row.get("fallback_reason") or "") for row in rows if row.get("fallback_reason")}),
            "rows": sorted({str(row.get("rows")) for row in rows}),
        }

    output = {
        "schema": "khitmee-report-delivery-probe-v1",
        "label": args.label,
        "started_epoch": started_epoch,
        "base_url": args.base_url,
        "user": args.user,
        "samples_per_workload": args.samples,
        "warmups_per_workload": args.warmups,
        "accept_encoding": args.accept_encoding,
        "bootstrap": bootstrap,
        "workloads": {name: workload_defs[name] for name in selected},
        "report_samples": all_report_samples,
        "report_summary": report_summary,
        "export_filters": export_filters,
        "export_results": export_results,
        "memory_before_exports": memory_before_exports,
        "memory_after_exports": memory_after_exports,
        "log_correlation": correlations,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(output, indent=2, sort_keys=True) + "\n")
    print(json.dumps({"out": str(args.out), "reports": report_summary, "exports": [
        {
            "mode": row.get("mode"),
            "status": (row.get("download") or {}).get("status"),
            "end_to_end_ms": row.get("end_to_end_ms"),
            "download_total_ms": (row.get("download") or {}).get("total_ms"),
            "download_ttfb_ms": (row.get("download") or {}).get("ttfb_ms"),
            "bytes": (row.get("download") or {}).get("bytes"),
        }
        for row in export_results
    ]}, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
