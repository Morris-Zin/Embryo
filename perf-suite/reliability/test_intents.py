import unittest
from decimal import Decimal

from intents import verify
from ledger import TABLES


def row(table, values):
    fields = TABLES[table][1]
    missing = object()
    values.setdefault("is_cancelled", 0)
    return [values.get(field, missing if field == "idx" else 0) for field in fields]


class IntentsTest(unittest.TestCase):
    def test_sales_invoice_lines_use_named_oracle_fields(self):
        item = {
            "idx": 1,
            "item_code": "ITEM-A",
            "qty": Decimal(2),
            "price_list_rate": Decimal(100),
            "warehouse": "Shop 1 - KMD",
            "margin_type": "Amount",
            "margin_rate_or_amount": Decimal(999),
        }
        request = {
            "items": [{"item_code": "ITEM-A", "qty": Decimal(2)}],
            "warehouse": "Shop 1 - KMD",
            "customer": "Walk-in Customer",
            "payment_mode": None,
        }
        invoice = dict(
            zip(
                TABLES["Sales Invoice"][1],
                row(
                    "Sales Invoice",
                    {
                        "grand_total": Decimal(200),
                        "currency": "USD",
                        "customer": "Walk-in Customer",
                        "paid_amount": Decimal(0),
                        "outstanding_amount": Decimal(200),
                        "docstatus": 1,
                    },
                ),
                strict=True,
            )
        )
        doc = {
            "Sales Invoice": [list(invoice.values())],
            "Sales Invoice Item": [row("Sales Invoice Item", item)],
        }
        self.assertNotIn(
            "basket or price",
            verify(doc, request, {"ITEM-A": Decimal(100)}, {"Shop 1 - KMD": "Stock In Hand - KMD"}),
        )


if __name__ == "__main__":
    unittest.main()
