import argparse
import hashlib
import json
import os
import random
import re
import statistics
import subprocess
import threading
import time
from collections import Counter, defaultdict
from datetime import UTC, datetime
from pathlib import Path
from urllib.parse import quote

import requests

EXPORT_FILTERS = {
    "company": "Khit Me Distribution",
    "from_date": "2025-11-27",
    "to_date": "2026-11-26",
    "group_by": "Invoice",
}
SUMMARY_FILTERS_BASE = {
    "company": "Khit Me Distribution",
    "from_date": "2026-01-01",
    "to_date": "2026-11-26",
    "include_returned_invoices": 1,
}
STOCK_BALANCE_FILTERS_BASE = {
    "company": "Khit Me Distribution",
    "from_date": "2026-01-01",
    "to_date": "2026-11-26",
}
PYTHON_REPORT_WORKLOAD = [
    {
        "kind": "gp_invoice",
        "report_name": "Gross Profit",
        "filters": dict(SUMMARY_FILTERS_BASE, group_by="Invoice"),
    },
    {
        "kind": "stock_balance",
        "report_name": "Stock Balance",
        "filters": STOCK_BALANCE_FILTERS_BASE,
    },
]
PROTECTED_PORTS = {"18085", "18086"}


def utc_now():
    return datetime.now(UTC).isoformat()


def read_int(path):
    try:
        return int(Path(path).read_text().strip())
    except (OSError, ValueError):
        return None


def read_status_rss(pid):
    try:
        with open(f"/proc/{pid}/status", encoding="ascii") as handle:
            for line in handle:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1]) * 1024
    except (OSError, ValueError, IndexError):
        pass
    return 0


def docker_inspect(name, fmt):
    result = subprocess.run(
        ["docker", "inspect", "-f", fmt, name],
        check=True,
        capture_output=True,
        text=True,
    )
    return result.stdout.strip()


class ContainerSampler(threading.Thread):
    def __init__(self, names, interval=0.05):
        super().__init__(daemon=True)
        self.names = list(names)
        self.interval = interval
        self.stop_event = threading.Event()
        self.samples = []
        self.errors = []
        self.containers = {}
        self.started_monotonic = None
        self.slice_dir = Path("/sys/fs/cgroup/khitmeew2peakram.slice")

    def resolve(self):
        for name in self.names:
            root_pid = int(docker_inspect(name, "{{.State.Pid}}"))
            cgroup = Path(f"/proc/{root_pid}/cgroup").read_text().splitlines()[0].split(":", 2)[2].lstrip("/")
            cgroup_dir = Path("/sys/fs/cgroup") / cgroup
            if not (cgroup_dir / "memory.current").exists():
                raise RuntimeError(f"cgroup memory.current missing for {name}: {cgroup_dir}")
            self.containers[name] = {"root_pid": root_pid, "cgroup_dir": cgroup_dir}

    def sample_container(self, spec):
        cgroup_dir = spec["cgroup_dir"]
        stat = {}
        try:
            for line in (cgroup_dir / "memory.stat").read_text().splitlines():
                key, value = line.split(None, 1)
                if key in {"anon", "file", "kernel", "slab", "sock", "shmem"}:
                    stat[key] = int(value)
        except (OSError, ValueError):
            pass
        procs = []
        try:
            procs = [int(value) for value in (cgroup_dir / "cgroup.procs").read_text().split()]
        except (OSError, ValueError):
            pass
        per_pid = {pid: read_status_rss(pid) for pid in procs}
        root_pid = spec["root_pid"]
        return {
            "cgroup_current": read_int(cgroup_dir / "memory.current"),
            "rss": sum(per_pid.values()),
            "root_rss": per_pid.get(root_pid, 0),
            "child_rss": sum(value for pid, value in per_pid.items() if pid != root_pid),
            "process_count": len(procs),
            "anon": stat.get("anon"),
            "file": stat.get("file"),
            "kernel": stat.get("kernel"),
            "slab": stat.get("slab"),
        }

    def sample_slice(self):
        if not (self.slice_dir / "memory.current").exists():
            return {}
        stat = {}
        try:
            for line in (self.slice_dir / "memory.stat").read_text().splitlines():
                key, value = line.split(None, 1)
                if key in {"anon", "file", "kernel", "slab", "sock", "shmem"}:
                    stat[key] = int(value)
        except (OSError, ValueError):
            pass
        return {
            "current": read_int(self.slice_dir / "memory.current"),
            "peak": read_int(self.slice_dir / "memory.peak"),
            "anon": stat.get("anon"),
            "file": stat.get("file"),
            "kernel": stat.get("kernel"),
            "slab": stat.get("slab"),
        }

    def run(self):
        self.resolve()
        self.started_monotonic = time.monotonic()
        next_at = self.started_monotonic
        while not self.stop_event.is_set():
            now = time.monotonic()
            row = {"t": now - self.started_monotonic, "wall": utc_now(), "containers": {}, "slice": self.sample_slice()}
            for name, spec in self.containers.items():
                try:
                    row["containers"][name] = self.sample_container(spec)
                except (OSError, ValueError, subprocess.SubprocessError) as exc:
                    self.errors.append(f"{name}: {exc}")
            row["total_rss"] = sum((entry.get("rss") or 0) for entry in row["containers"].values())
            row["total_cgroup_current"] = sum((entry.get("cgroup_current") or 0) for entry in row["containers"].values())
            self.samples.append(row)
            next_at += self.interval
            delay = next_at - time.monotonic()
            if delay > 0:
                self.stop_event.wait(delay)
            else:
                next_at = time.monotonic()

    def final_memory_peaks(self):
        result = {}
        for name, spec in self.containers.items():
            result[name] = read_int(spec["cgroup_dir"] / "memory.peak")
        return result


class EventLog:
    def __init__(self):
        self.lock = threading.Lock()
        self.events = []

    def add(self, kind, start, end, ok, worker, status=None, bytes_out=None, detail=None):
        event = {
            "kind": kind,
            "start": start,
            "end": end,
            "duration": end - start,
            "ok": bool(ok),
            "worker": worker,
            "status": status,
            "bytes": bytes_out,
        }
        if detail:
            event.update(detail)
        with self.lock:
            self.events.append(event)


class ProbeClient:
    def __init__(self, base_url, site, user, password):
        self.base_url = base_url.rstrip("/")
        self.site = site
        self.user = user
        self.session = requests.Session()
        self.session.headers.update(
            {
                "Accept": "application/json",
                "Host": site,
                "X-Frappe-Site-Name": site,
            }
        )
        self.login(password)

    def login(self, password):
        response = None
        for attempt in range(4):
            response = self.session.post(
                f"{self.base_url}/api/method/login",
                data={"usr": self.user, "pwd": password},
                timeout=30,
                allow_redirects=False,
            )
            if response.status_code != 429:
                break
            time.sleep(2.5 + attempt)
        if response is None or response.status_code >= 400:
            status = response.status_code if response is not None else "none"
            raise RuntimeError(f"login failed for {self.user} with HTTP {status}")
        sid = self.session.cookies.get("sid")
        if not sid or sid == "Guest":
            raise RuntimeError("login did not return an authenticated sid")
        csrf = self.session.cookies.get("csrf_token")
        if not csrf:
            try:
                body = response.json()
                message = body.get("message")
                if isinstance(message, dict):
                    csrf = message.get("csrf_token")
                else:
                    csrf = None
                csrf = csrf or body.get("csrf_token")
            except ValueError:
                csrf = None
        if not csrf:
            boot = self.session.get(f"{self.base_url}/app", timeout=30, headers={"Accept": "text/html"})
            csrf = self.session.cookies.get("csrf_token")
            if not csrf and boot.ok:
                for pattern in (
                    r"""frappe\.csrf_token\s*=\s*["']([^"']+)["']""",
                    r"""window\.csrf_token\s*=\s*["']([^"']+)["']""",
                    r"""["']csrf_token["']\s*:\s*["']([^"']+)["']""",
                ):
                    match = re.search(pattern, boot.text)
                    if match:
                        csrf = match.group(1)
                        break
        if csrf:
            self.session.headers.update({"X-Frappe-CSRF-Token": csrf})

    def post_form(self, method, payload, timeout=60):
        return self.session.post(f"{self.base_url}/api/method/{method}", data=payload, timeout=timeout)

    def post_json(self, method, payload, timeout=60):
        return self.session.post(f"{self.base_url}/api/method/{method}", json=payload, timeout=timeout)

    def get_method(self, method_and_query, timeout=60, stream=False):
        return self.session.get(f"{self.base_url}/api/method/{method_and_query}", timeout=timeout, stream=stream)


def load_manifest(path):
    return json.loads(Path(path).read_text())


def make_basket(rng, items, line_count):
    chosen = rng.sample(items, line_count)
    return [
        {"item_code": row["item_code"], "qty": 1, "uom": row.get("uom") or "Nos"}
        for row in chosen
    ]


def response_size(response):
    return int(response.headers.get("content-length") or len(response.content or b""))


def cashier_worker(index, client, manifest, events, stop_event, run_id):
    warehouse = f"Shop {(index % 4) + 1} - KMD"
    stock = manifest["in_stock_items"][warehouse]
    rng = random.Random(f"peak-ram-cashier-{run_id}-{index}")
    customers = manifest["customers"]
    pattern = [3, 3, 3, 20, 3, 3, 20, 3, 3, 200]
    sequence = 0
    while not stop_event.is_set():
        lines = pattern[(sequence + index * 3) % len(pattern)]
        basket = make_basket(rng, stock, lines)
        payload = {
            "client_voucher_id": f"peakram-{run_id}-c{index}-{sequence}",
            "warehouse": warehouse,
            "customer": customers[rng.randrange(len(customers))],
            "price_list": manifest["price_list"],
            "payment_mode": manifest["payment_mode"],
            "printer_type": "voucher",
            "items": json.dumps(basket, separators=(",", ":")),
        }
        start = time.monotonic()
        ok = False
        status = None
        size = None
        try:
            response = client.post_form("khitmee_ops.api.vouchers.submit_sale", payload, timeout=120)
            status = response.status_code
            size = response_size(response)
            ok = response.ok and response.headers.get("X-Khitmee-Edge-Handler") != "oracle-error"
        except requests.RequestException as exc:
            status = type(exc).__name__
        end = time.monotonic()
        events.add("sale", start, end, ok, f"cashier-{index}", status, size, {"line_count": lines})
        sequence += 1
        stop_event.wait(0.01)


def search_worker(index, client, manifest, events, stop_event):
    warehouse = "Shop 4 - KMD"
    stock = manifest["in_stock_items"][warehouse]
    rng = random.Random(f"peak-ram-search-{index}")
    sequence = 0
    while not stop_event.is_set():
        item = stock[rng.randrange(min(len(stock), 500))]
        term = item["item_code"][: 4 + (sequence % 4)]
        query = (
            "khitmee_ops.api.search.search_items?"
            f"q={quote(term)}&warehouse={quote(warehouse)}&price_list={quote(manifest['price_list'])}&limit=15"
        )
        start = time.monotonic()
        try:
            response = client.get_method(query, timeout=30)
            events.add("item_search", start, time.monotonic(), response.ok, f"search-{index}", response.status_code, response_size(response), {"term_len": len(term)})
        except requests.RequestException as exc:
            events.add("item_search", start, time.monotonic(), False, f"search-{index}", type(exc).__name__)
        stop_event.wait(0.03)
        if stop_event.is_set():
            break
        term = "KM-CUST-0" if sequence % 3 else ""
        query = f"khitmee_ops.api.search.search_customers?query={quote(term)}&start=0&page_length=20"
        start = time.monotonic()
        try:
            response = client.get_method(query, timeout=30)
            events.add("customer_search", start, time.monotonic(), response.ok, f"search-{index}", response.status_code, response_size(response), {"fallback_query": bool(term)})
        except requests.RequestException as exc:
            events.add("customer_search", start, time.monotonic(), False, f"search-{index}", type(exc).__name__)
        sequence += 1
        stop_event.wait(0.03)


def summary_worker(index, client, events, stop_event):
    spec = PYTHON_REPORT_WORKLOAD[index % len(PYTHON_REPORT_WORKLOAD)]
    while not stop_event.is_set():
        payload = {
            "report_name": spec["report_name"],
            "filters": json.dumps(spec["filters"], separators=(",", ":")),
            "ignore_prepared_report": 1,
        }
        start = time.monotonic()
        try:
            response = client.post_form("frappe.desk.query_report.run", payload, timeout=180)
            events.add(
                spec["kind"],
                start,
                time.monotonic(),
                response.ok,
                f"summary-{index}",
                response.status_code,
                response_size(response),
                {
                    "report_name": spec["report_name"],
                    "group_by": spec["filters"].get("group_by"),
                    "edge_handler": response.headers.get("X-Khitmee-Edge-Handler"),
                    "admission_rejection": response.headers.get("X-Khitmee-Admission-Rejection"),
                    "retry_after": response.headers.get("Retry-After"),
                },
            )
        except requests.RequestException as exc:
            events.add(
                spec["kind"],
                start,
                time.monotonic(),
                False,
                f"summary-{index}",
                type(exc).__name__,
                detail={"report_name": spec["report_name"], "group_by": spec["filters"].get("group_by")},
            )
        stop_event.wait(0.20)


def perform_export(client, events, stop_after_seconds, enqueue_timeout_seconds):
    result = {"ok": False}
    start = time.monotonic()
    try:
        response = client.post_json(
            "khitmee_ops.profit_summary.export_service.enqueue_profit_csv_export",
            {"filters": EXPORT_FILTERS},
            timeout=enqueue_timeout_seconds,
        )
        enqueue_end = time.monotonic()
        body = response.json() if response.content else {}
        message = body.get("message") if isinstance(body, dict) else {}
        if not isinstance(message, dict):
            message = {}
        export_log_name = message.get("export_log_name") or message.get("name")
        events.add("export_enqueue", start, enqueue_end, response.ok and bool(export_log_name), "export", response.status_code, response_size(response), {"status_body": message.get("status"), "deduplicated": message.get("deduplicated")})
        if not export_log_name:
            result["reason"] = f"missing export_log_name HTTP {response.status_code}"
            return result
        result["export_log_name"] = export_log_name
        result["deduplicated"] = message.get("deduplicated")
        query = f"khitmee_ops.profit_summary.export_service.download_profit_csv_export?export_log_name={quote(export_log_name)}"
        deadline = time.monotonic() + stop_after_seconds
        download = None
        while time.monotonic() < deadline:
            probe_start = time.monotonic()
            download = client.get_method(query, timeout=180, stream=True)
            if download.status_code == 200:
                break
            size = len(download.content or b"")
            events.add("export_poll", probe_start, time.monotonic(), download.status_code == 409, "export", download.status_code, size)
            download.close()
            if download.status_code != 409:
                result["reason"] = f"unexpected poll HTTP {download.status_code}"
                return result
            time.sleep(2)
        if download is None or download.status_code != 200:
            result["reason"] = "export did not become downloadable"
            return result
        download_start = time.monotonic()
        digest = hashlib.sha256()
        total = 0
        for chunk in download.iter_content(1024 * 1024):
            if chunk:
                digest.update(chunk)
                total += len(chunk)
        download.close()
        end = time.monotonic()
        events.add("export_download", download_start, end, True, "export", 200, total)
        result.update(
            {
                "ok": total > 0,
                "bytes": total,
                "sha256": digest.hexdigest(),
                "duration": end - start,
                "admission_duration": enqueue_end - start,
                "generation_duration": download_start - enqueue_end,
                "download_duration": end - download_start,
            }
        )
        return result
    except (requests.RequestException, ValueError) as exc:
        end = time.monotonic()
        events.add("export_error", start, end, False, "export", type(exc).__name__)
        result["reason"] = str(exc)
        return result


def overlapping_events(events, at, tolerance=0.08):
    return sorted(
        {
            event["kind"] if "line_count" not in event else f"{event['kind']}_{event['line_count']}"
            for event in events
            if event["start"] - tolerance <= at <= event["end"] + tolerance
        }
    )


def percentile(values, fraction):
    if not values:
        return None
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, round((len(ordered) - 1) * fraction)))
    return ordered[index]


def summarize(samples, events, containers, export_result):
    if not samples:
        raise RuntimeError("no memory samples captured")
    duration = samples[-1]["t"]
    export_start = None
    for event in events:
        if event["kind"] == "export_enqueue" and event.get("status_body") in {"Queued", "Running", "Completed"}:
            export_start = event["start"] if export_start is None else min(export_start, event["start"])
    pre_end = export_start if export_start is not None else min(15, duration)
    pre_samples = [row for row in samples if row["t"] >= 3 and row["t"] < pre_end]
    if not pre_samples:
        pre_samples = samples[: max(1, min(20, len(samples)))]
    peak_total = max(samples, key=lambda row: row["total_rss"])
    peak_cgroup = max(samples, key=lambda row: row["total_cgroup_current"])
    peak_slice = max(samples, key=lambda row: (row.get("slice") or {}).get("current") or 0)
    container_summary = {}
    for name in containers:
        rss_values = [row["containers"][name]["rss"] for row in samples if name in row["containers"]]
        cgroup_values = [row["containers"][name]["cgroup_current"] or 0 for row in samples if name in row["containers"]]
        pre_values = [row["containers"][name]["rss"] for row in pre_samples if name in row["containers"]]
        peak_row = max((row for row in samples if name in row["containers"]), key=lambda row: row["containers"][name]["rss"])
        peak = peak_row["containers"][name]
        at = peak_row["t"]
        container_summary[name] = {
            "rss_start": rss_values[0] if rss_values else None,
            "rss_steady_pre_median": statistics.median(pre_values) if pre_values else None,
            "rss_peak": peak["rss"],
            "rss_peak_at": at,
            "rss_peak_root": peak.get("root_rss"),
            "rss_peak_children": peak.get("child_rss"),
            "rss_peak_anon": peak.get("anon"),
            "rss_peak_file_cache": peak.get("file"),
            "rss_peak_kernel": peak.get("kernel"),
            "rss_peak_process_count": peak.get("process_count"),
            "active_request_classes_at_rss_peak": overlapping_events(events, at),
            "cgroup_current_max_sampled": max(cgroup_values) if cgroup_values else None,
            "anon_max_sampled": max((row["containers"][name].get("anon") or 0) for row in samples if name in row["containers"]),
            "file_cache_max_sampled": max((row["containers"][name].get("file") or 0) for row in samples if name in row["containers"]),
            "cgroup_steady_pre_median": statistics.median(
                [row["containers"][name]["cgroup_current"] or 0 for row in pre_samples if name in row["containers"]]
            ) if pre_samples else None,
        }
    event_counts = Counter(event["kind"] for event in events)
    event_errors = Counter(event["kind"] for event in events if not event["ok"])
    durations = defaultdict(list)
    for event in events:
        durations[event["kind"]].append(event["duration"])
    top_samples = []
    for row in sorted(samples, key=lambda item: item["total_rss"], reverse=True)[:8]:
        top_samples.append(
            {
                "t": row["t"],
                "total_rss": row["total_rss"],
                "total_cgroup_current": row["total_cgroup_current"],
                "container_rss": {name: entry["rss"] for name, entry in row["containers"].items()},
                "active_request_classes": overlapping_events(events, row["t"]),
            }
        )
    return {
        "duration_seconds": duration,
        "sample_count": len(samples),
        "total_rss_peak": peak_total["total_rss"],
        "total_rss_peak_at": peak_total["t"],
        "active_request_classes_at_total_rss_peak": overlapping_events(events, peak_total["t"]),
        "total_rss_steady_pre_median": statistics.median([row["total_rss"] for row in pre_samples]),
        "total_cgroup_current_max_sampled": peak_cgroup["total_cgroup_current"],
        "total_cgroup_current_max_at": peak_cgroup["t"],
        "slice_current_max_sampled": (peak_slice.get("slice") or {}).get("current"),
        "slice_current_max_at": peak_slice["t"],
        "active_request_classes_at_slice_peak": overlapping_events(events, peak_slice["t"]),
        "slice_peak_row": peak_slice.get("slice"),
        "container_summary": container_summary,
        "event_counts": dict(sorted(event_counts.items())),
        "event_errors": dict(sorted(event_errors.items())),
        "event_duration_median_seconds": {key: statistics.median(values) for key, values in sorted(durations.items()) if values},
        "event_duration_p95_seconds": {key: percentile(values, 0.95) for key, values in sorted(durations.items()) if values},
        "top_total_rss_samples": top_samples,
        "export": export_result,
    }



def fetch_json_url(url, timeout=5):
    if not url:
        return None
    try:
        response = requests.get(url, timeout=timeout)
        if response.ok:
            return response.json()
        return {"error": f"HTTP {response.status_code}"}
    except (requests.RequestException, ValueError) as exc:
        return {"error": str(exc)}


def validate_target(base_url):
    if not base_url.startswith("http://127.0.0.1:"):
        raise RuntimeError("edge memory probe only targets a private localhost stack")
    port = base_url.rsplit(":", 1)[-1].split("/")[0]
    if port in PROTECTED_PORTS:
        raise RuntimeError(f"refusing protected shared perf/live port {port}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--site", default="bench-loadtest.localhost")
    parser.add_argument("--manifest", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--samples-output")
    parser.add_argument("--run-id", default=str(int(time.time())))
    parser.add_argument("--cashiers", type=int, default=4)
    parser.add_argument("--searchers", type=int, default=2)
    parser.add_argument("--summary-readers", type=int, default=2)
    parser.add_argument("--pre-export-seconds", type=float, default=18.0)
    parser.add_argument("--post-export-seconds", type=float, default=12.0)
    parser.add_argument("--export-timeout-seconds", type=float, default=720.0)
    parser.add_argument("--export-enqueue-timeout-seconds", type=float, default=420.0)
    parser.add_argument("--sample-interval", type=float, default=0.05)
    parser.add_argument("--containers", default="khitmee-w2-peak-ram-edge,khitmee-w2-peak-ram-backend,khitmee-w2-peak-ram-db,khitmee-w2-peak-ram-redis-cache,khitmee-w2-peak-ram-redis-queue,khitmee-w2-peak-ram-frontend")
    parser.add_argument("--cashier-user", default=os.environ.get("PERF_USER", "cashier@seasonal.invalid"))
    parser.add_argument("--summary-warehouse-user", default=os.environ.get("SEASONAL_MANAGER_WAREHOUSE_USER", "summary-warehouse@seasonal.invalid"))
    parser.add_argument("--summary-monthly-user", default=os.environ.get("SEASONAL_MANAGER_MONTHLY_USER", "summary-monthly@seasonal.invalid"))
    parser.add_argument("--export-user", default=os.environ.get("SEASONAL_MANAGER_EXPORT_USER", "export-requester@seasonal.invalid"))
    parser.add_argument("--edge-metrics-url", default="")
    args = parser.parse_args()
    validate_target(args.base_url)
    password = os.environ.get("ADMIN_PASSWORD")
    if not password:
        raise RuntimeError("ADMIN_PASSWORD environment variable is required")
    containers = [part.strip() for part in args.containers.split(",") if part.strip()]
    if not all(name.startswith("khitmee-w2-peak-ram-") for name in containers):
        raise RuntimeError("probe only samples private khitmee-w2-peak-ram containers")
    manifest = load_manifest(args.manifest)
    client_users = [args.cashier_user] * (args.cashiers + args.searchers)
    for index in range(args.summary_readers):
        client_users.append(args.summary_warehouse_user if index % 2 == 0 else args.summary_monthly_user)
    client_users.append(args.export_user)
    passwords = {
        args.cashier_user: os.environ.get("PERF_PASSWORD") or password,
        args.summary_warehouse_user: os.environ.get("SEASONAL_MANAGER_WAREHOUSE_PASSWORD") or password,
        args.summary_monthly_user: os.environ.get("SEASONAL_MANAGER_MONTHLY_PASSWORD") or password,
        args.export_user: os.environ.get("SEASONAL_MANAGER_EXPORT_PASSWORD") or password,
    }
    clients = [ProbeClient(args.base_url, args.site, user, passwords[user]) for user in client_users]
    edge_metrics_before = fetch_json_url(args.edge_metrics_url)
    warmup = clients[-1]
    for spec in PYTHON_REPORT_WORKLOAD:
        filters = dict(spec["filters"])
        filters["from_date"] = "2025-11-28"
        filters["to_date"] = "2025-11-28"
        warmup.post_form(
            "frappe.desk.query_report.run",
            {"report_name": spec["report_name"], "filters": json.dumps(filters), "ignore_prepared_report": 1},
            timeout=180,
        ).close()
    sampler = ContainerSampler(containers, args.sample_interval)
    events = EventLog()
    stop_event = threading.Event()
    sampler.start()
    time.sleep(0.25)
    origin = sampler.started_monotonic or time.monotonic()

    def rel(started):
        return started - origin

    raw_events = events.events
    threads = []
    for index in range(args.cashiers):
        thread = threading.Thread(target=cashier_worker, args=(index, clients[index], manifest, events, stop_event, args.run_id), daemon=True)
        thread.start()
        threads.append(thread)
    offset = args.cashiers
    for index in range(args.searchers):
        thread = threading.Thread(target=search_worker, args=(index, clients[offset + index], manifest, events, stop_event), daemon=True)
        thread.start()
        threads.append(thread)
    offset += args.searchers
    for index in range(args.summary_readers):
        thread = threading.Thread(target=summary_worker, args=(index, clients[offset + index], events, stop_event), daemon=True)
        thread.start()
        threads.append(thread)
    export_client = clients[-1]
    time.sleep(args.pre_export_seconds)
    export_result = perform_export(export_client, events, args.export_timeout_seconds, args.export_enqueue_timeout_seconds)
    time.sleep(args.post_export_seconds)
    stop_event.set()
    for thread in threads:
        thread.join(timeout=10)
    time.sleep(0.2)
    sampler.stop_event.set()
    sampler.join(timeout=5)
    edge_metrics_after = fetch_json_url(args.edge_metrics_url)
    shifted_events = []
    for event in raw_events:
        copy = dict(event)
        copy["start"] = rel(copy["start"])
        copy["end"] = rel(copy["end"])
        shifted_events.append(copy)
    summary = summarize(sampler.samples, shifted_events, containers, export_result)
    summary["workload"] = {
        "cashier_workers": args.cashiers,
        "cashier_basket_pattern_per_worker": [3, 3, 3, 20, 3, 3, 20, 3, 3, 200],
        "search_workers": args.searchers,
        "summary_readers": args.summary_readers,
        "summary_filters": SUMMARY_FILTERS_BASE,
        "python_report_workload": PYTHON_REPORT_WORKLOAD,
        "export_filters": EXPORT_FILTERS,
        "pre_export_seconds": args.pre_export_seconds,
        "export_enqueue_timeout_seconds": args.export_enqueue_timeout_seconds,
        "post_export_seconds": args.post_export_seconds,
        "sample_interval_seconds": args.sample_interval,
        "closed_loop": True,
    }
    summary["run"] = {
        "run_id": args.run_id,
        "base_url": args.base_url,
        "site": args.site,
        "containers": containers,
        "client_users": client_users,
        "sampler_errors": sampler.errors,
        "cgroup_memory_peak_at_end": sampler.final_memory_peaks(),
        "edge_metrics_before": edge_metrics_before,
        "edge_metrics_after": edge_metrics_after,
    }
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    if args.samples_output:
        samples_path = Path(args.samples_output)
        samples_path.parent.mkdir(parents=True, exist_ok=True)
        samples_path.write_text(json.dumps({"samples": sampler.samples, "events": shifted_events}) + "\n")
    print(json.dumps({"output": str(output), "total_rss_peak": summary["total_rss_peak"], "export_ok": export_result.get("ok")}, sort_keys=True))


if __name__ == "__main__":
    main()
