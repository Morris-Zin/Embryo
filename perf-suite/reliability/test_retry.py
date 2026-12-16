import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import retry
from ledger import TABLES


def invoice_doc(gl=None):
    columns = TABLES["Sales Invoice"][1]
    header = [1 if column == "docstatus" else 0 for column in columns]
    return {
        "Sales Invoice": [header],
        "Sales Invoice Item": [],
        "GL Entry": gl or [],
    }


def stock_movement():
    row = [0] * 13
    row[0] = "KM-01026"
    row[1] = "Shop 1 - KMD"
    row[4] = -1
    return row


def write_events(root, events):
    with (root / "events.jsonl").open("w", encoding="utf-8", newline="") as out:
        for event in events:
            out.write(json.dumps(event) + "\n")


class RetryReplayTests(unittest.TestCase):
    def test_committed_retry_failure_groups_intent_and_adds_zero_invoices(self):
        voucher = "lane2-s249-4"
        invoice = "INV-1"
        payload = {"client_voucher_id": voucher, "items": []}
        base = {
            "arm": "edge",
            "employee": "cashier1",
            "method": retry.SALE,
            "request": payload,
        }
        events = [
            dict(base, step=voucher, status=200, name=invoice),
            dict(base, step=voucher, status=500),
            dict(base, step=voucher + "-retry", status=500),
        ]
        key = retry.intent_key(events[0])
        docs = {invoice: invoice_doc()}

        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary)
            write_events(source, events)
            log = Mock()
            employee = Mock()
            with patch.multiple(
                retry,
                LANE=2,
                Employee=employee,
                snapshot=Mock(return_value=docs),
                count=Mock(return_value=1),
                balances=Mock(return_value={}),
                sale_references=Mock(return_value={key: invoice}),
            ):
                employee.return_value.call.return_value = {"voucher_no": invoice}
                with patch("ledger.balances", return_value={}):
                    status = retry.run(log, source)
                result = log.save.call_args.args[1]

        self.assertEqual(status, 0)
        self.assertEqual(result["refs"], [invoice])
        self.assertEqual(result["added"], 0)
        self.assertEqual(result["existing"], 1)
        self.assertEqual(result["errors"], [])
        self.assertEqual(employee.return_value.call.call_count, 2)

    def test_existing_invoice_unbalanced_gl_is_reported(self):
        log = Mock()
        invoice = "INV-1"
        failed = {
            "customer-key": {
                "employee": "cashier1",
                "step": "lane2-s1-1-retry",
                "request": {},
            }
        }
        existing = {"customer-key": invoice}
        docs = {
            invoice: {
                "Sales Invoice Item": [],
                "Stock Ledger Entry": [stock_movement()],
                "GL Entry": [("Cash", None, None, 10, 0)],
            }
        }
        employee = Mock()
        with patch.multiple(
            retry,
            LANE=2,
            Employee=employee,
            snapshot=Mock(return_value=docs),
            count=Mock(return_value=1),
            balances=Mock(return_value={}),
            failed_sales=Mock(return_value=(failed, existing)),
        ), patch("ledger.balances", return_value={}):
            employee.return_value.call.return_value = {"voucher_no": invoice}
            columns = TABLES["Sales Invoice"][1]
            docs[invoice]["Sales Invoice"] = [
                [1 if column == "docstatus" else 0 for column in columns]
            ]
            status = retry.run(log, Path("."))
            result = log.save.call_args.args[1]

        self.assertEqual(status, 1)
        self.assertIn([invoice, "unbalanced GL"], result["errors"])
        self.assertEqual(result["added"], 0)


if __name__ == "__main__":
    unittest.main()
