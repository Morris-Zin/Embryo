"""Compare the ordered snapshot lookup with an independent backwards scan."""

import sqlite3
from contextlib import closing
from unittest import TestCase

from hypothesis import given
from hypothesis import strategies as st
from probe_export_ledger_snapshot import LedgerSnapshot

ROWS = st.lists(
    st.tuples(
        st.sampled_from(["item-a", "item-b", "item-c"]),
        st.sampled_from(["bin-a", "bin-b"]),
        st.sampled_from(["Sales Invoice", "Stock Entry", "Delivery Note"]),
        st.sampled_from(["voucher-a", "voucher-b", "voucher-c", "voucher-d"]),
        st.sampled_from(["line-a", "line-b"]),
        st.integers(1, 100),
        st.integers(1, 3),
        st.decimals(min_value=-1000, max_value=1000, places=9),
        st.integers(-100, 100),
    ),
    min_size=1,
    max_size=180,
)


class TestLedgerSnapshot(TestCase):
    @given(ROWS)
    def test_snapshot_agrees_with_latest_ordered_match_and_prior_movement(self, rows):
        ordered = sorted(rows, key=lambda row: (row[:2], row[5:7]))
        keys = list(dict.fromkeys(row[:5] for row in rows))
        keys.append(("unknown item", "bin-a", "Sales Invoice", "voucher-a", "line-a"))
        expected = {}
        for key in keys:
            if key[2] == "Stock Entry":
                continue
            history = sorted(
                (row for row in rows if row[:2] == key[:2]),
                key=lambda row: row[5:7],
                reverse=True,
            )
            if len({row[5:7] for row in history}) != len(history):
                continue
            for index, row in enumerate(history):
                if row[:5] == key:
                    previous = (
                        history[index + 1][7] if index + 1 < len(history) else None
                    )
                    expected[key] = (
                        str(row[7]),
                        str(row[8]),
                        None if previous is None else str(previous),
                    )
                    break

        with closing(sqlite3.connect(":memory:")) as connection:
            snapshot = LedgerSnapshot(connection)
            self.assertEqual(snapshot.build(map(list, ordered)), len(rows))
            actual = {row[:5]: row[5:] for row in snapshot.find(keys)}
            self.assertEqual(actual, expected)

    def test_null_ordering_falls_back_without_affecting_other_pairs(self):
        rows = [
            ("a", "bin", "Stock Entry", "entry", "1", None, 1, 5, 5),
            ("a", "bin", "Sales Invoice", "sale", "1", 3, 1, 4, -1),
            ("b", "bin", "Stock Entry", "entry", "2", 1, 1, 10, 5),
            ("b", "bin", "Sales Invoice", "sale", "2", 3, 1, 8, -1),
        ]
        with closing(sqlite3.connect(":memory:")) as connection:
            snapshot = LedgerSnapshot(connection)
            snapshot.build(rows)
            self.assertEqual(
                list(snapshot.find([rows[1][:5], rows[3][:5]])),
                [(*rows[3][:5], "8", "-1", "10")],
            )

    def test_tied_predecessors_defer_even_when_match_is_unique(self):
        rows = [
            ("item", "bin", "Stock Entry", "entry-a", "1", 1, 1, 7, 5),
            ("item", "bin", "Stock Entry", "entry-b", "2", 1, 1, 10, 5),
            ("item", "bin", "Sales Invoice", "sale", "3", 2, 1, 8, -1),
        ]
        with closing(sqlite3.connect(":memory:")) as connection:
            snapshot = LedgerSnapshot(connection)
            snapshot.build(rows)
            self.assertEqual(list(snapshot.find([rows[2][:5]])), [])
