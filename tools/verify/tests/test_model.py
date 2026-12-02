from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import (
	BASE_NAMESPACE,
	LawKind,
	LawSpec,
	Level,
	Outcome,
)


class ModelTests(unittest.TestCase):
	def test_level_rank_orders_strongest_first(self):
		self.assertLess(Level.PROVEN_MODEL.rank, Level.TESTED.rank)
		self.assertLess(Level.TESTED.rank, Level.UNVERIFIED.rank)

	def test_only_pass_and_inconclusive_are_not_failures(self):
		non_failures = {outcome for outcome in Outcome if not outcome.is_failure}
		self.assertEqual(non_failures, {Outcome.PASS, Outcome.INCONCLUSIVE})

	def test_qualified_id_namespaces_candidates(self):
		base = LawSpec(id="a", kind=LawKind.INVARIANT, func=lambda ctx: None)
		cand = LawSpec(id="a", kind=LawKind.INVARIANT, func=lambda ctx: None, namespace="candidate:pr1")
		self.assertEqual(base.namespace, BASE_NAMESPACE)
		self.assertEqual(base.qualified_id, "a")
		self.assertEqual(cand.qualified_id, "candidate:pr1/a")


if __name__ == "__main__":
	unittest.main()
