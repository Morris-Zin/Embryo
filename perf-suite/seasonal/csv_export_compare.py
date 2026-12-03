#!/usr/bin/env python3
"""Issue-28 CSV export comparison rules.

Rule: headers and column counts are exact; detail rows are an order-insensitive
multiset; total rows compare numerically at currency precision.  Detail-cell
text is not normalized away, so this does not weaken identity, quantity, rate or
non-total comparisons.
"""

import argparse
from collections import Counter
from contextlib import closing
import csv
from dataclasses import dataclass
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP
import hashlib
import io
from itertools import islice
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory

COMPARISON_MODE = "headers exact; detail rows order-insensitive multiset; final Total rows at currency precision"
# The pinned stock report's effective precision is recorded in stock_oracle_reference.py.
PINNED_EXPORT_CURRENCY_PRECISION = 3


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
    totals: list
    file_identity: dict | None = None


class HashingReader(io.RawIOBase):
    """Hash the exact bytes delivered to the CSV decoder."""

    def __init__(self, raw):
        super().__init__()
        self.raw = raw
        self.digest = hashlib.sha256()
        self.byte_count = 0

    def readable(self):
        return True

    def readinto(self, buffer):
        count = self.raw.readinto(buffer)
        self.digest.update(memoryview(buffer)[:count])
        self.byte_count += count
        return count


def scan_csv(handle, currency_precision, add_detail, expected_width=None, *, skip_detail_keys=False):
    """Parse one logical record at a time and send exact detail keys to the caller."""
    reader = csv.reader(handle)
    header = next(reader, None)
    width = len(header or []) if expected_width is None else expected_width
    malformed = [0] if header is not None and len(header) != width else []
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
        elif not skip_detail_keys:
            # Use one string per distinct row while preserving exact field
            # boundaries, embedded newlines, and all detail cell text.
            add_detail(json.dumps(current, ensure_ascii=False, separators=(",", ":")))
        current = following
    return CsvScan(header, data_rows, malformed, totals)


def scan_csv_file(path, currency_precision, add_detail, expected_width=None):
    with path.open("rb", buffering=0) as raw:
        reader = HashingReader(raw)
        with io.TextIOWrapper(io.BufferedReader(reader), encoding="utf-8", newline="") as handle:
            scan = scan_csv(handle, currency_precision, add_detail, expected_width)
        scan.file_identity = {
            "sha256": reader.digest.hexdigest(),
            "bytes": reader.byte_count,
            "data_rows": scan.data_rows,
        }
        return scan


def compare_scans(stock, candidate, detail_mismatches, currency_precision):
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
    mismatches.extend(detail_mismatches)
    if stock.totals != candidate.totals:
        mismatches.append({"kind": "total_row_mismatch", "expected": stock.totals, "actual": candidate.totals})

    return result(
        not mismatches, mismatches, stock.data_rows - len(stock.totals), len(stock.totals), currency_precision,
    )


def compare_csv_text(expected_text, actual_text, currency_precision=2):
    if (
        type(expected_text) is str
        and type(actual_text) is str
        and type(currency_precision) is int
        and expected_text == actual_text
    ):
        stock = scan_csv(
            io.StringIO(expected_text, newline=""),
            currency_precision,
            None,
            skip_detail_keys=True,
        )
        candidate = CsvScan(
            stock.header, stock.data_rows, stock.malformed_row_indexes.copy(), stock.totals,
        )
        return compare_scans(stock, candidate, [], currency_precision)

    stock_details, candidate_details = Counter(), Counter()
    stock = scan_csv(
        io.StringIO(expected_text, newline=""), currency_precision, lambda row: stock_details.update((row,)),
    )
    candidate = scan_csv(
        io.StringIO(actual_text, newline=""), currency_precision,
        lambda row: candidate_details.update((row,)), len(stock.header or []),
    )
    detail_mismatches = []
    for kind, diff in (
        ("detail_rows_missing", stock_details - candidate_details),
        ("detail_rows_extra", candidate_details - stock_details),
    ):
        if diff:
            detail_mismatches.append({
                "kind": kind, "rows": [json.loads(row) for row in islice(diff, 20)], "count": diff.total(),
            })
    return compare_scans(stock, candidate, detail_mismatches, currency_precision)


def compare_file_rows(database, stock_path, candidate_path, currency_precision):
    # Full-year exports contain over a million distinct rows. Store the exact
    # signed counts on disk so comparison also fits on the qualification guest.
    database.execute("PRAGMA cache_size = -16384")
    database.execute("PRAGMA journal_mode = OFF")
    database.execute("CREATE TABLE details (row TEXT PRIMARY KEY, delta INTEGER NOT NULL) WITHOUT ROWID")
    upsert = (
        "INSERT INTO details VALUES (?, ?) "
        "ON CONFLICT(row) DO UPDATE SET delta = delta + excluded.delta"
    )
    stock = scan_csv_file(stock_path, currency_precision, lambda row: database.execute(upsert, (row, 1)))
    candidate = scan_csv_file(
        candidate_path, currency_precision, lambda row: database.execute(upsert, (row, -1)), len(stock.header or []),
    )
    detail_mismatches = []
    for kind, predicate in (("detail_rows_missing", "delta > 0"), ("detail_rows_extra", "delta < 0")):
        count = database.execute(f"SELECT SUM(ABS(delta)) FROM details WHERE {predicate}").fetchone()[0]
        if count:
            examples = database.execute(f"SELECT row FROM details WHERE {predicate} ORDER BY row LIMIT 20")
            detail_mismatches.append({"kind": kind, "rows": [json.loads(row) for (row,) in examples], "count": count})
    return stock, candidate, detail_mismatches


def compare_csv_files(stock_path, candidate_path, filters, currency_precision=2, *, scratch_dir=None):
    if stock_path.samefile(candidate_path):
        raise ValueError("stock and candidate must be independent CSV files")
    with TemporaryDirectory(prefix=".csv-compare-", dir=scratch_dir) as scratch:
        with closing(sqlite3.connect(Path(scratch) / "detail-counts.db")) as database:
            stock, candidate, detail_mismatches = compare_file_rows(database, stock_path, candidate_path, currency_precision)
    stock_file, candidate_file = stock.file_identity, candidate.file_identity
    header_exact = bool(stock.header) and candidate.header == stock.header
    row_count_exact = stock.data_rows > 0 and candidate.data_rows == stock.data_rows
    comparison = compare_scans(stock, candidate, detail_mismatches, currency_precision)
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
    parser.add_argument("--stock-filters", type=Path, required=True, help="JSON filters and actor captured by the stock report runner")
    parser.add_argument("--output", type=Path, required=True, help="Path for csv-export-verification.json")
    parser.add_argument("--currency-precision", type=int, default=PINNED_EXPORT_CURRENCY_PRECISION)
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
    actor = filters.pop("actor_user", None)
    if actor is not None and (not isinstance(actor, str) or not actor.strip()):
        parser.error("stock actor must be a non-empty user name")
    receipt = compare_csv_files(
        args.stock, args.candidate, filters, args.currency_precision, scratch_dir=args.output.parent,
    )
    if actor is not None:
        receipt["stock_actor_user"] = actor
    args.output.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    return 0 if receipt["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
