#!/usr/bin/env python3
"""Compare live Fast Gross Profit grouped-report responses between ERPNext Oracle and candidate Edge."""

from __future__ import annotations

import argparse
import hashlib
import json
import time
import urllib.parse
import urllib.request
from http.cookiejar import CookieJar
from pathlib import Path
from typing import Any

COMPANY = "Khit Me Distribution"
DATE_TO = "2026-11-26"
DATE_30D_FROM = "2026-10-27"
DATE_1Y_FROM = "2025-11-27"
SHOP1 = "Shop 1 - KMD"


def parse_env_file(path: Path) -> dict[str, str]:
    entries: dict[str, str] = {}
    for line in path.read_text().splitlines():
        if line and not line.startswith("#") and "=" in line:
            key, value = line.split("=", 1)
            entries[key] = value.strip().strip("'\"")
    return entries


class HttpClient:
    def __init__(self, base_url: str, timeout: float):
        self.base_url = base_url.rstrip("/")
        self.timeout = timeout
        self.opener = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(CookieJar()))

    def login(self, user: str, password: str) -> None:
        body = urllib.parse.urlencode({"usr": user, "pwd": password}).encode()
        req = urllib.request.Request(
            self.base_url + "/api/method/login",
            data=body,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        with self.opener.open(req, timeout=self.timeout) as resp:
            payload = resp.read()
        if b"Logged In" not in payload:
            raise RuntimeError(f"login failed for {self.base_url}: {payload[:160]!r}")

    def query_report(self, filters: dict[str, Any]) -> dict[str, Any]:
        query = urllib.parse.urlencode(
            {
                "report_name": "Fast Gross Profit",
                "filters": json.dumps(filters, separators=(",", ":")),
                "ignore_prepared_report": "1",
                "are_default_filters": "0",
            }
        )
        req = urllib.request.Request(self.base_url + "/api/method/frappe.desk.query_report.run?" + query)
        started = time.perf_counter()
        with self.opener.open(req, timeout=self.timeout) as resp:
            body = resp.read()
            headers = dict(resp.headers.items())
            status = resp.status
        elapsed_ms = (time.perf_counter() - started) * 1000.0
        return {
            "status": status,
            "elapsed_ms": elapsed_ms,
            "bytes": len(body),
            "sha256": hashlib.sha256(body).hexdigest(),
            "headers": {k.lower(): v for k, v in headers.items()},
            "json": json.loads(body),
        }


def grouped_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []
    for window_label, from_date in [("30d", DATE_30D_FROM), ("1y", DATE_1Y_FROM)]:
        for group_by in ["Warehouse", "Monthly"]:
            for include_returns in [0, 1]:
                cases.append(
                    {
                        "name": f"{group_by.lower()}-{window_label}-ret{include_returns}",
                        "filters": {
                            "company": COMPANY,
                            "from_date": from_date,
                            "to_date": DATE_TO,
                            "group_by": group_by,
                            "include_returned_invoices": include_returns,
                        },
                    }
                )
    for group_by in ["Warehouse", "Monthly"]:
        cases.append(
            {
                "name": f"{group_by.lower()}-1y-ret1-shop1",
                "filters": {
                    "company": COMPANY,
                    "from_date": DATE_1Y_FROM,
                    "to_date": DATE_TO,
                    "group_by": group_by,
                    "include_returned_invoices": 1,
                    "warehouse": SHOP1,
                },
            }
        )
    return cases


def without_execution_time(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: without_execution_time(v) for k, v in value.items() if k != "execution_time"}
    if isinstance(value, list):
        return [without_execution_time(v) for v in value]
    return value


def key_orders_equal(left_rows: list[Any], right_rows: list[Any]) -> bool:
    if len(left_rows) != len(right_rows):
        return False
    for left, right in zip(left_rows, right_rows):
        if isinstance(left, dict) and isinstance(right, dict) and list(left.keys()) != list(right.keys()):
            return False
    return True


def compare_case(oracle: dict[str, Any], candidate: dict[str, Any]) -> dict[str, Any]:
    oracle_message = oracle["json"].get("message") or {}
    candidate_message = candidate["json"].get("message") or {}
    oracle_result = oracle_message.get("result") or []
    candidate_result = candidate_message.get("result") or []
    oracle_columns = oracle_message.get("columns") or []
    candidate_columns = candidate_message.get("columns") or []
    canonical_oracle = without_execution_time(oracle["json"])
    canonical_candidate = without_execution_time(candidate["json"])
    return {
        "statuses": [oracle["status"], candidate["status"]],
        "oracle_ms": oracle["elapsed_ms"],
        "candidate_ms": candidate["elapsed_ms"],
        "oracle_bytes": oracle["bytes"],
        "candidate_bytes": candidate["bytes"],
        "candidate_handled_by": candidate["headers"].get("x-khitmee-handled-by", ""),
        "columns_equal": oracle_columns == candidate_columns,
        "result_equal": oracle_result == candidate_result,
        "column_key_order_equal": key_orders_equal(oracle_columns, candidate_columns),
        "result_key_order_equal": key_orders_equal(oracle_result, candidate_result),
        "top_key_order_equal": list(oracle["json"].keys()) == list(candidate["json"].keys()),
        "message_key_order_equal": list(oracle_message.keys()) == list(candidate_message.keys()),
        "canonical_equal_except_execution_time": canonical_oracle == canonical_candidate,
        "raw_equal": oracle["sha256"] == candidate["sha256"],
        "oracle_sha256": oracle["sha256"],
        "candidate_sha256": candidate["sha256"],
        "oracle_rows": len(oracle_result),
        "candidate_rows": len(candidate_result),
        "oracle_message_keys": list(oracle_message.keys()),
        "candidate_message_keys": list(candidate_message.keys()),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--oracle-url", required=True)
    parser.add_argument("--candidate-url", required=True)
    parser.add_argument("--env-file", type=Path, required=True)
    parser.add_argument("--user", default="Administrator")
    parser.add_argument("--timeout", type=float, default=240.0)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()

    env = parse_env_file(args.env_file)
    password = env.get("ADMIN_PASSWORD", "")
    if not password:
        raise SystemExit("missing ADMIN_PASSWORD in env file")

    oracle = HttpClient(args.oracle_url, args.timeout)
    candidate = HttpClient(args.candidate_url, args.timeout)
    oracle.login(args.user, password)
    candidate.login(args.user, password)

    results: dict[str, Any] = {}
    for case in grouped_cases():
        oracle_response = oracle.query_report(case["filters"])
        candidate_response = candidate.query_report(case["filters"])
        row = compare_case(oracle_response, candidate_response)
        row["filters"] = case["filters"]
        results[case["name"]] = row

    summary = {
        "cases": len(results),
        "all_columns_equal": all(row["columns_equal"] for row in results.values()),
        "all_results_equal": all(row["result_equal"] for row in results.values()),
        "all_canonical_equal_except_execution_time": all(
            row["canonical_equal_except_execution_time"] for row in results.values()
        ),
        "all_key_orders_equal": all(
            row["column_key_order_equal"]
            and row["result_key_order_equal"]
            and row["top_key_order_equal"]
            and row["message_key_order_equal"]
            for row in results.values()
        ),
        "all_candidate_native": all(
            row["candidate_handled_by"] == "khitmee-edge" for row in results.values()
        ),
    }
    payload = {"summary": summary, "cases": results}
    args.out.write_text(json.dumps(payload, indent=2, sort_keys=True) + chr(10))
    print(json.dumps(summary, sort_keys=True))
    return 0 if all(v is True for k, v in summary.items() if k != "cases") else 1


if __name__ == "__main__":
    raise SystemExit(main())
