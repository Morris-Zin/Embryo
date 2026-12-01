from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.erpnext.gap_defects import (
	ExactProfitRoundingWorld,
	FloatProfitRoundingWorld,
	IdealSaleFingerprintWorld,
	OverrideRateOmissionFingerprintWorld,
	RealProfitRoundingWorld,
	RealSaleFingerprintWorld,
	SortedRowFloatQtyFingerprintWorld,
)
from verify.packs.erpnext.laws import idempotency_payload_completeness, rounding_exactness

IDEMPOTENCY = "erpnext.idempotency_payload_completeness"
ROUNDING = "erpnext.rounding_exactness"
PAYLOAD = {
	"customer": "Customer-1",
	"warehouse": "Shop-1",
	"price_list": "Price-1",
	"payment_mode": "Cash",
	"posting_date": "2026-01-02",
	"posting_time": "10:20:30",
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
		{"qty": "1.000", "base_amount": "1.005", "buying_amount": "0.000", "tie": True, "negative": False},
		{"qty": "2.000", "base_amount": "-2.675", "buying_amount": "0.015", "tie": True, "negative": True},
		{"qty": "3.000", "base_amount": "0.084", "buying_amount": "-0.026", "tie": False, "negative": True},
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
	return run_law(registry.get(ROUNDING), world_type, tier=Tier.EDIT, max_examples=1)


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
			},
		)

	def test_real_fingerprint_omits_material_item_rate(self):
		ctx = FixedContext(RealSaleFingerprintWorld(), PAYLOAD)
		with self.assertRaisesRegex(AssertionError, "rate changes"):
			idempotency_payload_completeness.idempotency_payload_completeness(ctx)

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

	def test_real_fingerprint_runner_result_is_a_finding(self):
		result = run_idempotency(RealSaleFingerprintWorld)
		self.assertIs(result.outcome, Outcome.FAIL)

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
	def test_exact_reference_rounding_passes(self):
		ctx = FixedContext(ExactProfitRoundingWorld(), ROUNDING_CASE)
		rounding_exactness.rounding_exactness(ctx)
		self.assertEqual(
			ctx.commit(),
			{
				rounding_exactness.POSITIVE_HALF,
				rounding_exactness.NEGATIVE_HALF,
				rounding_exactness.NEAR_HALF,
			},
		)

	def test_real_rounding_misses_legacy_half_cent_tie(self):
		ctx = FixedContext(RealProfitRoundingWorld(), ROUNDING_CASE)
		with self.assertRaisesRegex(AssertionError, "selling amount"):
			rounding_exactness.rounding_exactness(ctx)

	def test_float_rounding_canary_is_killed(self):
		ctx = FixedContext(FloatProfitRoundingWorld(), ROUNDING_CASE)
		with self.assertRaisesRegex(AssertionError, "selling amount"):
			rounding_exactness.rounding_exactness(ctx)
		result = run_rounding(FloatProfitRoundingWorld)
		self.assertIs(result.outcome, Outcome.FAIL)

	def test_real_rounding_runner_result_is_a_finding(self):
		result = run_rounding(RealProfitRoundingWorld)
		self.assertIs(result.outcome, Outcome.FAIL)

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
