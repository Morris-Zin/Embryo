#!/usr/bin/env python3
"""Issue-28 CSV export comparison rules.

Rule: headers and column counts are exact; detail rows are an order-insensitive
multiset; total rows compare numerically at currency precision.  Detail-cell
text is not normalized away, so this does not weaken identity, quantity, rate or
non-total comparisons.
"""

import csv
from collections import Counter
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP
import io

COMPARISON_MODE = "headers exact; detail rows order-insensitive multiset; totals at currency precision"


def parse_csv_text(text):
    return list(csv.reader(io.StringIO(text, newline="")))


def first_nonempty(row):
    for cell in row:
        value = str(cell or "").strip()
        if value:
            return value
    return ""


def is_total_row(row):
    label = first_nonempty(row).lower()
    return label == "total" or label.startswith("total ") or label.startswith("grand total")


def decimal_at_precision(value, precision):
    text = str(value or "").strip().replace(",", "")
    if not text:
        return None
    try:
        number = Decimal(text)
    except InvalidOperation:
        return None
    quantum = Decimal(1).scaleb(-int(precision))
    return format(number.quantize(quantum, rounding=ROUND_HALF_UP), "f")


def canonical_total_row(row, precision):
    canonical = []
    for cell in row:
        numeric = decimal_at_precision(cell, precision)
        canonical.append(numeric if numeric is not None else str(cell or ""))
    return tuple(canonical)


def compare_csv_text(expected_text, actual_text, currency_precision=2):
    expected_rows = parse_csv_text(expected_text)
    actual_rows = parse_csv_text(actual_text)
    mismatches = []

    if not expected_rows:
        mismatches.append({"kind": "expected_empty", "detail": "expected CSV has no rows"})
    if not actual_rows:
        mismatches.append({"kind": "actual_empty", "detail": "actual CSV has no rows"})
    if mismatches:
        return result(False, mismatches, 0, 0, currency_precision)

    expected_header = expected_rows[0]
    actual_header = actual_rows[0]
    if actual_header != expected_header:
        mismatches.append({"kind": "header_mismatch", "expected": expected_header, "actual": actual_header})

    expected_width = len(expected_header)
    for side, rows in (("expected", expected_rows), ("actual", actual_rows)):
        bad = [index for index, row in enumerate(rows) if len(row) != expected_width]
        if bad:
            mismatches.append({"kind": "column_count_mismatch", "side": side, "row_indexes": bad[:20], "expected_columns": expected_width})

    expected_body = expected_rows[1:]
    actual_body = actual_rows[1:]
    expected_details = [row for row in expected_body if not is_total_row(row)]
    actual_details = [row for row in actual_body if not is_total_row(row)]
    expected_detail_counter = Counter(tuple(row) for row in expected_details)
    actual_detail_counter = Counter(tuple(row) for row in actual_details)
    missing = expected_detail_counter - actual_detail_counter
    extra = actual_detail_counter - expected_detail_counter
    if missing:
        mismatches.append({"kind": "detail_rows_missing", "rows": [list(row) for row, _count in missing.items()][:20], "count": sum(missing.values())})
    if extra:
        mismatches.append({"kind": "detail_rows_extra", "rows": [list(row) for row, _count in extra.items()][:20], "count": sum(extra.values())})

    expected_totals = [canonical_total_row(row, currency_precision) for row in expected_body if is_total_row(row)]
    actual_totals = [canonical_total_row(row, currency_precision) for row in actual_body if is_total_row(row)]
    if actual_totals != expected_totals:
        mismatches.append({"kind": "total_row_mismatch", "expected": [list(row) for row in expected_totals], "actual": [list(row) for row in actual_totals]})

    return result(not mismatches, mismatches, len(expected_details), len(expected_totals), currency_precision)


def result(passed, mismatches, detail_count, total_count, precision):
    return {
        "passed": bool(passed),
        "comparison_mode": COMPARISON_MODE,
        "currency_precision": int(precision),
        "detail_rows_compared": int(detail_count),
        "total_rows_compared": int(total_count),
        "mismatches": mismatches,
    }
