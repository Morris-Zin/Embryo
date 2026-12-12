#!/usr/bin/env python3
"""Attribute Edge voucher database round trips from sqlx JSON logs.

The input is the docker log stream of a diagnostic khitmee-edge process started
with RUST_LOG=info,sqlx::query=debug. Every sqlx log record is one client-side
database call; for raw multi-statement batches that is also one MariaDB
COM_QUERY round trip. The script correlates the unique client_voucher_id in the
first voucher batch with the auth, transaction-control, read, write and commit
calls around it.
"""

from __future__ import annotations

import argparse
import json
import statistics
import subprocess
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Any


@dataclass(frozen=True)
class QueryEvent:
    ts: datetime
    elapsed_ms: float
    summary: str
    statement: str
    rows_returned: int
    raw_index: int


def parse_ts(value: str) -> datetime:
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def read_query_events(container: str) -> list[QueryEvent]:
    result = subprocess.run(
        ["docker", "logs", container],
        check=True,
        capture_output=True,
        text=True,
    )
    events: list[QueryEvent] = []
    for raw_index, line in enumerate((result.stdout + "\n" + result.stderr).splitlines()):
        if not line.startswith("{"):
            continue
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            continue
        if row.get("target") != "sqlx::query":
            continue
        fields = row.get("fields") or {}
        events.append(
            QueryEvent(
                ts=parse_ts(row["timestamp"]),
                elapsed_ms=float(fields.get("elapsed_secs") or 0.0) * 1000.0,
                summary=str(fields.get("summary") or ""),
                statement=str(fields.get("db.statement") or ""),
                rows_returned=int(fields.get("rows_returned") or 0),
                raw_index=raw_index,
            )
        )
    events.sort(key=lambda event: (event.ts, event.raw_index))
    return events


def classify(event: QueryEvent) -> str:
    summary = event.summary.strip().lower()
    statement = event.statement.lstrip()
    if summary == "begin":
        return "tx_begin"
    if summary == "commit":
        return "tx_commit"
    if statement.startswith("SELECT s.`user`"):
        return "auth_session"
    if statement.startswith("SELECT 'R' AS kind"):
        return "authz_context"
    if statement.startswith("SELECT DISTINCT 1 AS `__rs`"):
        return "role_docperm"
    if statement.startswith("INSERT INTO `tabKhitmee Idempotency Log`"):
        return "rtt1_idempotency_item_bin_locks"
    if statement.startswith("SELECT 10 AS `__rs`"):
        return "rtt2_master_valuation_reads"
    if statement.startswith("SELECT `current` FROM `tabSeries`"):
        return "naming_series"
    if statement.startswith("INSERT INTO `tabSales Invoice`") or statement.startswith("INSERT INTO `tabStock Entry`"):
        return "row_write_batch"
    if statement.startswith("SET sql_mode=") or statement.startswith("SET SESSION transaction_isolation"):
        return "connection_setup"
    return "other"


def statement_count(sql: str) -> int:
    return sum(1 for part in sql.split(";") if part.strip())


def median(values: list[float]) -> float:
    if not values:
        return 0.0
    return float(statistics.median(values))


def quantiles(values: list[float]) -> dict[str, float]:
    if not values:
        return {"median": 0.0, "min": 0.0, "max": 0.0}
    return {
        "median": median(values),
        "min": min(values),
        "max": max(values),
    }


def find_voucher_group(events: list[QueryEvent], client_id: str) -> dict[str, Any] | None:
    rtt1_indexes = [
        idx
        for idx, event in enumerate(events)
        if client_id in event.statement and classify(event) == "rtt1_idempotency_item_bin_locks"
    ]
    if len(rtt1_indexes) != 1:
        return {"client_id": client_id, "error": f"expected one RTT1 match, got {len(rtt1_indexes)}"}
    rtt1_idx = rtt1_indexes[0]

    commit_idx = None
    for idx in range(rtt1_idx + 1, len(events)):
        cls = classify(events[idx])
        if cls == "tx_begin":
            return {"client_id": client_id, "error": "missing COMMIT before next BEGIN"}
        if cls == "tx_commit":
            commit_idx = idx
            break
    if commit_idx is None:
        return {"client_id": client_id, "error": "missing COMMIT after RTT1"}

    begin_idx = None
    for idx in range(rtt1_idx - 1, -1, -1):
        if classify(events[idx]) == "tx_begin":
            begin_idx = idx
            break
    if begin_idx is None:
        return {"client_id": client_id, "error": "missing BEGIN before RTT1"}

    # Auth and authorization happen immediately before BEGIN on the sequential probe.
    start_idx = begin_idx
    for idx in range(begin_idx - 1, max(-1, begin_idx - 8), -1):
        cls = classify(events[idx])
        if cls in {"auth_session", "authz_context", "role_docperm"}:
            start_idx = idx
        elif cls == "tx_commit":
            break

    group = events[start_idx : commit_idx + 1]
    rows = []
    for event in group:
        rows.append(
            {
                "class": classify(event),
                "elapsed_ms": event.elapsed_ms,
                "rows_returned": event.rows_returned,
                "statement_count": statement_count(event.statement),
                "sql_text_bytes": len(event.statement.encode()),
                "completed_at": event.ts.isoformat(),
                "summary": event.summary,
            }
        )

    rtt1 = events[rtt1_idx]
    commit = events[commit_idx]
    rtt1_start = rtt1.ts.timestamp() - rtt1.elapsed_ms / 1000.0
    lock_lower_ms = (commit.ts.timestamp() - rtt1.ts.timestamp()) * 1000.0
    lock_upper_ms = (commit.ts.timestamp() - rtt1_start) * 1000.0
    return {
        "client_id": client_id,
        "round_trips": len(group),
        "events": rows,
        "sql_elapsed_total_ms": sum(event.elapsed_ms for event in group),
        "lock_window_lower_ms": lock_lower_ms,
        "lock_window_upper_ms": lock_upper_ms,
        "lock_held_round_trips_including_acquire": sum(
            1
            for event in group
            if classify(event)
            in {
                "rtt1_idempotency_item_bin_locks",
                "rtt2_master_valuation_reads",
                "naming_series",
                "row_write_batch",
                "tx_commit",
            }
        ),
    }


def summarize(groups: list[dict[str, Any]], transport_floor_ms: float) -> dict[str, Any]:
    successful = [group for group in groups if "error" not in group]
    class_names = sorted({row["class"] for group in successful for row in group["events"]})
    by_class: dict[str, Any] = {}
    for cls in class_names:
        per_group_elapsed = []
        per_group_count = []
        per_group_bytes = []
        per_group_statements = []
        for group in successful:
            rows = [row for row in group["events"] if row["class"] == cls]
            per_group_count.append(len(rows))
            per_group_elapsed.append(sum(row["elapsed_ms"] for row in rows))
            per_group_bytes.append(sum(row["sql_text_bytes"] for row in rows))
            per_group_statements.append(sum(row["statement_count"] for row in rows))
        server_estimates = [max(elapsed - transport_floor_ms, 0.0) for elapsed in per_group_elapsed]
        by_class[cls] = {
            "round_trips_per_voucher": median([float(v) for v in per_group_count]),
            "client_elapsed_ms": quantiles(per_group_elapsed),
            "server_execution_estimate_ms": quantiles(server_estimates),
            "transport_floor_estimate_ms": transport_floor_ms if median([float(v) for v in per_group_count]) else 0.0,
            "sql_text_bytes": quantiles([float(v) for v in per_group_bytes]),
            "statements_per_voucher": quantiles([float(v) for v in per_group_statements]),
        }

    return {
        "n": len(successful),
        "errors": [group for group in groups if "error" in group],
        "round_trips_per_voucher": quantiles([float(group["round_trips"]) for group in successful]),
        "statements_per_voucher": quantiles(
            [float(sum(row["statement_count"] for row in group["events"])) for group in successful]
        ),
        "lock_held_round_trips_including_acquire": quantiles(
            [float(group["lock_held_round_trips_including_acquire"]) for group in successful]
        ),
        "sql_elapsed_total_ms": quantiles([group["sql_elapsed_total_ms"] for group in successful]),
        "lock_window_lower_ms": quantiles([group["lock_window_lower_ms"] for group in successful]),
        "lock_window_upper_ms": quantiles([group["lock_window_upper_ms"] for group in successful]),
        "transport_floor_ms": transport_floor_ms,
        "by_class": by_class,
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--edge-container", default="khitmee-w2-voucher-roundtrips-edge-base")
    parser.add_argument("--seed-prefix", required=True)
    parser.add_argument("--samples", type=int, required=True)
    parser.add_argument("--warmups", type=int, required=True)
    parser.add_argument("--cases", default="sale:3,sale:20,sale:200,transfer:3,transfer:20")
    parser.add_argument("--json-out")
    args = parser.parse_args()

    events = read_query_events(args.edge_container)
    case_specs = []
    for part in args.cases.split(","):
        kind, lines = part.split(":", 1)
        case_specs.append((kind, int(lines)))

    report: dict[str, Any] = {
        "edge_container": args.edge_container,
        "seed_prefix": args.seed_prefix,
        "samples_per_case": args.samples,
        "warmups_per_case": args.warmups,
        "method": (
            "One sqlx::query log record is counted as one client-to-MariaDB round trip. "
            "raw_sql multi-statement batches are one COM_QUERY despite containing many SQL statements. "
            "The lock window lower bound starts when RTT1 completes; the upper bound starts at RTT1 client-call start. "
            "The transport floor is the median BEGIN elapsed time in the measured groups and bounds client+unix-socket RTT cost."
        ),
        "cases": {},
    }

    all_begin_elapsed: list[float] = []
    groups_by_case: dict[str, list[dict[str, Any]]] = {}
    for kind, lines in case_specs:
        groups = []
        for idx in range(args.warmups, args.warmups + args.samples):
            client_id = f"{args.seed_prefix}-{kind}-{lines}L-{idx}"
            group = find_voucher_group(events, client_id)
            groups.append(group)
            if "error" not in group:
                all_begin_elapsed.extend(
                    row["elapsed_ms"] for row in group["events"] if row["class"] == "tx_begin"
                )
        groups_by_case[f"{kind}_{lines}L"] = groups

    transport_floor = median(all_begin_elapsed)
    for case_name, groups in groups_by_case.items():
        report["cases"][case_name] = summarize(groups, transport_floor)

    text = json.dumps(report, indent=2, sort_keys=True)
    if args.json_out:
        Path(args.json_out).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
