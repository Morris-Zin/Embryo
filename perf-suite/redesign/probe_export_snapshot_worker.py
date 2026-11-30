"""Exercise the ledger snapshot inside a disposable Frappe queue worker."""

import json
import os
import resource
import sys
import time
from pathlib import Path
from unittest.mock import patch

import frappe
from frappe.utils.bench_helper import main as bench
from probe_export_ledger_snapshot import LEDGER_READ_INDEXES, ledger_snapshot_lookup

EXPORT_METHOD = "khitmee_ops.profit_summary.export_service.run_profit_csv_export"
FIXTURE_SITE = "bench-loadtest-dense.localhost"


def measure_export(export, **job_args):
    from khitmee_ops.profit_summary import export_service

    write_original = export_service.write_profit_csv
    mode = os.environ.get("KHITMEE_PROBE_LEDGER_MODE", "ledger-snapshot-single-scan")
    index = LEDGER_READ_INDEXES[mode]

    def write_indexed(filters, path, **kwargs):
        if filters.get("group_by") != "Invoice":
            return write_original(filters, path, **kwargs)
        with ledger_snapshot_lookup(
            Path(path).parent, index, single_scan=True,
            use_detail_row_bound=os.environ.get("KHITMEE_PROBE_USE_DETAIL_ROW_BOUND") == "1",
        ):
            return write_original(filters, path, **kwargs)

    started = time.monotonic()
    cpu = time.process_time()
    with patch.object(export_service, "write_profit_csv", write_indexed):
        result = export(**job_args)
    print(
        "LEDGER_SNAPSHOT_WORKER " + json.dumps({
            "elapsed_seconds": time.monotonic() - started,
            "cpu_seconds": time.process_time() - cpu,
            "max_rss_kib": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
        }),
        flush=True,
    )
    return result


def measure_worker():
    get_attr = frappe.get_attr

    def export_job(method):
        original = get_attr(method)
        if method == EXPORT_METHOD and frappe.local.site == FIXTURE_SITE:
            return lambda **kwargs: measure_export(original, **kwargs)
        return original

    sys.argv[1:] = ["frappe", "worker", "--queue", "short,default,long"]
    with patch.object(frappe, "get_attr", export_job):
        bench()


if __name__ == "__main__":
    measure_worker()
