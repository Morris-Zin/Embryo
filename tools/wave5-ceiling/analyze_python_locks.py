#!/usr/bin/env python3
import argparse
import json
import math
import re
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path


def parse_iso(value):
    text = str(value or "").strip()
    if not text:
        return None
    try:
        if text.endswith("Z"):
            return datetime.fromisoformat(text[:-1] + "+00:00").timestamp()
        if "T" in text:
            return datetime.fromisoformat(text).timestamp()
        return datetime.fromisoformat(text).replace(tzinfo=timezone.utc).timestamp()
    except ValueError:
        return None


def percentile(values, q):
    vals = sorted(float(v) for v in values if v is not None)
    if not vals:
        return None
    return vals[min(len(vals) - 1, max(0, math.ceil(len(vals) * q) - 1))]


def stats(values):
    vals = sorted(float(v) for v in values if v is not None)
    if not vals:
        return {"n": 0, "mean": None, "p50": None, "p95": None, "max": None}
    return {
        "n": len(vals),
        "mean": round(sum(vals) / len(vals), 3),
        "p50": round(percentile(vals, 0.5), 3),
        "p95": round(percentile(vals, 0.95), 3),
        "max": round(vals[-1], 3),
    }


def read_events(path):
    events = []
    for line in Path(path).open(errors="replace"):
        match = re.search(r'msg="(KHITMEE_SEASONAL_EVENT .*)" source=console', line)
        if not match:
            continue
        try:
            text = json.loads('"' + match.group(1) + '"')
            events.append(json.loads(text[len("KHITMEE_SEASONAL_EVENT "):]))
        except Exception:
            continue
    return events


def voucher_intervals(events):
    starts = {}
    completes = []
    for event in events:
        if event.get("event") == "voucher_start":
            starts[event.get("client_voucher_id")] = event
        elif event.get("event") == "voucher_complete":
            completes.append(event)
    rows = []
    for complete in completes:
        start_event = starts.get(complete.get("client_voucher_id"))
        if not start_event:
            continue
        start = parse_iso(start_event.get("at"))
        end = parse_iso(complete.get("at"))
        if start is None or end is None:
            continue
        rows.append({
            "type": complete.get("type"),
            "line_count": int(complete.get("line_count") or 0),
            "start": start,
            "end": end,
            "duration_ms": float(complete.get("duration_ms") or 0),
            "voucher_no": complete.get("voucher_no") or "",
            "client_voucher_id": complete.get("client_voucher_id") or "",
        })
    return rows


def host_engine(host):
    if not host:
        return "unknown"
    if host == "localhost":
        return "edge"
    return "python"


def query_path_evidence(query):
    q = " ".join(str(query or "").split()).lower()
    if not q:
        return None
    if "acc-pinv-" in q or "`tabpurchase invoice`" in q or "voucher_type`='purchase invoice'" in q or "voucher_type` = 'purchase invoice'" in q:
        return "purchase_invoice_savedocs"
    if "mat-pre-" in q or "`tabpurchase receipt`" in q or "voucher_type`='purchase receipt'" in q or "voucher_type` = 'purchase receipt'" in q:
        return "purchase_receipt_savedocs"
    if "acc-sinv-" in q or "`tabsales invoice`" in q or "voucher_type`='sales invoice'" in q or "voucher_type` = 'sales invoice'" in q:
        return "python_fallback_sale"
    if "mat-ste-" in q or "`tabstock entry`" in q or "voucher_type`='stock entry'" in q or "voucher_type` = 'stock entry'" in q:
        return "python_fallback_transfer"
    return None


def voucher_class(row):
    voucher_no = str(row.get("voucher_no") or "")
    if voucher_no.startswith("ACC-PINV-"):
        return "purchase_invoice_savedocs"
    if voucher_no.startswith("MAT-PRE-"):
        return "purchase_receipt_savedocs"
    if voucher_no.startswith("ACC-SINV-"):
        return "python_fallback_sale"
    if voucher_no.startswith("MAT-STE-"):
        return "python_fallback_transfer"
    if row["type"] == "purchase_receipt":
        return "purchase_receipt_savedocs"
    if row["type"] == "purchase_invoice":
        return "purchase_invoice_savedocs"
    if row["type"] == "sale":
        return "python_fallback_sale"
    if row["type"] == "transfer":
        return "python_fallback_transfer"
    return row["type"]


def overlap(a_start, a_end, b_start, b_end):
    return max(0.0, min(a_end, b_end) - max(a_start, b_start))


def summarize_queries(counter):
    rows = []
    for query, count in counter.most_common(8):
        rows.append({"count": count, "fingerprint": " ".join(query.split())[:360]})
    return rows


def analyze(engine_path, k6_log):
    events = read_events(k6_log) if k6_log else []
    vouchers = voucher_intervals(events)
    trxs = {}
    waits = []
    samples = 0
    first_sample = None
    last_sample = None
    for line in Path(engine_path).open(errors="replace"):
        try:
            sample = json.loads(line)
        except json.JSONDecodeError:
            continue
        at = parse_iso(sample.get("at"))
        if at is None:
            continue
        samples += 1
        first_sample = at if first_sample is None else min(first_sample, at)
        last_sample = at if last_sample is None else max(last_sample, at)
        trx_rows = sample.get("db_trx", {}).get("transactions", [])
        present = set()
        for row in trx_rows:
            trx_id = str(row.get("trx_id") or "")
            if not trx_id or trx_id == "0":
                continue
            present.add(trx_id)
            rec = trxs.setdefault(trx_id, {
                "trx_id": trx_id,
                "first_seen": at,
                "last_seen": at,
                "snapshots": 0,
                "states": Counter(),
                "queries": Counter(),
                "hosts": Counter(),
                "max_rows_locked": 0,
                "max_rows_modified": 0,
                "max_age_seconds": 0.0,
                "trx_started": None,
                "thread_ids": Counter(),
            })
            rec["first_seen"] = min(rec["first_seen"], at)
            rec["last_seen"] = max(rec["last_seen"], at)
            rec["snapshots"] += 1
            rec["states"][row.get("state") or ""] += 1
            if row.get("query"):
                rec["queries"][row["query"]] += 1
            if row.get("host"):
                rec["hosts"][row["host"]] += 1
            if row.get("thread_id"):
                rec["thread_ids"][str(row["thread_id"])] += 1
            rec["max_rows_locked"] = max(rec["max_rows_locked"], int(row.get("rows_locked") or 0))
            rec["max_rows_modified"] = max(rec["max_rows_modified"], int(row.get("rows_modified") or 0))
            rec["max_age_seconds"] = max(rec["max_age_seconds"], float(row.get("trx_age_seconds") or 0.0))
            started = parse_iso(row.get("trx_started"))
            if started is not None:
                rec["trx_started"] = started if rec["trx_started"] is None else min(rec["trx_started"], started)
        for wait in sample.get("db_trx", {}).get("waits", []):
            waits.append({**wait, "at": at})

    interval = 2.0
    if samples > 1 and first_sample is not None and last_sample is not None:
        interval = max(0.1, (last_sample - first_sample) / max(1, samples - 1))

    trx_rows = []
    for rec in trxs.values():
        host = rec["hosts"].most_common(1)[0][0] if rec["hosts"] else ""
        engine = host_engine(host)
        evidence = Counter(filter(None, (query_path_evidence(q) for q in rec["queries"])))
        observed_start = rec["trx_started"]
        if observed_start is None:
            observed_start = rec["first_seen"] - max(0.0, rec["max_age_seconds"] - (rec["last_seen"] - rec["first_seen"]))
        observed_end = rec["last_seen"] + interval
        overlaps = []
        for voucher in vouchers:
            amount = overlap(observed_start, observed_end, voucher["start"], voucher["end"])
            if amount > 0:
                overlaps.append((amount, voucher))
        overlaps.sort(key=lambda row: row[0], reverse=True)
        correlation = None
        correlation_overlap_seconds = 0.0
        if overlaps:
            correlation = overlaps[0][1]
            correlation_overlap_seconds = overlaps[0][0]
        path = evidence.most_common(1)[0][0] if evidence else None
        classification_basis = "sql_fingerprint" if path else "unclassified"
        if path is None and engine == "python" and correlation is not None:
            candidate = voucher_class(correlation)
            voucher_no = str(correlation.get("voucher_no") or "")
            if voucher_no.startswith(("ACC-PINV-", "MAT-PRE-", "ACC-SINV-", "MAT-STE-")):
                path = candidate
                classification_basis = "k6_voucher_prefix"
            elif len(overlaps) == 1 or overlaps[0][0] >= overlaps[1][0] * 1.5:
                path = candidate
                classification_basis = "k6_time_correlation"
        if path is None:
            path = "unclassified_python_write" if engine == "python" else f"{engine}_transaction"
        age = max(rec["max_age_seconds"], rec["last_seen"] - rec["first_seen"])
        trx_rows.append({
            "trx_id": rec["trx_id"],
            "engine": engine,
            "host": host,
            "path": path,
            "classification_basis": classification_basis,
            "first_seen": rec["first_seen"],
            "last_seen": rec["last_seen"],
            "observed_age_seconds": round(age, 3),
            "observed_span_seconds": round(rec["last_seen"] - rec["first_seen"], 3),
            "max_rows_locked": rec["max_rows_locked"],
            "max_rows_modified": rec["max_rows_modified"],
            "lock_wait_snapshots": rec["states"].get("LOCK WAIT", 0),
            "snapshots": rec["snapshots"],
            "queries": rec["queries"],
            "correlation": correlation,
            "correlation_overlap_seconds": round(correlation_overlap_seconds, 3),
        })

    python_rows = [row for row in trx_rows if row["engine"] == "python"]
    by_path = defaultdict(list)
    for row in python_rows:
        by_path[row["path"]].append(row)
    path_summary = {}
    for path, rows in sorted(by_path.items()):
        query_counter = Counter()
        for row in rows:
            query_counter.update(row["queries"])
        correlated = [row for row in rows if row["correlation"] is not None]
        path_summary[path] = {
            "transactions": len(rows),
            "observed_age_seconds": stats(row["observed_age_seconds"] for row in rows),
            "max_rows_locked": stats(row["max_rows_locked"] for row in rows),
            "max_rows_modified": stats(row["max_rows_modified"] for row in rows),
            "lock_wait_snapshots_total": sum(row["lock_wait_snapshots"] for row in rows),
            "sql_fingerprinted": sum(1 for row in rows if row["classification_basis"] == "sql_fingerprint"),
            "voucher_prefix_correlated": sum(1 for row in rows if row["classification_basis"] == "k6_voucher_prefix"),
            "time_correlated": sum(1 for row in rows if row["classification_basis"] == "k6_time_correlation"),
            "endpoint_duration_ms": stats(row["correlation"]["duration_ms"] for row in correlated),
            "top_queries": summarize_queries(query_counter),
        }

    longest = []
    for row in sorted(python_rows, key=lambda r: (r["observed_age_seconds"], r["max_rows_locked"]), reverse=True)[:12]:
        longest.append({
            "trx_id": row["trx_id"],
            "path": row["path"],
            "classification_basis": row["classification_basis"],
            "observed_age_seconds": row["observed_age_seconds"],
            "max_rows_locked": row["max_rows_locked"],
            "max_rows_modified": row["max_rows_modified"],
            "lock_wait_snapshots": row["lock_wait_snapshots"],
            "endpoint_duration_ms": row["correlation"]["duration_ms"] if row["correlation"] else None,
            "voucher_no": row["correlation"]["voucher_no"] if row["correlation"] else "",
            "top_queries": summarize_queries(row["queries"])[:3],
        })

    pair_counts = Counter()
    lock_objects = Counter()
    requester_statements = Counter()
    blocker_statements = Counter()
    python_involved = 0
    edge_waiting_on_python = 0
    for wait in waits:
        req = host_engine(wait.get("requesting_host"))
        block = host_engine(wait.get("blocking_host"))
        pair_counts[f"{req}->{block}"] += 1
        if req == "python" or block == "python":
            python_involved += 1
        if req == "edge" and block == "python":
            edge_waiting_on_python += 1
        lock_objects[(wait.get("lock_table"), wait.get("lock_index"), wait.get("lock_mode"), wait.get("lock_data"))] += 1
        if wait.get("requesting_query"):
            requester_statements[" ".join(wait["requesting_query"].split())[:240]] += 1
        if wait.get("blocking_query"):
            blocker_statements[" ".join(wait["blocking_query"].split())[:240]] += 1

    wait_total = sum(pair_counts.values())
    endpoint_by_type = {}
    for voucher_type in sorted({row["type"] for row in vouchers}):
        rows = [row for row in vouchers if row["type"] == voucher_type]
        endpoint_by_type[voucher_type] = stats(row["duration_ms"] for row in rows)

    return {
        "engine_attribution": str(engine_path),
        "k6_log": str(k6_log),
        "samples": samples,
        "sample_interval_seconds_estimate": round(interval, 3),
        "python_transaction_classification": path_summary,
        "longest_python_transactions": longest,
        "wait_evidence": {
            "sampled_wait_rows": wait_total,
            "requester_to_blocker_counts": dict(pair_counts.most_common()),
            "python_involved_rows": python_involved,
            "python_involved_fraction": round(python_involved / wait_total, 6) if wait_total else None,
            "edge_waiting_on_python_rows": edge_waiting_on_python,
            "edge_waiting_on_python_fraction": round(edge_waiting_on_python / wait_total, 6) if wait_total else None,
            "top_lock_objects": [
                {"count": count, "table": key[0], "index": key[1], "mode": key[2], "data": key[3]}
                for key, count in lock_objects.most_common(12)
            ],
            "top_requesting_statements": [
                {"count": count, "fingerprint": query}
                for query, count in requester_statements.most_common(8)
            ],
            "top_blocking_statements": [
                {"count": count, "fingerprint": query}
                for query, count in blocker_statements.most_common(8)
            ],
        },
        "endpoint_duration_ms_by_type": endpoint_by_type,
        "measurement_limits": [
            "transaction ages are lower bounds because the collector samples every two seconds and can miss commit completion inside the final interval",
            "when a transaction is idle between ERPNext statements its current SQL is empty; those transactions are classified by definitive series/doctype SQL when observed and otherwise by overlap with the independent k6 voucher interval",
            "rows_locked and rows_modified are InnoDB transaction cumulative counters, not counts inside one individual SQL statement",
        ],
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("engine_attribution")
    parser.add_argument("k6_log")
    parser.add_argument("out")
    args = parser.parse_args()
    result = analyze(args.engine_attribution, args.k6_log)
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", newline="\n")
    print(out)


if __name__ == "__main__":
    main()
