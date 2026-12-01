from __future__ import annotations

import sys
import unittest
from datetime import datetime
from decimal import Decimal
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import LawKind, Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.erpnext.laws import dirty_range_completeness
from verify.packs.erpnext.protocol import Cancel, Receipt, Return, Sale, SaleLine
from verify.packs.erpnext.world_gap import GapModelWorld, IgnoresValuationDirtyWorld, ValuationMasterDataChange

DIRTY_LAW = "erpnext.dirty_range_completeness"
WAREHOUSE = "SHOP-A"
ITEM = "ITEM-A"


def fixed_dirty_ops():
	def line(qty: int) -> SaleLine:
		return SaleLine(ITEM, Decimal(qty), Decimal("10.00"))

	return (
		Sale("GAP-S-FALLBACK", WAREHOUSE, datetime(2026, 1, 1, 8), (line(1),)),
		Receipt("GAP-R-INITIAL", WAREHOUSE, datetime(2026, 1, 2, 8), ITEM, Decimal(12), Decimal("5.00")),
		Sale("GAP-S-PARTIAL", WAREHOUSE, datetime(2026, 1, 3, 9), (line(2),)),
		Sale("GAP-S-FULL", WAREHOUSE, datetime(2026, 1, 3, 10), (line(2),)),
		Sale("GAP-S-CANCEL", WAREHOUSE, datetime(2026, 1, 3, 11), (line(1),)),
		Return("GAP-RT-PARTIAL", "GAP-S-PARTIAL", datetime(2026, 1, 4, 9), (line(1),)),
		Return("GAP-RT-FULL", "GAP-S-FULL", datetime(2026, 1, 4, 10), (line(2),)),
		Cancel("GAP-S-CANCEL"),
		Receipt("GAP-R-BACKDATED", WAREHOUSE, datetime(2026, 1, 2, 20), ITEM, Decimal(4), Decimal("6.00")),
		ValuationMasterDataChange(ITEM, Decimal("7.00")),
	)


class DirtyRangeCompletenessTests(unittest.TestCase):
	def law_spec(self):
		registry = Registry()
		dirty_range_completeness.register(registry)
		return registry.get(DIRTY_LAW)

	def test_correct_world_marks_master_data_edit_dirty_and_keeps_stored_rows_out_of_trust(self):
		world = GapModelWorld()
		for op in fixed_dirty_ops()[:-1]:
			world.apply(op)
		self.assertEqual(world.dirty_days(), frozenset())

		world.apply(fixed_dirty_ops()[-1])

		self.assertIn("2026-01-01", world.dirty_days())
		self.assertIn(
			{"company": world.company, "from_date": "2026-01-01", "to_date": "2026-01-01", "source_doctype": "Model Dirty Range", "source_docname": "2026-01-01"},
			world.dirty_ranges(),
		)
		self.assertNotEqual(
			world.summary_rows("2026-01-01", "2026-01-01"),
			world.clean_set_a_contributions("2026-01-01", "2026-01-01"),
		)

	def test_defective_world_ignores_master_data_dirty_marking(self):
		world = IgnoresValuationDirtyWorld()
		for op in fixed_dirty_ops():
			world.apply(op)
		self.assertEqual(world.dirty_days(), frozenset())

	def test_dirty_law_passes_correct_model(self):
		result = run_law(self.law_spec(), GapModelWorld, tier=Tier.EDIT, seed=0, max_examples=2)
		self.assertIs(result.outcome, Outcome.PASS)
		self.assertEqual(result.missing_classes, frozenset())

	def test_dirty_law_kills_dirty_marking_canary(self):
		result = run_law(self.law_spec(), IgnoresValuationDirtyWorld, tier=Tier.EDIT, seed=0, max_examples=1)
		self.assertIs(result.outcome, Outcome.FAIL)

	def test_dirty_law_registration(self):
		spec = self.law_spec()
		self.assertIs(spec.kind, LawKind.METAMORPHIC)
		self.assertEqual(spec.world, "erpnext.model")
		self.assertFalse(spec.needs_bench)
		self.assertFalse(spec.live)
		self.assertIn("valuation_master_change", spec.required_classes)


if __name__ == "__main__":
	unittest.main()
