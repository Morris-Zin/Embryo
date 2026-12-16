import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import fifo

KM01026_ROWS = [
    [
        "Shop 1 - KMD",
        "KM-01026",
        "OPENING",
        "1",
        "1",
        "9.05",
        "9.05",
        "[[1, 9.05]]",
        "9.05",
        "9.05",
        "0",
    ],
    [
        "Shop 1 - KMD",
        "KM-01026",
        "INV-1",
        "-1",
        "0",
        "-9.05",
        "0",
        "[[0, 9.05]]",
        "9.05",
        "0",
        "0",
    ],
]


def source(root, name="INV-1"):
    event = {"arm": "edge", "method": fifo.SALE, "status": 200, "name": name}
    (root / "events.jsonl").write_text(json.dumps(event) + "\n", encoding="utf-8")
    return root


def replay_rows(rows):
    with (
        tempfile.TemporaryDirectory() as temporary,
        patch.object(fifo, "rows", return_value=rows),
    ):
        return fifo.replay("edge", [source(Path(temporary))])


class FifoReplayTests(unittest.TestCase):
    def test_km01026_final_unit_retains_zero_rate_layer(self):
        result = replay_rows(KM01026_ROWS)

        self.assertEqual(result["movements"], 1)
        self.assertEqual(result["invoices"], 1)
        self.assertEqual(result["missing"], [])
        self.assertFalse(result["mismatches"])
        self.assertEqual(result["examples"], [])

    def test_retained_zero_layer_errors_keep_discrepancy_data(self):
        cases = [
            ("missing layer", "[]", "[]"),
            ("wrong rate", "[[0, 9.06]]", "[[0, Decimal('9.06')]]"),
            (
                "extra layer",
                "[[0, 9.05], [0, 9.05]]",
                "[[0, Decimal('9.05')], [0, Decimal('9.05')]]",
            ),
        ]
        for label, stored, found in cases:
            with self.subTest(label):
                rows = [KM01026_ROWS[0], [*KM01026_ROWS[1]]]
                rows[1][7] = stored
                result = replay_rows(rows)

                self.assertEqual(result["mismatches"]["queue"], 1)
                self.assertIn(
                    [
                        "INV-1",
                        ("Shop 1 - KMD", "KM-01026"),
                        "queue",
                        "[[0, Decimal('9.05')]]",
                        found,
                    ],
                    result["examples"],
                )

    def test_retained_rate_uses_incoming_outgoing_then_previous_rate(self):
        cases = [
            ("8.25", "7.5", "[[0, 8.25]]"),
            ("0", "7.5", "[[0, 7.5]]"),
            ("0", "0", "[[0, 9.05]]"),
        ]
        for incoming, outgoing, stored in cases:
            with self.subTest(incoming=incoming, outgoing=outgoing):
                rows = [KM01026_ROWS[0], [*KM01026_ROWS[1]]]
                rows[1][7] = stored
                rows[1][9] = incoming
                rows[1][10] = outgoing
                result = replay_rows(rows)

                self.assertFalse(result["mismatches"])
                self.assertEqual(result["examples"], [])


if __name__ == "__main__":
    unittest.main()
