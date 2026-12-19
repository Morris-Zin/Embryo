import json
import tempfile
import unittest
from pathlib import Path

import campaign_report


class CampaignReportTests(unittest.TestCase):
    def test_collect_groups_metadata_and_positive_concurrency(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "review").mkdir()
            (root / "review" / "summary.json").write_text(json.dumps({
                "matched_history": 2,
                "mismatches": {"Sales Invoice.cost_center": 2},
                "examples": {"Sales Invoice.cost_center": "sale-1"},
                "counts": {"edge/frappe.client.get/429/unknown": 1},
                "ledger_diffs": 0,
                "bin_diffs": 0,
            }))
            (root / "concurrency").mkdir()
            (root / "concurrency" / "summary.json").write_text(json.dumps({
                "levels": [{"users": 1, "missing": 0, "invariant_errors": 0, "duplicate_acknowledgments": 0}],
                "latency_ms": {"1": {"p95": 3}},
                "failures": [],
            }))
            result = campaign_report.collect(root)
            titles = [row["title"] for row in result["findings"]]
            self.assertIn("candidate hot-path invoices omit or differ in ERPNext-populated document metadata", titles)
            self.assertIn("candidate native read-back requests were rate-limited during paired replay while oracle reads were not", titles)
            self.assertTrue(any("exactly-once" in row for row in result["positive_evidence"]))
            self.assertTrue(result["runners"]["concurrency-1"]["exactly_once"])


if __name__ == "__main__":
    unittest.main()
