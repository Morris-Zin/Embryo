import tempfile
import unittest
import unittest.mock

import extended
from ledger import TABLES
from bench import Log


class ExtendedTests(unittest.TestCase):
    def test_normalize_logical_document_references_without_touching_amounts(self):
        doc = {
            "Payment Entry Reference": [["Sales Invoice", "ACC-SINV-1", "10.0", "0"]],
            "GL Entry": [["ACC-SINV-1", "x"]],
        }
        result = extended.normalize_doc(doc, ["ACC-SINV-1"])
        self.assertEqual(result["Payment Entry Reference"][0][1], "document-0")
        self.assertEqual(result["GL Entry"][0][0], "document-0")
        self.assertEqual(doc["Payment Entry Reference"][0][1], "ACC-SINV-1")

    def test_evaluate_reports_missing_arm_and_differential_values(self):
        with tempfile.TemporaryDirectory() as temporary:
            errors = []
            width = len(TABLES["Sales Invoice"][1])
            states = {
                "stock": [{"Sales Invoice": [[1] + [0] * (width - 1)]}],
                "edge": [{"Sales Invoice": [[2] + [0] * (width - 1)]}],
            }
            names = {"stock": ["s"], "edge": ["e"]}
            with unittest.mock.patch.object(extended, "PROJECTS", ("stock", "edge")):
                extended.evaluate(Log(temporary + "/out"), "step", states, names, errors)
            self.assertEqual(errors[0][0], "differential")
            self.assertEqual(errors[0][2], 0)


if __name__ == "__main__":
    unittest.main()
