import unittest

from ledger import TABLES, compare


class LedgerCompareTests(unittest.TestCase):
    def test_ordering_sensitive_company_stock_preserves_zero_detection(self):
        fields = TABLES["Sales Invoice Item"][1]
        index = fields.index("company_total_stock")
        left_row = ["same"] * len(fields)
        right_row = ["same"] * len(fields)
        zero_row = ["same"] * len(fields)
        left_row[index] = "7313.000000000"
        right_row[index] = "7310.000000000"
        zero_row[index] = "0E-9"
        left = {"Sales Invoice Item": [left_row]}
        right = {"Sales Invoice Item": [right_row]}
        zero = {"Sales Invoice Item": [zero_row]}
        self.assertEqual(compare(left, right, ordering_sensitive=True), [])
        self.assertEqual(
            compare(left, zero, ordering_sensitive=True),
            [("Sales Invoice Item", "company_total_stock", 0, "7313.000000000", "0E-9")],
        )
        self.assertNotEqual(compare(left, right), [])


if __name__ == "__main__":
    unittest.main()
