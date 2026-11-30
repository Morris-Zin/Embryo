"""Check the resolver's batch lifetime and native fallback for price contexts."""

from unittest import TestCase

from hypothesis import given, strategies as st
from probe_item_price_batch import PRICE_FILTERS, ItemPriceBatch


class TestItemPriceBatch(TestCase):
    @given(
        st.lists(st.tuples(st.integers(0, 2), st.sampled_from(["a", "b", "x"])),
                 min_size=1, max_size=40),
        st.integers(0, 40),
    )
    def test_only_unique_rows_from_the_first_context_before_writes(self, requests, first_write):
        calls = []
        position = 0
        unique = {"a": {"name": "price-a", "price_list_rate": 5}}

        def read(context, codes):
            self.assertEqual(codes, ["a", "b"])
            calls.append(tuple(context.get(field) for field in PRICE_FILTERS))
            return unique

        batch = ItemPriceBatch({"a", "b"}, read, lambda: position < first_write)
        first_context = None
        for position, (tier, code) in enumerate(requests):
            pctx = {"price_list": f"list-{tier}", "uom": "Nos"}
            if first_context is None and code != "x" and position < first_write:
                first_context = tier
            expected = unique.get(code) if tier == first_context and position < first_write else None
            self.assertEqual(batch.find(pctx, code, False, False, None), expected)
        self.assertEqual(len(calls), int(first_context is not None))

    def test_batch_and_other_native_query_variants_are_not_cached(self):
        def unexpected_read(*args):
            self.fail(f"Unexpected prefetch for {args}")

        batch = ItemPriceBatch({"a", "b"}, unexpected_read, lambda: True)
        pctx = {"price_list": "selling", "uom": "Nos"}
        self.assertIsNone(batch.find(pctx, "a", True, False, None))
        self.assertIsNone(batch.find(pctx, "a", False, True, None))
        self.assertIsNone(batch.find(pctx, "a", False, False, 1))
        self.assertIsNone(batch.find({**pctx, "batch_no": "lot"}, "a", False, False, None))
