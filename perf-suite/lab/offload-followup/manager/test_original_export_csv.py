import unittest

import verify_original_export_csv as verifier


class ExportColumnTests(unittest.TestCase):
    def test_label_fallback_preserves_values_and_display_headers(self):
        columns = [{"label": "Brand"}, {"label": "Net Unit-Price"}, {"label": "Alias", "fieldname": "explicit"}, {}]
        fields = verifier.column_fieldnames(columns)
        self.assertEqual(fields, ["brand", "net_unit_price", "explicit", "3"])
        self.assertEqual(verifier.column_headers(columns), ["Brand", "Net Unit-Price", "Alias", ""])
        row = {"brand": "Phsar Select", "net_unit_price": 7, "explicit": 1, "3": "x"}
        self.assertEqual(verifier.serialize_csv_record(verifier.row_values(row, fields)), b"Phsar Select,7,1,x\r\n")


class Issue28LogicalComparisonTests(unittest.TestCase):
    def test_detail_order_is_multiset_and_totals_use_currency_precision(self):
        import gzip
        import json
        import tempfile
        from pathlib import Path

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            rows_path = root / "rows.ndjson.gz"
            columns = [
                {"label": "Invoice", "fieldname": "sales_invoice"},
                {"label": "Qty", "fieldname": "qty"},
                {"label": "Amount", "fieldname": "amount"},
            ]
            rows = [
                {"sales_invoice": "SINV-1", "qty": 1, "amount": 10.004},
                {"sales_invoice": "SINV-2", "qty": 2, "amount": 20.0},
                {"sales_invoice": "Total", "qty": None, "amount": 30.004},
            ]
            with gzip.open(rows_path, "wt", encoding="utf-8") as stream:
                stream.write(json.dumps({"schema_version": "oracle-detail-rows-v1", "row_count": len(rows), "filters": {}, "columns": columns}) + "\n")
                for index, row in enumerate(rows):
                    stream.write(json.dumps({"row_index": index, "row": row}) + "\n")
            csv_path = root / "actual.csv"
            csv_path.write_text("Invoice,Qty,Amount\nSINV-2,2,20.0\nSINV-1,1,10.004\nTotal,,30.0049\n", encoding="utf-8")
            result = verifier.logical_csv_compare(csv_path, {"columns": columns, "row_count": len(rows), "filters": {}}, rows_path, verifier.column_fieldnames(columns))
            self.assertTrue(result["passed"], result["mismatches"])
            self.assertEqual(result["detail_rows_compared"], 2)

            csv_path.write_text("Invoice,Qty,Amount\nSINV-2,2,20.0\nTotal,,30.00\n", encoding="utf-8")
            missing = verifier.logical_csv_compare(csv_path, {"columns": columns, "row_count": len(rows), "filters": {}}, rows_path, verifier.column_fieldnames(columns))
            self.assertFalse(missing["passed"])
            self.assertIn("detail_rows_missing", {row["kind"] for row in missing["mismatches"]})

    def test_detail_label_starting_total_does_not_become_aggregate_row(self):
        import gzip
        import json
        import tempfile
        from pathlib import Path

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            rows_path = root / "rows.ndjson.gz"
            columns = [{"label": "Item", "fieldname": "item"}, {"label": "Qty", "fieldname": "qty"}]
            rows = [
                {"item": "Total Care", "qty": 1.001},
            ]
            with gzip.open(rows_path, "wt", encoding="utf-8") as stream:
                stream.write(json.dumps({"schema_version": "oracle-detail-rows-v1", "row_count": len(rows), "filters": {}, "columns": columns}) + chr(10))
                for index, row in enumerate(rows):
                    stream.write(json.dumps({"row_index": index, "row": row}) + chr(10))
            csv_path = root / "actual.csv"
            csv_text = "Item,Qty" + chr(10) + "Total Care,1.004" + chr(10)
            csv_path.write_text(csv_text, encoding="utf-8")
            result = verifier.logical_csv_compare(csv_path, {"columns": columns, "row_count": len(rows), "filters": {}}, rows_path, verifier.column_fieldnames(columns))
            self.assertFalse(result["passed"], result)
            self.assertEqual(result["detail_rows_compared"], 1)
            self.assertIn("detail_rows_missing", {row["kind"] for row in result["mismatches"]})
