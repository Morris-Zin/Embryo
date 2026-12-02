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
		self.assertEqual(len(result.obligations), 8)
		self.assertEqual(sum(obligation.observed for obligation in result.obligations), 251)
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
