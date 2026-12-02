from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import CanaryCorpus, corpus_from_pack, run_canaries
from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.erpnext.gap_defects import (
	BANKERS_ROUNDING,
	COMMERCIAL_ROUNDING,
	LEGACY_ROUNDING,
	ROUNDING_METHODS,
	FloatProfitRoundingWorld,
	IdealSaleFingerprintWorld,
	OverrideRateOmissionFingerprintWorld,
	RealProfitRoundingWorld,
	RealSaleFingerprintWorld,
	SortedRowFloatQtyFingerprintWorld,
	TailSortedSaleFingerprintWorld,
	TruncatedSaleFingerprintWorld,
	TwoLineSortedSaleFingerprintWorld,
	pinned_flt,
)
from verify.packs.erpnext.laws import idempotency_payload_completeness, rounding_exactness

IDEMPOTENCY = "erpnext.idempotency_payload_completeness"
ROUNDING = "erpnext.rounding_exactness"
PAYLOAD = {
	"customer": "Customer-1",
	"warehouse": "Shop-1",
	"price_list": "Price-1",
	"payment_mode": "Cash",
	"override_rate": True,
	"items": [
		{"item_code": "ITEM-1", "qty": "2.500", "uom": "Nos", "rate": "10.00", "discount_amount": "1.00"},
		{"item_code": "ITEM-1", "qty": "3.000", "uom": "Nos", "rate": "11.00", "discount_amount": "2.00"},
	],
}
ROUNDING_CASE = {
	"currency_precision": 2,
	"float_precision": 2,
	"rows": [
		{"qty": "1.000", "base_amount": "1.005", "buying_amount": "0.000"},
		{"qty": "1.000", "base_amount": "1.60", "buying_amount": "1.49"},
		{"qty": "2.000", "base_amount": "-2.675", "buying_amount": "0.015"},
		{"qty": "3.000", "base_amount": "0.084", "buying_amount": "-0.026"},
	],
}


class FixedContext(LawContext):
	def __init__(self, world, *draws):
		values = iter(draws)
		super().__init__(world, lambda _strategy: next(values))


def run_idempotency(world_type):
	registry = Registry()
	idempotency_payload_completeness.register(registry)
	return run_law(registry.get(IDEMPOTENCY), world_type, tier=Tier.EDIT, max_examples=1)


def run_rounding(world_type):
	registry = Registry()
	rounding_exactness.register(registry)
	return run_law(registry.get(ROUNDING), world_type, tier=Tier.EDIT)


class IdempotencyPayloadCompletenessTests(unittest.TestCase):
	def test_exact_reference_fingerprint_passes(self):
		ctx = FixedContext(IdealSaleFingerprintWorld(), PAYLOAD)
		idempotency_payload_completeness.idempotency_payload_completeness(ctx)
		self.assertEqual(
			ctx.commit(),
			{
				idempotency_payload_completeness.SEMANTIC_FIELD,
				idempotency_payload_completeness.LINE_ORDER,
				idempotency_payload_completeness.NONSEMANTIC_EQUIVALENCE,
				"single_line",
				"two_lines",
			},
		)

	def test_override_rate_omission_canary_is_killed(self):
		ctx = FixedContext(OverrideRateOmissionFingerprintWorld(), PAYLOAD)
		with self.assertRaisesRegex(AssertionError, "override rate flag"):
			idempotency_payload_completeness.idempotency_payload_completeness(ctx)
		result = run_idempotency(OverrideRateOmissionFingerprintWorld)
		self.assertIs(result.outcome, Outcome.FAIL)

	def test_sorted_rows_and_float_qty_canary_is_killed(self):
		ctx = FixedContext(SortedRowFloatQtyFingerprintWorld(), PAYLOAD)
		with self.assertRaisesRegex(AssertionError, "line order"):
			idempotency_payload_completeness.idempotency_payload_completeness(ctx)
		result = run_idempotency(SortedRowFloatQtyFingerprintWorld)
		self.assertIs(result.outcome, Outcome.FAIL)

	def test_real_sale_fingerprint_passes(self):
		result = run_idempotency(RealSaleFingerprintWorld)
		self.assertIs(result.outcome, Outcome.PASS)
		self.assertIn(idempotency_payload_completeness.TAIL_LINES, result.covered_classes)
		self.assertIn(idempotency_payload_completeness.TAIL_ORDER, result.covered_classes)
		self.assertLessEqual({"single_line", "two_lines", "three_lines"}, result.covered_classes)

	def assert_canary_killed(self, case_id):
		registry = Registry()
		idempotency_payload_completeness.register(registry)
		corpus = corpus_from_pack("verify.packs.erpnext")
		canary = next(case for case in corpus.canaries() if case.case_id == case_id)
		matrix = run_canaries(CanaryCorpus((canary,)), registry, tier=Tier.EDIT, seed=0)
		self.assertEqual(matrix[case_id, IDEMPOTENCY], "killed")

	def test_truncated_rows_canary_is_killed_by_a_third_line_change(self):
		payload = dict(PAYLOAD, items=[*PAYLOAD["items"], dict(PAYLOAD["items"][0], item_code="ITEM-3")])
		idempotency_payload_completeness.idempotency_payload_completeness(FixedContext(RealSaleFingerprintWorld(), payload))
		ctx = FixedContext(TruncatedSaleFingerprintWorld(), payload)
		with self.assertRaisesRegex(AssertionError, "line 3 item code"):
			idempotency_payload_completeness.idempotency_payload_completeness(ctx)
		self.assert_canary_killed("cnr-truncated-sale-fingerprint")

	def test_tail_sort_canary_is_killed_by_reordering_at_positions_three_and_four(self):
		third = dict(PAYLOAD["items"][0], item_code="ITEM-3")
		fourth = dict(PAYLOAD["items"][1], item_code="ITEM-4")
		payload = dict(PAYLOAD, items=[*PAYLOAD["items"], third, fourth])
		idempotency_payload_completeness.idempotency_payload_completeness(FixedContext(RealSaleFingerprintWorld(), payload))
		ctx = FixedContext(TailSortedSaleFingerprintWorld(), payload)
		with self.assertRaisesRegex(AssertionError, "line order changes at positions 3 and 4"):
			idempotency_payload_completeness.idempotency_payload_completeness(ctx)
		self.assert_canary_killed("cnr-unordered-sale-fingerprint-tail")

	def test_order_bug_confined_to_two_line_baskets_is_killed(self):
		third = dict(PAYLOAD["items"][0], item_code="ITEM-3")
		fourth = dict(PAYLOAD["items"][1], item_code="ITEM-4")
		payload = dict(PAYLOAD, items=[*PAYLOAD["items"], third, fourth])
		ctx = FixedContext(TwoLineSortedSaleFingerprintWorld(), payload)
		with self.assertRaisesRegex(AssertionError, "line order changes at positions 1 and 2 in a 2-line basket"):
			idempotency_payload_completeness.idempotency_payload_completeness(ctx)
		self.assert_canary_killed("cnr-unordered-two-line-sale-fingerprint")

	def test_registration(self):
		registry = Registry()
		idempotency_payload_completeness.register(registry)
		spec = registry.get(IDEMPOTENCY)
		self.assertIs(spec.kind, LawKind.METAMORPHIC)
		self.assertEqual(spec.world, "erpnext.sale_fingerprint.real")
		self.assertTrue(callable(registry.world("erpnext.sale_fingerprint.real")))
		self.assertTrue(callable(registry.world("erpnext.sale_fingerprint.omits_override_rate")))
		self.assertTrue(callable(registry.world("erpnext.sale_fingerprint.sorts_rows_floats_qty")))


class RoundingExactnessTests(unittest.TestCase):
	def test_pinned_frappe_half_cent_results(self):
		# Expected results from executing Frappe v16.60.2's flt/rounded.
		inputs = ("1.005", "-1.005", "2.675", "-2.675", "1.00499999999")
		for method, expected in (
			(LEGACY_ROUNDING, [1.01, -1.00, 2.68, -2.67, 1.01]),
			(BANKERS_ROUNDING, [1.00, -1.00, 2.68, -2.68, 1.00]),
			(COMMERCIAL_ROUNDING, [1.01, -1.01, 2.68, -2.68, 1.00]),
		):
			with self.subTest(method=method):
				self.assertEqual([pinned_flt(value, 2, rounding_method=method) for value in inputs], expected)
		self.assertEqual(pinned_flt("1.005", 2), 1.01)

	def test_real_rounding_matches_oracle_in_every_mode(self):
		for method in ROUNDING_METHODS:
			with self.subTest(method=method):
				ctx = FixedContext(RealProfitRoundingWorld(), dict(ROUNDING_CASE, rounding_method=method))
				rounding_exactness.rounding_exactness(ctx)
				self.assertEqual(
					ctx.commit(),
					{
						method,
						rounding_exactness.POSITIVE_HALF,
						rounding_exactness.NEGATIVE_HALF,
						rounding_exactness.NEAR_HALF,
					},
				)

	def test_float_rounding_canary_is_killed(self):
		for method in ROUNDING_METHODS:
			with self.subTest(method=method):
				ctx = FixedContext(FloatProfitRoundingWorld(), dict(ROUNDING_CASE, rounding_method=method))
				with self.assertRaisesRegex(AssertionError, "SHOP-1 gross profit percent"):
					rounding_exactness.rounding_exactness(ctx)
		result = run_rounding(FloatProfitRoundingWorld)
		self.assertIs(result.outcome, Outcome.FAIL)

	def test_real_rounding_runner_passes(self):
		result = run_rounding(RealProfitRoundingWorld)
		self.assertIs(result.outcome, Outcome.PASS)

	def test_registration(self):
		registry = Registry()
		rounding_exactness.register(registry)
		spec = registry.get(ROUNDING)
		self.assertIs(spec.kind, LawKind.ROUNDING)
		self.assertEqual(spec.world, "erpnext.profit_rounding.real")
		self.assertTrue(callable(registry.world("erpnext.profit_rounding.real")))
		self.assertTrue(callable(registry.world("erpnext.profit_rounding.float")))


if __name__ == "__main__":
	unittest.main()
