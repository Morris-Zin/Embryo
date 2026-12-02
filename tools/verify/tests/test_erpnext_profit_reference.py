from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.canaries import CanaryCorpus, corpus_from_pack, run_canaries
from verify.kernel.context import LawContext, LawViolation
from verify.kernel.model import Outcome, Tier
from verify.kernel.registry import Registry
from verify.kernel.runner import run_law
from verify.packs.erpnext.laws.constant_cost_profit_reference import LAW_ID, constant_cost_profit_reference
from verify.packs.erpnext.protocol import ProfitFilters
from verify.packs.erpnext.world_gap import (
	DoubledSaleConsiderationWorld,
	DoubledSellingWorld,
	GapModelWorld,
	OmitsBreakEvenWarehouseWorld,
)

PACK = "verify.packs.erpnext"
TERMS = {
	"paired": 2,
	"returned": 1,
	"singles": 2,
	"cost_a": 200,
	"cost_b": 400,
	"price_a": 1000,
	"price_b": 1500,
	"discount": 100,
}


class ProfitReferenceTests(unittest.TestCase):
	def setUp(self):
		self.registry = Registry()
		self.registry.load_pack(PACK)

	def test_reference_passes_clean_world_and_checks_every_view(self):
		spec = self.registry.get(LAW_ID)
		result = run_law(spec, self.registry.world(spec.world), tier=Tier.EDIT, max_examples=3)
		self.assertIs(result.outcome, Outcome.PASS, result.detail)
		self.assertEqual(result.covered_classes, spec.required_classes)

	def test_shared_formatter_fault_agrees_with_model_oracle_but_fails_reference(self):
		world = DoubledSellingWorld()
		ctx = LawContext(world, lambda _strategy: TERMS)
		with self.assertRaisesRegex(LawViolation, "constant-cost reference differs"):
			constant_cost_profit_reference(ctx)
		filters = ProfitFilters(world.company, "2026-01-31", "2026-02-01", group_by="Warehouse")
		self.assertEqual(world.profit_query(filters), world.oracle_profit(filters))
		# Net Pair sale 9 + Nos sale 30 gives 39 revenue; 12 cost gives 27 profit.
		wrong = world.profit_query(filters)[-1]
		self.assertEqual(wrong["gross_profit"], 66)

	def test_reference_detects_missing_break_even_group_with_an_unchanged_total(self):
		clean = GapModelWorld()
		constant_cost_profit_reference(LawContext(clean, lambda _strategy: TERMS))
		mutant = OmitsBreakEvenWarehouseWorld()
		with self.assertRaisesRegex(LawViolation, "constant-cost reference differs"):
			constant_cost_profit_reference(LawContext(mutant, lambda _strategy: TERMS))
		filters = ProfitFilters(clean.company, "2026-01-31", "2026-02-02", group_by="Warehouse")
		clean_rows = clean.profit_query(filters)
		mutant_rows = mutant.profit_query(filters)
		self.assertEqual(mutant_rows, mutant.oracle_profit(filters))
		self.assertEqual(clean_rows[-1], mutant_rows[-1])
		self.assertEqual(clean_rows[-1]["gross_profit"], 27)
		group = next(row for row in clean_rows if row["warehouse"] == "SHOP-C")
		self.assertEqual((group["qty"], group["selling_amount"], group["buying_amount"], group["gross_profit"]), (2, 8, 8, 0))
		self.assertNotIn("SHOP-C", {row["warehouse"] for row in mutant_rows})

	def test_reference_detects_doubled_consideration_in_a_balanced_journal(self):
		clean = GapModelWorld()
		constant_cost_profit_reference(LawContext(clean, lambda _strategy: TERMS))
		mutant = DoubledSaleConsiderationWorld()
		with self.assertRaisesRegex(LawViolation, "commercial journal differs"):
			constant_cost_profit_reference(LawContext(mutant, lambda _strategy: TERMS))
		filters = ProfitFilters(clean.company, "2026-01-31", "2026-02-01", group_by="Warehouse")
		self.assertEqual(mutant.profit_query(filters), clean.profit_query(filters))
		clean_sale = [entry for entry in clean.gl_entries() if entry.voucher_ref == "SA"]
		mutant_sale = [entry for entry in mutant.gl_entries() if entry.voucher_ref == "SA"]
		self.assertEqual(sum(entry.debit for entry in mutant_sale), sum(entry.credit for entry in mutant_sale))
		for account, amount_field in (("Debtors", "debit"), ("Income", "credit")):
			with self.subTest(account=account):
				self.assertEqual(next(getattr(entry, amount_field) for entry in clean_sale if entry.account == account), 18)
				self.assertEqual(next(getattr(entry, amount_field) for entry in mutant_sale if entry.account == account), 36)

	def test_pinned_reference_canaries_are_killed(self):
		case_ids = {
			"cnr-balanced-sale-consideration-doubled", "cnr-break-even-warehouse-omitted",
			"cnr-common-mode-doubled-selling", "cnr-warehouse-buying-swapped",
		}
		canaries = (case for case in corpus_from_pack(PACK).canaries() if case.case_id in case_ids)
		matrix = run_canaries(CanaryCorpus(canaries), self.registry, tier=Tier.EDIT, seed=0)
		self.assertEqual(matrix, {(case_id, LAW_ID): "killed" for case_id in case_ids})
