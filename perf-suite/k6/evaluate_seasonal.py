#!/usr/bin/env python3
"""Seasonal acceptance scorecard.

The scorecard keeps feature gates independent: cashier evidence can pass even when the
issue-#2 detail-pagination/export surfaces are absent, while full seasonal qualification
still fails closed until every applicable gate passes.
"""

import argparse
import hashlib
import json
import math
import sys
from bisect import bisect_left
from collections import Counter, defaultdict
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "seasonal"))
import verify_run  # noqa: E402
import background_posting  # noqa: E402
from steady_arrival import check_steady_arrivals  # noqa: E402

import evaluate_run as base  # noqa: E402

SEARCH_P95_MS = 300.0
SUBMIT_P95_MS = 1500.0
ADR0006_LARGE_SALE_P95_MS = 4000.0
LARGE_ACCEPTANCE_P95_MS = 1500.0
LARGE_CONFIRMATION_P95_MS = 10000.0
LARGE_BASKET_MIN_LINES = 100
SUMMARY_P95_MS = 500.0
DETAIL_FIRST_ROWS_P95_MS = 2000.0
CORE_PHASES = ("baseline", "margin", "recovery")
VOUCHER_TYPES = ("sale", "transfer", "purchase_receipt", "purchase_invoice")
# Baseline, margin and recovery are non-overload phases: no manager rejection is an
# intended outcome there. The overload phase is deliberately excluded because the
# cashier 2x burst/admission-429 evidence is a designed overload outcome. Manager
# iteration exceptions are folded into endpoint-specific reject events by the k6
# scenario, so this event criterion also covers errors that never reach a success path.
MANAGER_CORE_REJECT_RATE_LIMIT = 0.0
MANAGER_CORE_MIN_SUCCESSES = 1


@dataclass
class Gate:
    name: str
    status: str
    observed: str
    threshold: str
    detail: str = ""


def percentile(values, quantile):
    if not values or not all(background_posting.valid_nonnegative_number(value) for value in values):
        return None
    values = sorted(values)
    index = max(0, min(len(values) - 1, math.ceil(len(values) * quantile) - 1))
    return values[index]


def fmt_ms(value):
    return "no data" if value is None else f"{value:.1f} ms"


def fmt_int(value):
    return "no data" if value is None else str(int(value))


def load_json(path, required=False):
    try:
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, json.JSONDecodeError) as exc:
        if required:
            raise ValueError(f"cannot load JSON {path}: {exc}") from exc
        return None



def canonical_json_text(value):
    """canonical-json-v1 helper for trusted manager-output replay implementations.

    Object keys are sorted recursively, array order is preserved, and no whitespace is
    emitted. Numbers use at most 15 fractional digits with trailing zeroes trimmed;
    integer-valued floats are rendered as integers to match JavaScript's single Number
    type. Non-finite numbers are rejected rather than silently hashed.
    """
    if value is None or isinstance(value, bool):
        return json.dumps(value, separators=(",", ":"))
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError("non-finite numbers cannot be canonically hashed")
        if value == 0:
            return "0"
        if value.is_integer() and abs(value) <= 9007199254740991:
            return str(int(value))
        text = format(value, ".15f").rstrip("0").rstrip(".")
        return text if text not in {"", "-0"} else "0"
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False, separators=(",", ":"))
    if isinstance(value, (list, tuple)):
        return "[" + ",".join(canonical_json_text(item) for item in value) + "]"
    if isinstance(value, dict):
        return "{" + ",".join(
            json.dumps(str(key), ensure_ascii=False, separators=(",", ":")) + ":" + canonical_json_text(value[key])
            for key in sorted(value, key=lambda item: str(item))
        ) + "}"
    raise TypeError(f"unsupported canonical JSON value type: {type(value).__name__}")


def canonical_json_sha256(value):
    return hashlib.sha256(canonical_json_text(value).encode("utf-8")).hexdigest()

def metric_count(summary, name):
    return base.numeric_metric(summary, name, ["count", "value"])


def successful_events(events, kind):
    return [event for event in events["events"] if event.get("event") == kind]


def rejected_events(events, kinds):
    return [event for event in events["events"] if event.get("event") in kinds]


def latency_rows(events, kind, duration_field, phases=CORE_PHASES, group_field=None):
    rows = []
    for phase in phases:
        phase_events = [event for event in events["events"] if event.get("event") == kind and event.get("phase") == phase]
        groups = defaultdict(list)
        for event in phase_events:
            key = event.get(group_field) if group_field else "all"
            groups[key].append(event.get(duration_field))
        for key, durations in sorted(groups.items()):
            rows.append({"phase": phase, "group": key, "count": len(durations), "p95": percentile(durations, 0.95)})
    return rows


def latency_gate(name, rows, threshold, missing_is_fail=True, *, threshold_label=None):
    label = threshold_label or f"p95 < {threshold:.0f} ms"
    if not rows:
        return Gate(name, "FAIL" if missing_is_fail else "NO DATA", "no data", label)
    failures = []
    parts = []
    for row in rows:
        parts.append(f"{row['phase']}/{row['group']}: {fmt_ms(row['p95'])} (n={row['count']})")
        inclusive_limit = row.get("inclusive_limit")
        p95 = row["p95"]
        if p95 is None or row["count"] < 1 or (
            p95 > inclusive_limit if inclusive_limit is not None else p95 >= threshold
        ):
            failures.append(f"{row['phase']}/{row['group']}")
    status = "PASS" if not failures else "FAIL"
    return Gate(name, status, "; ".join(parts), label, "failed groups: " + ", ".join(failures) if failures else "")


def core_phases(events):
    return ("baseline",) if events["config"].get("steady_target_rate") else CORE_PHASES


def voucher_latency_gate(events, scheduled=False, *, adr0006_large_sale_amendment=False):
    rows = []
    completes = [event for event in events["events"] if event.get("event") == "voucher_complete"]
    for phase in core_phases(events):
        for voucher_type in VOUCHER_TYPES:
            if voucher_type == "sale":
                # Basket classes are independent acceptance populations. Pooling
                # them lets the dominant 10-line class mask a slow 50-line class.
                shapes = [(10, "sale/10-lines"), (50, "sale/50-lines")]
                if events["config"].get("steady_target_rate") or events["config"].get("background_sale_min_lines") == 0:
                    shapes.append((200, "sale/200-lines"))
            else:
                shapes = [(50, voucher_type)]
            for line_count, group in shapes:
                amended = adr0006_large_sale_amendment and voucher_type == "sale" and line_count == 200
                duration_field = "scheduled_to_confirmation_ms" if scheduled else (
                    "http_submit_to_confirmation_ms" if amended else "duration_ms"
                )
                durations = [
                    event.get(duration_field)
                    for event in completes
                    if event.get("phase") == phase
                    and event.get("type") == voucher_type
                    and int(event.get("line_count") or 0) == line_count
                ]
                rows.append({
                    "phase": phase, "group": group, "count": len(durations),
                    "p95": percentile(durations, 0.95),
                    **({"inclusive_limit": ADR0006_LARGE_SALE_P95_MS} if amended else {}),
                })
    name = "Cashier scheduled-to-confirmation p95" if scheduled else "Cashier submit-to-confirmation p95"
    label = (
        f"p95 < {SUBMIT_P95_MS:.0f} ms for other vouchers, "
        f"p95 ≤ {ADR0006_LARGE_SALE_P95_MS:.0f} ms for 200-line sales (ADR 0006)"
    ) if adr0006_large_sale_amendment else None
    return latency_gate(name, rows, SUBMIT_P95_MS, threshold_label=label)


def large_sale_group_key(phase, segment, line_count):
    phase_text = str(phase or "")
    return (phase_text, str(segment or phase_text), int(line_count or 0))


def scheduled_large_sale_groups(events, min_lines=LARGE_BASKET_MIN_LINES):
    config = events.get("config") if isinstance(events, dict) else {}
    groups = {}
    for segment in (config or {}).get("phases") or []:
        phase = str(segment.get("phase") or segment.get("name") or "")
        if phase not in CORE_PHASES:
            continue
        segment_name = str(segment.get("name") or phase)
        template = segment.get("voucher_template") or []
        if not template:
            continue
        bounds = ((segment.get("arrival_bounds") or {}).get("regular_iterations") or {})
        try:
            guaranteed_iterations = max(0, int(bounds.get("minimum", len(template))))
        except (TypeError, ValueError):
            guaranteed_iterations = len(template)
        for iteration in range(guaranteed_iterations):
            entry = template[iteration % len(template)]
            if isinstance(entry, (list, tuple)) and len(entry) >= 2:
                mix_key = entry[1]
            elif isinstance(entry, dict):
                mix_key = entry.get("mix_key") or entry.get("mixKey")
            else:
                continue
            for voucher_type, line_count in REGULAR_TEMPLATE_SHAPES.get(str(mix_key), []):
                if voucher_type != "sale" or int(line_count) < min_lines:
                    continue
                key = large_sale_group_key(phase, segment_name, line_count)
                row = groups.setdefault(key, {"phase": key[0], "segment": key[1], "line_count": key[2], "scheduled": 0})
                row["scheduled"] += 1
    return [groups[key] for key in sorted(groups)]


def missing_large_metric_tags(row):
    phase = row.get("phase")
    segment = row.get("segment")
    # Archived ADR 0008 summaries identify their core groups by phase and line
    # count. Reconciliation still requires events in that same phase segment.
    if phase in CORE_PHASES and segment in ("", phase) and "basket_class" not in row["tags"]:
        return []

    missing = []
    if not phase:
        missing.append("phase")
    if not segment:
        missing.append("segment")
    if row.get("basket_class") != "large":
        missing.append("basket_class")
    return missing


def large_basket_latency_gate(name, events, summary, metric_name, threshold_ms):
    starts = background_posting.large_sale_start_events(events, LARGE_BASKET_MIN_LINES)
    metric_rows = background_posting.large_basket_metric_rows(summary, metric_name, LARGE_BASKET_MIN_LINES)
    coverage_rows = background_posting.large_sale_latency_coverage(events, LARGE_BASKET_MIN_LINES)
    scheduled_rows = scheduled_large_sale_groups(events, LARGE_BASKET_MIN_LINES)

    def event_key(event):
        return large_sale_group_key(event.get("phase"), event.get("segment") or event.get("phase"), event.get("line_count"))

    def metric_key(row):
        return large_sale_group_key(row.get("phase"), (row.get("tags") or {}).get("segment") or row.get("phase"), row.get("line_count"))

    coverage_by_key = {large_sale_group_key(row["phase"], row.get("segment"), row["line_count"]): row for row in coverage_rows}
    metric_by_key = {}
    scheduled_by_key = {large_sale_group_key(row["phase"], row.get("segment"), row["line_count"]): row for row in scheduled_rows}
    start_keys = {event_key(event) for event in starts.values()}

    line_counts = sorted(
        {int(start.get("line_count") or 0) for start in starts.values()}
        | {row["line_count"] for row in metric_rows}
        | {row["line_count"] for row in coverage_rows}
        | {row["line_count"] for row in scheduled_rows}
    )
    metrics_by_class = defaultdict(list)
    for row in metric_rows:
        metrics_by_class[row["phase"], row["line_count"]].append(row)

    failures = []
    parts = []
    for phase in CORE_PHASES:
        for line_count in line_counts or [None]:
            basket = f"{line_count}-lines" if line_count else "large"
            for row in metrics_by_class.get((phase, line_count), [{}]):
                segment = row.get("segment") or phase
                group = f"{phase}/{segment}/sale/{basket}"
                count = row.get("count", 0)
                p95 = row.get("p95")
                parts.append(f"{group}: {fmt_ms(p95)} (n={count:g})")
                if not math.isfinite(count) or count < 1 or not background_posting.valid_nonnegative_number(p95) or p95 > threshold_ms:
                    failures.append(group)

    coverage_failures = []
    for metric_row in metric_rows:
        missing_tags = missing_large_metric_tags(metric_row)
        if missing_tags:
            coverage_failures.append(f"{metric_row.get('key', metric_name)}: missing required tags {', '.join(missing_tags)}")
        group_key = metric_key(metric_row)
        if group_key in metric_by_key:
            coverage_failures.append(f"{metric_row['key']}: duplicate large-sale metric group")
        metric_by_key[group_key] = metric_row
    metric_kind = "acceptance" if metric_name == "acceptance_latency" else "confirmation"
    empty_coverage = {"accepted": 0, "acceptance_valid": 0, "acceptance_missing": [], "posted": 0, "confirmation_valid": 0, "confirmation_missing": []}
    all_keys = sorted(set(coverage_by_key) | set(metric_by_key) | set(scheduled_by_key) | start_keys)
    for key in all_keys:
        phase, segment, line_count = key
        coverage = coverage_by_key.get(key, empty_coverage)
        metric_row = metric_by_key.get(key, {"count": 0})
        metric_count = metric_row.get("count", 0)
        event_present = key in coverage_by_key or key in start_keys
        group = f"{phase}/{segment}/sale/{line_count}-lines"
        if metric_count and not event_present:
            coverage_failures.append(f"{group}: {metric_name} has {metric_count} samples without events")
        if key in scheduled_by_key and not event_present:
            coverage_failures.append(f"{group}: plan-expected large-sale group has no events")
        if not event_present:
            continue
        if metric_kind == "acceptance":
            expected = coverage["accepted"]
            valid = coverage["acceptance_valid"]
            missing_ids = coverage["acceptance_missing"]
        else:
            expected = coverage["posted"]
            valid = coverage["confirmation_valid"]
            missing_ids = coverage["confirmation_missing"]
        if valid != expected:
            coverage_failures.append(
                f"{group}: {expected - valid} of {expected} {metric_kind} events lack a measured latency"
                + (f" (first ids: {', '.join(missing_ids[:3])})" if missing_ids else "")
            )
        if metric_count != expected:
            coverage_failures.append(f"{group}: {metric_name} sample count {metric_count}, expected {expected} sale events")

    failures.extend(coverage_failures)
    return Gate(
        name,
        "PASS" if not failures else "FAIL",
        "; ".join(parts),
        f"p95 <= {threshold_ms:.0f} ms for each large-basket segment and class in baseline/margin/recovery; every accepted/posted sale must contribute exactly one sample",
        "failed groups: " + "; ".join(failures) if failures else "",
    )

def background_terminal_correlation_gate(events, verification=None, require_ledger=False):
    result = background_posting.correlate_background_sales(events, verification=verification, require_ledger=require_ledger, min_lines=LARGE_BASKET_MIN_LINES)
    accepted = result["counts"].get("accepted", 0)
    defects = list(result["defects"])
    if not accepted:
        defects.append({"kind": "acceptance_missing", "detail": "no large-sale acceptance events observed"})
    status = "PASS" if accepted and not defects else "FAIL"
    counts = result["counts"]
    observed = (
        f"accepted={accepted}, terminal={counts.get('terminal_events', 0)}, "
        f"posted={counts.get('terminal_posted', 0)}, failed={counts.get('terminal_failed', 0)}, "
        f"needs_review={counts.get('terminal_needs_review', 0)}, unresolved={counts.get('unresolved', 0)}"
    )
    detail = "; ".join(f"{d.get('kind')}:{d.get('client_voucher_id','')}" for d in defects[:8])
    return Gate(
        "Background posting terminal correlation",
        status,
        observed,
        "every accepted large sale reaches exactly one terminal state with matching confirmation/receipt/ledger identity",
        detail,
    )


def background_queue_gate(events):
    report = background_posting.queue_report(events, events.get("config") if isinstance(events, dict) else None, LARGE_BASKET_MIN_LINES)
    if not report["accepted"]:
        return Gate("Background posting queue drain", "FAIL", "no large-sale acceptance evidence", "queue age/backlog/drain must be reported; no unresolved accepted requests")
    failures = []
    if report["unresolved"]:
        failures.append(f"unresolved accepted requests={report['unresolved']}")
    if report["drain_time_seconds"] is None:
        failures.append("drain time could not be measured from scheduled_load_start/measured events")
    if report.get("queue_age_missing", 0):
        failures.append(f"queue-age evidence missing for {report['queue_age_missing']} of {report['accepted']} accepted large sales")
    elif report["max_queue_age_seconds"] is None:
        failures.append("queue-age evidence missing")
    observed = (
        f"max queue age={report['max_queue_age_seconds'] if report['max_queue_age_seconds'] is not None else 'no data'}s, "
        f"backlog peak={report['backlog_peak']}, slope={report['backlog_slope_per_minute']:.3f}/min, "
        f"drain after load={report['drain_time_seconds'] if report['drain_time_seconds'] is not None else 'no data'}s"
    )
    return Gate(
        "Background posting queue drain",
        "PASS" if not failures else "FAIL",
        observed,
        "report queue age/backlog slope/drain; every accepted request terminal within measured window plus drain",
        "; ".join(failures),
    )


def background_evidence_gates(events, summary, verification=None, require_ledger=False):
    if events["config"].get("steady_target_rate") or events["config"].get("background_sale_min_lines") == 0:
        accepted = successful_events(events, "sale_accepted")
        return [Gate("Synchronous voucher posting", "FAIL" if accepted else "PASS",
                     f"{len(accepted)} asynchronous acceptances", "all vouchers use synchronous posting")]
    return [
        large_basket_latency_gate("Large-basket acceptance p95", events, summary, "acceptance_latency", LARGE_ACCEPTANCE_P95_MS),
        large_basket_latency_gate("Large-basket confirmation p95", events, summary, "confirmation_latency", LARGE_CONFIRMATION_P95_MS),
        background_terminal_correlation_gate(events, verification=verification, require_ledger=require_ledger),
        background_queue_gate(events),
    ]


def discovery_gate(events):
    discoveries = successful_events(events, "cashier_discovery")
    if discoveries and any(event.get("passed") for event in discoveries):
        return Gate("Real cashier-only discovery", "PASS", "login + counter search", "must pass before mutation")
    if discoveries:
        return Gate("Real cashier-only discovery", "FAIL", "probe failed", "must pass before mutation")
    return Gate("Real cashier-only discovery", "NO DATA", "no event", "must pass before mutation")


def shape_key(voucher_type, line_count):
    return (str(voucher_type), int(line_count))


REGULAR_TEMPLATE_SHAPES = {
    "sale_small": [("sale", 10)],
    "sale_medium": [("sale", 50)],
    "sale_large": [("sale", 200)],
    "transfer": [("transfer", 50)],
    "purchase_cycle": [("purchase_receipt", 50), ("purchase_invoice", 50)],
}


def integer_stream_bounds(segment, kind, base_per_minute):
    configured = (segment.get("arrival_bounds") or {}).get(kind) or {}
    duration = float(segment.get("duration_seconds") or 0)
    scale_num, scale_den = scale_ratio(segment)
    nominal = (duration / 60.0) * base_per_minute * scale_num / scale_den
    minimum = max(1, math.ceil(nominal - 1e-9))
    endpoint_aligned = abs(nominal - round(nominal)) < 1e-9
    maximum = minimum + (1 if endpoint_aligned else 0)
    failures = []
    for key, expected in (("minimum", minimum), ("maximum", maximum)):
        if configured.get(key) != expected:
            failures.append(f"{kind}.{key}={configured.get(key)}, expected {expected}")
    configured_nominal = configured.get("nominal")
    if not isinstance(configured_nominal, (int, float)) or abs(float(configured_nominal) - nominal) > 1e-9:
        failures.append(f"{kind}.nominal={configured.get('nominal')}, expected {nominal:g}")
    if configured.get("endpoint_aligned") is not endpoint_aligned:
        failures.append(f"{kind}.endpoint_aligned={configured.get('endpoint_aligned')}, expected {endpoint_aligned}")
    return {"minimum": minimum, "maximum": maximum, "nominal": nominal, "endpoint_aligned": endpoint_aligned, "failures": failures}


def counter_add_shape(counter, voucher_type, line_count, count=1):
    counter[shape_key(voucher_type, line_count)] += count


def scheduled_arrival_matrix(segment, regular_iterations, contention_iterations):
    template = segment.get("voucher_template") or []
    contention_template = segment.get("contention_template") or []
    if not template or not contention_template:
        raise ValueError("missing voucher_template or contention_template in seasonal config")
    scale_den = int(segment.get("scale_den") or 0)
    if scale_den <= 0:
        raise ValueError("missing positive scale_den in seasonal config")
    matrix = defaultdict(Counter)
    template_length = len(template)
    for iteration in range(regular_iterations):
        entry = template[iteration % template_length]
        entry_minute, mix_key = template_entry_parts(entry)
        minute = int(entry_minute) + (iteration // template_length) * scale_den
        shapes = REGULAR_TEMPLATE_SHAPES.get(mix_key)
        if not shapes:
            raise ValueError(f"unknown voucher template mix key {mix_key}")
        for voucher_type, line_count in shapes:
            counter_add_shape(matrix[minute], voucher_type, line_count)
    contention_length = len(contention_template)
    for iteration in range(contention_iterations):
        entry = contention_template[iteration % contention_length]
        minute = int(entry.get("minute")) + (iteration // contention_length) * scale_den
        counter_add_shape(matrix[minute], "sale", 10, 6)
        counter_add_shape(matrix[minute], "transfer", 50, 1)
    return matrix


def observed_arrival_matrix(events, segment_name):
    matrix = defaultdict(Counter)
    duplicate_ids = Counter()
    starts = 0
    for event in events["events"]:
        if event.get("event") != "voucher_start" or event.get("segment") != segment_name:
            continue
        starts += 1
        client_id = str(event.get("client_voucher_id") or "")
        if client_id:
            duplicate_ids[client_id] += 1
        try:
            minute = int(event.get("minute"))
            voucher_type = str(event.get("type") or "")
            line_count = int(event.get("line_count") or 0)
        except (TypeError, ValueError):
            minute = "invalid"
            voucher_type = "invalid"
            line_count = 0
        counter_add_shape(matrix[minute], voucher_type, line_count)
    duplicates = sorted(client_id for client_id, count in duplicate_ids.items() if count > 1)
    return matrix, starts, duplicates


def matrix_shape_totals(matrix):
    totals = Counter()
    for counter in matrix.values():
        totals.update(counter)
    return totals


def sorted_minutes(matrix):
    def key(value):
        return (0, value) if isinstance(value, int) else (1, 0)
    return sorted(matrix, key=key)


def matrix_differences(expected, observed, limit=8):
    differences = []
    for minute in sorted_minutes(set(expected) | set(observed)):
        expected_counter = expected.get(minute, Counter())
        observed_counter = observed.get(minute, Counter())
        for shape in sorted(set(expected_counter) | set(observed_counter)):
            expected_count = expected_counter.get(shape, 0)
            observed_count = observed_counter.get(shape, 0)
            if expected_count != observed_count:
                differences.append(
                    f"minute {minute} {shape[0]}x{shape[1]}: started {observed_count}, integer schedule {expected_count}"
                )
                if len(differences) >= limit:
                    return differences
    return differences




def template_entry_parts(entry):
    if isinstance(entry, (list, tuple)) and len(entry) >= 2:
        return entry[0], str(entry[1] or "")
    if isinstance(entry, dict):
        return entry.get("minute"), str(entry.get("mix_key") or "")
    return None, ""

def validate_template_structure(segment):
    template = segment.get("voucher_template") or []
    contention_template = segment.get("contention_template") or []
    failures = []
    scale_num, scale_den = scale_ratio(segment)
    if len(template) != 88 * scale_num:
        failures.append(f"voucher_template length {len(template)}, expected {88 * scale_num}")
    if len(contention_template) != scale_num:
        failures.append(f"contention_template length {len(contention_template)}, expected {scale_num}")
    expected_mix = {
        "sale_small": 54,
        "sale_medium": 16,
        "sale_large": 4,
        "transfer": 9,
        "purchase_cycle": 5,
    }
    by_minute = defaultdict(Counter)
    for position, entry in enumerate(template):
        minute, mix_key = template_entry_parts(entry)
        if mix_key not in expected_mix or not isinstance(minute, int) or minute < 0 or minute >= scale_den:
            failures.append(f"voucher_template[{position}] has invalid mix/minute")
            continue
        by_minute[minute][mix_key] += 1
    cumulative = Counter()
    cumulative_rows = 0
    for minute in range(scale_den):
        for mix_key in expected_mix:
            cumulative[mix_key] += by_minute[minute].get(mix_key, 0)
        cumulative_rows += sum(by_minute[minute].values())
        step = minute + 1
        expected_row_cumulative = (88 * scale_num * step) // scale_den
        if cumulative_rows != expected_row_cumulative:
            failures.append(
                f"voucher_template cumulative regular iterations through minute {minute}: "
                f"{cumulative_rows}, expected {expected_row_cumulative}"
            )
        for mix_key, per_minute in expected_mix.items():
            numerator = per_minute * scale_num * step
            lower = numerator // scale_den
            upper = -(-numerator // scale_den)
            observed = cumulative[mix_key]
            if observed < lower or observed > upper:
                failures.append(
                    f"voucher_template cumulative minute {minute} {mix_key}: {observed}, "
                    f"outside integer bounds {lower}..{upper}"
                )
    contention_counts = Counter(int(entry.get("minute")) for entry in contention_template if isinstance(entry.get("minute"), int))
    for minute in range(scale_den):
        expected = allocated_count(1, minute, scale_num, scale_den)
        if contention_counts.get(minute, 0) != expected:
            failures.append(f"contention_template minute {minute}: {contention_counts.get(minute, 0)}, expected {expected}")
    return failures

def match_integer_arrival_schedule(events, segment):
    name = str(segment.get("name") or "")
    regular = integer_stream_bounds(segment, "regular_iterations", 88)
    contention = integer_stream_bounds(segment, "contention_iterations", 1)
    config_failures = regular["failures"] + contention["failures"]
    observed, started_count, duplicates = observed_arrival_matrix(events, name)
    config_failures += validate_template_structure(segment)
    steady_target = events["config"].get("steady_target_rate")
    if steady_target:
        schedule = segment.get("steady_schedule") or {}
        regular["maximum"] = regular["minimum"]
        contention["maximum"] = contention["minimum"]
        if schedule.get("regularIterations") != regular["minimum"] or schedule.get("contentionIterations") != contention["minimum"]:
            config_failures.append("steady schedule does not match the exact stream iteration counts")
    result = {
        "segment": name,
        "started": started_count,
        "duplicates": duplicates,
        "config_failures": config_failures,
        "matched": None,
        "differences": [],
        "total_range": None,
        "type_range": {},
    }
    if config_failures:
        result["differences"] = config_failures
        return result
    candidates = []
    try:
        for regular_count in range(regular["minimum"], regular["maximum"] + 1):
            for contention_count in range(contention["minimum"], contention["maximum"] + 1):
                matrix = scheduled_arrival_matrix(segment, regular_count, contention_count)
                totals = matrix_shape_totals(matrix)
                candidates.append((regular_count, contention_count, matrix, totals))
    except ValueError as exc:
        result["config_failures"] = [str(exc)]
        result["differences"] = [str(exc)]
        return result

    total_values = [sum(candidate[3].values()) for candidate in candidates]
    result["total_range"] = (min(total_values), max(total_values))
    if steady_target and result["total_range"] != (steady_target * 60, steady_target * 60):
        result["config_failures"].append("steady schedule does not match the requested voucher count")
    for voucher_shape in sorted(set(shape for candidate in candidates for shape in candidate[3])):
        values = [candidate[3].get(voucher_shape, 0) for candidate in candidates]
        result["type_range"][f"{voucher_shape[0]}x{voucher_shape[1]}"] = (min(values), max(values))

    best = None
    for regular_count, contention_count, matrix, totals in candidates:
        differences = matrix_differences(matrix, observed)
        candidate = {
            "regular_iterations": regular_count,
            "contention_iterations": contention_count,
            "totals": totals,
            "differences": differences,
        }
        if not differences and not duplicates:
            result["matched"] = candidate
            return result
        if best is None or len(differences) < len(best["differences"]):
            best = candidate
    result["differences"] = (best or {}).get("differences") or []
    if duplicates:
        result["differences"] = [f"duplicate voucher_start client id {client_id}" for client_id in duplicates[:4]] + result["differences"]
    return result


def arrival_schedule_matches(events):
    segments = events["config"].get("phases") or []
    return [match_integer_arrival_schedule(events, segment) for segment in segments]


def voucher_outcome_problems(raw_events, phases):
    phase_by_segment = {
        segment["name"]: segment["name"] if segment["name"] in CORE_PHASES else segment.get("phase")
        for segment in phases
    }
    starts = {}
    terminals = defaultdict(list)
    problems = []
    for event in raw_events:
        kind = event.get("event")
        if kind not in {"voucher_start", "voucher_complete", "voucher_reject", "voucher_unknown"}:
            continue
        client_id = event.get("client_voucher_id")
        if not isinstance(client_id, str) or not client_id.strip():
            problems.append(f"{kind} has no client voucher identity")
            continue
        if kind == "voucher_start":
            if client_id in starts:
                problems.append(f"duplicate voucher_start for {client_id}")
            starts[client_id] = event
            segment = event.get("segment")
            expected_phase = phase_by_segment.get(segment)
            if not expected_phase or event.get("phase") != expected_phase:
                problems.append(f"voucher_start {client_id} has invalid phase for segment {segment!r}")
        else:
            terminals[client_id].append(event)

    for client_id, start in starts.items():
        outcomes = terminals.get(client_id, [])
        if len(outcomes) != 1:
            problems.append(f"{client_id} has {len(outcomes)} terminal outcomes; expected exactly one")
            continue
        mismatched_fields = [
            field for field in ("phase", "segment", "type", "line_count")
            if outcomes[0].get(field) != start.get(field)
        ]
        if mismatched_fields:
            problems.append(f"terminal outcome for {client_id} disagrees with its voucher_start on {', '.join(mismatched_fields)}")
    for client_id in terminals:
        if client_id not in starts:
            problems.append(f"terminal outcome for {client_id} has no voucher_start")
    return problems


def offered_counts_gate(events, summary):
    config = events["config"]
    phases = config.get("phases") or []
    if not phases:
        return Gate("Offered/started/completed/rejected/dropped accounting", "NO DATA", "missing config", "exact bounded integer schedule required"), []
    matches = arrival_schedule_matches(events)
    rows = []
    mismatches = []
    total_started = 0
    total_minimum = 0
    total_maximum = 0
    for match in matches:
        total_started += match["started"]
        if match["total_range"]:
            total_minimum += match["total_range"][0]
            total_maximum += match["total_range"][1]
        type_parts = []
        for shape, bounds in sorted(match["type_range"].items()):
            type_parts.append(f"{shape} {bounds[0]}..{bounds[1]}")
        rows.append(
            {
                "segment": match["segment"],
                "expected": f"{match['total_range'][0]}..{match['total_range'][1]}" if match["total_range"] else "unknown",
                "expected_minimum": match["total_range"][0] if match["total_range"] else None,
                "expected_maximum": match["total_range"][1] if match["total_range"] else None,
                "started": match["started"],
                "types": ", ".join(type_parts),
            }
        )
        if match["config_failures"]:
            mismatches.append(f"{match['segment']}: invalid integer schedule config: {'; '.join(match['config_failures'][:4])}")
        elif not match["matched"]:
            mismatches.append(f"{match['segment']}: " + "; ".join((match["differences"] or ["no integer schedule candidate matched"])[:4]))
    dropped = metric_count(summary, "dropped_iterations")
    if dropped:
        mismatches.append(f"k6 reported {int(dropped)} dropped iterations; the generator must not drop offered load")
    mismatches.extend(voucher_outcome_problems(events["events"], phases))
    unknown = events.get("unknown", {})
    unaccounted = len(events["started"]) - len(events["completed"]) - len(events["rejected"]) - len(unknown)
    if unaccounted:
        mismatches.append(f"{unaccounted} started vouchers have neither completion, rejection nor unknown events")
    observed = (
        f"started {total_started}; bounded integer schedule total {total_minimum}..{total_maximum}; "
        f"completed {len(events['completed'])}; rejected {len(events['rejected'])}; unknown {len(unknown)}; "
        f"dropped_iterations {fmt_int(dropped)}; unaccounted {unaccounted}"
    )
    return Gate(
        "Offered/started/completed/rejected/dropped accounting",
        "PASS" if not mismatches else "FAIL",
        observed,
        "started events exactly match one endpoint-bounded integer schedule; one matching terminal outcome per start; dropped = 0",
        "; ".join(mismatches[:12]),
    ), rows

def contention_gate(events):
    starts = [event for event in events["events"] if event.get("event") == "voucher_start" and event.get("contention")]
    failures = []
    observed_parts = []
    for phase in core_phases(events):
        phase_events = [event for event in starts if event.get("phase") == phase]
        by_minute = defaultdict(list)
        for event in phase_events:
            by_minute[str(event.get("minute"))].append(event)
        if not by_minute:
            failures.append(f"{phase}: no contention burst")
            continue
        checked = 0
        for minute, minute_events in sorted(by_minute.items(), key=lambda item: int(item[0])):
            sales = [event for event in minute_events if event.get("type") == "sale"]
            transfers = [event for event in minute_events if event.get("type") == "transfer"]
            shops = {str(event.get("warehouse") or "") for event in sales}
            sale_hot = {str(event.get("shared_contention_item") or "") for event in sales if event.get("shared_contention_item")}
            transfer_hot = {str(event.get("shared_contention_item") or "") for event in transfers if event.get("shared_contention_item")}
            if len(shops) != 6 or len(sales) % 6:
                failures.append(f"{phase} minute {minute}: {len(sales)} contention sales across {len(shops)} shops")
            if not transfers:
                failures.append(f"{phase} minute {minute}: missing contention transfer")
            elif sale_hot != transfer_hot or not sale_hot:
                failures.append(f"{phase} minute {minute}: sale/transfer hot-item evidence mismatch")
            checked += 1
        observed_parts.append(f"{phase}: {checked} minute(s)")
    return Gate(
        "Six-shop hot-stock contention",
        "PASS" if not failures else "FAIL",
        "; ".join(observed_parts),
        "every minute has six simultaneous shop sales and one transfer sharing hot stock",
        "; ".join(failures[:8]),
    )


def retry_witness_start(event):
    if event.get("contention") or event.get("segment") != "baseline":
        return False
    try:
        minute = int(event.get("minute"))
        sequence = int(event.get("sequence"))
    except (TypeError, ValueError):
        return False
    return minute == 0 and sequence == 0 and event.get("mix_key") in {
        "sale_small", "transfer", "purchase_receipt", "purchase_invoice"
    }


def retry_identity_gate(events):
    completes = successful_events(events, "voucher_complete")
    mismatches = [
        event for event in completes
        if event.get("first_committed_voucher") and event.get("voucher_no") != event.get("first_committed_voucher")
    ]
    if mismatches:
        return Gate(
            "Lost-acknowledgement retry identity",
            "FAIL",
            f"{len(mismatches)} retry/voucher mismatch(es)",
            "sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher",
        )
    expected_types = {"sale", "transfer", "purchase_receipt", "purchase_invoice"}
    witnesses = {}
    overlaps = {
        str(event.get("client_voucher_id") or ""): event
        for event in events.get("events", [])
        if event.get("event") == "voucher_retry_overlap"
    }
    for start in events["started"].values():
        if retry_witness_start(start):
            witnesses[str(start.get("type") or "")] = start
    missing = sorted(expected_types - set(witnesses))
    failures = []
    proofs = []
    for voucher_type in sorted(expected_types & set(witnesses)):
        start = witnesses[voucher_type]
        client_id = start.get("client_voucher_id")
        completion = events["completed"].get(client_id)
        if not completion:
            failures.append(f"{voucher_type}: witness has no completion")
            continue
        overlap = overlaps.get(str(client_id)) or {}
        base_proof = (
            completion.get("lost_ack") is True
            and completion.get("retried") is True
            and completion.get("retry_confirmed") is True
            and completion.get("retry_overlap") is True
            and overlap.get("first_inflight") is True
            and int(overlap.get("concurrent_attempts") or 0) >= 2
            and bool(completion.get("first_committed_voucher"))
            and completion.get("voucher_no") == completion.get("first_committed_voucher")
        )
        if voucher_type in {"purchase_receipt", "purchase_invoice"}:
            valid = (
                base_proof
                and completion.get("recovery_attempted") is True
                and completion.get("reconciled") is True
                and completion.get("resubmitted") is False
                and int(completion.get("attempts") or 0) == 1
                and int(completion.get("recovery_reads") or 0) >= 1
                and completion.get("retry_overlap_mode") == "submit_plus_readonly_recovery_batch"
            )
            mode = "read-only recovery started while submit was in flight"
        else:
            valid = (
                base_proof
                and completion.get("resubmitted") is True
                and int(completion.get("attempts") or 0) >= 2
                and completion.get("retry_overlap_mode") == "duplicate_idempotent_submit_batch"
            )
            mode = "idempotent resubmission started while the first submit was in flight"
        if valid:
            proofs.append((voucher_type, mode))
        else:
            failures.append(f"{voucher_type}: missing valid {mode} evidence")
    if missing or failures:
        detail = []
        if missing:
            detail.append("missing witness start(s): " + ", ".join(missing))
        detail.extend(failures)
        return Gate(
            "Lost-acknowledgement retry identity",
            "FAIL",
            f"{len(proofs)}/{len(expected_types)} verified retry confirmation(s)",
            "sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher",
            "; ".join(detail[:10]),
        )
    return Gate(
        "Lost-acknowledgement retry identity",
        "PASS",
        f"{len(proofs)} verified retry confirmation(s) returned the original voucher",
        "sales/transfers resubmit idempotently in flight; purchases start read-only recovery in flight; both must return the original voucher",
    )


def correctness_gate(verification, events):
    if verification is None:
        return Gate("Independent database correctness", "NO DATA", "missing verifier JSON", "verifier must pass")
    if verification.get("passed") is True:
        if not verify_run.verification_matches_workload(verification, events):
            return Gate(
                "Independent database correctness", "FAIL", "database receipt disagrees with the k6 run",
                "verifier must pass for the exact k6 log and outcome counts",
            )
        observed = (
            f"started {verification.get('started')}; confirmed {verification.get('completed')}; unknown {verification.get('unknown', 0)}; "
            f"retried confirmations {verification.get('retried_completed')}; lost acks {verification.get('lost_ack_observed')}"
        )
        return Gate("Independent database correctness", "PASS", observed, "no lost/duplicate/ledger defects")
    defects = verification.get("defects") or []
    detail = "; ".join(f"{item.get('kind')}: {item.get('detail', '')}" for item in defects[:8])
    return Gate(
        "Independent database correctness",
        "FAIL",
        f"{len(defects)} defect(s)",
        "no lost/duplicate/ledger defects",
        detail or str(verification),
    )


def manager_core_reliability(events, endpoint_label, success_kind, reject_kind, *, require_success_each_phase=True):
    """Evaluate unexpected manager terminal failures independently of latency.

    The unit of account is a terminal manager operation in baseline/margin/recovery.
    A zero reject-rate limit is intentional: those phases have no designed manager
    admission rejection. Overload rejections are not counted here because overload
    intentionally proves cashier admission/backpressure behavior instead.
    """
    rows = []
    failures = []
    reasons = []
    for phase in core_phases(events):
        successes = [
            event for event in events["events"]
            if event.get("event") == success_kind and event.get("phase") == phase
        ]
        rejects = [
            event for event in events["events"]
            if event.get("event") == reject_kind and event.get("phase") == phase
        ]
        success_count = len(successes)
        reject_count = len(rejects)
        attempts = success_count + reject_count
        reject_rate = (reject_count / attempts) if attempts else None
        minimum = MANAGER_CORE_MIN_SUCCESSES if require_success_each_phase else (MANAGER_CORE_MIN_SUCCESSES if attempts else 0)
        if attempts:
            passed = success_count >= minimum and reject_rate <= MANAGER_CORE_REJECT_RATE_LIMIT
        else:
            passed = not require_success_each_phase
        row = {
            "endpoint": endpoint_label,
            "phase": phase,
            "attempts": attempts,
            "successes": success_count,
            "rejects": reject_count,
            "reject_rate": reject_rate,
            "minimum_successes": minimum,
            "passed": passed,
        }
        rows.append(row)
        if not passed:
            failures.append(f"{endpoint_label}/{phase}")
        reasons.extend(str(event.get("reason") or "manager operation failed") for event in rejects)
    return {"rows": rows, "failures": failures, "reasons": sorted(set(reasons))}


def merge_manager_reliability(gate, reliability):
    parts = []
    for row in reliability["rows"]:
        rate = "no attempts" if row["reject_rate"] is None else f"{row['reject_rate'] * 100:.1f}% rejects"
        parts.append(
            f"{row['phase']}: {row['successes']}/{row['attempts']} successful, {rate}"
        )
    gate.observed = (gate.observed + "; core reliability " if gate.observed else "core reliability ") + "; ".join(parts)
    gate.threshold += f"; core reject rate <= {MANAGER_CORE_REJECT_RATE_LIMIT * 100:.0f}% and >= {MANAGER_CORE_MIN_SUCCESSES} successful attempt(s) per phase"
    if reliability["failures"]:
        gate.status = "FAIL"
        detail = "manager core-phase failure criterion failed: " + ", ".join(reliability["failures"])
        if reliability["reasons"]:
            detail += "; rejection evidence: " + "; ".join(reliability["reasons"][:4])
        gate.detail = (gate.detail + "; " if gate.detail else "") + detail
    return gate


def summary_gate(events, enabled):
    if not enabled:
        return Gate("Manager warm summary p95", "SKIP", "managers disabled", "p95 < 500 ms")
    rows = []
    summaries = successful_events(events, "manager_summary")
    for phase in core_phases(events):
        for group_by in ("Warehouse", "Monthly"):
            durations = [
                event.get("duration_ms")
                for event in summaries
                if event.get("phase") == phase and event.get("group_by") == group_by and event.get("warm")
            ]
            rows.append({"phase": phase, "group": group_by, "count": len(durations), "p95": percentile(durations, 0.95)})
    gate = latency_gate("Manager warm summary p95", rows, SUMMARY_P95_MS)
    reliability = manager_core_reliability(events, "summary", "manager_summary", "manager_summary_reject")
    return merge_manager_reliability(gate, reliability)


def detail_gate(events, enabled):
    if not enabled:
        return Gate("Issue #2 detail pagination", "SKIP", "managers disabled", "pages honored; first 50 p95 < 2000 ms")
    successes = successful_events(events, "manager_detail")
    rows = []
    for phase in core_phases(events):
        durations = [
            event.get("first_50_duration_ms")
            for event in successes
            if event.get("phase") == phase and event.get("pagination_honored")
        ]
        rows.append({"phase": phase, "group": "first-50", "count": len(durations), "p95": percentile(durations, 0.95)})
    gate = latency_gate("Issue #2 detail pagination", rows, DETAIL_FIRST_ROWS_P95_MS)
    reliability = manager_core_reliability(events, "detail", "manager_detail", "manager_detail_reject")
    return merge_manager_reliability(gate, reliability)


def export_gate(events, enabled):
    if not enabled:
        return Gate("Issue #2 full-year export", "SKIP", "export disabled", "at least one verified CSV export")
    completes = successful_events(events, "export_complete")
    all_rejects = successful_events(events, "export_reject")
    rejects = [event for event in all_rejects if event.get("phase") in CORE_PHASES]
    # Export cycles are long-running and can straddle a short recovery phase, so
    # the per-phase success floor is applied to recurrent summary/detail reads.
    # Core-phase export rejects have zero tolerance. Overload-phase terminal
    # failures are excluded here just like other manager overload failures; the
    # overload scorecard intentionally proves cashier 2x/admission-429 behavior,
    # while export acceptance still requires separate verified success evidence.
    reliability = manager_core_reliability(
        events, "export", "export_complete", "export_reject", require_success_each_phase=False
    )
    if rejects or reliability["failures"]:
        reasons = sorted({str(event.get("reason") or "export failed") for event in rejects})
        core_parts = [
            f"{row['phase']}: {row['successes']}/{row['attempts']} successful"
            for row in reliability["rows"] if row["attempts"]
        ]
        return Gate(
            "Issue #2 full-year export",
            "FAIL",
            f"{len(rejects)} rejection(s)" + ("; core attempts " + "; ".join(core_parts) if core_parts else ""),
            "zero export rejections and at least one verified CSV export",
            "; ".join(reasons[:4]),
        )
    valid = [
        event for event in completes
        if int(event.get("row_count") or 0) > 0
        and int(event.get("body_bytes") or 0) > 0
        and isinstance(event.get("sha256"), str)
        and len(event.get("sha256")) == 64
    ]
    if valid:
        latest = valid[-1]
        return Gate(
            "Issue #2 full-year export",
            "PASS",
            f"{len(valid)} verified export(s); latest rows={latest.get('row_count')} bytes={latest.get('body_bytes')} sha256={str(latest.get('sha256') or '')[:16]}",
            "at least one verified non-empty CSV export with a body hash",
        )
    if completes:
        return Gate(
            "Issue #2 full-year export",
            "FAIL",
            f"{len(completes)} completion event(s) lacked positive row/byte evidence or a 64-hex body hash",
            "at least one verified non-empty CSV export with a body hash",
        )
    return Gate("Issue #2 full-year export", "NO DATA", "no export events", "at least one verified non-empty CSV export with a body hash")


def overload_failure_gate(events):
    rejects = [
        event
        for event in events["events"]
        if event.get("phase") == "overload" and event.get("event") in {"voucher_reject", "voucher_unknown", "search_reject"}
    ]
    slow = []
    for event in events["events"]:
        if event.get("phase") != "overload":
            continue
        if event.get("event") == "voucher_complete":
            large_sale = event.get("type") == "sale" and int(event.get("line_count") or 0) >= LARGE_BASKET_MIN_LINES
            threshold = LARGE_CONFIRMATION_P95_MS if large_sale else SUBMIT_P95_MS
            if float(event.get("duration_ms") or 0) >= threshold:
                slow.append(event)
        if event.get("event") == "search_complete" and float(event.get("duration_ms") or 0) >= SEARCH_P95_MS:
            slow.append(event)
    if rejects or slow:
        return Gate(
            "Overload failure induced",
            "PASS",
            f"{len(rejects)} rejection(s), {len(slow)} SLA breach sample(s)",
            "at least one cashier target must fail under overload",
        )
    return Gate(
        "Overload failure induced",
        "FAIL",
        "no cashier rejection or SLA breach observed",
        "at least one cashier target must fail under overload",
        "Increase overload multipliers/durations; surviving the maximum step does not prove recovery.",
    )


def recovery_gate(events):
    rejects = [
        event
        for event in events["events"]
        if event.get("phase") == "recovery" and event.get("event") in {"voucher_reject", "voucher_unknown", "search_reject"}
    ]
    rows = []
    completes = [
        event
        for event in events["events"]
        if event.get("event") == "voucher_complete"
        and event.get("phase") == "recovery"
        and not (event.get("type") == "sale" and int(event.get("line_count") or 0) >= LARGE_BASKET_MIN_LINES)
    ]
    searches = [event for event in events["events"] if event.get("event") == "search_complete" and event.get("phase") == "recovery"]
    rows.append({"phase": "recovery", "group": "vouchers", "count": len(completes), "p95": percentile([e.get("duration_ms") for e in completes], 0.95)})
    rows.append({"phase": "recovery", "group": "searches", "count": len(searches), "p95": percentile([e.get("duration_ms") for e in searches], 0.95)})
    bad_latency = any(row["p95"] is None or row["p95"] >= (SUBMIT_P95_MS if row["group"] == "vouchers" else SEARCH_P95_MS) for row in rows)
    if rejects or bad_latency:
        return Gate(
            "Recovery within 2 minutes",
            "FAIL",
            f"{len(rejects)} rejection(s); voucher p95 {fmt_ms(rows[0]['p95'])}; search p95 {fmt_ms(rows[1]['p95'])}",
            "no restart and core SLAs recovered within 2 minutes",
        )
    return Gate(
        "Recovery within 2 minutes",
        "PASS",
        f"voucher p95 {fmt_ms(rows[0]['p95'])} (n={rows[0]['count']}); search p95 {fmt_ms(rows[1]['p95'])} (n={rows[1]['count']})",
        "no restart and core SLAs recovered within 2 minutes",
    )


def memory_gates(memory):
    if not memory.row_count:
        detail = memory.error or "No container statistics rows were parsed."
        return [
            Gate("Container OOM/restart evidence", "NO DATA", "no stats", "0 OOM kills, 0 restarts", detail),
        ]
    missing_oom = sorted(entry.name for entry in memory.containers.values() if entry.oom_evidence_missing or entry.docker_evidence_missing)
    missing_restart = sorted(entry.name for entry in memory.containers.values() if entry.restart_evidence_missing)
    restarts = max((base.observed_restarts(entry) for entry in memory.containers.values()), default=0.0)
    docker_killed = sorted(entry.name for entry in memory.containers.values() if entry.docker_oom_killed)
    if missing_oom or missing_restart:
        return [
            Gate(
                "Container OOM/restart evidence",
                "FAIL",
                "missing telemetry",
                "0 OOM kills, 0 restarts",
                "missing OOM telemetry: " + ", ".join(missing_oom) + "; missing restart telemetry: " + ", ".join(missing_restart),
            )
        ]
    failed = memory.total_oom_kills > 0 or docker_killed or restarts > 0
    return [
        Gate(
            "Container OOM/restart evidence",
            "FAIL" if failed else "PASS",
            f"oom={memory.total_oom_kills:.0f}, docker_oom={len(docker_killed)}, restarts={restarts:.0f}",
            "0 OOM kills, 0 restarts",
        )
    ]



def normalize_events(events):
    """Accept either a raw event list or the indexed mapping returned by parse_events."""
    if isinstance(events, dict) and isinstance(events.get("events"), list):
        return events
    if not isinstance(events, list):
        raise TypeError("events must be a list of seasonal events or verify_run.parse_events() output")
    indexed = {"events": events, "started": {}, "completed": {}, "rejected": {}, "unknown": {}, "config": {}}
    for event in events:
        if not isinstance(event, dict):
            continue
        client_id = str(event.get("client_voucher_id") or "")
        kind = event.get("event")
        if kind == "config" and isinstance(event.get("config"), dict):
            indexed["config"] = event["config"]
        elif kind == "voucher_start" and client_id:
            indexed["started"][client_id] = event
        elif kind == "voucher_complete" and client_id:
            indexed["completed"][client_id] = event
        elif kind == "voucher_reject" and client_id:
            indexed["rejected"][client_id] = event
        elif kind == "voucher_unknown" and client_id:
            indexed["unknown"][client_id] = event
    return indexed


def allocated_count(per_minute, minute, scale_num, scale_den):
    local_minute = int(minute) % int(scale_den)
    end = ((local_minute + 1) * per_minute * scale_num) // scale_den
    start = (local_minute * per_minute * scale_num) // scale_den
    return end - start


def scale_ratio(segment):
    num = segment.get("scale_num")
    den = segment.get("scale_den")
    if isinstance(num, int) and isinstance(den, int) and num > 0 and den > 0:
        return num, den
    scale = float(segment.get("scale") or 1)
    den = 1000000
    num = round(scale * den)
    divisor = math.gcd(num, den)
    return num // divisor, den // divisor


def per_minute_mix_gate(events):
    segments = events["config"].get("phases") or []
    if not segments:
        return Gate(
            "Approved per-minute voucher mix",
            "NO DATA",
            "missing phase config",
            "exact endpoint-bounded integer schedule each logical minute",
        )
    matches = arrival_schedule_matches(events)
    failures = []
    observed_parts = []
    for match in matches:
        if match["config_failures"]:
            failures.append(f"{match['segment']}: {'; '.join(match['config_failures'][:4])}")
            continue
        if not match["matched"]:
            failures.append(f"{match['segment']}: " + "; ".join((match["differences"] or ["no integer schedule candidate matched"])[:4]))
            continue
        matched = match["matched"]
        observed_parts.append(
            f"{match['segment']}: regular={matched['regular_iterations']}, contention={matched['contention_iterations']}"
        )
    return Gate(
        "Approved per-minute voucher mix",
        "PASS" if not failures else "FAIL",
        "; ".join(observed_parts),
        "each logical minute exactly matches one endpoint-bounded integer schedule candidate",
        "; ".join(failures[:12]),
    )


def time_unit_minutes(value):
    text = str(value or "")
    if text.endswith("ms"):
        return float(text[:-2]) / 60000.0
    if text.endswith("s"):
        return float(text[:-1]) / 60.0
    if text.endswith("m"):
        return float(text[:-1])
    if text.endswith("h"):
        return float(text[:-1]) * 60.0
    return float(text) / 60.0


def rate_per_minute(rate):
    if not isinstance(rate, dict):
        return None
    try:
        return float(rate.get("rate")) / time_unit_minutes(rate.get("timeUnit"))
    except (TypeError, ValueError, ZeroDivisionError):
        return None


def approved_margin_rate_gate(events):
    config = events["config"]
    segments = config.get("phases") or []
    if not segments:
        return Gate("Approved margin/recovery offered rates", "NO DATA", "missing phase config", "baseline/recovery 1x; margin 1.25x; overload >1x")
    failures = []
    observed = []
    configured_rate = config.get("regular_vouchers_per_minute", 88)
    try:
        base_scale = Fraction(str(configured_rate)) / Fraction(88, 1)
    except (ValueError, ZeroDivisionError):
        base_scale = Fraction(1, 1)
    if base_scale <= 0:
        base_scale = Fraction(1, 1)
    expected_scales = {"baseline": base_scale, "margin": base_scale * Fraction(5, 4), "recovery": base_scale}
    for segment in segments:
        name = str(segment.get("name") or "")
        phase = str(segment.get("phase") or name)
        num, den = scale_ratio(segment)
        scale = num / den
        actual_ratio = Fraction(num, den)
        if phase in expected_scales and actual_ratio != expected_scales[phase]:
            expected_ratio = expected_scales[phase]
            failures.append(f"{name}: scale {num}/{den}, expected {expected_ratio.numerator}/{expected_ratio.denominator}")
        if phase == "overload" and actual_ratio <= base_scale:
            failures.append(f"{name}: overload scale {scale:g} is not above baseline")
        rates = {
            "regular": rate_per_minute(segment.get("regular_rate")),
            "contention": rate_per_minute(segment.get("contention_rate")),
            "search": rate_per_minute(segment.get("search_rate")),
        }
        expected = {"regular": 88.0 * scale, "contention": 1.0 * scale, "search": 80.0 * scale}
        for key, expected_rate in expected.items():
            if rates[key] is None or abs(rates[key] - expected_rate) > 1e-9:
                failures.append(f"{name}: {key} rate {rates[key]}/min, expected {expected_rate:g}/min")
        if int(segment.get("template_iterations_per_block") or 0) != 88 * num:
            failures.append(f"{name}: template block {segment.get('template_iterations_per_block')}, expected {88 * num}")
        observed.append(
            f"{name}: {scale:g}x regular={rates['regular'] if rates['regular'] is not None else 'missing'}/min "
            f"contention={rates['contention'] if rates['contention'] is not None else 'missing'}/min"
        )
    if str(config.get("profile") or "") == "acceptance":
        expected_durations = {"baseline": 3600, "margin": 900, "recovery": 120}
        for segment in segments:
            phase = str(segment.get("phase") or "")
            if phase in expected_durations and int(segment.get("duration_seconds") or 0) != expected_durations[phase]:
                failures.append(
                    f"{segment.get('name')}: duration {segment.get('duration_seconds')}s, expected {expected_durations[phase]}s"
                )
    return Gate(
        "Approved margin/recovery offered rates",
        "PASS" if not failures else "FAIL",
        "; ".join(observed),
        f"baseline/recovery {configured_rate}/min, margin 1.25x baseline, overload above baseline",
        "; ".join(failures[:10]),
    )

CASHIER_REQUIRED_GATE_NAMES = frozenset({
    "Real cashier-only discovery",
    "Authorized exact distinct actor users",
    "Offered/started/completed/rejected/dropped accounting",
    "Approved per-minute voucher mix",
    "Approved margin/recovery offered rates",
    "Cashier submit-to-confirmation p95",
    "Cashier scheduled-to-confirmation p95",
    "Steady backlog",
    "Steady arrival lattice",
    "Synchronous voucher posting",
    "Large-basket acceptance p95",
    "Large-basket confirmation p95",
    "Background posting terminal correlation",
    "Background posting queue drain",
    "Six-shop hot-stock contention",
    "Cashier search p95",
    "Independent database correctness",
    "Lost-acknowledgement retry identity",
    "Baseline/margin/recovery workflow completion",
    "Overload failure induced",
    "Recovery within 2 minutes",
    "Container OOM/restart evidence",
})


def actor_separation_gate(events):
    actors = events["config"].get("actors") or {}
    managers_enabled = bool(events["config"].get("managers_enabled", True))
    required = ["cashier"] + (["summary_warehouse", "summary_monthly", "detail_reader", "export_requester"] if managers_enabled else [])
    failures = []
    for key in required:
        actor = actors.get(key)
        if not isinstance(actor, dict) or not actor.get("user") or not actor.get("authorization"):
            failures.append(f"missing explicit authorized actor {key}")
    users = [str(actors[key].get("user") or "") for key in required if isinstance(actors.get(key), dict)]
    normalized = [user.casefold() for user in users]
    if len(set(normalized)) != len(normalized):
        failures.append("actor users are not exact distinct users")
    if "administrator" in normalized:
        failures.append("Administrator is not an authorized seasonal role user")
    cashier_user = str((actors.get("cashier") or {}).get("user") or "")
    cashier_events = [
        event for event in events["events"]
        if event.get("event") in {"voucher_start", "voucher_complete", "voucher_reject", "voucher_unknown", "search_complete", "search_reject"}
    ]
    cashier_actor_users = {str(event.get("actor_user") or "") for event in cashier_events}
    if cashier_events and ("" in cashier_actor_users or cashier_actor_users != {cashier_user}):
        failures.append(f"cashier load events use actor users {sorted(cashier_actor_users)}, expected exactly {cashier_user}")
    for event in events["events"]:
        kind = event.get("event")
        if kind == "manager_summary":
            expected_keys = {"summary_warehouse" if event.get("group_by") == "Warehouse" else "summary_monthly"}
        else:
            expected_keys = {
                "manager_detail": {"detail_reader"},
                "export_complete": {"export_requester"},
            }.get(kind)
        if not expected_keys:
            continue
        actor_key = str(event.get("actor") or "")
        configured = str((actors.get(actor_key) or {}).get("user") or "")
        if actor_key not in expected_keys or not configured or str(event.get("actor_user") or "") != configured:
            failures.append(f"{event.get('event')} actor evidence {actor_key}/{event.get('actor_user')} does not match the configured authorized user")
    observed = "; ".join(f"{key}={actors.get(key, {}).get('user', 'missing')}" for key in required) or "no actors"
    return Gate(
        "Authorized exact distinct actor users",
        "PASS" if not failures else "FAIL",
        observed,
        "cashier, two summary readers, detail reader and export requester are distinct non-administrator users",
        "; ".join(failures),
    )


def report_window_gate(events):
    windows = events["config"].get("report_windows") or {}
    failures = []
    for scope in ("year_to_date", "full_year"):
        window = windows.get(scope)
        if not isinstance(window, dict) or not window.get("from_date") or not window.get("to_date") or window.get("scope") != scope:
            failures.append(f"missing explicit {scope} window")
    if not failures:
        full = windows["full_year"]
        try:
            from datetime import date
            start = date.fromisoformat(full["from_date"])
            end = date.fromisoformat(full["to_date"])
            if (end - start).days < 364:
                failures.append("full-year export window spans fewer than 365 inclusive dates")
        except (TypeError, ValueError):
            failures.append("full-year export window is not ISO YYYY-MM-DD")
    if not failures:
        expected_by_event = {
            "manager_summary": "year_to_date",
            "manager_detail": "year_to_date",
            "export_complete": "full_year",
        }
        for event in events["events"]:
            scope = expected_by_event.get(event.get("event"))
            if not scope:
                continue
            expected = windows[scope]
            actual = (event.get("window_scope"), event.get("window_from_date"), event.get("window_to_date"))
            wanted = (scope, expected["from_date"], expected["to_date"])
            if actual != wanted:
                failures.append(f"{event.get('event')} window evidence {actual} does not match explicit {wanted}")
    observed = "; ".join(
        f"{scope}={windows.get(scope, {}).get('from_date', '?')}..{windows.get(scope, {}).get('to_date', '?')}"
        for scope in ("year_to_date", "full_year")
    )
    return Gate(
        "Explicit YTD and full-year windows",
        "PASS" if not failures else "FAIL",
        observed,
        "manager events must declare year_to_date; export events must declare a >=365-date full_year window",
        "; ".join(failures),
    )


def workflow_completion_gate(events):
    failures = []
    for phase in core_phases(events):
        rejects = [
            event for event in events["events"]
            if event.get("phase") == phase and event.get("event") in {"voucher_reject", "search_reject"}
        ]
        unknown = [
            event for event in events["events"]
            if event.get("phase") == phase and event.get("event") == "voucher_unknown"
        ]
        if rejects or unknown:
            failures.append(f"{phase}: {len(rejects)} cashier rejection(s), {len(unknown)} unknown voucher(s)")
    purchase_pairs = 0
    missing_invoice = 0
    for client_id, start in events["started"].items():
        if start.get("type") != "purchase_receipt":
            continue
        purchase_pairs += 1
        expected_invoice = client_id.replace("-purchase_receipt-", "-purchase_invoice-")
        if expected_invoice not in events["started"]:
            missing_invoice += 1
    if missing_invoice:
        failures.append(f"{missing_invoice}/{purchase_pairs} purchase receipts have no linked invoice start")
    return Gate(
        "Baseline/margin/recovery workflow completion",
        "PASS" if not failures else "FAIL",
        f"{purchase_pairs} purchase receipt/invoice pair(s) started",
        "no core-phase rejection/unknown; every receipt workflow starts its linked invoice",
        "; ".join(failures[:8]),
    )


def overload_recovery_gates(events):
    if events["config"].get("steady_target_rate"):
        return []
    return [overload_failure_gate(events), recovery_gate(events)]


def steady_arrival_gates(events, *, shared_hour=False):
    if not events["config"].get("steady_target_rate"):
        return []
    name = "Steady arrival lattice"
    threshold = "every voucher follows the native 60-minute schedule and completes within its observed run"
    try:
        count = check_steady_arrivals(events["config"], events["events"], REGULAR_TEMPLATE_SHAPES,
                                      shared_hour=shared_hour)
    except (ValueError, TypeError, KeyError, AttributeError, OverflowError) as exc:
        return [Gate(name, "FAIL", str(exc), threshold)]
    return [Gate(name, "PASS", f"{count} voucher starts matched", threshold)]


def steady_schedule_gates(events, *, adr0006_large_sale_amendment=False):
    if not events["config"].get("steady_target_rate"):
        return []
    completed = events["completed"]
    starts = events["started"]
    scheduled = []
    finished = []
    overdue_at = []
    overdue_finished = []
    invalid_timing = 0
    for client_id, start in starts.items():
        stamp = start.get("scheduled_at_ms")
        completion = completed.get(client_id) or {}
        end = background_posting.event_time(completion)
        delay = completion.get("scheduled_to_confirmation_ms")
        # The k6 producer uses an integer Date.now() for the completion instant
        # and may retain fractional milliseconds for the open-loop schedule.
        finished_at = round(end.timestamp() * 1000) if end is not None else None
        if (
            not background_posting.valid_nonnegative_number(stamp)
            or finished_at is None or finished_at < stamp
            or not background_posting.valid_nonnegative_number(delay)
            or delay != finished_at - stamp
        ):
            invalid_timing += 1
            continue
        scheduled.append(stamp)
        finished.append(finished_at)
        deadline = stamp + SUBMIT_P95_MS
        if finished_at > deadline:
            overdue_at.append(deadline)
            overdue_finished.append(finished_at)
    latency = voucher_latency_gate(events, scheduled=True, adr0006_large_sale_amendment=adr0006_large_sale_amendment)
    name = "Steady backlog"
    threshold = "each scheduled voucher confirms; no sustained backlog growth"
    if not scheduled or invalid_timing:
        observed = f"{invalid_timing} started voucher(s) have missing or inconsistent schedule and confirmation timing"
        return [latency, Gate(name, "FAIL", observed, threshold)]
    scheduled.sort()
    finished.sort()
    overdue_at.sort()
    overdue_finished.sort()
    t0 = scheduled[0]
    backlog = []
    overdue = []
    for minutes in range(5, 61, 5):
        boundary = t0 + minutes * 60000
        backlog.append(bisect_left(scheduled, boundary) - bisect_left(finished, boundary))
        overdue.append(bisect_left(overdue_at, boundary) - bisect_left(overdue_finished, boundary))
    unbroken_growth_at_end = all(later > earlier for earlier, later in zip(backlog[-4:], backlog[-3:]))
    changes = [later - earlier for earlier, later in zip(overdue, overdue[1:])]
    # Requests still within their latency budget are normal in-flight work.
    # Count sustained buildup of overdue work anywhere in the hour.
    growing = unbroken_growth_at_end or any(
        min(window) >= 0 and sum(change > 0 for change in window) >= 2
        for window in (changes[i:i + 3] for i in range(len(changes) - 2))
    )
    drain = max(0.0, (finished[-1] - t0 - 3600000) / 1000)
    observed = f"backlog every five minutes: {backlog}; overdue: {overdue}; drain after the hour: {drain:.3f}s"
    return [latency, Gate(name, "FAIL" if growing else "PASS", observed, threshold)]


def collect_manager_outputs(events):
    """Return hash-only manager evidence in load order for external trusted replay comparison."""
    indexed = normalize_events(events)
    outputs = []
    for index, event in enumerate(indexed["events"]):
        kind = event.get("event")
        output = None
        if kind == "manager_summary" and event.get("result_sha256"):
            output = {
                "output_type": "ordered_financial_summary",
                "sha256": event.get("result_sha256"),
                "hash_input": "sha256(canonical_json([columns,result])); object keys sorted recursively, row/column order preserved, max 15 fractional digits",
            }
        elif kind == "manager_detail" and event.get("first_page_sha256"):
            output = {
                "output_type": "invoice_detail_first_page",
                "sha256": event.get("first_page_sha256"),
                "hash_input": "sha256(canonical_json([columns,result])); object keys sorted recursively, max 15 fractional digits, first ordered page only",
            }
        elif kind == "export_complete" and event.get("sha256"):
            output = {
                "output_type": "full_year_export_body",
                "sha256": event.get("sha256"),
                "hash_input": "sha256(raw CSV response body bytes decoded as text)",
            }
        if output:
            output.update(
                {
                    "event_index": index,
                    "observation_id": event.get("observation_id"),
                    "event": kind,
                    "phase": event.get("phase"),
                    "segment": event.get("segment"),
                    "group_by": event.get("group_by"),
                    "actor": event.get("actor"),
                    "actor_user": event.get("actor_user"),
                    "hash_algorithm": event.get("hash_algorithm") or "sha256",
                    "hash_canonicalization": event.get("hash_canonicalization"),
                    "window": {
                        "scope": event.get("window_scope"),
                        "from_date": event.get("window_from_date"),
                        "to_date": event.get("window_to_date"),
                    },
                }
            )
            outputs.append(output)
    return outputs


def comparable_manager_output_gate(events, enabled):
    if not enabled:
        return Gate("Comparable manager output hashes", "SKIP", "managers disabled", "summary/detail/export hashes required")
    outputs = collect_manager_outputs(events)
    required = {
        "ordered_financial_summary/Warehouse": any(o["output_type"] == "ordered_financial_summary" and o.get("group_by") == "Warehouse" for o in outputs),
        "ordered_financial_summary/Monthly": any(o["output_type"] == "ordered_financial_summary" and o.get("group_by") == "Monthly" for o in outputs),
        "invoice_detail_first_page": any(o["output_type"] == "invoice_detail_first_page" for o in outputs),
        "full_year_export_body": any(o["output_type"] == "full_year_export_body" for o in outputs),
    }
    missing = [name for name, present in required.items() if not present]
    bad_hash = [o["observation_id"] for o in outputs if not isinstance(o.get("sha256"), str) or len(o["sha256"]) != 64]
    status = "PASS" if not missing and not bad_hash and outputs else "FAIL"
    return Gate(
        "Comparable manager output hashes",
        status,
        f"{len(outputs)} hash-only observation(s)",
        "Warehouse/Monthly ordered summaries, first detail page and export body hashes present",
        ("missing: " + ", ".join(missing) if missing else "") + ("; invalid hash observations" if bad_hash else ""),
    )



def public_arrival_schedule(events):
    """Machine-readable integer-arrival interpretation for the protected driver."""
    rows = []
    for match in arrival_schedule_matches(events):
        matched = match.get("matched")
        rows.append(
            {
                "segment": match["segment"],
                "started": match["started"],
                "matched": bool(matched),
                "regular_iterations": matched.get("regular_iterations") if matched else None,
                "contention_iterations": matched.get("contention_iterations") if matched else None,
                "bounded_total_range": list(match["total_range"]) if match.get("total_range") else None,
                "bounded_type_ranges": {
                    shape: list(bounds) for shape, bounds in sorted((match.get("type_range") or {}).items())
                },
                "shape_totals": {
                    f"{shape[0]}x{shape[1]}": count
                    for shape, count in sorted((matched.get("totals") or {}).items())
                } if matched else {},
                "config_failures": match.get("config_failures") or [],
                "differences": (match.get("differences") or [])[:12],
            }
        )
    return rows

def validate_large_sale_amendment(config, requested, cashier_only):
    if config.get("adr0006_large_sale_amendment", False) is not requested or (
        requested and (
            config.get("steady_target_rate") not in (100, 125)
            or cashier_only
            or config.get("managers_enabled") is not True
        )
    ):
        raise ValueError("ADR 0006 large-sale amendment must be explicitly selected for a steady hour with managers")


def evaluate_events(events, k6_summary, *, cashier_only=False, adr0006_large_sale_amendment=False):
    """Evaluate seasonal load evidence without requiring any production endpoint.

    ``events`` may be a raw list of KHITMEE_SEASONAL_EVENT payloads or the indexed
    mapping returned by ``verify_run.parse_events``. The result is JSON-serializable.
    It is a workload-evidence verdict, not a substitute for database/machine attestation.
    """
    indexed = normalize_events(events)
    summary = k6_summary or {}
    config = indexed["config"]
    validate_large_sale_amendment(config, adr0006_large_sale_amendment, cashier_only)
    managers_enabled = bool(config.get("managers_enabled", True)) and not cashier_only
    export_enabled = managers_enabled and bool(config.get("export_enabled", True))

    gates = [
        discovery_gate(indexed),
        actor_separation_gate(indexed),
        report_window_gate(indexed),
    ]
    counts_gate, count_rows = offered_counts_gate(indexed, summary)
    gates.extend(
        [
            counts_gate,
            per_minute_mix_gate(indexed),
            approved_margin_rate_gate(indexed),
            voucher_latency_gate(indexed, adr0006_large_sale_amendment=adr0006_large_sale_amendment),
            *background_evidence_gates(indexed, summary),
            contention_gate(indexed),
        ]
    )
    searches = successful_events(indexed, "search_complete")
    search_rows = []
    for phase in core_phases(indexed):
        durations = [event.get("duration_ms") for event in searches if event.get("phase") == phase]
        search_rows.append({"phase": phase, "group": "all", "count": len(durations), "p95": percentile(durations, 0.95)})
    gates.extend(
        [
            latency_gate("Cashier search p95", search_rows, SEARCH_P95_MS),
            retry_identity_gate(indexed),
            workflow_completion_gate(indexed),
            *steady_arrival_gates(indexed),
            *steady_schedule_gates(indexed, adr0006_large_sale_amendment=adr0006_large_sale_amendment),
            *overload_recovery_gates(indexed),
            summary_gate(indexed, managers_enabled),
            detail_gate(indexed, managers_enabled),
            export_gate(indexed, export_enabled),
            comparable_manager_output_gate(indexed, managers_enabled),
        ]
    )

    def status_of(names):
        relevant = [gate for gate in gates if gate.name in names]
        return "NO-GO" if any(gate.status in {"FAIL", "NO DATA"} for gate in relevant) else "GO"

    cashier_status = status_of(CASHIER_REQUIRED_GATE_NAMES)
    summary_status = summary_gate(indexed, managers_enabled).status
    detail_status = detail_gate(indexed, managers_enabled).status
    export_status = export_gate(indexed, export_enabled).status
    feature_statuses = {
        "cashier qualification": cashier_status,
        "manager summary": "SKIP" if summary_status == "SKIP" else ("GO" if summary_status == "PASS" else "NO-GO"),
        "issue #2 detail pagination": "SKIP" if detail_status == "SKIP" else ("GO" if detail_status == "PASS" else "NO-GO"),
        "issue #2 full-year export": "SKIP" if export_status == "SKIP" else ("GO" if export_status == "PASS" else "NO-GO"),
    }
    pass_statuses = {"PASS"} if not cashier_only else {"PASS", "SKIP"}
    verdict = "GO" if all(gate.status in pass_statuses for gate in gates) else "NO-GO"
    return {
        "passed": verdict == "GO",
        "verdict": verdict,
        "scope": "cashier-only" if cashier_only else "standalone seasonal workload",
        "gates": [vars(gate) for gate in gates],
        "feature_statuses": feature_statuses,
        "offered_work": count_rows,
        "offered_totals": {
            "minimum": sum(row["expected_minimum"] or 0 for row in count_rows),
            "maximum": sum(row["expected_maximum"] or 0 for row in count_rows),
        },
        "arrival_schedule": public_arrival_schedule(indexed),
        "manager_outputs": collect_manager_outputs(indexed),
        "report_windows": config.get("report_windows") or {},
        "actors": config.get("actors") or {},
        "notes": [
            "This callable uses only k6 events and the k6 summary; it does not replace direct database, machine-size, or trusted-replay attestation.",
            "manager_outputs are hash-only and intentionally omit customer row values.",
        ],
    }


def login_lifecycle(events):
    rows = events.get("events") or []
    begins = [event for event in rows if event.get("event") == "auth_login_begin"]
    ends = [event for event in rows if event.get("event") == "auth_login_end"]
    login_http = [event["login_http_ms"] for event in ends if event.get("login_http_ms") is not None]
    bootstrap = [event["bootstrap_ms"] for event in ends if event.get("bootstrap_ms") is not None]
    total = [sum(values) for values in zip(
        [event.get("login_http_ms") or 0 for event in ends],
        [event.get("bootstrap_ms") or 0 for event in ends],
    )]
    return {
        "begin_count": len(begins),
        "end_count": len(ends),
        "failed_or_incomplete_count": max(0, len(begins) - len(ends)),
        "login_http_ms": {"total": sum(login_http), "p50": percentile(login_http, 0.50), "p95": percentile(login_http, 0.95)},
        "bootstrap_ms": {"total": sum(bootstrap), "p50": percentile(bootstrap, 0.50), "p95": percentile(bootstrap, 0.95)},
        "combined_ms": {"total": sum(total), "p50": percentile(total, 0.50), "p95": percentile(total, 0.95)},
        "session_lifecycle": "one authenticated SID/CSRF pair per active k6 VU actor; cached across iterations until that client is reinitialized or login fails",
    }


def render_attribution(lines, attribution):
    if not attribution:
        return lines
    lines.extend([
        "",
        "## Request attribution: nginx to Gunicorn",
        "",
        "`estimated dispatch/entry` is nginx upstream response time minus Gunicorn service duration. It includes proxy dispatch/transport and worker admission wait; it is not a true nginx upstream_queue_time.",
        "",
    ])
    if attribution.get("collection_passed") is False:
        lines.extend([
            "**COLLECTION FAILED:** " + "; ".join(attribution.get("collection_problems") or ["attribution collection incomplete"]),
            "",
        ])
    lines.extend([
        "| Endpoint class | Requests | Joined | nginx response p50/p95 ms | Gunicorn service p50/p95 ms | Est. dispatch/entry p50/p95 ms |",
        "|---|---:|---:|---:|---:|---:|",
    ])
    classes = attribution.get("endpoint_classes") or {}
    for endpoint_class in ("cashier_submit", "cashier_status", "search", "login/bootstrap", "manager_summary", "manager_detail", "manager_export", "unclassified"):
        row = classes.get(endpoint_class)
        if not row:
            continue
        def pair(name):
            values = row.get(name) or {}
            return f"{fmt_ms(values.get('p50'))} / {fmt_ms(values.get('p95'))}"
        lines.append(
            f"| {endpoint_class} | {row.get('count', 0)} | {row.get('joined_count', 0)} | "
            f"{pair('upstream_response_ms')} | {pair('gunicorn_service_ms')} | {pair('estimated_dispatch_to_entry_ms')} |"
        )
    lines.extend([
        "",
        "Attribution join counts: "
        f"nginx={attribution.get('nginx_rows', 0)}, gunicorn={attribution.get('gunicorn_rows', 0)}, "
        f"joined={attribution.get('joined_rows', 0)}, nginx-only={attribution.get('unjoined_nginx_rows', 0)}.",
    ])
    redis_cache = attribution.get("redis_cache_commandstats_delta") or []
    redis_queue = attribution.get("redis_queue_commandstats_delta") or []
    if redis_cache or redis_queue:
        lines.extend(["", "### Redis command deltas", "", "| Redis | Command | Calls | Total ms | Avg ms |", "|---|---|---:|---:|---:|"])
        for label, rows in (("cache", redis_cache[:8]), ("queue", redis_queue[:8])):
            for row in rows:
                lines.append(f"| {label} | {row.get('command')} | {row.get('calls', 0)} | {row.get('total_ms', 0):.1f} | {row.get('avg_ms', 0):.3f} |")
    locks = attribution.get("db_innodb_row_locks_delta") or {}
    lines.extend([
        "",
        "### InnoDB row-lock deltas",
        "",
        "```json",
        json.dumps(locks, indent=2, sort_keys=True),
        "```",
    ])
    return lines

def render_markdown(run_label, gates, count_rows, feature_statuses, verification, memory=None, attribution=None, login=None):
    lines = [
        f"# Seasonal acceptance scorecard: {run_label}",
        "",
        "## Feature qualification",
        "",
        "| Feature | Status |",
        "|---|---|",
    ]
    for name, status in feature_statuses.items():
        lines.append(f"| {name} | {status} |")
    lines.extend(["", "## Gates", "", "| Gate | Status | Observed | Threshold | Detail |", "|---|---|---|---|---|"])
    for gate in gates:
        detail = str(gate.detail or "").replace("|", "\\|").replace("\n", " ")
        observed = str(gate.observed).replace("|", "\\|")
        lines.append(f"| {gate.name} | {gate.status} | {observed} | {gate.threshold} | {detail} |")
    if count_rows:
        lines.extend(["", "## Offered voucher mix by segment", "", "| Segment | Started / offered | Type breakdown |", "|---|---|---|"])
        for row in count_rows:
            lines.append(f"| {row['segment']} | {row['started']} / {row['expected']} | {row['types']} |")
    if memory is not None and memory.row_count:
        lines.extend(["", "## Container memory, OOM and restart evidence", "", "| Container | Peak cgroup MiB | Limit MiB | OOM kills | OOM events | Restarts | Docker OOM |", "|---|---:|---:|---:|---:|---:|---|"])
        for entry in sorted(memory.containers.values(), key=lambda item: item.name):
            restarts = base.observed_restarts(entry)
            lines.append("| {} | {} | {} | {} | {} | {} | {} |".format(
                str(entry.name).replace("|", "\\|"),
                "no data" if entry.peak_cgroup_bytes is None else f"{entry.peak_cgroup_bytes / 1024**2:.1f}",
                "no data" if entry.memory_limit_bytes is None else f"{entry.memory_limit_bytes / 1024**2:.1f}",
                int(entry.peak_oom_kills),
                "no data" if entry.peak_cgroup_oom_events is None else int(entry.peak_cgroup_oom_events),
                int(restarts),
                "yes" if entry.docker_oom_killed else "no",
            ))
    if login:
        lines.extend([
            "", "## Login/session lifecycle", "",
            f"login begins: {login['begin_count']}; login completions: {login['end_count']}; failed/incomplete: {login['failed_or_incomplete_count']}",
            f"login HTTP cost total/p50/p95: {login['login_http_ms']['total']:.1f} ms / {fmt_ms(login['login_http_ms']['p50'])} / {fmt_ms(login['login_http_ms']['p95'])}",
            f"Desk bootstrap cost total/p50/p95: {login['bootstrap_ms']['total']:.1f} ms / {fmt_ms(login['bootstrap_ms']['p50'])} / {fmt_ms(login['bootstrap_ms']['p95'])}",
            f"combined login+bootstrap total/p50/p95: {login['combined_ms']['total']:.1f} ms / {fmt_ms(login['combined_ms']['p50'])} / {fmt_ms(login['combined_ms']['p95'])}",
            f"session lifecycle: {login['session_lifecycle']}",
        ])
    lines = render_attribution(lines, attribution)
    if verification:
        lines.extend(["", "## Independent verifier", "", "```json", json.dumps({k: verification.get(k) for k in ("passed", "run_prefix", "started", "completed", "rejected", "unknown", "retried_completed", "reconciled_completed", "lost_ack_observed", "by_type")}, indent=2, sort_keys=True), "```"])
    lines.append("")
    return "\n".join(lines)


def evaluate(args, *, shared_hour=False):
    events = verify_run.parse_events(args.k6_log)
    summary = load_json(args.k6_summary, required=True)
    verification = load_json(args.verification) if args.verification else None
    attribution = load_json(args.attribution) if args.attribution else None
    memory = base.analyze_memory(args.stats_csv)
    config = events["config"]
    amendment = getattr(args, "adr0006_large_sale_amendment", False)
    validate_large_sale_amendment(config, amendment, args.cashier_only)
    managers_enabled = bool(config.get("managers_enabled", True)) and not args.cashier_only
    export_enabled = managers_enabled and bool(config.get("export_enabled", True))

    gates = [discovery_gate(events), actor_separation_gate(events), report_window_gate(events)]
    counts_gate, count_rows = offered_counts_gate(events, summary)
    gates.append(counts_gate)
    gates.append(per_minute_mix_gate(events))
    gates.append(approved_margin_rate_gate(events))
    gates.append(voucher_latency_gate(events, adr0006_large_sale_amendment=amendment))
    gates.extend(background_evidence_gates(events, summary, verification=verification, require_ledger=True))
    gates.append(contention_gate(events))
    searches = successful_events(events, "search_complete")
    search_rows = []
    for phase in core_phases(events):
        durations = [event.get("duration_ms") for event in searches if event.get("phase") == phase]
        search_rows.append({"phase": phase, "group": "all", "count": len(durations), "p95": percentile(durations, 0.95)})
    gates.append(latency_gate("Cashier search p95", search_rows, SEARCH_P95_MS))
    gates.append(correctness_gate(verification, events))
    gates.append(retry_identity_gate(events))
    gates.append(workflow_completion_gate(events))
    gates.extend(steady_arrival_gates(events, shared_hour=shared_hour))
    gates.extend(steady_schedule_gates(events, adr0006_large_sale_amendment=amendment))
    gates.extend(overload_recovery_gates(events))
    gates.extend(memory_gates(memory))
    gates.append(summary_gate(events, managers_enabled))
    gates.append(detail_gate(events, managers_enabled))
    gates.append(export_gate(events, export_enabled))
    gates.append(comparable_manager_output_gate(events, managers_enabled))

    def status_of(names):
        relevant = [gate for gate in gates if gate.name in names]
        if any(gate.status in {"FAIL", "NO DATA"} for gate in relevant):
            return "NO-GO"
        return "GO"

    cashier_status = status_of(CASHIER_REQUIRED_GATE_NAMES)
    summary_status = summary_gate(events, managers_enabled).status
    detail_status = detail_gate(events, managers_enabled).status
    export_status = export_gate(events, export_enabled).status
    feature_statuses = {
        "cashier qualification": cashier_status,
        "manager summary": "SKIP" if summary_status == "SKIP" else ("GO" if summary_status == "PASS" else "NO-GO"),
        "issue #2 detail pagination": "SKIP" if detail_status == "SKIP" else ("GO" if detail_status == "PASS" else "NO-GO"),
        "issue #2 full-year export": "SKIP" if export_status == "SKIP" else ("GO" if export_status == "PASS" else "NO-GO"),
    }
    cashier_only = bool(args.cashier_only)
    if cashier_only:
        feature_statuses["overall seasonal qualification"] = "NOT RUN (cashier-only mode; manager gates intentionally skipped)"
        verdict = cashier_status
        feature_statuses["cashier-only verdict"] = verdict
    else:
        verdict = "GO" if all(gate.status == "PASS" for gate in gates) else "NO-GO"
        feature_statuses["standalone workload verdict"] = verdict
        feature_statuses["2 GiB seasonal qualification"] = "Recorded by the protected supervisor after its guest and oracle checks"
    markdown = render_markdown(args.run_label, gates, count_rows, feature_statuses, verification, memory, attribution=attribution, login=login_lifecycle(events))
    return verdict, markdown


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--k6-summary", required=True)
    parser.add_argument("--k6-log", required=True)
    parser.add_argument("--stats-csv", required=True)
    parser.add_argument("--verification")
    parser.add_argument("--attribution")
    parser.add_argument("--output", required=True)
    parser.add_argument("--run-label", default="seasonal")
    parser.add_argument("--cashier-only", action="store_true")
    parser.add_argument("--adr0006-large-sale-amendment", action="store_true")
    args = parser.parse_args(argv)
    try:
        verdict, markdown = evaluate(args)
    except Exception as exc:
        verdict = "NO-GO"
        markdown = f"# Seasonal acceptance scorecard: {args.run_label}\n\nNO-GO: scorecard evaluation failed closed: {exc}\n"
    Path(args.output).write_text(markdown, encoding="utf-8")
    print(markdown)
    return 0 if verdict == "GO" else 1


if __name__ == "__main__":
    sys.exit(main())
