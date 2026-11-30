"""Properties of the projected ledger writer's batch boundary."""

from types import SimpleNamespace
from unittest import TestCase

from hypothesis import given
from hypothesis import strategies as st
from probe_ledger_batch import LedgerBatch


def ledger_batch(insert):
    frappe = SimpleNamespace(
        local=SimpleNamespace(site="bench-loadtest.localhost"),
        conf=SimpleNamespace(db_host="db"),
        db=SimpleNamespace(bulk_insert=insert),
        get_hooks=lambda name: {},
    )
    return LedgerBatch(frappe, verify=False)


class TestLedgerBatch(TestCase):
    @given(
        st.lists(st.tuples(st.integers(), st.one_of(st.none(), st.text())), min_size=1)
    )
    def test_flush_publishes_complete_rows_in_document_order(self, values):
        inserts = []

        def insert(table, columns, rows):
            inserts.append((table, columns, list(rows)))

        batch = ledger_batch(insert)
        batch.rows.extend(
            {"actual_qty": qty, "stock_queue": queue} for qty, queue in values
        )
        batch.flush()

        self.assertEqual(
            inserts, [("Stock Ledger Entry", ("actual_qty", "stock_queue"), values)]
        )
        self.assertEqual(batch.rows, [])

    @given(st.integers())
    def test_different_columns_fail_before_insert(self, qty):
        def reject_insert(*args):
            self.fail("A batch with inconsistent columns must not reach the database")

        batch = ledger_batch(reject_insert)
        batch.rows.extend([{"actual_qty": qty}, {"qty_after_transaction": qty}])

        with self.assertRaisesRegex(ValueError, "different columns"):
            batch.flush()

    @given(st.lists(st.integers(min_value=1), min_size=1, max_size=30))
    def test_a_second_leg_flush_cannot_repeat_the_first(self, quantities):
        inserted = []

        def insert(table, columns, rows):
            inserted.append([qty for (qty,) in rows])

        batch = ledger_batch(insert)
        for sign in (-1, 1):
            batch.rows.extend({"actual_qty": sign * qty} for qty in quantities)
            batch.flush()

        self.assertEqual(inserted, [[-qty for qty in quantities], quantities])

    @given(st.lists(st.integers(), min_size=1))
    def test_write_error_propagates_to_voucher_transaction(self, quantities):
        def fail_insert(table, columns, rows):
            next(rows)
            raise RuntimeError("database write failed")

        batch = ledger_batch(fail_insert)
        batch.rows.extend({"actual_qty": qty} for qty in quantities)

        with self.assertRaisesRegex(RuntimeError, "database write failed"):
            batch.flush()
        self.assertEqual(batch.rows, [{"actual_qty": qty} for qty in quantities])
