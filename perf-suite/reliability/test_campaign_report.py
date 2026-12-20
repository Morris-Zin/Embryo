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
                "levels": [
                    {
                        "users": 1,
                        "planned": 10,
                        "distinct": 10,
                        "missing": 0,
                        "invariant_errors": 0,
                        "duplicate_acknowledgments": 0,
                    },
                    {
                        "users": 5,
                        "planned": 10,
                        "distinct": 9,
                        "missing": 0,
                        "invariant_errors": 0,
                        "duplicate_acknowledgments": 0,
                    },
                ],
                "latency_ms": {"1": {"p95": 3}, "5": {"p95": 8}},
                "failures": [],
            }))
            result = campaign_report.collect(root)
            titles = [row["title"] for row in result["findings"]]
            self.assertIn("candidate hot-path invoices omit or differ in ERPNext-populated document metadata", titles)
            self.assertIn("candidate native read-back requests were rate-limited during paired replay while oracle reads were not", titles)
            self.assertTrue(any("exactly-once" in row for row in result["positive_evidence"]))
            self.assertTrue(result["runners"]["concurrency-1"]["exactly_once"])
            self.assertFalse(result["runners"]["concurrency-5"]["exactly_once"])
            self.assertFalse(any("GL balanced" in row or "FIFO replay matched" in row for row in result["positive_evidence"]))

    def test_collect_reports_shared_invariant_and_fifo_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "review").mkdir()
            (root / "review" / "summary.json").write_text(json.dumps({
                "matched_history": 4,
                "mismatches": {},
                "counts": {},
                "ledger_diffs": 0,
                "bin_diffs": 0,
                "issues": [],
                "totals": {
                    "stock": {
                        "gl_unbalanced": [1],
                        "negative": [0],
                        "ar_drift": [0],
                        "ap_drift": [0],
                        "pending_repost": [0],
                        "bin_drift": [0, 0],
                    },
                    "edge": {
                        "gl_unbalanced": [1],
                        "negative": [0],
                        "ar_drift": [0],
                        "ap_drift": [0],
                        "pending_repost": [0],
                        "bin_drift": [0, 1],
                    },
                },
            }))
            (root / "fifo").mkdir()
            (root / "fifo" / "summary.json").write_text(json.dumps({
                "stock": {"movements": 4, "invoices": 4, "missing": [], "mismatches": {}},
                "edge": {"movements": 4, "invoices": 4, "missing": [], "mismatches": {"value": 1}},
            }))
            result = campaign_report.collect(root)
            titles = [row["title"] for row in result["findings"]]
            self.assertIn("paired replay violated accounting or stock invariants", titles)
            self.assertIn("FIFO stock valuation replay diverged from recorded ledger layers", titles)
            self.assertFalse(any("GL balanced" in row or "FIFO replay matched" in row for row in result["positive_evidence"]))

    def test_collect_reports_invariants_and_fifo_only_when_verified(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "review").mkdir()
            zero = {
                "gl_unbalanced": [0],
                "negative": [0],
                "ar_drift": [0],
                "ap_drift": [0],
                "pending_repost": [0],
                "bin_drift": [0, 0],
            }
            (root / "review" / "summary.json").write_text(json.dumps({
                "matched_history": 4,
                "mismatches": {},
                "counts": {},
                "ledger_diffs": 0,
                "bin_diffs": 0,
                "issues": [],
                "totals": {"stock": zero, "edge": zero},
            }))
            (root / "fifo").mkdir()
            (root / "fifo" / "summary.json").write_text(json.dumps({
                "stock": {"movements": 4, "invoices": 4, "missing": [], "mismatches": {}},
                "edge": {"movements": 4, "invoices": 4, "missing": [], "mismatches": {}},
            }))
            result = campaign_report.collect(root)
            self.assertEqual(result["findings"], [])
            self.assertTrue(
                any(
                    "GL balanced" in row and "FIFO replay matched" in row
                    for row in result["positive_evidence"]
                )
            )


if __name__ == "__main__":
    unittest.main()
