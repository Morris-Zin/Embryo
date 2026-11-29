#!/usr/bin/env python3
"""Pure helpers for ADR 0008 background-sale load evidence.

The functions in this module deliberately do not know how k6 was launched or how
MariaDB is queried.  They parse exported k6 summary metrics and the structured
KHITMEE_SEASONAL_EVENT stream so the evaluator and tests share one exact rule.
"""

from collections import Counter, defaultdict
from datetime import datetime, timezone
import math
import re

LARGE_BASKET_MIN_LINES = 100
TERMINAL_STATUSES = {"posted", "failed", "needs_review"}


def parse_metric_key(key):
    """Return (metric_name, tags) for plain or k6-tagged summary metric keys."""
    text = str(key or "")
    if "{" not in text or not text.endswith("}"):
        return text, {}
    name, tag_text = text.split("{", 1)
    tags = {}
    for part in tag_text[:-1].split(","):
        if ":" not in part:
            continue
        tag, value = part.split(":", 1)
        tags[tag.strip()] = value.strip()
    return name, tags


def metric_values(metric):
    values = metric.get("values") if isinstance(metric, dict) else None
    return values if isinstance(values, dict) else (metric if isinstance(metric, dict) else {})


def numeric_metric_value(metric, *names):
    values = metric_values(metric)
    for name in names:
        value = values.get(name)
        if value is not None:
            try:
                return float(value)
            except (TypeError, ValueError):
                return None
    return None


def tagged_metric_points(summary, metric_name):
    """Return tagged metric rows from either direct or values-nested k6 JSON."""
    metrics = (summary or {}).get("metrics") or {}
    rows = []
    for key, metric in metrics.items():
        name, tags = parse_metric_key(key)
        if name != metric_name:
            continue
        rows.append(
            {
                "key": key,
                "tags": tags,
                "count": numeric_metric_value(metric, "count") or 0.0,
                "p95": numeric_metric_value(metric, "p(95)", "p95"),
                "avg": numeric_metric_value(metric, "avg"),
                "max": numeric_metric_value(metric, "max"),
                "min": numeric_metric_value(metric, "min"),
            }
        )
    return rows


def large_basket_metric_rows(summary, metric_name, min_lines=LARGE_BASKET_MIN_LINES):
    rows = []
    for row in tagged_metric_points(summary, metric_name):
        tags = row["tags"]
        try:
            line_count = int(float(tags.get("line_count", "0") or 0))
        except ValueError:
            line_count = 0
        if tags.get("voucher_type") == "sale" and line_count >= min_lines:
            copied = dict(row)
            copied["line_count"] = line_count
            copied["phase"] = tags.get("phase", "")
            copied["segment"] = tags.get("segment", "")
            copied["basket_class"] = tags.get("basket_class", "")
            rows.append(copied)
    return sorted(rows, key=lambda row: (row["phase"], row["line_count"], row["key"]))


def tagged_counter_total(summary, metric_name, **required_tags):
    total = 0.0
    rows = []
    for row in tagged_metric_points(summary, metric_name):
        if all(str(row["tags"].get(key, "")) == str(value) for key, value in required_tags.items()):
            total += row["count"]
            rows.append(row)
    return total, rows


def valid_nonnegative_number(value):
    try:
        number = float(value)
    except (TypeError, ValueError):
        return False
    return math.isfinite(number) and number >= 0


def large_sale_latency_coverage(events, min_lines=LARGE_BASKET_MIN_LINES):
    """Count accepted/posted large sales and their usable latency evidence.

    Keys are ``(phase, segment, line_count)``.  Only groups present in the event stream
    are returned; schedule completeness across phases remains the verdict gate's
    separate responsibility.  This function is the exact reconciliation input
    used to ensure a terminal replay cannot silently censor acceptance latency.
    """
    groups = defaultdict(lambda: {
        "accepted": 0,
        "acceptance_valid": 0,
        "acceptance_missing": [],
        "posted": 0,
        "confirmation_valid": 0,
        "confirmation_missing": [],
    })
    for event in event_list(events):
        if event.get("event") not in {"sale_accepted", "sale_terminal"}:
            continue
        try:
            line_count = int(event.get("line_count") or 0)
        except (TypeError, ValueError):
            continue
        if line_count < min_lines:
            continue
        key = (str(event.get("phase") or ""), str(event.get("segment") or event.get("phase") or ""), line_count)
        row = groups[key]
        client_id = str(event.get("client_voucher_id") or "")
        if event.get("event") == "sale_accepted":
            row["accepted"] += 1
            if event.get("acceptance_observed") is True and valid_nonnegative_number(event.get("acceptance_latency_ms")):
                row["acceptance_valid"] += 1
            else:
                row["acceptance_missing"].append(client_id)
        elif event.get("event") == "sale_terminal" and event.get("terminal_status") == "posted":
            row["posted"] += 1
            if valid_nonnegative_number(event.get("confirmation_latency_ms")):
                row["confirmation_valid"] += 1
            else:
                row["confirmation_missing"].append(client_id)
    return [
        dict({"phase": key[0], "segment": key[1], "line_count": key[2]}, **value)
        for key, value in sorted(groups.items())
    ]


def terminal_failure_counts(summary):
    counts = Counter()
    for row in tagged_metric_points(summary, "sale_terminal_failure"):
        terminal_status = row["tags"].get("terminal_status", "")
        if terminal_status in {"failed", "needs_review"}:
            counts[(terminal_status, row["tags"].get("error_code", "unknown") or "unknown")] += int(row["count"])
    return dict(sorted(counts.items()))


def event_list(events):
    if isinstance(events, dict):
        return list(events.get("events") or [])
    return list(events or [])


def event_time(event):
    text = str((event or {}).get("at") or "")
    if not text:
        return None
    try:
        return datetime.fromisoformat(text.replace("Z", "+00:00")).astimezone(timezone.utc)
    except ValueError:
        return None


def by_client(events, name):
    result = defaultdict(list)
    for event in event_list(events):
        if event.get("event") == name and event.get("client_voucher_id"):
            result[str(event["client_voucher_id"])].append(event)
    return result


def large_sale_start_events(events, min_lines=LARGE_BASKET_MIN_LINES):
    result = {}
    for event in event_list(events):
        if event.get("event") != "voucher_start" or event.get("type") != "sale":
            continue
        try:
            line_count = int(event.get("line_count") or 0)
        except (TypeError, ValueError):
            line_count = 0
        if line_count >= min_lines and event.get("client_voucher_id"):
            result[str(event["client_voucher_id"])] = event
    return result


def correlate_background_sales(events, verification=None, require_ledger=False, min_lines=LARGE_BASKET_MIN_LINES):
    """Correlate accepted large sales to exactly one terminal and voucher outcome.

    Returns a deterministic dict with counts, per-client rows and defects.  This
    is intentionally strict about duplicates: a replayed terminal response must
    update the same logical outcome rather than emit a second terminal event.
    """
    accepted = by_client(events, "sale_accepted")
    terminals = by_client(events, "sale_terminal")
    raw_events = event_list(events)
    voucher_terminal = defaultdict(list)
    for event in raw_events:
        if event.get("event") in {"voucher_complete", "voucher_reject", "voucher_unknown"} and event.get("client_voucher_id"):
            voucher_terminal[str(event["client_voucher_id"])].append(event)

    defects = []
    rows = []
    counts = Counter()
    all_ids = sorted(set(accepted) | set(terminals))
    for client_id in all_ids:
        accepts = accepted.get(client_id, [])
        terms = terminals.get(client_id, [])
        outcomes = voucher_terminal.get(client_id, [])
        row = {
            "client_voucher_id": client_id,
            "accepted": len(accepts),
            "terminal_events": len(terms),
            "terminal_status": terms[0].get("terminal_status") if len(terms) == 1 else "",
            "request_id": (terms[0] if terms else accepts[0] if accepts else {}).get("request_id", ""),
            "voucher_no": (terms[0] if terms else {}).get("voucher_no", ""),
            "voucher_outcome": outcomes[0].get("event") if len(outcomes) == 1 else "",
            "receipt_present": bool((terms[0] if terms else {}).get("receipt_present")),
        }
        if len(accepts) != 1:
            defects.append({"kind": "acceptance_event_count", "client_voucher_id": client_id, "detail": f"observed {len(accepts)} sale_accepted events"})
        if len(terms) != 1:
            defects.append({"kind": "terminal_event_count", "client_voucher_id": client_id, "detail": f"observed {len(terms)} sale_terminal events"})
            rows.append(row)
            continue
        terminal = terms[0]
        status = terminal.get("terminal_status")
        counts[f"terminal_{status or 'unknown'}"] += 1
        if status not in TERMINAL_STATUSES:
            defects.append({"kind": "invalid_terminal_status", "client_voucher_id": client_id, "detail": repr(status)})
        if len(outcomes) != 1:
            defects.append({"kind": "voucher_outcome_count", "client_voucher_id": client_id, "detail": f"observed {len(outcomes)} voucher terminal events"})
        elif status == "posted":
            outcome = outcomes[0]
            if outcome.get("event") != "voucher_complete":
                defects.append({"kind": "posted_without_confirmation", "client_voucher_id": client_id, "detail": outcome.get("event", "")})
            if terminal.get("voucher_no") and outcome.get("voucher_no") != terminal.get("voucher_no"):
                defects.append({"kind": "confirmation_voucher_mismatch", "client_voucher_id": client_id, "detail": f"terminal={terminal.get('voucher_no')} outcome={outcome.get('voucher_no')}"})
            if not terminal.get("receipt_present") or not outcome.get("receipt_present"):
                defects.append({"kind": "posted_receipt_missing", "client_voucher_id": client_id, "detail": "posted terminal or completion lacks receipt evidence"})
        elif status in {"failed", "needs_review"}:
            outcome = outcomes[0]
            if outcome.get("event") != "voucher_reject":
                defects.append({"kind": "terminal_failure_outcome_mismatch", "client_voucher_id": client_id, "detail": outcome.get("event", "")})
            if outcome.get("terminal_status") != status:
                defects.append({"kind": "terminal_failure_status_mismatch", "client_voucher_id": client_id, "detail": f"terminal={status} outcome={outcome.get('terminal_status')}"})
        rows.append(row)

    counts["accepted"] = sum(len(v) for v in accepted.values())
    counts["terminal_events"] = sum(len(v) for v in terminals.values())
    counts["unresolved"] = sum(1 for row in rows if row["accepted"] and not row["terminal_events"])

    verification_rows = {}
    if isinstance(verification, dict):
        verification_rows = {str(row.get("client_voucher_id")): row for row in (verification.get("background_posting") or {}).get("rows", [])}
        for defect in (verification.get("background_posting") or {}).get("defects", []):
            defects.append(dict(defect))
    if require_ledger:
        if not verification_rows:
            defects.append({"kind": "ledger_correlation_missing", "client_voucher_id": "", "detail": "no independent background-posting ledger rows were supplied"})
        for row in rows:
            if row.get("terminal_status") != "posted":
                continue
            ledger = verification_rows.get(row["client_voucher_id"])
            if not ledger:
                defects.append({"kind": "ledger_correlation_missing", "client_voucher_id": row["client_voucher_id"], "detail": "posted sale has no independent ledger row"})
            elif not (ledger.get("stock_ledger_count", 0) or 0) or not (ledger.get("gl_count", 0) or 0):
                defects.append({"kind": "ledger_incomplete", "client_voucher_id": row["client_voucher_id"], "detail": f"stock_rows={ledger.get('stock_ledger_count')} gl_rows={ledger.get('gl_count')}"})

    return {
        "passed": not defects,
        "counts": dict(sorted(counts.items())),
        "rows": rows,
        "defects": defects,
    }


def _linear_slope(points):
    if len(points) < 2:
        return 0.0
    xs = [point[0] for point in points]
    ys = [point[1] for point in points]
    x_mean = sum(xs) / len(xs)
    y_mean = sum(ys) / len(ys)
    denominator = sum((x - x_mean) ** 2 for x in xs)
    if not denominator:
        return 0.0
    return sum((x - x_mean) * (y - y_mean) for x, y in points) / denominator


def valid_queue_age(value):
    try:
        number = float(value)
    except (TypeError, ValueError):
        return False
    return math.isfinite(number) and number >= 0


def queue_report(events, config=None, min_lines=LARGE_BASKET_MIN_LINES):
    """Compute large-sale queue age, backlog slope and post-load drain time.

    Backlog is the number of accepted large sales without a terminal event,
    sampled once per second from the first acceptance through the last terminal
    or the measured window end.  The slope is least-squares backlog per second.
    """
    raw = event_list(events)
    config = config or (next((event.get("config") for event in raw if event.get("event") == "config"), None) or {})
    accepted = [event for event in raw if event.get("event") == "sale_accepted" and int(event.get("line_count") or 0) >= min_lines]
    terminals = [event for event in raw if event.get("event") == "sale_terminal" and int(event.get("line_count") or 0) >= min_lines]
    polls = [event for event in raw if event.get("event") == "sale_status_poll" and int(event.get("line_count") or 0) >= min_lines]
    if not accepted:
        return {
            "accepted": 0,
            "terminal": 0,
            "max_queue_age_seconds": None,
            "backlog_peak": 0,
            "backlog_slope_per_minute": 0.0,
            "drain_time_seconds": None,
            "unresolved": 0,
            "queue_age_measurements": 0,
            "queue_age_missing": 0,
            "queue_age_missing_ids": [],
        }

    changes = []
    for event in accepted:
        at = event_time(event)
        if at:
            changes.append((at, 1))
    terminal_by_id = {}
    for event in terminals:
        at = event_time(event)
        if at:
            changes.append((at, -1))
            terminal_by_id[str(event.get("client_voucher_id"))] = event
    if not changes:
        return {"accepted": len(accepted), "terminal": len(terminals), "max_queue_age_seconds": None, "backlog_peak": 0, "backlog_slope_per_minute": 0.0, "drain_time_seconds": None, "unresolved": len(accepted), "queue_age_measurements": 0, "queue_age_missing": len(accepted), "queue_age_missing_ids": sorted(str(event.get("client_voucher_id")) for event in accepted)}
    start = min(change[0] for change in changes)
    end = max(change[0] for change in changes)
    window_end = next((event_time(event) for event in reversed(raw) if event.get("event") == "measured_window_end" and event_time(event)), None)
    if window_end and window_end > end:
        end = window_end
    elapsed = max(1, int(math.ceil((end - start).total_seconds())))
    ordered = sorted(changes, key=lambda item: item[0])
    index = 0
    backlog = 0
    points = []
    peak = 0
    for second in range(elapsed + 1):
        at = start.timestamp() + second
        while index < len(ordered) and ordered[index][0].timestamp() <= at:
            backlog += ordered[index][1]
            index += 1
        backlog = max(0, backlog)
        peak = max(peak, backlog)
        points.append((float(second), float(backlog)))
    slope_per_minute = _linear_slope(points) * 60.0

    queue_ages = []
    queue_age_ids = set()
    queue_age_measurements = 0
    for event in polls + terminals:
        value = event.get("pending_age_seconds")
        if event.get("pending_age_observed") is True and valid_queue_age(value):
            queue_ages.append(float(value))
            queue_age_measurements += 1
            if event.get("client_voucher_id"):
                queue_age_ids.add(str(event["client_voucher_id"]))

    load_start_event = next((event for event in raw if event.get("event") == "scheduled_load_start"), None)
    load_start = event_time(load_start_event or {})
    duration = (load_start_event or {}).get("total_duration_seconds", config.get("total_duration_seconds"))
    drain_time = None
    if load_start and duration is not None:
        try:
            load_stop = load_start.timestamp() + float(duration)
            terminal_times = [event_time(event).timestamp() for event in terminals if event_time(event)]
            drain_time = max(0.0, (max(terminal_times) if terminal_times else load_stop) - load_stop)
        except (TypeError, ValueError):
            drain_time = None

    accepted_ids = {str(event.get("client_voucher_id")) for event in accepted}
    unresolved = len(accepted_ids - set(terminal_by_id))
    queue_age_missing_ids = sorted(accepted_ids - queue_age_ids)
    return {
        "accepted": len(accepted),
        "terminal": len(terminals),
        "max_queue_age_seconds": max(queue_ages) if queue_ages else None,
        "backlog_peak": peak,
        "backlog_slope_per_minute": slope_per_minute,
        "drain_time_seconds": drain_time,
        "unresolved": unresolved,
        "queue_age_measurements": queue_age_measurements,
        "queue_age_missing": len(queue_age_missing_ids),
        "queue_age_missing_ids": queue_age_missing_ids,
    }
