from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import CanaryCorpus, corpus_from_pack, run_canaries
from verify.kernel.model import Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.erpnext.laws import durable_posting_recovery, lock_coordinate_completeness, posting_exactly_once

PACK = "verify.packs.erpnext"


class GapLawsTests(unittest.TestCase):
	def setUp(self):
		self.registry = Registry()
		self.registry.load_pack(PACK)

	def assert_law_passes(self, law_id):
		spec = self.registry.get(law_id)
		result = run_law(spec, self.registry.world(spec.world), tier=Tier.EDIT, max_examples=4)
		self.assertIs(result.outcome, Outcome.PASS, result.detail)
		self.assertEqual(result.covered_classes, spec.required_classes)

	def assert_canary_killed(self, case_id, law_id):
		corpus = CanaryCorpus()
		entry = next(entry for entry in corpus_from_pack(PACK).canaries() if entry.case_id == case_id)
		corpus.add(entry)
		matrix = run_canaries(corpus, self.registry, tier=Tier.EDIT, seed=0)
		self.assertEqual(matrix[case_id, law_id], "killed")

	def test_lock_coordinates_cover_modeled_ledger_legs(self):
		self.assert_law_passes(lock_coordinate_completeness.LAW_ID)

	def test_lock_coordinates_kill_missing_target_warehouse(self):
		self.assert_canary_killed("cnr-unlocked-packed-transfer-coordinate", lock_coordinate_completeness.LAW_ID)

	def test_posting_exactly_once_through_retries_and_ambiguous_commit(self):
		self.assert_law_passes(posting_exactly_once.LAW_ID)

	def test_posting_exactly_once_kills_claim_without_fence_token(self):
		self.assert_canary_killed("cnr-background-claim-expiry-crash-commit", posting_exactly_once.LAW_ID)

	def test_durable_posting_recovers_all_and_only_unposted_acceptances(self):
		self.assert_law_passes(durable_posting_recovery.LAW_ID)

	def test_durable_posting_recovery_kills_dispatcher_skipping_stale_claims(self):
		self.assert_canary_killed("cnr-redis-loss-scheduler-restart", durable_posting_recovery.LAW_ID)


if __name__ == "__main__":
	unittest.main()
