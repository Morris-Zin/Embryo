#!/usr/bin/env python3
"""Private-fixture voucher round-trip and commit-latency probe.

This probe is intentionally small and explicit: it creates a database-backed
Frappe session row on a disposable MariaDB, submits Edge-native vouchers over
HTTP, and records client-observed wall time. SQL round-trip attribution comes
from the Edge service's sqlx query logs or MariaDB logs collected around the
same requests.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import statistics
import subprocess
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

DB_USER = "_a540a3a0df36f60d"
DB_PASSWORD = os.environ.get("KHITMEE_PROBE_DB_PASSWORD", "")
DB_NAME = "_a540a3a0df36f60d"
SITE = "bench-loadtest.localhost"


def docker_sql(container: str, sql: str) -> str:
    if not DB_PASSWORD:
        raise RuntimeError("KHITMEE_PROBE_DB_PASSWORD is required for the disposable fixture database user")
    result = subprocess.run(
        ["docker", "exec", container, "mariadb", f"-u{DB_USER}", f"-p{DB_PASSWORD}", DB_NAME, "-N", "-B", "-e", sql],
        check=True,
        capture_output=True,
        text=True,
    )
    return result.stdout


def sql_quote(value: str) -> str:
    return "'" + value.replace("\\", "\\\\").replace("'", "''") + "'"


def ensure_session(container: str, user: str, raw_sid: str, csrf: str) -> None:
    sid_hash = hashlib.sha256(raw_sid.encode()).hexdigest()
    sessiondata = json.dumps(
        {"user": user, "csrf_token": csrf, "session_expiry": "170:00:00"},
        separators=(",", ":"),
    )
    sql = (
        "REPLACE INTO `tabSessions` (`user`,`sid`,`sessiondata`,`ipaddress`,`lastupdate`,`status`) VALUES ("
        + ",".join(
            [
                sql_quote(user),
                sql_quote(sid_hash),
                sql_quote(sessiondata),
                sql_quote("127.0.0.1"),
                "NOW(6)",
                sql_quote("Active"),
            ]
        )
        + ")"
    )
    docker_sql(container, sql)


def stock_items(container: str, limit: int = 200) -> list[dict[str, Any]]:
    out = docker_sql(
        container,
        "SELECT name, stock_uom FROM `tabItem` WHERE disabled=0 AND has_variants=0 AND is_stock_item=1 "
        f"ORDER BY name LIMIT {int(limit)}",
    )
    rows = []
    for line in out.splitlines():
        if not line.strip():
            continue
        name, uom = (line.split("\t") + ["Nos"])[:2]
        rows.append({"item_code": name, "qty": 1, "uom": uom or "Nos"})
    return rows


def sale_payload(lines: int, client_id: str, items: list[dict[str, Any]]) -> dict[str, Any]:
    return {
        "client_voucher_id": client_id,
        "warehouse": "Shop 1 - KMD",
        "customer": "KM-CUST-0001",
        "price_list": "Standard Selling",
        "payment_mode": "Cash",
        "printer_type": "voucher",
        "override_rate": False,
        "items": items[:lines],
    }


def transfer_payload(lines: int, client_id: str, items: list[dict[str, Any]]) -> dict[str, Any]:
    return {
        "client_voucher_id": client_id,
        "source_warehouse": "Dist Hub 1 - KMD",
        "target_warehouse": "Shop 2 - KMD",
        "transfer_mode": "direct",
        "printer_type": "voucher",
        "items": items[:lines],
    }


def post_json(url: str, payload: dict[str, Any], raw_sid: str, csrf: str, timeout: float) -> tuple[int, dict[str, str], dict[str, Any], float]:
    req = urllib.request.Request(
        url,
        data=json.dumps(payload, separators=(",", ":")).encode(),
        headers={
            "Content-Type": "application/json",
            "Cookie": f"sid={raw_sid}",
            "X-Frappe-CSRF-Token": csrf,
            "X-Frappe-Site-Name": SITE,
        },
        method="POST",
    )
    t0 = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read().decode()
            elapsed = time.perf_counter() - t0
            headers = {k.lower(): v for k, v in resp.headers.items()}
            return resp.status, headers, json.loads(body), elapsed
    except urllib.error.HTTPError as err:
        elapsed = time.perf_counter() - t0
        body = err.read().decode(errors="replace")
        headers = {k.lower(): v for k, v in err.headers.items()}
        try:
            parsed = json.loads(body)
        except json.JSONDecodeError:
            parsed = {"raw_body": body}
        return err.code, headers, parsed, elapsed


def median_iqr(values: list[float]) -> dict[str, float]:
    ordered = sorted(values)
    if len(ordered) < 4:
        return {"median_ms": statistics.median(ordered), "min_ms": ordered[0], "max_ms": ordered[-1]}
    mid = len(ordered) // 2
    lower = ordered[:mid]
    upper = ordered[mid + (1 if len(ordered) % 2 else 0):]
    return {
        "median_ms": statistics.median(ordered),
        "q1_ms": statistics.median(lower),
        "q3_ms": statistics.median(upper),
        "min_ms": ordered[0],
        "max_ms": ordered[-1],
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--edge-url", default="http://127.0.0.1:18110")
    parser.add_argument("--db-container", default="khitmee-w2-voucher-roundtrips-db")
    parser.add_argument("--user", default="cashier@seasonal.invalid")
    parser.add_argument("--samples", type=int, default=8)
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--seed-prefix", default="w2voucher")
    parser.add_argument("--json-out")
    parser.add_argument("--include-transfers", action="store_true")
    args = parser.parse_args()

    raw_sid = f"{args.seed_prefix}-sid"
    csrf = f"{args.seed_prefix}-csrf"
    ensure_session(args.db_container, args.user, raw_sid, csrf)
    items = stock_items(args.db_container, 200)
    transfer_seed_items = stock_items(args.db_container, 3)
    cases: list[tuple[str, str, int]] = [("sale", "submit_sale", lines) for lines in (3, 20, 200)]
    if args.include_transfers:
        cases.extend(("transfer", "submit_transfer", lines) for lines in (3, 20))

    report: dict[str, Any] = {
        "edge_url": args.edge_url,
        "db_container": args.db_container,
        "user": args.user,
        "samples_per_case": args.samples,
        "warmups_per_case": args.warmups,
        "cases": {},
    }
    for kind, method, lines in cases:
        endpoint = f"{args.edge_url}/api/method/khitmee_ops.api.vouchers.{method}"
        times: list[float] = []
        statuses: list[int] = []
        handled: list[str] = []
        errors: list[dict[str, Any]] = []
        total = args.warmups + args.samples
        for idx in range(total):
            cid = f"{args.seed_prefix}-{kind}-{lines}L-{idx}"
            if kind == "sale":
                payload = sale_payload(lines, cid, items)
            else:
                repeated = [transfer_seed_items[i % len(transfer_seed_items)] for i in range(lines)]
                payload = transfer_payload(lines, cid, repeated)
            status, headers, body, elapsed = post_json(endpoint, payload, raw_sid, csrf, timeout=30.0)
            if idx >= args.warmups:
                times.append(elapsed * 1000.0)
                statuses.append(status)
                handled.append(headers.get("x-khitmee-handled-by") or headers.get("x-khitmee-edge-handler") or "")
            if status != 200 and len(errors) < 2:
                errors.append({"sample": idx, "status": status, "body": body})
        report["cases"][f"{kind}_{lines}L"] = {
            "line_count": lines,
            "n": len(times),
            "statuses": statuses,
            "handled_by": sorted(set(handled)),
            "wall_ms": median_iqr(times),
            "samples_ms": [round(v, 3) for v in times],
            "errors": errors[:2],
        }

    text = json.dumps(report, indent=2, sort_keys=True)
    if args.json_out:
        Path(args.json_out).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
