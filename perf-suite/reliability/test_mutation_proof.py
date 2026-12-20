import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import mutation_proof


class MutationProofTests(unittest.TestCase):
    def test_mutation_anchor_is_exactly_one_behavioral_change(self):
        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary) / "source.py"
            source.write_text('x\ndef lock_stock_voucher_before_submit(doc, method=None):\n\ty\n')
            with patch.object(mutation_proof, "SOURCE", source):
                path = mutation_proof.mutant_copy(Path(temporary) / "mutant")
            self.assertIn('* 2', path.read_text())
            self.assertIn('row.qty = float(row.qty) * 2', (Path(temporary) / "mutant/mutation.diff").read_text())

    def test_detection_requires_quantity_or_ledger_evidence(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "checkpoint-0.json").write_text(json.dumps({
                "errors": [["sale", {}, [["Sales Invoice Item", "qty", 0, "1", "2"]]]]
            }))
            hits, _ = mutation_proof.detection_evidence(root)
            self.assertIn("Sales Invoice Item.qty", hits)
            (root / "checkpoint-0.json").write_text(json.dumps({
                "errors": [["sale", {}, [["Sales Invoice", "title", 0, None, "x"]]]],
                "audit_errors": {
                    "stock": [["Bin", "SHOP-A", "ITEM-A"]],
                    "edge": [["Bin", "SHOP-A", "ITEM-A"]],
                },
            }))
            hits, _ = mutation_proof.detection_evidence(root)
            self.assertEqual(hits, [])


if __name__ == "__main__":
    unittest.main()
