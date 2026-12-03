from __future__ import annotations

import json
import sys
import unittest
from dataclasses import replace
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import (
	Binding,
	ExitCode,
	LawKind,
	LawResult,
	LawSpec,
	Level,
	Outcome,
	RunVerdict,
	Tier,
	Verdict,
)
from verify.kernel.report import ProductionObservation, build_report, production_bound


class FakeRegistry:
	def __init__(self, specs):
		self._specs = {spec.id: spec for spec in specs}

	def laws(self, tier=None):
		return tuple(
			spec
			for spec in sorted(self._specs.values(), key=lambda item: item.id)
			if tier is None or tier in spec.tiers
		)

	def get(self, law_id):
		return self._specs[law_id]


def make_spec(law_id="law.ok", *, max_level=Level.TESTED, description="The law holds.", **options):
	return LawSpec(
		id=law_id,
		kind=LawKind.INVARIANT,
		func=lambda ctx: None,
		max_level=max_level,
		required_classes=frozenset({"base"}),
		description=description,
		**options,
	)


def make_verdict(results=(), *, integration_tree="tree-sha"):
	return RunVerdict(
		verdict=Verdict.PASS,
		exit=ExitCode.PASS,
		tier=Tier.PR,
		required_ids=tuple(result.law_id for result in results),
		results=tuple(results),
		binding=Binding(integration_tree=integration_tree),
	)


class ReportTests(unittest.TestCase):
	def test_law_result_never_exceeds_tested(self):
		spec = make_spec(max_level=Level.PROVEN_MODEL)
		result = LawResult(law_id=spec.id, outcome=Outcome.PASS, examples=7, level=Level.PROVEN_MODEL, covered_classes=spec.required_classes)
		report = build_report(make_verdict([result]), FakeRegistry([spec]), assumptions=())

		claim = report.claims[0]
		self.assertEqual(claim.level, Level.TESTED)
		self.assertEqual(claim.evidence["max_level"], Level.PROVEN_MODEL.value)

	def test_law_without_result_is_unverified(self):
		spec = make_spec("law.missing")
		report = build_report(make_verdict(), FakeRegistry([spec]), assumptions=())

		self.assertEqual(report.claims[0].level, Level.UNVERIFIED)
		self.assertEqual(report.claims[0].evidence["outcome"], "missing")

	def test_inadequate_evidence_cannot_earn_tested(self):
		spec = make_spec(live=True)
		checked = LawResult(law_id=spec.id, outcome=Outcome.PASS, examples=1, level=Level.TESTED, covered_classes=spec.required_classes)
		verdict = make_verdict([checked])
		cases = {
			"unchecked coverage": replace(verdict, results=(replace(checked, covered_classes=frozenset()),)),
			"stale live observation": replace(verdict, results=(replace(checked, fresh=False),)),
			"unrated evidence": replace(verdict, results=(replace(checked, level=Level.UNVERIFIED),)),
			"unsolicited result": replace(verdict, required_ids=()),
			"failed judge": replace(verdict, verdict=Verdict.FAIL, exit=ExitCode.KERNEL, kernel_errors=("canary survived",)),
		}
		registry = FakeRegistry([spec])
		self.assertEqual(build_report(verdict, registry, assumptions=()).claims[0].level, Level.TESTED)
		for name, case in cases.items():
			with self.subTest(name=name):
				self.assertEqual(build_report(case, registry, assumptions=()).claims[0].level, Level.UNVERIFIED)

	def test_model_proof_and_conformance_are_separate_claims(self):
		model = {
			"id": "lock-model",
			"statement": "The posting lock protocol is safe.",
			"scope": "posting locks",
			"proof": {"evidence": {"tool": "TLA+"}},
			"conformance": {"evidence": {"traces": 25, "seed": 7}},
		}
		report = build_report(make_verdict(), FakeRegistry([]), assumptions=(), models=(model,))

		by_id = {claim.id: claim for claim in report.claims}
		self.assertEqual(set(by_id), {"lock-model.proof", "lock-model.conformance"})
		self.assertEqual(by_id["lock-model.proof"].level, Level.PROVEN_MODEL)
		self.assertEqual(by_id["lock-model.conformance"].level, Level.MODEL_CONFORMANCE)
		self.assertEqual(by_id["lock-model.proof"].integration_tree, "tree-sha")
		self.assertEqual(by_id["lock-model.conformance"].integration_tree, "tree-sha")

	def test_production_bound_requires_zero_discrepancies_and_all_fields(self):
		valid = ProductionObservation(
			claim_id="law.ok",
			dates=("2026-11-01", "2026-11-02"),
			reconciled=30,
			discrepancies=0,
			failure_event="profit misstatement",
			population="nightly production reconciliations",
			independence="each day exercises independently generated postings",
		)
		self.assertEqual(production_bound(valid), "< 3/30 at 95%")

		for field in ("failure_event", "population", "independence"):
			values = valid.__dict__ | {field: None}
			self.assertIsNone(production_bound(ProductionObservation(**values)), field)

		values = valid.__dict__ | {"discrepancies": 1}
		self.assertIsNone(production_bound(ProductionObservation(**values)))

	def test_report_shows_production_dates_counts_and_discrepancies_without_unjustified_bound(self):
		obs = ProductionObservation(
			claim_id="law.ok",
			dates=("2026-11-01", "2026-11-02"),
			reconciled=2,
			discrepancies=0,
			failure_event="profit misstatement",
			population="nightly production reconciliations",
			independence=None,
		)
		report = build_report(make_verdict(), FakeRegistry([]), assumptions=(), production=(obs,))
		markdown = report.to_markdown()
		payload = json.loads(report.to_json())

		self.assertIn("Dates: 2026-11-01, 2026-11-02", markdown)
		self.assertIn("Reconciled: 2", markdown)
		self.assertIn("Discrepancies: 0", markdown)
		self.assertNotIn("Bound:", markdown)
		self.assertEqual(payload["production"][0]["dates"], ["2026-11-01", "2026-11-02"])
		self.assertEqual(payload["production"][0]["reconciled"], 2)
		self.assertEqual(payload["production"][0]["discrepancies"], 0)
		self.assertIsNone(payload["production"][0]["bound"])

	def test_markdown_is_grouped_strongest_first_with_assumed_and_unverified(self):
		tested = make_spec("law.tested")
		missing = make_spec("law.missing")
		result = LawResult(law_id=tested.id, outcome=Outcome.PASS, examples=3, level=Level.TESTED, covered_classes=tested.required_classes)
		model = {"id": "model", "proof": {}, "conformance": {}}
		report = build_report(
			make_verdict([result]),
			FakeRegistry([tested, missing]),
			assumptions=("ERPNext Oracle is part of the trust base.",),
			models=(model,),
		)
		markdown = report.to_markdown()

		positions = [
			markdown.index("## Proven (model)"),
			markdown.index("## Model conformance (sampled)"),
			markdown.index("## Tested"),
			markdown.index("## Assumed"),
			markdown.index("## Unverified"),
		]
		self.assertEqual(positions, sorted(positions))
		self.assertIn("ERPNext Oracle is part of the trust base.", markdown)
		self.assertIn("`law.missing`", markdown)

	def test_json_is_deterministic_and_claims_include_integration_tree(self):
		spec = make_spec()
		result = LawResult(law_id=spec.id, outcome=Outcome.PASS, examples=5, level=Level.TESTED)
		registry = FakeRegistry([spec])
		first = build_report(make_verdict([result], integration_tree="tree-1"), registry, assumptions=("assumption",))
		second = build_report(make_verdict([result], integration_tree="tree-1"), registry, assumptions=("assumption",))

		self.assertEqual(first.to_json(), second.to_json())
		payload = json.loads(first.to_json())
		self.assertEqual(payload["integration_tree"], "tree-1")
		self.assertEqual(payload["claims"][0]["integration_tree"], "tree-1")


if __name__ == "__main__":
	unittest.main()
