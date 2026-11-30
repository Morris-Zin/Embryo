"""Isolated export probe using one disk-backed index of an ordered ledger scan."""

import os
import sqlite3
import sys
import time
from contextlib import closing, contextmanager, nullcontext
from itertools import batched, groupby
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

REPORT_VOUCHERS = {"Sales Invoice", "Delivery Note"}
CHECK_PAIR_ALIASES = """
    SELECT 1
    FROM `tabStock Ledger Entry` FORCE INDEX (item_code_warehouse_posting_datetime_creation_index)
    WHERE company = %s AND is_cancelled = 0
    GROUP BY item_code, warehouse
    HAVING MIN(BINARY item_code) <> MAX(BINARY item_code)
        OR MIN(BINARY warehouse) <> MAX(BINARY warehouse)
    LIMIT 1
"""
READ_LEDGER = """
    SELECT item_code, warehouse, voucher_type, voucher_no, voucher_detail_no,
           posting_datetime, creation, stock_value, actual_qty
    FROM `tabStock Ledger Entry` FORCE INDEX ({index})
    WHERE company = %s AND is_cancelled = 0
    ORDER BY item_code, warehouse, posting_datetime, creation
"""
LEDGER_READ_INDEXES = {
    "ledger-snapshot": "item_code_warehouse_posting_datetime_creation_index",
    "ledger-snapshot-sort": "PRIMARY",
    "ledger-snapshot-drop-csv-cache": "item_code_warehouse_posting_datetime_creation_index",
}
WRITE_LEDGER = """
    INSERT OR REPLACE INTO movement VALUES (?, ?, ?, ?, ?, ?, ?, ?)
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
            CREATE TABLE movement (
                item TEXT, warehouse TEXT, voucher_type TEXT, voucher TEXT, detail TEXT,
                value TEXT, quantity TEXT, predecessor TEXT,
                PRIMARY KEY (item, warehouse, voucher_type, voucher, detail)
            ) WITHOUT ROWID;
            CREATE TABLE ambiguous (
                item TEXT, warehouse TEXT, PRIMARY KEY (item, warehouse)
            ) WITHOUT ROWID;
        """)

    def build(self, ledger):
        scanned = 0
        for pair, rows in groupby(ledger, lambda row: row[:2]):
            previous_value = None
            order = None
            ambiguous = False
            inserts = []
            for row in rows:
                scanned += 1
                key, next_order, value, quantity = row[:5], row[5:7], row[7], row[8]
                ambiguous |= None in next_order or next_order == order
                order = next_order
                value = None if value is None else str(value)
                if key[2] in REPORT_VOUCHERS and all(key):
                    inserts.append((*key, value, str(quantity), previous_value))
                    if len(inserts) == 512:
                        self.connection.executemany(WRITE_LEDGER, inserts)
                        inserts.clear()
                previous_value = value
            self.connection.executemany(WRITE_LEDGER, inserts)
            if ambiguous and all(pair):
                self.connection.execute(
                    "INSERT OR IGNORE INTO ambiguous VALUES (?, ?)", pair
                )
        self.connection.commit()
        return scanned

    def find(self, keys):
        for chunk in batched(keys, 100):
            values = ", ".join(["(?, ?, ?, ?, ?)"] * len(chunk))
            arguments = [field for key in chunk for field in key]
            yield from self.connection.execute(
                f"""
                WITH wanted(item, warehouse, voucher_type, voucher, detail) AS (VALUES {values})
                SELECT w.*, m.value, m.quantity, m.predecessor
                FROM wanted w
                JOIN movement m USING (item, warehouse, voucher_type, voucher, detail)
                LEFT JOIN ambiguous a USING (item, warehouse)
                WHERE a.item IS NULL
                """,
                arguments,
            )


def capture_ledger(frappe, company, output, index):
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
    if frappe.db.sql(CHECK_PAIR_ALIASES, (company,)):
        raise ValueError(
            "Ledger pairs have multiple spellings under the database collation"
        )
    with frappe.db.unbuffered_cursor():
        rows = frappe.db.sql(
            READ_LEDGER.format(index=index), (company,), as_list=True, as_iterator=True
        )
        return output.build(rows)


def measure():
    import cloud_export_study as study
    from khitmee_ops.khitmee_ops.report.fast_gross_profit import (
        fast_gross_profit as report,
    )

    arm = sys.argv[1]
    if arm == "baseline":
        study.main("candidate")
        return
    index = LEDGER_READ_INDEXES[arm]
    output_path = Path(sys.argv[2])

    original = report.FastGrossProfitGenerator._fetch_sle_chunk
    bound_database = None
    bound_company = None
    native_keys = hits = 0
    with TemporaryDirectory(
        prefix="ledger-snapshot-", dir=output_path.parent
    ) as workspace:
        path = Path(workspace) / "ledger.sqlite"
        with closing(sqlite3.connect(path)) as connection:
            snapshot = LedgerSnapshot(connection)

            def fetch(generator, keys):
                nonlocal bound_database, bound_company, native_keys, hits
                if not keys:
                    return
                company = generator.filters.company
                if bound_database is None:
                    started = time.monotonic()
                    scanned = capture_ledger(report.frappe, company, snapshot, index)
                    bound_database, bound_company = report.frappe.db, company
                    print(
                        f"Ledger scanned={scanned} sqlite_bytes={path.stat().st_size} "
                        f"build_seconds={time.monotonic() - started:.3f}",
                        flush=True,
                    )
                if report.frappe.db is not bound_database or company != bound_company:
                    raise ValueError("The ledger index is bound to one export snapshot")
                remaining = dict.fromkeys(keys)
                for row in snapshot.find(tuple(remaining)):
                    key = row[:5]
                    generator._matched_sles[key] = {
                        "stock_value": row[5],
                        "qty": row[6],
                    }
                    generator._sle_predecessors[key] = (
                        None if row[7] is None else {"stock_value": row[7]}
                    )
                    generator._sle_pair_exists[key[:2]] = True
                    remaining.pop(key)
                    hits += 1
                native_keys += len(remaining)
                original(generator, remaining)

            cache_policy = drop_csv_cache(output_path) if arm == "ledger-snapshot-drop-csv-cache" else nullcontext()
            with (
                patch.object(report.FastGrossProfitGenerator, "_fetch_sle_chunk", fetch),
                cache_policy,
            ):
                study.main("candidate")
    if not hits:
        raise ValueError("The export did not use the ledger snapshot")
    print(f"Ledger index hits={hits} native_lookup_keys={native_keys}", file=sys.stderr)


if __name__ == "__main__":
    measure()
