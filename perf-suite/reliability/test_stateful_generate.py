import unittest
from datetime import datetime
from decimal import Decimal

import stateful_generate
from verify.packs.erpnext.protocol import Return, Sale, SaleLine


def line(item, qty, rate="10", discount="0", uom="Nos", conversion="1"):
    return SaleLine(
        item_code=item,
        qty=Decimal(qty),
        rate=Decimal(rate),
        uom=uom,
        conversion_factor=Decimal(conversion),
        discount_amount=Decimal(discount),
    )


class FixtureProjectionTests(unittest.TestCase):
    def test_repeated_fractional_returns_project_to_executable_whole_units(self):
        posting = datetime(2024, 1, 1)
        sale = Sale("SAL-1", "SHOP", posting, (line("ITEM", "1", uom="Pack", conversion="12"),))
        first = Return("RET-1", "SAL-1", posting, (line("ITEM", "0.5", discount="1"),))
        second = Return("RET-2", "SAL-1", posting, (line("ITEM", "0.5", discount="1"),))

        projected = stateful_generate.project_fixture_sequence((sale, first, second))

        self.assertEqual([operation.ref for operation in projected], ["SAL-1", "RET-1"])
        self.assertEqual(projected[1].lines[0].qty, Decimal(1))
        self.assertEqual(projected[1].lines[0].discount_amount, Decimal(2))
        self.assertIn("full_return", stateful_generate.fixture_coverage_classes(projected))

    def test_fractional_return_rounds_down_without_exceeding_sale(self):
        posting = datetime(2024, 1, 1)
        sale = Sale("SAL-1", "SHOP", posting, (line("ITEM", "3", discount="3"),))
        partial = Return("RET-1", "SAL-1", posting, (line("ITEM", "1.5", discount="1.5"),))

        projected = stateful_generate.project_fixture_sequence((sale, partial))
        projected_line = projected[1].lines[0]

        self.assertEqual(projected_line.qty, Decimal(1))
        self.assertEqual(projected_line.uom, "Nos")
        self.assertEqual(projected_line.conversion_factor, Decimal(1))
        self.assertEqual(projected_line.discount_amount, Decimal(1))
        self.assertIn("partial_return", stateful_generate.fixture_coverage_classes(projected))


if __name__ == "__main__":
    unittest.main()
