"""Exercise the native checkpoint handoff with real artifact files."""

import csv
import gzip
from hashlib import sha256
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from stock_export_from_checkpoint import write_stock_export
from manager_offload import canonical_json_streaming_sha256
from stock_oracle_reference import sorted_json_sha256


class StockExportFromCheckpointTests(unittest.TestCase):
    def test_identity_and_row_counts_are_checked_before_publishing_stock_files(self):
        fixture = "1" * 64
        actor = "exporter@example.invalid"
        filters = {
            "company": "Khit Me Distribution", "group_by": "Invoice",
            "from_date": "2025-11-28", "to_date": "2026-11-27",
        }
        export = {
            "company": filters["company"], "window_from_date": filters["from_date"],
            "window_to_date": filters["to_date"], "actor_user": actor,
        }
        columns = [{"label": "Invoice", "fieldname": "invoice"}, {"label": "Profit", "fieldname": "profit"}]
        meta = {
            "schema_version": "oracle-detail-rows-v1", "report": "Gross Profit", "implementation": "stock",
            "actor": actor, "snapshot_id": fixture, "filters": filters, "columns": columns, "row_count": 2,
        }
        with TemporaryDirectory() as directory:
            root = Path(directory)
            checker, archive = root / "checkpoint.json", root / "rows.jsonl.gz"
            output, output_filters = root / "stock.csv", root / "filters.json"
            rows = [
                {"row_index": 0, "row": {"invoice": "INV\n1", "profit": 12.345}},
                {"row_index": 1, "row": {"invoice": "Total", "profit": 12.345}},
            ]

            def save_checkpoint(records):
                with gzip.open(archive, "wt", encoding="utf-8") as handle:
                    for record in (meta, *records):
                        handle.write(json.dumps(record) + "\n")
                archive.chmod(0o600)
                checker.write_text(json.dumps({
                    **meta, "schema_version": "oracle-detail-checkpoint-v1",
                    "rows_artifact": archive.name, "rows_artifact_format": "oracle-detail-rows-ndjson-gzip-v1",
                    "rows_artifact_sha256": sha256(archive.read_bytes()).hexdigest(),
                    "rows_artifact_bytes": archive.stat().st_size, "rows_artifact_permissions": "0600",
                    "columns_sha256": sorted_json_sha256(columns),
                    "rows_sha256": canonical_json_streaming_sha256([record["row"] for record in rows]),
                }), encoding="utf-8")

            save_checkpoint(rows[:1])
            with self.assertRaisesRegex(ValueError, "artifact row count mismatch"):
                write_stock_export(checker, export, fixture, output, output_filters)
            with self.assertRaisesRegex(ValueError, "checkpoint actor mismatch"):
                write_stock_export(checker, {**export, "actor_user": "other@example.invalid"}, fixture, output, output_filters)
            save_checkpoint([{"row_index": 0, "row": {"invoice": "INV\n1", "profit": 0}}, rows[1]])
            with self.assertRaisesRegex(ValueError, "native stock rows sha256 mismatch"):
                write_stock_export(checker, export, fixture, output, output_filters)
            bad_columns = {**json.loads(checker.read_text(encoding="utf-8")), "columns_sha256": "0" * 64}
            checker.write_text(json.dumps(bad_columns), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "native stock columns sha256 mismatch"):
                write_stock_export(checker, export, fixture, output, output_filters)
            self.assertFalse(output.exists())
            self.assertFalse(output_filters.exists())

            save_checkpoint(rows)
            write_stock_export(checker, export, fixture, output, output_filters)
            with output.open(encoding="utf-8", newline="") as handle:
                self.assertEqual(list(csv.reader(handle)), [["Invoice", "Profit"], ["INV\n1", "12.345"], ["Total", "12.345"]])
            self.assertEqual(json.loads(output_filters.read_text(encoding="utf-8")), {**filters, "actor_user": actor})
