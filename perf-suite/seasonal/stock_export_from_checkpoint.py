#!/usr/bin/env python3
"""Write stock CSV inputs for qualify_2gb.sh from a fresh native report checkpoint."""

import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

from verify_run import parse_events

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "lab/offload-followup/manager"))
from manager_offload import canonical_json_update
from stock_oracle_reference import open_detail_rows, require, sorted_json_sha256, validate_common_checkpoint
from verify_original_export_csv import column_fieldnames, column_headers, row_values


def write_stock_export(checkpoint_path, complete, fixture_sha, output, filters_output):
    filters = {
        "company": complete["company"],
        "group_by": "Invoice",
        "from_date": complete["window_from_date"],
        "to_date": complete["window_to_date"],
    }
    actor = complete["actor_user"]
    checkpoint = json.loads(checkpoint_path.read_text(encoding="utf-8"))
    validate_common_checkpoint(checkpoint, "stock", actor, filters, fixture_sha)
    require(checkpoint.get("schema_version") == "oracle-detail-checkpoint-v1", "expected a native detail checkpoint")
    cols = checkpoint["columns"]
    expected_rows = checkpoint["row_count"]
    require(type(expected_rows) is int and expected_rows > 0, "invalid native stock row count")
    require(isinstance(cols, list) and bool(cols), "invalid native stock columns")
    require(checkpoint.get("columns_sha256") == sorted_json_sha256(cols), "native stock columns sha256 mismatch")
    artifact_name = checkpoint["rows_artifact"]
    require(artifact_name and Path(artifact_name).name == artifact_name, "invalid native stock artifact name")
    rows_path = checkpoint_path.with_name(artifact_name)
    require(output != filters_output, "stock CSV and filter paths must be distinct")
    require(output.parent == filters_output.parent, "stock CSV and filters must share an artifact directory")
    require(not output.exists() and not filters_output.exists(), "stock outputs must be fresh")
    fields = column_fieldnames(cols)
    with TemporaryDirectory(dir=output.parent, prefix=".stock-export-") as scratch:
        csv_path = Path(scratch) / "stock.csv"
        filters_path = Path(scratch) / "filters.json"
        stream, meta = open_detail_rows(rows_path, checkpoint, filters, fixture_sha, actor, "stock")
        with stream, csv_path.open("w", encoding="utf-8", newline="") as handle:
            require(meta.get("row_count") == expected_rows, "native stock metadata row count mismatch")
            writer = csv.writer(handle)
            writer.writerow(column_headers(cols))
            rows_hash = hashlib.sha256(b"[")
            count = 0
            for record in stream:
                item = json.loads(record)
                require(item.get("row_index") == count, "native stock row indexes are not contiguous")
                row = item["row"]
                if count:
                    rows_hash.update(b",")
                canonical_json_update(rows_hash, row)
                writer.writerow(row_values(row, fields))
                count += 1
            require(count == expected_rows, "native stock artifact row count mismatch")
            rows_hash.update(b"]")
            require(rows_hash.hexdigest() == checkpoint.get("rows_sha256"), "native stock rows sha256 mismatch")
        filters_path.write_text(json.dumps({**filters, "actor_user": actor}, indent=2) + "\n", encoding="utf-8")
        csv_path.chmod(0o600)
        filters_path.chmod(0o600)
        csv_path.replace(output)
        filters_path.replace(filters_output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkpoint", type=Path, help="Fresh native ERPNext detail checkpoint and sibling rows archive")
    args = parser.parse_args()
    artifact_dir = Path(os.environ["ORACLE_ARTIFACT_DIR"])
    completions = [
        event for event in parse_events(artifact_dir / "k6.log")["events"]
        if event.get("event") == "export_complete"
    ]
    require(len(completions) == 1 and completions[0].get("cold_enqueue") is True, "expected one measured cold export")
    write_stock_export(
        args.checkpoint,
        completions[0],
        os.environ["ORACLE_FIXTURE_SHA256"],
        Path(os.environ["ORACLE_STOCK_CSV"]),
        Path(os.environ["ORACLE_STOCK_CSV_FILTERS"]),
    )


if __name__ == "__main__":
    main()
