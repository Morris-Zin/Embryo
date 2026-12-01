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
	IdealSaleFingerprintWorld,
	OverrideRateOmissionFingerprintWorld,
	RealSaleFingerprintWorld,
	SortedRowFloatQtyFingerprintWorld,
)
from verify.packs.erpnext.laws import idempotency_payload_completeness

IDEMPOTENCY = "erpnext.idempotency_payload_completeness"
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


class FixedContext(LawContext):
	def __init__(self, world, *draws):
		values = iter(draws)
		super().__init__(world, lambda _strategy: next(values))


def run_idempotency(world_type):
	registry = Registry()
	idempotency_payload_completeness.register(registry)
	return run_law(registry.get(IDEMPOTENCY), world_type, tier=Tier.EDIT, max_examples=1)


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


if __name__ == "__main__":
	unittest.main()
