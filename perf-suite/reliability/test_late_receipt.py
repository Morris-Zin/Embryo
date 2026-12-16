import unittest

from journeys import SHOP, TARGET
from late_receipt import check_movements


def movement(code, warehouse, qty, cancelled=0):
    row = [0] * 13
    row[0] = code
    row[1] = warehouse
    row[4] = qty
    row[12] = cancelled
    return row


def documents(code, transfer_out=-3, receipt_in=7, include_receipt=True):
    docs = {
        "TRF": {
            "Stock Ledger Entry": [
                movement(code, SHOP, transfer_out),
                movement(code, TARGET, -transfer_out),
            ]
        },
        "RCPT": {"Stock Ledger Entry": []},
    }
    if include_receipt:
        docs["RCPT"]["Stock Ledger Entry"].append(movement(code, SHOP, receipt_in))
    return docs


class LateReceiptMovementTests(unittest.TestCase):
    def test_exact_transfer_and_receipt_movements_pass(self):
        errors = check_movements(documents("KM-00185"), "TRF", "RCPT", "KM-00185")

        self.assertEqual(errors, [])

    def test_missing_receipt_movement_is_an_error(self):
        docs = documents("KM-00185", include_receipt=False)

        errors = check_movements(docs, "TRF", "RCPT", "KM-00185")

        self.assertEqual(len(errors), 1)
        self.assertEqual(errors[0][0], "RCPT")
        self.assertEqual(errors[0][1], "unexpected stock movements")

    def test_offsetting_receipt_and_transfer_changes_are_errors(self):
        docs = documents("KM-00185", transfer_out=-4, receipt_in=8)

        errors = check_movements(docs, "TRF", "RCPT", "KM-00185")

        self.assertEqual({error[0] for error in errors}, {"TRF", "RCPT"})


if __name__ == "__main__":
    unittest.main()
