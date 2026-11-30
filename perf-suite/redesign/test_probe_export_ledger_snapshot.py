"""Compare the ordered snapshot lookup with an independent backwards scan."""

import sqlite3
from contextlib import closing
from types import SimpleNamespace
from unittest import TestCase

from hypothesis import given
from hypothesis import strategies as st
from probe_export_ledger_snapshot import (
    LedgerSnapshot,
    fetch_snapshot_chunk,
    has_pair_alias,
)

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
            actual = {row[:5]: row[5:8] for row in snapshot.find(keys)}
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
                [(*rows[3][:5], "8", "-1", "10", 2)],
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

    def test_same_voucher_and_detail_across_coordinates_and_types(self):
        rows = [
            ("a", "bin-a", "Stock Entry", "opening", "1", 1, 1, 40, 5),
            ("a", "bin-a", "Sales Invoice", "voucher", "1", 2, 1, 38, -1),
            ("a", "bin-a", "Delivery Note", "voucher", "1", 3, 1, 33, -1),
            ("a", "bin-b", "Sales Invoice", "voucher", "1", 1, 1, 70, -1),
            ("b", "bin-a", "Sales Invoice", "voucher", "1", 1, 1, 44, -1),
        ]
        missing = [("unknown", "bin-a", "Sales Invoice", str(i), "1") for i in range(100)]
        keys = [rows[1][:5], *missing, *(row[:5] for row in rows[2:])]
        with closing(sqlite3.connect(":memory:")) as connection:
            snapshot = LedgerSnapshot(connection)
            snapshot.build(rows)
            self.assertEqual(
                {row[:5]: row[5:8] for row in snapshot.find(keys)},
                {
                    rows[1][:5]: ("38", "-1", "40"),
                    rows[2][:5]: ("33", "-1", "38"),
                    rows[3][:5]: ("70", "-1", None),
                    rows[4][:5]: ("44", "-1", None),
                },
            )

    @given(st.lists(st.tuples(
        st.sampled_from(["A", "a", "B", "b", "C"]),
        st.sampled_from(["Warehouse", "warehouse", None]),
        st.booleans(),
    ), max_size=50))
    def test_boundaries_find_aliases_even_when_neither_group_is_indexed(self, rows):
        def collation(value):
            return value.casefold() if value is not None else ""

        def rank(pair):
            return tuple(map(collation, pair))

        class Database:
            def sql(self, sql, values):
                self.assert_shape(sql, values)
                aliases = any(
                    rank((item, warehouse)) == rank((next_item, next_warehouse))
                    for item, next_item, warehouse, next_warehouse
                    in zip(values[::4], values[1::4], values[2::4], values[3::4], strict=True)
                )
                return [(1,)] if aliases else []

            @staticmethod
            def assert_shape(sql, values):
                if sql.count("%s") != len(values):
                    raise ValueError("Wrong number of collation comparison arguments")

        ordered = sorted(rows, key=lambda row: rank(row[:2]))
        entries = [
            (item, warehouse, "Sales Invoice" if indexed else "Stock Entry",
             f"voucher-{position}", "1", position, 1, 15, -1)
            for position, (item, warehouse, indexed) in enumerate(ordered)
        ]
        distinct_pairs = {row[:2] for row in rows}
        expected = len({rank(pair) for pair in distinct_pairs}) != len(distinct_pairs)
        with closing(sqlite3.connect(":memory:")) as connection:
            snapshot = LedgerSnapshot(connection)
            snapshot.build(entries, record_boundaries=True)
            self.assertEqual(has_pair_alias(Database(), snapshot.pair_boundaries()), expected)

    def test_alias_after_first_query_batch(self):
        from unittest.mock import Mock

        db = Mock()
        db.sql.side_effect = [[], [(1,)]]
        boundaries = [
            ((f"item-{i}", "warehouse"), (f"item-{i + 1}", "warehouse"))
            for i in range(128)
        ]
        last_pair = (("item-128", "warehouse"), ("ITEM-128", "warehouse"))
        self.assertTrue(has_pair_alias(db, [*boundaries, last_pair]))
        self.assertEqual(db.sql.call_count, 2)
        self.assertEqual(db.sql.call_args.args[1], ["item-128", "ITEM-128", "warehouse", "warehouse"])

    @given(
        st.lists(st.tuples(
            st.sampled_from(["INV-1", "inv-1", "INV-2"]),
            st.sampled_from(["line", "LINE ", "unrelated"]),
            st.booleans(),
        ), max_size=12),
        st.integers(0, 14),
    )
    def test_bounded_lookup_matches_native_for_duplicate_and_case_variant_vouchers(self, vouchers, limit):
        class BatchTooLarge(Exception):
            pass

        rows = [
            ("other" if other_item else "item", "bin", "Sales Invoice", voucher, detail, order, 1, 10 - order, -1)
            for order, (voucher, detail, other_item) in enumerate(vouchers, start=1)
        ]
        keys = [
            ("item", "bin", "Sales Invoice", "INV-1", "line"),
            ("other", "bin", "Sales Invoice", "inv-1", "line"),
            ("other", "bin", "Sales Invoice", "UNKNOWN", "line"),
        ]

        def collate(value):
            return value.casefold().rstrip(" ")

        def native(generator, selected):
            folded = {tuple(map(collate, key)) for key in selected}
            sql_rows = [row for row in rows if tuple(map(collate, row[:5])) in folded]
            if len(sql_rows) > generator._invoice_row_limit:
                raise BatchTooLarge()
            for key in selected:
                pair = key[:2]
                history = [row for row in rows if row[:2] == pair]
                generator._sle_pair_exists[pair] = bool(history)
                match = next((row for row in reversed(history) if row[:5] == key), None)
                if match is None:
                    generator._matched_sles[key] = None
                    continue
                index = history.index(match)
                generator._matched_sles[key] = {"stock_value": str(match[7]), "qty": str(match[8])}
                generator._sle_predecessors[key] = {"stock_value": str(history[index - 1][7])} if index else None

        def generator():
            return SimpleNamespace(_invoice_row_limit=limit, _matched_sles={}, _sle_predecessors={}, _sle_pair_exists={})

        def within_detail_limit(selected, row_limit):
            details = {collate(key[4]) for key in selected}
            candidates = sum(collate(row[4]) in details for row in rows)
            return candidates <= row_limit

        expected = generator()
        with closing(sqlite3.connect(":memory:")) as connection:
            snapshot = LedgerSnapshot(connection)
            snapshot.build(sorted(rows, key=lambda row: row[:2]))
            try:
                native(expected, keys)
            except BatchTooLarge:
                rejected = True
            else:
                rejected = False
            for check_details in (None, within_detail_limit):
                actual = generator()
                try:
                    fetch_snapshot_chunk(snapshot, actual, keys, native, BatchTooLarge, check_details)
                except BatchTooLarge:
                    self.assertTrue(rejected)
                else:
                    self.assertFalse(rejected)
                self.assertEqual(vars(actual), vars(expected))
