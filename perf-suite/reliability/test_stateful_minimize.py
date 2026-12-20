import tempfile
import unittest

import stateful_minimize
from bench import Log


def sale(ref):
    return {"type": "sale", "ref": ref, "warehouse": "SHOP-A", "posting": "2026-01-01T10:00:00", "lines": []}


class StatefulMinimizeTests(unittest.TestCase):
    def test_removing_a_sale_removes_dependent_return_and_cancel(self):
        operations = [
            sale("SAL-1"),
            {"type": "return", "ref": "RET-1", "against_ref": "SAL-1"},
            {"type": "cancel", "ref": "SAL-1"},
            sale("SAL-2"),
        ]
        result = stateful_minimize.removal_closure(operations, 0)
        self.assertEqual([row["ref"] for row in result], ["SAL-2"])

    def test_minimizer_removes_independent_operations_while_preserving_failure(self):
        bad = sale("SAL-BAD")
        noise = sale("SAL-NOISE")
        receipt = {"type": "receipt", "ref": "RCP-0"}
        artifact = {"operations": [receipt, noise, bad], "seed": 1, "coverage_classes": []}
        calls = []

        def replay(operations, iteration):
            calls.append([operation["ref"] for operation in operations])
            failing = any(operation["ref"] == "SAL-BAD" for operation in operations)
            return {
                "failures": failing,
                "stopped": None,
                "comparison": {
                    "errors": [["differential", "final", 0, [["Sales Invoice", "total", 0, 1, 2]]]] if failing else [],
                    "audit_errors": {},
                    "bin_mismatch_count": 0,
                },
            }

        with tempfile.TemporaryDirectory() as temporary:
            result = stateful_minimize.minimize(artifact, replay, Log(temporary + "/out"))
        self.assertEqual([operation["ref"] for operation in result["operations"]], ["SAL-BAD"])
        self.assertGreater(len(calls), 1)

    def test_minimizer_rejects_repost_failure_on_opposite_lane(self):
        artifact = {"operations": [sale("SAL-1"), sale("SAL-2")], "seed": 2, "coverage_classes": []}

        def replay(operations, iteration):
            if len(operations) == 2:
                repost = {"edge": ["1 valuation reposts still pending after 30s"], "stock": []}
            else:
                repost = {"edge": [], "stock": ["1 valuation reposts still pending after 30s"]}
            return {
                "failures": True,
                "stopped": None,
                "comparison": {
                    "errors": [],
                    "audit_errors": {},
                    "repost_errors": repost,
                    "bin_mismatch_count": 0,
                },
            }

        with tempfile.TemporaryDirectory() as temporary:
            result = stateful_minimize.minimize(artifact, replay, Log(temporary + "/out"))
        self.assertEqual([operation["ref"] for operation in result["operations"]], ["SAL-1", "SAL-2"])


if __name__ == "__main__":
    unittest.main()
