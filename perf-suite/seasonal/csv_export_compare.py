#!/usr/bin/env python3
"""Issue-28 CSV export comparison rules.

Rule: headers and column counts are exact; detail rows are an order-insensitive
multiset; total rows compare numerically at currency precision.  Detail-cell
text is not normalized away, so this does not weaken identity, quantity, rate or
non-total comparisons.
"""

import argparse
from collections import Counter
import csv
from dataclasses import dataclass
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP
import hashlib
import io
from itertools import islice
import json
from pathlib import Path

COMPARISON_MODE = "headers exact; detail rows order-insensitive multiset; final Total rows at currency precision"


def parse_csv_text(text):
    return list(csv.reader(io.StringIO(text, newline="")))


def first_nonempty(row):
    for cell in row:
        value = str(cell or "").strip()
        if value:
            return value
    return ""


def is_total_row(row, is_final=None):
    """Return whether a CSV row is the report's structural aggregate row.

    The stock profit export writes exactly one aggregate row: the final data row
    whose first column is the exact marker ``Total``.  Text such as ``Total
    Care`` is a legitimate detail label and must remain in the exact detail-row
    multiset.  ``is_final`` is optional for small in-memory callers; the
    comparison paths below always supply it.
    """
    label = str(row[0] if row else "").strip()
    if label != "Total":
        return False
    return True if is_final is None else bool(is_final)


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


@dataclass
class CsvScan:
    header: list | None
    data_rows: int
    malformed_row_indexes: list
    details: Counter
    totals: list


def scan_csv(handle, currency_precision, expected_width=None):
    """Parse one logical record at a time, retaining exact detail row counts."""
    reader = csv.reader(handle)
    header = next(reader, None)
    width = len(header or []) if expected_width is None else expected_width
    malformed = [0] if header is not None and len(header) != width else []
    details = Counter()
    totals = []
    current = next(reader, None)
    data_rows = 0
    while current is not None:
        data_rows += 1
        following = next(reader, None)
        if len(current) != width and len(malformed) < 20:
            malformed.append(data_rows)
        if is_total_row(current, following is None):
            totals.append(list(canonical_total_row(current, currency_precision)))
        else:
            # Use one string per distinct row while preserving exact field
            # boundaries, embedded newlines, and all detail cell text.
            details[json.dumps(current, ensure_ascii=False, separators=(",", ":"))] += 1
        current = following
    return CsvScan(header, data_rows, malformed, details, totals)


def file_identity(path, data_rows):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(block)
        return {
            "sha256": digest.hexdigest(),
            "bytes": handle.tell(),
            "data_rows": data_rows,
        }


def compare_scans(stock, candidate, currency_precision):
    mismatches = []
    for side, scan in (("expected", stock), ("actual", candidate)):
        if scan.header is None:
            mismatches.append({"kind": f"{side}_empty", "detail": f"{side} CSV has no rows"})
    if mismatches:
        return result(False, mismatches, 0, 0, currency_precision)

    if stock.header != candidate.header:
        mismatches.append({"kind": "header_mismatch", "expected": stock.header, "actual": candidate.header})
    for side, scan in (("expected", stock), ("actual", candidate)):
        if scan.malformed_row_indexes:
            mismatches.append({
                "kind": "column_count_mismatch", "side": side,
                "row_indexes": scan.malformed_row_indexes, "expected_columns": len(stock.header),
            })
    for kind, left, right in (
        ("detail_rows_missing", stock.details, candidate.details),
        ("detail_rows_extra", candidate.details, stock.details),
    ):
        diff = left - right
        if diff:
            mismatches.append({
                "kind": kind, "rows": [json.loads(row) for row in islice(diff, 20)], "count": diff.total(),
            })
    if stock.totals != candidate.totals:
        mismatches.append({"kind": "total_row_mismatch", "expected": stock.totals, "actual": candidate.totals})

    return result(
        not mismatches, mismatches, stock.details.total(), len(stock.totals), currency_precision,
    )


def compare_csv_text(expected_text, actual_text, currency_precision=2):
    stock = scan_csv(io.StringIO(expected_text, newline=""), currency_precision)
    candidate = scan_csv(io.StringIO(actual_text, newline=""), currency_precision, len(stock.header or []))
    return compare_scans(stock, candidate, currency_precision)


def compare_csv_files(stock_path, candidate_path, filters, currency_precision=2):
    with stock_path.open(encoding="utf-8", newline="") as handle:
        stock = scan_csv(handle, currency_precision)
    with candidate_path.open(encoding="utf-8", newline="") as handle:
        candidate = scan_csv(handle, currency_precision, len(stock.header or []))
    stock_file = file_identity(stock_path, stock.data_rows)
    candidate_file = file_identity(candidate_path, candidate.data_rows)
    header_exact = bool(stock.header) and candidate.header == stock.header
    row_count_exact = stock.data_rows > 0 and candidate.data_rows == stock.data_rows
    comparison = compare_scans(stock, candidate, currency_precision)
    passed = comparison["passed"] and header_exact and row_count_exact and len(stock.totals) == 1
    return {
        "schema_version": "original-export-csv-verification-v1",
        "passed": passed,
        "filters": filters,
        "expected_csv": stock_file,
        "actual_csv": candidate_file,
        "header_exact": header_exact,
        "row_count_exact": row_count_exact,
        "exact_bytes": stock_file == candidate_file,
        "logical_comparison": comparison,
    }


def result(passed, mismatches, detail_count, total_count, precision):
    return {
        "passed": bool(passed),
        "comparison_mode": COMPARISON_MODE,
        "currency_precision": int(precision),
        "detail_rows_compared": int(detail_count),
        "total_rows_compared": int(total_count),
        "mismatches": mismatches,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description="Compare a fresh stock Gross Profit CSV with the measured export.")
    parser.add_argument("--stock", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--stock-filters", type=Path, required=True, help="JSON filters captured by the stock report runner")
    parser.add_argument("--output", type=Path, required=True, help="Path for csv-export-verification.json")
    args = parser.parse_args(argv)
    if args.stock.samefile(args.candidate):
        parser.error("stock and candidate must be independent CSV files")
    filters = json.loads(args.stock_filters.read_text(encoding="utf-8"))
    if (
        not isinstance(filters, dict)
        or filters.get("group_by") != "Invoice"
        or not all(filters.get(key) for key in ("company", "from_date", "to_date"))
    ):
        parser.error("stock filters must identify the company, date range and Invoice grouping")
    receipt = compare_csv_files(args.stock, args.candidate, filters)
    args.output.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    return 0 if receipt["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
