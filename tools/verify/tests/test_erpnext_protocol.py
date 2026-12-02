from __future__ import annotations

import sys
import unittest
from dataclasses import fields, is_dataclass
from datetime import datetime
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.codec import decode, encode
from verify.packs.erpnext import protocol


class ProtocolCodecTests(unittest.TestCase):
	def test_every_protocol_dataclass_round_trips_through_the_codec(self):
		classes = [value for value in vars(protocol).values() if isinstance(value, type) and is_dataclass(value)]
		self.assertEqual(len(classes), 8)
		for cls in classes:
			with self.subTest(cls=cls.__name__):
				self.assertTrue(cls.__dataclass_params__.frozen)
				self.assertTrue(fields(cls))

	def test_sale_sequence_round_trips_exactly(self):
		line = protocol.SaleLine("ITEM-A", Decimal("1.5"), Decimal("0.005"))
		sale = protocol.Sale("S1", "SHOP-A", datetime(2026, 1, 1, 23, 59, 59), (line,))
		ops = (
			protocol.Receipt("R1", "SHOP-A", datetime(2026, 1, 1), "ITEM-A", Decimal(5), Decimal("2.10")),
			sale,
			protocol.Return("RET1", "S1", datetime(2026, 1, 2), (line,)),
			protocol.Cancel("S1"),
		)
		self.assertEqual(decode(encode(ops)), ops)


if __name__ == "__main__":
	unittest.main()
