import json
import tempfile
import unittest
from pathlib import Path

import coverage


class CoverageMatrixTests(unittest.TestCase):
    def test_committed_matrix_is_valid_machine_readable_inventory(self):
        matrix = coverage.load()
        self.assertEqual(coverage.validate(matrix), [])
        summary = coverage.summarize(matrix)
        self.assertGreaterEqual(summary["workflow_count"], 50)
        self.assertGreater(summary["supported_count"], 40)
        self.assertGreater(summary["unsupported_count"], 0)
        self.assertGreater(summary["open_gap_count"], 0)

    def test_validator_rejects_silent_supported_gap_removal(self):
        matrix = coverage.load()
        matrix["workflows"] = [
            row for row in matrix["workflows"] if row["verification"] != "missing"
        ]
        self.assertIn(
            "matrix must retain explicit missing supported workflows",
            coverage.validate(matrix),
        )

    def test_report_outputs_are_machine_readable_and_self_contained(self):
        matrix = coverage.load()
        summary = coverage.summarize(matrix)
        with tempfile.TemporaryDirectory() as temporary:
            json_out = Path(temporary) / "coverage.json"
            md_out = Path(temporary) / "coverage.md"
            status = coverage.main(
                ["--json-out", str(json_out), "--markdown-out", str(md_out)]
            )
            self.assertEqual(status, 0)
            payload = json.loads(json_out.read_text())
            self.assertEqual(payload["summary"]["workflow_count"], summary["workflow_count"])
            text = md_out.read_text()
            self.assertIn("Open supported gaps", text)
            self.assertIn("unsupported.manufacturing", text)


if __name__ == "__main__":
    unittest.main()
