import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import paired
from bench import Employee, Log


class PairedIntentTests(unittest.TestCase):
    def test_resolved_basket_is_persisted_before_either_arm_dispatches(self):
        products = {"Shop 1 - KMD": [("KM-00185", 200, "barcode-185")]}
        step = "lane2-s249-0"
        draw = {
            "branch": 1,
            "action": 0,
            "customer": 1,
            "items": [{"rank": 0, "qty": 2}],
        }
        dispatched = []

        def make_user(arm, name, log):
            user = Mock()
            user.arm = arm
            return user

        def journey(user, step, action, payload, barcode, prices, replies):
            planned = (log.root / "intents.jsonl").read_text(encoding="utf-8")
            dispatched.append((user.arm, json.loads(planned.splitlines()[0]), payload))
            replies[step] = user.arm + "-INV"

        with tempfile.TemporaryDirectory() as temporary:
            log = Log(Path(temporary) / "run")
            with (
                patch.object(paired, "LANE", 2),
                patch.object(paired, "inventory", return_value=products),
                patch.object(paired, "catalog", return_value={}),
                patch.object(paired, "balances", return_value={}),
                patch.object(paired, "generate", return_value=[(step, draw)]),
                patch.object(paired, "Employee", side_effect=make_user),
                patch.object(paired, "journey", side_effect=journey),
                patch.object(paired, "check_batch", return_value=0),
            ):
                status = paired.run(log, 249, 1, 1, False)

        self.assertEqual(status, 0)
        self.assertEqual({arm for arm, _, _ in dispatched}, {"edge", "stock"})
        for _, planned, payload in dispatched:
            self.assertEqual(planned, payload)
            self.assertEqual(planned["client_voucher_id"], step)
            self.assertEqual(planned["warehouse"], "Shop 1 - KMD")
            self.assertEqual(
                planned["items"], [{"item_code": "KM-00185", "qty": 2, "uom": "Nos"}]
            )


class PairedReopenTests(unittest.TestCase):
    def payload(self):
        return {"client_voucher_id": "lane2-s612-58", "customer": "KM-CUST-0001"}

    def test_edge_reopen_uses_sale_status_get_and_preserves_invoice_reference(self):
        user = Mock()
        user.arm = "edge"
        payload = self.payload()
        name = "ACC-SINV-2026-31009"
        response = {
            "status": "posted",
            "voucher_no": name,
            "receipt": {"voucher_no": name, "party": payload["customer"]},
        }
        user.call.return_value = response

        result = paired.reopen_committed_invoice(
            user,
            "lane2-s612-58",
            payload,
            name,
            monotonic=lambda: 0.0,
        )

        self.assertIs(result, response)
        user.call.assert_called_once_with(
            "lane2-s612-58",
            paired.SALE_STATUS,
            {"client_voucher_id": payload["client_voucher_id"]},
            expected=(200, 429),
            http_method="GET",
        )

    def test_stock_reopen_honors_retry_after_and_succeeds_within_budget(self):
        user = Mock()
        user.arm = "stock"
        payload = self.payload()
        name = "ACC-SINV-2026-31009"
        user.call.side_effect = [
            {"status": 429, "retry_after": "0.2"},
            {"docstatus": 1, "name": name, "customer": payload["customer"]},
        ]
        sleeps = []
        clock = iter([0.0, 0.1])

        result = paired.reopen_committed_invoice(
            user,
            "lane2-s612-58",
            payload,
            name,
            sleep=sleeps.append,
            monotonic=lambda: next(clock),
            random_value=lambda: 0.5,
        )

        self.assertEqual(result["name"], name)
        self.assertEqual(user.call.call_count, 2)
        self.assertEqual(user.call.call_args_list[0].args[1], "frappe.client.get")
        self.assertEqual(len(sleeps), 1)
        self.assertAlmostEqual(sleeps[0], 0.2125)

    def test_reopen_stops_when_retry_after_exceeds_remaining_budget(self):
        user = Mock()
        user.arm = "stock"
        payload = self.payload()
        user.call.return_value = {"status": 429, "retry_after": "2"}
        sleeps = []
        clock = iter([0.0, 11.99])

        with self.assertRaisesRegex(ValueError, "12-second HTTP 429 admission budget"):
            paired.reopen_committed_invoice(
                user,
                "lane2-s612-58",
                payload,
                "ACC-SINV-2026-31009",
                sleep=sleeps.append,
                monotonic=lambda: next(clock),
                random_value=lambda: 0.5,
            )

        self.assertEqual(user.call.call_count, 1)
        self.assertEqual(sleeps, [])

    def test_reopen_rejects_a_changed_invoice_reference(self):
        user = Mock()
        user.arm = "edge"
        payload = self.payload()
        user.call.return_value = {
            "status": "posted",
            "voucher_no": "ACC-SINV-OTHER",
            "receipt": {"voucher_no": "ACC-SINV-OTHER", "party": payload["customer"]},
        }

        with self.assertRaisesRegex(ValueError, "reopen mismatch"):
            paired.reopen_committed_invoice(
                user,
                "lane2-s612-58",
                payload,
                "ACC-SINV-2026-31009",
                monotonic=lambda: 0.0,
            )

    def test_employee_get_calls_use_query_parameters(self):
        employee = object.__new__(Employee)
        employee.arm = "edge"
        employee.name = "cashier2"
        employee.log = Mock()
        employee.client = Mock()
        employee.client.request.return_value = (
            200,
            {},
            b'{"message":{"status":"posted"}}',
            [],
        )
        params = {"client_voucher_id": "lane2-s612-58"}

        result = employee.call(
            "lane2-s612-58",
            paired.SALE_STATUS,
            params,
            expected=(200, 429),
            http_method="GET",
        )

        self.assertEqual(result, {"status": "posted"})
        employee.client.request.assert_called_once_with(
            "GET", "/api/method/" + paired.SALE_STATUS, query=params
        )


if __name__ == "__main__":
    unittest.main()
