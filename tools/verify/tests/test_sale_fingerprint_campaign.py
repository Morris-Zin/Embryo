from __future__ import annotations

import unittest

from verify.campaigns.sale_fingerprint import evaluate
from verify.packs.erpnext.gap_defects import (
	RealSaleFingerprintWorld,
	TailSortedSaleFingerprintWorld,
	TruncatedSaleFingerprintWorld,
	TwoLineSortedSaleFingerprintWorld,
)


class SaleFingerprintCampaignTests(unittest.TestCase):
	def setUp(self):
		self.real = RealSaleFingerprintWorld().fingerprint

	def test_observes_every_planned_case_against_the_real_implementation(self):
		result = evaluate(self.real)
		self.assertTrue(result.passed)
		self.assertEqual(len(result.obligations), 9)
		self.assertEqual(sum(obligation.observed for obligation in result.obligations), 262)
		self.assertTrue(all(obligation.observed == obligation.attempted for obligation in result.obligations))

	def test_known_order_and_presence_faults_have_distinguishing_witnesses(self):
		for world in (TruncatedSaleFingerprintWorld, TailSortedSaleFingerprintWorld, TwoLineSortedSaleFingerprintWorld):
			with self.subTest(world=world.__name__):
				fingerprint = world().fingerprint
				result = evaluate(fingerprint)
				self.assertEqual(result.outcome, "violation")
				witness = next(witness for witness in result.findings if witness.obligation == "ordered_baskets_1_to_4")
				self.assertFalse(witness.expected_equal)
				self.assertEqual(fingerprint(**witness.left), fingerprint(**witness.right))
				self.assertNotEqual(self.real(**witness.left), self.real(**witness.right))

	def test_distinguishes_a_semantic_split_from_an_unavailable_observation(self):
		def sensitive_to_spelling(**payload):
			return self.real(**payload) + str(payload["items"][0]["qty"])

		result = evaluate(sensitive_to_spelling)
		self.assertEqual(result.outcome, "violation")
		self.assertTrue(any(witness.expected_equal for witness in result.findings))

		def unavailable(**payload):
			raise RuntimeError("no observation")

		result = evaluate(unavailable)
		self.assertEqual(result.outcome, "error")
		self.assertFalse(result.findings)
		self.assertEqual(len(result.errors), len(result.obligations))
		self.assertTrue(all(obligation.observed == 0 for obligation in result.obligations))

	def test_detects_rounding_authorized_three_place_rates_to_cents(self):
		def round_rates_to_cents(**payload):
			items = [
				dict(item, rate=round(float(item["rate"]), 2)) if item.get("rate") is not None else item
				for item in payload["items"]
			]
			return self.real(**(payload | {"items": items}))

		# This pair was independently specified before the initial campaign was frozen.
		request = {
			"customer": "Customer",
			"warehouse": "Shop",
			"price_list": "Standard",
			"payment_mode": "Card",
			"override_rate": True,
		}
		first = dict(request, items=[{"item_code": "A", "qty": 2, "uom": "Nos", "rate": "10.123"}])
		second = dict(request, items=[{"item_code": "A", "qty": 2, "uom": "Nos", "rate": "10.124"}])
		self.assertNotEqual(self.real(**first), self.real(**second))
		self.assertEqual(round_rates_to_cents(**first), round_rates_to_cents(**second))

		result = evaluate(round_rates_to_cents)
		self.assertEqual(result.outcome, "violation")
		self.assertEqual({witness.obligation for witness in result.findings}, {"override_rate_precision"})
		self.assertFalse(result.findings[0].expected_equal)

	def test_editing_returned_witnesses_does_not_change_campaign_inputs(self):
		failed = evaluate(lambda **payload: "")
		failed.errors[0].input["items"][0]["qty"] = "1.001"
		collapsed = evaluate(lambda **payload: "same")
		collapsed.findings[0].left["items"][0]["qty"] = "1.001"
		self.assertTrue(evaluate(self.real).passed)
