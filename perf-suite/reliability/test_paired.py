import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import paired
from bench import Log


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


if __name__ == "__main__":
    unittest.main()
