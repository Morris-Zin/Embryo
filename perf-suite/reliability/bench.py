import http.client
import json
import math
import os
import re
import subprocess
import sys
import threading
import time
from functools import cache
from pathlib import Path

from employees import SITE, password

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / "tools"))
import rust_oracle_diff as oracle

PERF_HTTP_PORT = int(os.environ.get("PERF_HTTP_PORT", "18086"))
PERF_EDGE_PORT = int(os.environ.get("PERF_EDGE_PORT", "18088"))
PROJECTS = {
    "stock": ("reliability-oracle", 18087),
    "edge": ("khitmee-perf", PERF_HTTP_PORT),
}
LANES = range(1, 16)
LANE = int(os.environ.get("RELIABILITY_LANE", "0"))
if LANE:
    if LANE not in LANES:
        raise ValueError(LANE)
    PROJECTS = {
        arm: (f"reliability-{arm}-{LANE}", 18100 + LANE * 3 + (arm == "stock"))
        for arm in PROJECTS
    }
KEY = Path.home() / ".local/state/embryo-reliability/key"
SALE = "khitmee_ops.api.vouchers.submit_sale"
TRANSFER = "khitmee_ops.api.vouchers.submit_transfer"
SEARCH = "khitmee_ops.api.search.search_items"
SALE_STATUS = "khitmee_ops.api.vouchers.get_sale_status"
REPORT = "frappe.desk.query_report.run"


def docker(*args, stdin=None):
    return subprocess.check_output(["docker", *args], input=stdin, text=True).strip()


@cache
def check(arm):
    project, port = PROJECTS[arm]
    for service in ("frontend", "backend", "db"):
        name = f"{project}-{service}-1"
        label = docker(
            "inspect",
            "-f",
            '{{index .Config.Labels "com.docker.compose.project"}}',
            name,
        )
        if label != project:
            raise RuntimeError(name)
    if f"127.0.0.1:{port}" not in docker("port", f"{project}-frontend-1").split():
        raise RuntimeError(f"Missing loopback port for {arm}")
    db = docker(
        "exec",
        f"{project}-backend-1",
        "env/bin/python",
        "-c",
        f'import json; print(json.load(open("sites/{SITE}/site_config.json"))["db_name"])',
    )
    if not re.fullmatch(r"_\w+", db):
        raise ValueError("Expected disposable database")
    return db


def rows(arm, sql):
    project, _ = PROJECTS[arm]
    raw = docker(
        "exec",
        "-i",
        f"{project}-db-1",
        "sh",
        "-c",
        'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" exec mariadb -uroot -BNr "$1"',
        "query",
        check(arm),
        stdin="START TRANSACTION READ ONLY;\n" + sql + ";\nROLLBACK;",
    )
    return [line.split("\t") for line in raw.splitlines()]


def quote(value):
    if not re.fullmatch(r"[\w .@/-]+", value):
        raise ValueError(value)
    return "'" + value + "'"


def percentiles(values):
    s = sorted(values)
    return {
        "n": len(s),
        **{
            f"p{p}": s[math.ceil(len(s) * p / 100) - 1] if s else None
            for p in (50, 95, 99)
        },
    }


class Log:
    def __init__(self, path):
        self.root = Path(path)
        self.root.mkdir(parents=True, exist_ok=False)
        self.lock = threading.Lock()
        self.events = []

    def write(self, event):
        with self.lock, (self.root / "events.jsonl").open("a") as out:
            self.events.append(event)
            print(json.dumps(event), file=out)

    def save(self, name, data):
        (self.root / f"{name}.json").write_text(
            json.dumps(data, indent=2, default=str) + "\n"
        )


class Employee:
    def __init__(self, arm, name, log):
        check(arm)
        self.arm, self.name, self.log = arm, name, log
        self.last_event = None
        self.client = oracle.FrappeHttpClient(
            f"http://127.0.0.1:{PROJECTS[arm][1]}", SITE, timeout=120
        )
        user = name + "@example.com"
        self.client.login(user, password(KEY.read_bytes(), user))

    def call(self, step, method, params, *, expected=(200,), form=False, http_method="POST"):
        start = time.time_ns()
        event = {
            "arm": self.arm,
            "employee": self.name,
            "step": step,
            "method": method,
            "start": start,
        }
        if method in (SALE, TRANSFER, SEARCH, SALE_STATUS, REPORT):
            event["request"] = params
        try:
            if http_method == "GET":
                kwargs = {"query": params}
            else:
                kwargs = {"form_body" if form else "json_body": params}
            status, headers, raw, _ = self.client.request(
                http_method, "/api/method/" + method, **kwargs
            )
        except (OSError, http.client.HTTPException) as error:
            status, headers, raw = 0, {}, b""
            event["transport"] = type(error).__name__
        end = time.time_ns()
        try:
            body = json.loads(raw)
        except ValueError:
            body = {}
        handler, fallback = oracle._extract_handler_and_reason(headers, body)
        result = body.get("message")
        if isinstance(result, dict):
            event["name"] = result.get("voucher_no") or result.get("name")
        if status != 200:
            event["error"] = (
                body.get("exc_type") or str(body.get("exception", ""))[:200]
            )
            event["detail"] = str(body.get("_server_messages", ""))[:350]
        if status == 429 and headers.get("retry-after"):
            event["retry_after"] = headers["retry-after"]
        event.update(
            status=status,
            handler=handler,
            fallback=fallback,
            end=end,
            ms=round((end - start) / 1e6, 3),
            expected=status in expected,
        )
        self.last_event = event
        self.log.write(event)
        if status not in expected:
            raise RuntimeError(event)
        if form:
            return raw
        return result if status == 200 else event


def sale(key, branch, items, customer=1, cash=True):
    return {
        "client_voucher_id": key,
        "warehouse": f"Shop {branch} - KMD",
        "customer": f"KM-CUST-{customer:04d}",
        "price_list": "Standard Selling",
        "items": items,
        "payment_mode": "Cash" if cash else None,
        "printer_type": "voucher",
    }


def item(code, qty=1):
    return {"item_code": code, "qty": qty, "uom": "Nos"}


def inventory(arm, minimum=50):
    result = {}
    for warehouse, code, qty, barcode in rows(
        arm,
        f"""
        SELECT b.warehouse,b.item_code,b.actual_qty,i.barcode FROM tabBin b
        JOIN `tabItem Barcode` i ON i.parent=b.item_code
        WHERE b.actual_qty>={int(minimum)} AND b.item_code LIKE 'KM-%'
        ORDER BY b.warehouse,b.item_code""",
    ):
        result.setdefault(warehouse, []).append((code, float(qty), barcode))
    return result
