#!/usr/bin/env python3
"""Paired ABBA latency/memory comparison for Stock Balance between two private Edge instances.

The probe expects two already-running Edge endpoints (baseline and candidate) fronting the
same private fixture stack, plus the private backend container. It alternates requests in
ABBA order per shape, measuring wall latency and cgroup memory peaks of the serving edge
container and the shared backend container during each request window. With the baseline
binary Stock Balance falls back to the Python oracle, so the backend peak carries the
memory cost; with the candidate binary the native Rust path should serve inside the edge.

Orchestration (stack build, binary build, container start) happens outside this probe;
pass the endpoints and container names explicitly. The probe refuses shared perf/live
ports and container names outside the required private prefix.
"""

import argparse
import json
import re
import statistics
import threading
import time
from pathlib import Path

import requests

COMPANY = "Khit Me Distribution"
WAREHOUSE = "Shop 1 - KMD"
DATE_30D_FROM = "2026-10-27"
DATE_1D_FROM = "2026-11-26"
DATE_TO = "2026-11-26"
PROTECTED_PORTS = {"18085", "18086"}

SHAPES = [
    {"label": "1d-Shop_1-closing", "from_date": DATE_1D_FROM, "warehouse": WAREHOUSE, "ignore_closing_balance": 0},
    {"label": "30d-Shop_1-closing", "from_date": DATE_30D_FROM, "warehouse": WAREHOUSE, "ignore_closing_balance": 0},
    {"label": "30d-Shop_1-ignore-closing", "from_date": DATE_30D_FROM, "warehouse": WAREHOUSE, "ignore_closing_balance": 1},
    {"label": "1d-Shop_1-ignore-closing", "from_date": DATE_1D_FROM, "warehouse": WAREHOUSE, "ignore_closing_balance": 1},
]


def docker_inspect(name, template):
    import subprocess

    out = subprocess.run(
        ["docker", "inspect", "--format", template, name],
        check=True,
        capture_output=True,
        text=True,
        stdin=subprocess.DEVNULL,
    )
    return out.stdout.strip()


def read_int(path):
    try:
        return int(Path(path).read_text().strip())
    except (OSError, ValueError):
        return 0


class CgroupSampler:
    """Direct cgroup memory sampler; must run where /sys/fs/cgroup is visible (WSL host)."""

    def __init__(self, names):
        self.specs = {}
        for name in names:
            root_pid = int(docker_inspect(name, "{{.State.Pid}}"))
            cgroup = Path(f"/proc/{root_pid}/cgroup").read_text().splitlines()[0].split(":", 2)[2].lstrip("/")
            cgroup_dir = Path("/sys/fs/cgroup") / cgroup
            if not (cgroup_dir / "memory.current").exists():
                raise RuntimeError(f"cgroup memory.current missing for {name}: {cgroup_dir}")
            self.specs[name] = cgroup_dir

    def current(self):
        return {name: read_int(cgroup_dir / "memory.current") for name, cgroup_dir in self.specs.items()}


class WindowSampler(threading.Thread):
    def __init__(self, sampler, interval):
        super().__init__(daemon=True)
        self.sampler = sampler
        self.interval = interval
        self.stop_event = threading.Event()
        self.peaks = {}

    def run(self):
        peaks = {}
        while not self.stop_event.is_set():
            for name, value in self.sampler.current().items():
                if value > peaks.get(name, 0):
                    peaks[name] = value
            time.sleep(self.interval)
        for name, value in self.sampler.current().items():
            if value > peaks.get(name, 0):
                peaks[name] = value
        self.peaks = peaks


class EdgeClient:
    def __init__(self, base_url, site, user, password):
        self.base_url = base_url.rstrip("/")
        self.session = requests.Session()
        login = self.session.post(
            f"{self.base_url}/api/method/login",
            data={"usr": user, "pwd": password},
            timeout=30,
        )
        if login.status_code != 200:
            raise RuntimeError(f"login failed on {self.base_url}: HTTP {login.status_code}")
        self.site = site
        self.csrf_token = self._acquire_csrf_token()
        if not self.csrf_token:
            raise RuntimeError(f"could not acquire csrf token on {self.base_url}")

    def _acquire_csrf_token(self):
        cookie_token = self.session.cookies.get("csrf_token")
        if cookie_token:
            return cookie_token
        boot = self.session.get(
            f"{self.base_url}/app",
            headers={"Accept": "text/html,application/xhtml+xml"},
            timeout=30,
        )
        if boot.status_code != 200:
            return ""
        match = re.search(r"csrf_token[\"']?\s*=\s*[\"']([0-9a-f]{32,})[\"']", boot.text)
        return match.group(1) if match else ""

    def stock_balance(self, filters, timeout=180):
        started = time.monotonic()
        response = self.session.post(
            f"{self.base_url}/api/method/frappe.desk.query_report.run",
            json={"report_name": "Stock Balance", "filters": filters, "ignore_prepared_report": 1},
            headers={"X-Frappe-CSRF-Token": self.csrf_token},
            timeout=timeout,
        )
        elapsed = time.monotonic() - started
        body = response.json() if response.headers.get("content-type", "").startswith("application/json") else {}
        message = body.get("message") or {}
        rows = message.get("result") or []
        return {
            "status": response.status_code,
            "seconds": elapsed,
            "rows": len(rows),
            "handler": response.headers.get("X-Khitmee-Edge-Handler") or "",
            "fallback_reason": response.headers.get("X-Khitmee-Edge-Fallback-Reason") or "",
        }


def validate_url(url, label):
    if not url.startswith(("http://127.0.0.1:", "http://localhost:")):
        raise RuntimeError(f"{label} must be a private localhost endpoint, got {url!r}")
    port = url.rsplit(":", 1)[-1].split("/")[0]
    if port in PROTECTED_PORTS:
        raise RuntimeError(f"refusing protected shared perf/live port {port}")


def build_filters(shape):
    filters = {
        "company": COMPANY,
        "from_date": shape["from_date"],
        "to_date": DATE_TO,
        "warehouse": shape["warehouse"],
    }
    if shape["ignore_closing_balance"]:
        filters["ignore_closing_balance"] = 1
    return filters


def median(values):
    values = sorted(values)
    return statistics.median(values) if values else None


def measure_one(client, sampler, filters, edge_container, backend_container, interval):
    pre = sampler.current()
    window = WindowSampler(sampler, interval)
    window.start()
    result = client.stock_balance(filters)
    window.stop_event.set()
    window.join(timeout=5)
    peaks = window.peaks
    edge_delta = max(0, peaks.get(edge_container, 0) - pre.get(edge_container, 0))
    backend_delta = max(0, peaks.get(backend_container, 0) - pre.get(backend_container, 0))
    result["edge_peak_delta_bytes"] = edge_delta
    result["backend_peak_delta_bytes"] = backend_delta
    result["combined_peak_delta_bytes"] = edge_delta + backend_delta
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline-url", required=True)
    parser.add_argument("--candidate-url", required=True)
    parser.add_argument("--baseline-container", required=True)
    parser.add_argument("--candidate-container", required=True)
    parser.add_argument("--backend-container", required=True)
    parser.add_argument("--name-prefix", default="khitmee-w3-sb")
    parser.add_argument("--site", default="bench-loadtest.localhost")
    parser.add_argument("--user", default="Administrator")
    parser.add_argument("--password-env", default="ADMIN_PASSWORD")
    parser.add_argument("--pairs", type=int, default=4, help="ABBA pairs per shape; each pair is 2 baseline + 2 candidate samples")
    parser.add_argument("--warmups", type=int, default=1)
    parser.add_argument("--sample-interval", type=float, default=0.05)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()

    validate_url(args.baseline_url, "baseline-url")
    validate_url(args.candidate_url, "candidate-url")
    containers = [args.baseline_container, args.candidate_container, args.backend_container]
    for name in containers:
        if not name.startswith(f"{args.name_prefix}-"):
            raise RuntimeError(f"container {name!r} outside private prefix {args.name_prefix!r}")

    import os

    password = os.environ.get(args.password_env)
    if not password:
        raise RuntimeError(f"{args.password_env} environment variable is required")

    sampler = CgroupSampler(containers)
    baseline = EdgeClient(args.baseline_url, args.site, args.user, password)
    candidate = EdgeClient(args.candidate_url, args.site, args.user, password)

    shapes_out = []
    for shape in SHAPES:
        filters = build_filters(shape)
        for _ in range(args.warmups):
            baseline.stock_balance(filters)
            candidate.stock_balance(filters)
        samples = {"baseline": [], "candidate": []}
        for pair in range(args.pairs):
            order = (
                ("baseline", "candidate", "candidate", "baseline")
                if pair % 2 == 0
                else ("candidate", "baseline", "baseline", "candidate")
            )
            for arm in order:
                client = baseline if arm == "baseline" else candidate
                edge_container = args.baseline_container if arm == "baseline" else args.candidate_container
                result = measure_one(
                    client, sampler, filters, edge_container, args.backend_container, args.sample_interval
                )
                result["pair"] = pair
                samples[arm].append(result)
                print(
                    f"{shape['label']} pair{pair} {arm}: {result['seconds']:.3f}s "
                    f"rows={result['rows']} handler={result['handler'] or '-'} "
                    f"edge+{result['edge_peak_delta_bytes'] / 1048576:.1f}MiB "
                    f"backend+{result['backend_peak_delta_bytes'] / 1048576:.1f}MiB",
                    flush=True,
                )
        shapes_out.append(
            {
                "label": shape["label"],
                "filters": filters,
                "n_per_arm": len(samples["baseline"]),
                "baseline": summarize_arm(samples["baseline"]),
                "candidate": summarize_arm(samples["candidate"]),
                "samples": samples,
            }
        )

    payload = {
        "schema": "khitmee-edge-wave3-stock-balance-abba-v1",
        "measured_at_unix": time.time(),
        "site": args.site,
        "pairs_per_shape": args.pairs,
        "sample_interval_seconds": args.sample_interval,
        "baseline_url": args.baseline_url,
        "candidate_url": args.candidate_url,
        "containers": {
            "baseline": args.baseline_container,
            "candidate": args.candidate_container,
            "backend": args.backend_container,
        },
        "shapes": shapes_out,
    }
    Path(args.output).parent.mkdir(parents=True, exist_ok=True)
    Path(args.output).write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")
    print(f"wrote {args.output}")


def summarize_arm(samples):
    latencies = [row["seconds"] for row in samples]
    edge_deltas = [row["edge_peak_delta_bytes"] for row in samples]
    backend_deltas = [row["backend_peak_delta_bytes"] for row in samples]
    combined = [row["combined_peak_delta_bytes"] for row in samples]
    statuses = sorted({row["status"] for row in samples})
    handlers = sorted({row["handler"] for row in samples})
    row_counts = sorted({row["rows"] for row in samples})
    return {
        "n": len(samples),
        "latency_seconds_median": median(latencies),
        "latency_seconds_min": min(latencies) if latencies else None,
        "latency_seconds_max": max(latencies) if latencies else None,
        "edge_peak_delta_bytes_median": median(edge_deltas),
        "backend_peak_delta_bytes_median": median(backend_deltas),
        "combined_peak_delta_bytes_median": median(combined),
        "combined_peak_delta_bytes_max": max(combined) if combined else None,
        "http_statuses": statuses,
        "edge_handlers": handlers,
        "row_counts": row_counts,
    }


if __name__ == "__main__":
    main()
