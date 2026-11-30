"""Isolated export probe using one disk-backed index of an ordered ledger scan."""

import os
import sqlite3
import sys
import time
from contextlib import closing, contextmanager, nullcontext
from itertools import batched, groupby, pairwise
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

REPORT_VOUCHERS = {"Sales Invoice": 1, "Delivery Note": 2}
REPORT_VOUCHER_NAMES = {value: key for key, value in REPORT_VOUCHERS.items()}
CHECK_PAIR_ALIASES = """
    SELECT 1
    FROM `tabStock Ledger Entry` FORCE INDEX (item_code_warehouse_posting_datetime_creation_index)
    WHERE company = %s AND is_cancelled = 0
    GROUP BY item_code, warehouse
    HAVING MIN(BINARY item_code) <> MAX(BINARY item_code)
        OR MIN(BINARY warehouse) <> MAX(BINARY warehouse)
    LIMIT 1
"""
PAIR_COLUMNS = """
    SELECT column_name, character_set_name, collation_name
    FROM information_schema.columns
    WHERE table_schema = DATABASE() AND table_name = 'tabStock Ledger Entry'
        AND column_name IN ('item_code', 'warehouse')
"""
PAIR_COLLATION = "CAST(%s AS CHAR CHARACTER SET utf8mb4) COLLATE utf8mb4_unicode_ci"
PAIR_EQUAL = " AND ".join([f"({PAIR_COLLATION} <=> {PAIR_COLLATION})"] * 2)
READ_LEDGER = """
    SELECT item_code, warehouse, voucher_type, voucher_no, voucher_detail_no,
           posting_datetime, creation, stock_value, actual_qty
    FROM `tabStock Ledger Entry` FORCE INDEX ({index})
    WHERE company = %s AND is_cancelled = 0
    ORDER BY item_code, warehouse, posting_datetime, creation
"""
COVERING_INDEX = "khitmee_probe_ledger_covering"
# Six VARCHAR(140) utf8mb4 fields would exceed InnoDB's 3072-byte key limit.
# Only exact report voucher types need a key. Other rows still supply predecessor values.
REPORT_KIND_COLUMN = "khitmee_probe_report_kind"
READ_COVERED_LEDGER = READ_LEDGER.replace(
    "voucher_type,",
    f"CASE {REPORT_KIND_COLUMN} WHEN 1 THEN 'Sales Invoice' "
    "WHEN 2 THEN 'Delivery Note' END,",
)
COVERING_DDL = (
    f"""
        ALTER TABLE `tabStock Ledger Entry`
            ADD COLUMN {REPORT_KIND_COLUMN} TINYINT UNSIGNED AS (
                CASE CAST(voucher_type AS BINARY)
                    WHEN CAST('Sales Invoice' AS BINARY) THEN 1
                    WHEN CAST('Delivery Note' AS BINARY) THEN 2
                    ELSE 0
                END
            ) VIRTUAL,
            ALGORITHM=INSTANT, LOCK=NONE
    """,
    f"""
        ALTER TABLE `tabStock Ledger Entry`
            ADD INDEX {COVERING_INDEX} (
                company, is_cancelled, item_code, warehouse, posting_datetime, creation,
                {REPORT_KIND_COLUMN}, voucher_no, voucher_detail_no, stock_value, actual_qty
            ),
            ALGORITHM=NOCOPY, LOCK=NONE
    """,
)
LEDGER_READ_INDEXES = {
    "ledger-snapshot": "item_code_warehouse_posting_datetime_creation_index",
    "ledger-snapshot-compact": "item_code_warehouse_posting_datetime_creation_index",
    "ledger-snapshot-single-scan": "item_code_warehouse_posting_datetime_creation_index",
    "ledger-snapshot-covering": COVERING_INDEX,
    "ledger-snapshot-sort": "PRIMARY",
    "ledger-snapshot-drop-csv-cache": "item_code_warehouse_posting_datetime_creation_index",
}
WRITE_LEDGER = """
    INSERT OR REPLACE INTO movement VALUES (?, ?, ?, ?, ?, ?, ?)
"""


class WritebackCsv:
    """Evict the already written, page-aligned CSV prefix from the page cache."""

    def __init__(self, handle, flush_bytes=8 * 1024 * 1024):
        self.handle = handle
        self.write = handle.write
        self.fd = handle.fileno()
        self.page_size = os.sysconf("SC_PAGE_SIZE")
        self.flush_bytes = flush_bytes
        self.evicted = 0

    def flush(self):
        self.handle.flush()
        position = os.lseek(self.fd, 0, os.SEEK_CUR)
        complete_pages = position - position % self.page_size
        length = complete_pages - self.evicted
        if length >= self.flush_bytes:
            os.fdatasync(self.fd)
            os.posix_fadvise(self.fd, self.evicted, length, os.POSIX_FADV_DONTNEED)
            self.evicted = complete_pages


@contextmanager
def drop_csv_cache(export_path):
    from khitmee_ops.profit_summary import export_service

    @contextmanager
    def open_output(path, mode, **options):
        with open(path, mode, **options) as handle:
            if Path(path) != export_path or mode != "w":
                yield handle
                return
            csv = WritebackCsv(handle)
            yield csv
            print(f"CSV cache eviction advised for {csv.evicted} bytes", file=sys.stderr)

    with patch.object(export_service, "open", open_output, create=True):
        yield


class LedgerSnapshot:
    def __init__(self, connection):
        self.connection = connection
        connection.executescript("""
            PRAGMA journal_mode = OFF;
            PRAGMA synchronous = OFF;
            PRAGMA cache_size = -4096;
            CREATE TABLE coordinate (
                id INTEGER PRIMARY KEY, item TEXT, warehouse TEXT, ambiguous BOOLEAN, row_count INTEGER,
                UNIQUE (item, warehouse)
            );
            CREATE TABLE movement (
                coordinate INTEGER, voucher_type INTEGER, voucher TEXT, detail TEXT,
                value TEXT, quantity TEXT, predecessor TEXT,
                PRIMARY KEY (coordinate, voucher_type, voucher, detail)
            ) WITHOUT ROWID;
        """)

    def build(self, ledger, *, record_boundaries=False):
        if record_boundaries:
            self.connection.execute("CREATE TABLE pair_order (item TEXT, warehouse TEXT)")
        scanned = 0
        for coordinate, (pair, rows) in enumerate(groupby(ledger, lambda row: row[:2]), 1):
            if record_boundaries:
                self.connection.execute("INSERT INTO pair_order VALUES (?, ?)", pair)
            previous_value = None
            order = None
            ambiguous = False
            indexed = False
            inserts = []
            row_count = 0
            for row in rows:
                row_count += 1
                key, next_order, value, quantity = row[:5], row[5:7], row[7], row[8]
                ambiguous |= None in next_order or next_order == order
                order = next_order
                value = None if value is None else str(value)
                kind = REPORT_VOUCHERS.get(key[2])
                if kind is not None and all(key):
                    indexed = True
                    inserts.append(
                        (coordinate, kind, key[3], key[4], value, str(quantity), previous_value)
                    )
                    if len(inserts) == 512:
                        self.connection.executemany(WRITE_LEDGER, inserts)
                        inserts.clear()
                previous_value = value
            scanned += row_count
            self.connection.executemany(WRITE_LEDGER, inserts)
            if indexed:
                self.connection.execute(
                    "INSERT INTO coordinate VALUES (?, ?, ?, ?, ?) "
                    "ON CONFLICT(item, warehouse) DO NOTHING",
                    (coordinate, *pair, ambiguous, row_count),
                )
        self.connection.commit()
        return scanned

    def pair_boundaries(self):
        pairs = self.connection.execute("SELECT item, warehouse FROM pair_order ORDER BY rowid")
        return pairwise(pairs)

    def find(self, keys):
        for chunk in batched(keys, 100):
            values = ", ".join(["(?, ?, ?, ?, ?)"] * len(chunk))
            arguments = [
                field
                for item, warehouse, kind, voucher, detail in chunk
                for field in (item, warehouse, REPORT_VOUCHERS.get(kind), voucher, detail)
            ]
            rows = self.connection.execute(
                f"""
                WITH wanted(item, warehouse, voucher_type, voucher, detail) AS (VALUES {values})
                SELECT w.*, m.value, m.quantity, m.predecessor, c.row_count
                FROM wanted w
                JOIN coordinate c USING (item, warehouse)
                JOIN movement m ON m.coordinate = c.id AND m.voucher_type = w.voucher_type
                    AND m.voucher = w.voucher AND m.detail = w.detail
                WHERE NOT c.ambiguous
                """,
                arguments,
            )
            for item, warehouse, kind, *projection in rows:
                yield item, warehouse, REPORT_VOUCHER_NAMES[kind], *projection


def has_pair_alias(db, boundaries):
    for chunk in batched(boundaries, 128):
        sql = "SELECT 1 WHERE " + " OR ".join(f"({PAIR_EQUAL})" for _ in chunk)
        values = [
            value
            for (item, wh), (next_item, next_wh) in chunk
            for value in (item, next_item, wh, next_wh)
        ]
        if db.sql(sql, values):
            return True
    return False


def capture_ledger(frappe, company, output, index, *, single_scan=False):
    if frappe.local.site not in {
        "bench-loadtest.localhost",
        "bench-loadtest-dense.localhost",
    }:
        raise ValueError("The ledger snapshot requires an isolated export fixture")
    if frappe.conf.db_host != "db":
        raise ValueError("The ledger snapshot requires the fixture database")
    (active,) = frappe.db.sql("SELECT @@in_transaction")[0]
    if not active or frappe.db.transaction_writes:
        raise ValueError("Begin the export's consistent read snapshot before scanning")
    if single_scan:
        columns = frappe.db.sql(PAIR_COLUMNS)
        single_scan = set(columns) == {
            (name, "utf8mb4", "utf8mb4_unicode_ci")
            for name in ("item_code", "warehouse")
        }
    if not single_scan and frappe.db.sql(CHECK_PAIR_ALIASES, (company,)):
        return None
    query = READ_COVERED_LEDGER if index == COVERING_INDEX else READ_LEDGER
    with frappe.db.unbuffered_cursor():
        rows = frappe.db.sql(
            query.format(index=index), (company,), as_list=True, as_iterator=True
        )
        scanned = output.build(rows, record_boundaries=single_scan)
    if single_scan:
        # A collation-equal pair occupies a contiguous run in the stream.
        # Compare adjacent raw spellings after the unbuffered cursor closes.
        started = time.monotonic()
        alias = has_pair_alias(frappe.db, output.pair_boundaries())
        print(f"Ledger boundary check seconds={time.monotonic() - started:.3f}", flush=True)
        if alias:
            return None
    return scanned


def voucher_details_within_row_limit(db, keys, row_limit):
    # Every native SQL match satisfies one of these detail predicates. Keep the
    # same column collation and count all companies and cancellation states.
    details = list(dict.fromkeys(key[4] for key in keys))
    placeholders = ", ".join(["%s"] * len(details))
    (row_count,) = db.sql(
        f"""
        SELECT COUNT(*) FROM (
            SELECT 1 FROM `tabStock Ledger Entry` FORCE INDEX (voucher_detail_no)
            WHERE voucher_detail_no IN ({placeholders})
            LIMIT %s
        ) AS candidate_rows
        """,
        [*details, row_limit + 1],
    )[0]
    return int(row_count) <= row_limit


def fetch_snapshot_chunk(
    snapshot, generator, keys, fetch_native, batch_limit_error, within_detail_limit=None
):
    """Preserve the native matched-row limit, including collation-equal SQL rows."""
    remaining = dict.fromkeys(keys)
    matches = list(snapshot.find(tuple(remaining)))
    row_limit = generator._invoice_row_limit
    if not matches:
        fetch_native(generator, remaining)
        return 0, len(remaining)

    for row in matches:
        remaining.pop(row[:5])

    if row_limit is None:
        fetch_native(generator, remaining)
    else:
        # Every SQL row for a hit belongs to its coordinate, even when the
        # voucher identifiers compare equal under MariaDB's collation.
        coordinate_sizes = {row[:2]: row[-1] for row in matches}
        miss_limit = row_limit - sum(coordinate_sizes.values())
        checked = False
        if miss_limit >= 0:
            generator._invoice_row_limit = miss_limit
            try:
                fetch_native(generator, remaining)
            except batch_limit_error:
                # Native checks the limit before touching its caches.
                pass
            else:
                checked = True
            finally:
                generator._invoice_row_limit = row_limit
        if not checked:
            if within_detail_limit is None or not within_detail_limit(keys, row_limit):
                fetch_native(generator, keys)
                return 0, len(keys)
            fetch_native(generator, remaining)

    for row in matches:
        key = row[:5]
        generator._matched_sles[key] = {"stock_value": row[5], "qty": row[6]}
        generator._sle_predecessors[key] = None if row[7] is None else {"stock_value": row[7]}
        generator._sle_pair_exists[key[:2]] = True
    return len(matches), len(remaining)


@contextmanager
def ledger_snapshot_lookup(spool_dir, index, *, single_scan=False, use_detail_row_bound=False):
    from khitmee_ops.khitmee_ops.report.fast_gross_profit import (
        fast_gross_profit as report,
    )

    original = report.FastGrossProfitGenerator._fetch_sle_chunk
    bound_database = None
    bound_company = None
    snapshot_ready = False
    native_keys = hits = 0
    detail_checks = detail_passes = 0
    with TemporaryDirectory(
        prefix="ledger-snapshot-", dir=spool_dir
    ) as workspace:
        path = Path(workspace) / "ledger.sqlite"
        with closing(sqlite3.connect(path)) as connection:
            snapshot = LedgerSnapshot(connection)

            def within_detail_limit(keys, row_limit):
                nonlocal detail_checks, detail_passes
                fits = voucher_details_within_row_limit(bound_database, keys, row_limit)
                detail_checks += 1
                detail_passes += fits
                return fits

            def fetch(generator, keys):
                nonlocal bound_database, bound_company, native_keys, hits, snapshot_ready
                if not keys:
                    return
                company = generator.filters.company
                if bound_database is None:
                    started = time.monotonic()
                    scanned = capture_ledger(
                        report.frappe, company, snapshot, index, single_scan=single_scan,
                    )
                    snapshot_ready = scanned is not None
                    bound_database, bound_company = report.frappe.db, company
                    print(
                        f"Ledger scanned={scanned} sqlite_bytes={path.stat().st_size} "
                        f"build_seconds={time.monotonic() - started:.3f}",
                        flush=True,
                    )
                if report.frappe.db is not bound_database or company != bound_company:
                    raise ValueError("The ledger index is bound to one export snapshot")
                if not snapshot_ready:
                    native_keys += len(keys)
                    original(generator, keys)
                    return
                indexed, native = fetch_snapshot_chunk(
                    snapshot, generator, keys, original, report.InvoiceBatchTooLarge,
                    within_detail_limit if use_detail_row_bound else None,
                )
                hits += indexed
                native_keys += native

            with patch.object(report.FastGrossProfitGenerator, "_fetch_sle_chunk", fetch):
                yield
    print(
        f"Ledger index hits={hits} native_lookup_keys={native_keys}",
        file=sys.stderr,
        flush=True,
    )
    if use_detail_row_bound:
        print(
            f"Ledger detail bound checks={detail_checks} passed={detail_passes}",
            file=sys.stderr,
            flush=True,
        )


def measure():
    import cloud_export_study as study

    arm = sys.argv[1]
    if arm == "baseline":
        study.main("candidate")
        return
    output_path = Path(sys.argv[2])
    cache_policy = drop_csv_cache(output_path) if arm == "ledger-snapshot-drop-csv-cache" else nullcontext()
    with (
        ledger_snapshot_lookup(
            output_path.parent, LEDGER_READ_INDEXES[arm], single_scan=arm == "ledger-snapshot-single-scan"
        ),
        cache_policy,
    ):
        study.main("candidate")


if __name__ == "__main__":
    measure()
