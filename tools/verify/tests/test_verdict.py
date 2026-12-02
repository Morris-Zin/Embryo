from __future__ import annotations

import json
import sys
import unittest
from dataclasses import replace
from itertools import product
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from verify.kernel.model import (
	Binding,
	ExitCode,
	KernelError,
	LawResult,
	Level,
	Outcome,
	Tier,
	Verdict,
)
from verify.kernel.verdict import (
	aggregate,
	evidence_digest,
	failure_text,
	from_json,
	one_line,
	to_json,
)


def result(law_id="law", outcome=Outcome.PASS, **overrides):
	values = {
		"law_id": law_id,
		"outcome": outcome,
		"examples": 3,
		"level": Level.TESTED,
	}
	values.update(overrides)
	return LawResult(**values)


class VerdictAggregationTests(unittest.TestCase):
	def test_bounded_aggregation_matches_independent_decision_table(self):
		# Enumerate two independently varying required laws, one candidate law,
		# a non-required failure and both states of the kernel error flag. The
		# table is the contract, independent of Outcome.is_failure/aggregate.
		terminal = ("pass", "fail", "inconclusive", "error", "skipped", "missing", "duplicate", "vacuous", "worker_death")
		self.assertEqual(set(terminal), {outcome.value for outcome in Outcome})
		single = (*terminal, "unchecked", "uncovered")
		required_states = (*single, "absent", "repeated")
		exit_by_state = {state: 1 for state in required_states} | {"pass": 0, "absent_candidate": 0, "inconclusive": 2}
		verdict_by_exit = (Verdict.PASS, Verdict.FAIL, Verdict.INCONCLUSIVE, Verdict.FAIL)

		def rows(law_id, state):
			if state in ("absent", "absent_candidate"):
				return ()
			if state == "repeated":
				return (result(law_id), result(law_id))
			if state == "unchecked":
				return (result(law_id, examples=0),)
			if state == "uncovered":
				return (result(law_id, missing_classes=frozenset({"required"})),)
			return (result(law_id, Outcome(state)),)

		for left, right, added, broken in product(required_states, required_states, (*single, "absent_candidate"), (False, True)):
			statuses = {exit_by_state[state] for state in (left, right, added)}
			expected = 3 if broken else next(status for status in (1, 2, 0) if status in statuses or status == 0)
			verdict = aggregate(
				("left", "right"),
				rows("right", right) + (result("unrelated", Outcome.FAIL),) + rows("left", left),
				tier=Tier.PR,
				candidate_results=rows("candidate:test/added", added),
				kernel_errors=("unreliable judge",) if broken else (),
			)
			self.assertEqual((verdict.verdict, verdict.exit), (verdict_by_exit[expected], expected), (left, right, added, broken))
			self.assertEqual(from_json(to_json(verdict)), verdict)

	def test_all_required_pass_exits_zero(self):
		verdict = aggregate(
			("law_b", "law_a"),
			(result("law_b"), result("law_a")),
			tier=Tier.PR,
		)
		self.assertEqual(verdict.verdict, Verdict.PASS)
		self.assertEqual(verdict.exit, ExitCode.PASS)
		self.assertEqual(verdict.required_ids, ("law_a", "law_b"))
		self.assertEqual(tuple(item.law_id for item in verdict.results), ("law_a", "law_b"))

	def test_any_required_failure_exits_one(self):
		for outcome in (
			Outcome.FAIL,
			Outcome.ERROR,
			Outcome.SKIPPED,
			Outcome.VACUOUS,
			Outcome.WORKER_DEATH,
		):
			with self.subTest(outcome=outcome):
				verdict = aggregate(("law",), (result("law", outcome),), tier=Tier.PR)
				self.assertEqual(verdict.verdict, Verdict.FAIL)
				self.assertEqual(verdict.exit, ExitCode.FAIL)

	def test_pass_with_missing_coverage_is_an_error_for_required_and_candidate_laws(self):
		for candidate in (False, True):
			with self.subTest(candidate=candidate):
				row = result("candidate:pr1/extra" if candidate else "base", missing_classes=frozenset({"class"}))
				verdict = aggregate(
					("base",),
					(result("base") if candidate else row,),
					tier=Tier.PR,
					candidate_results=(row,) if candidate else (),
				)
				rows = verdict.candidate_results if candidate else verdict.results
				self.assertEqual(verdict.exit, ExitCode.FAIL)
				self.assertEqual(rows[0].outcome, Outcome.ERROR)
				self.assertEqual(rows[0].missing_classes, row.missing_classes)
				self.assertIn(row.law_id, failure_text(verdict))

	def test_pass_without_examples_is_vacuous_for_required_and_candidate_laws(self):
		for examples in (0, -1):
			for candidate in (False, True):
				with self.subTest(examples=examples, candidate=candidate):
					row = result(
						"candidate:pr1/extra" if candidate else "base",
						examples=examples,
						evidence_sha256="a" * 64,
					)
					verdict = aggregate(
						("base",),
						(result("base") if candidate else row,),
						tier=Tier.PR,
						candidate_results=(row,) if candidate else (),
					)
					(evidence,) = verdict.candidate_results if candidate else verdict.results
					self.assertEqual(verdict.exit, ExitCode.FAIL)
					self.assertEqual(evidence.outcome, Outcome.VACUOUS)
					self.assertEqual(evidence.examples, 0)
					self.assertEqual(evidence.level, Level.UNVERIFIED)
					self.assertIsNone(evidence.evidence_sha256)
					self.assertIn("no completed examples", evidence.detail)

	def test_missing_required_id_is_synthesized_as_failure(self):
		verdict = aggregate(("missing_law",), (), tier=Tier.PR)
		self.assertEqual(verdict.exit, ExitCode.FAIL)
		self.assertEqual(len(verdict.results), 1)
		self.assertEqual(verdict.results[0].law_id, "missing_law")
		self.assertEqual(verdict.results[0].outcome, Outcome.MISSING)

	def test_duplicate_required_id_is_synthesized_as_failure(self):
		verdict = aggregate(
			("law",),
			(result("law"), result("law")),
			tier=Tier.PR,
		)
		self.assertEqual(verdict.exit, ExitCode.FAIL)
		self.assertEqual(len(verdict.results), 1)
		self.assertEqual(verdict.results[0].outcome, Outcome.DUPLICATE)

	def test_inconclusive_exits_two_and_is_never_a_pass(self):
		verdict = aggregate(
			("good", "budget_limited"),
			(result("good"), result("budget_limited", Outcome.INCONCLUSIVE)),
			tier=Tier.PR,
		)
		self.assertEqual(verdict.verdict, Verdict.INCONCLUSIVE)
		self.assertEqual(verdict.exit, ExitCode.INCONCLUSIVE)
		self.assertNotEqual(verdict.exit, ExitCode.PASS)

	def test_kernel_errors_exit_three_and_override_everything(self):
		verdict = aggregate(
			("law",),
			(result("law", Outcome.FAIL), result("law", Outcome.INCONCLUSIVE)),
			tier=Tier.PR,
			kernel_errors=("canary survived",),
		)
		self.assertEqual(verdict.verdict, Verdict.FAIL)
		self.assertEqual(verdict.exit, ExitCode.KERNEL)
		self.assertEqual(verdict.kernel_errors, ("canary survived",))

	def test_candidate_failure_adds_failure(self):
		verdict = aggregate(
			("base",),
			(result("base"),),
			tier=Tier.PR,
			candidate_results=(result("candidate:pr1/new", Outcome.FAIL),),
		)
		self.assertEqual(verdict.verdict, Verdict.FAIL)
		self.assertEqual(verdict.exit, ExitCode.FAIL)

	def test_candidate_pass_cannot_rescue_missing_base_id(self):
		verdict = aggregate(
			("base",),
			(),
			tier=Tier.PR,
			candidate_results=(result("candidate:pr1/new"),),
		)
		self.assertEqual(verdict.verdict, Verdict.FAIL)
		self.assertEqual(verdict.exit, ExitCode.FAIL)
		self.assertEqual(verdict.results[0].outcome, Outcome.MISSING)

	def test_candidate_inconclusive_prevents_pass(self):
		verdict = aggregate(
			("base",),
			(result("base"),),
			tier=Tier.PR,
			candidate_results=(result("candidate:pr1/new", Outcome.INCONCLUSIVE),),
		)
		self.assertEqual(verdict.verdict, Verdict.INCONCLUSIVE)
		self.assertEqual(verdict.exit, ExitCode.INCONCLUSIVE)

	def test_non_required_results_are_ignored_for_verdict_but_kept(self):
		extra_fail = result("extra_fail", Outcome.FAIL)
		extra_inconclusive = result("extra_inconclusive", Outcome.INCONCLUSIVE)
		verdict = aggregate(
			("base",),
			(result("base"), extra_fail, extra_inconclusive),
			tier=Tier.PR,
		)
		self.assertEqual(verdict.verdict, Verdict.PASS)
		self.assertEqual(verdict.exit, ExitCode.PASS)
		self.assertIn(extra_fail, verdict.results)
		self.assertIn(extra_inconclusive, verdict.results)


class VerdictOutputTests(unittest.TestCase):
	def test_json_is_deterministic_schema_shaped_and_round_trips(self):
		binding = Binding(
			repository="Morris-Zin/Embryo",
			run_id="run-1",
			pr=12,
			integration_tree="tree-sha",
			tooling_digest="tooling-sha",
			judge_manifest_digest="manifest-sha",
			contract_revision=1,
			contract_digest="contract-sha",
			obligation="obligation",
			review_identity="reviewer",
			parent_pins=("parent-a", "parent-b"),
		)
		base = result(
			"law_a",
			examples=7,
			covered_classes=frozenset({"return", "multi_line"}),
			missing_classes=frozenset({"cancel"}),
			fresh=False,
			evidence_sha256="evidence",
			replay="python tools/verify replay --law law_a --seed 0",
		)
		candidate = result("candidate:pr1/law_b", examples=2)
		verdict = aggregate(
			("law_a",),
			(base,),
			tier=Tier.EDIT,
			binding=binding,
			candidate_results=(candidate,),
			weakened=({"case": "canary", "lost": False},),
		)

		first = to_json(verdict)
		self.assertEqual(first, to_json(verdict))
		payload = json.loads(first)
		self.assertEqual(
			set(payload),
			{
				"verdict",
				"exit",
				"tier",
				"binding",
				"required_ids",
				"results",
				"candidate_results",
				"weakened",
				"kernel_errors",
			},
		)
		self.assertEqual(
			set(payload["results"][0]),
			{
				"id",
				"outcome",
				"level",
				"examples",
				"covered_classes",
				"missing_classes",
				"evidence_sha256",
				"fresh",
				"counterexample",
				"replay",
				"detail",
				"duration_s",
			},
		)
		self.assertEqual(payload["results"][0]["covered_classes"], ["multi_line", "return"])
		self.assertEqual(from_json(first), verdict)

	def test_from_json_rejects_malformed_input(self):
		with self.assertRaises(KernelError):
			from_json("{not json")
		with self.assertRaises(KernelError):
			from_json("{}")
		with self.assertRaises(KernelError):
			from_json(json.dumps({"verdict": "pass", "exit": 0, "tier": "edit"}))

	def test_decoding_rejects_contradictory_or_incomplete_evidence(self):
		payload = json.loads(to_json(aggregate(("law",), (result(),), tier=Tier.PR)))
		row = payload["results"][0]
		candidate = row | {"id": "candidate:test/extra"}
		cases = (
			{"exit": 1},
			{"exit": False},
			{"verdict": "fail"},
			{"required_ids": ["law", "law"]},
			{"required_ids": []},
			{"results": []},
			{"results": [row, row]},
			{"results": [row | {"outcome": "inconclusive"}]},
			{"results": [row | {"examples": 0}]},
			{"results": [row | {"missing_classes": ["required"]}]},
			{"results": [row | {"duration_s": 10**400}]},
			{"candidate_results": [candidate | {"outcome": "fail"}]},
			{"candidate_results": [candidate, candidate]},
			{"kernel_errors": ["canary survived"]},
		)
		for change in cases:
			with self.subTest(change=change), self.assertRaises(KernelError):
				from_json(json.dumps(payload | change))
		with self.assertRaises(KernelError):
			from_json(to_json(aggregate(("law",), (result(),), tier=Tier.PR)).replace('"exit": 0,', '"exit": 1, "exit": 0,'))

	def test_one_line_pass_counts_reused_and_ran_required_laws(self):
		verdict = aggregate(
			("law_a", "law_b"),
			(result("law_a", fresh=False), result("law_b", fresh=True)),
			tier=Tier.PR,
		)
		self.assertEqual(
			one_line(verdict, 38.04),
			"verify: 2 laws pass (reused 1, ran 1) 38.0s",
		)

	def test_one_line_fail_lists_failing_laws(self):
		verdict = aggregate(
			("law_a", "law_b", "law_c"),
			(
				result("law_a", Outcome.FAIL),
				result("law_b", Outcome.FAIL),
				result("law_c"),
			),
			tier=Tier.PR,
		)
		self.assertEqual(
			one_line(verdict, 38.04),
			"verify: FAIL 2/3 laws (law_a, law_b) 38.0s",
		)

	def test_failure_text_truncates_counterexample_and_includes_replay(self):
		counterexample = "\n".join(f"line {index}" for index in range(6))
		replay = "python tools/verify replay --law law_a --seed 0"
		verdict = aggregate(
			("law_a",),
			(result("law_a", Outcome.FAIL, counterexample=counterexample, replay=replay),),
			tier=Tier.PR,
		)
		text = failure_text(verdict, max_lines=3)
		self.assertIn("law_a (fail)", text)
		self.assertIn("line 0", text)
		self.assertIn("line 2", text)
		self.assertNotIn("line 3", text)
		self.assertIn("...", text)
		self.assertIn(f"replay: {replay}", text)

	def test_evidence_digest_excludes_duration_and_evidence_hash(self):
		base = result(
			"law_a",
			counterexample="counterexample",
			replay="replay command",
			detail="detail",
			duration_s=0.1,
			evidence_sha256="first",
		)
		same_evidence = replace(base, duration_s=99.9, evidence_sha256="second")
		different_evidence = replace(base, examples=base.examples + 1)
		self.assertEqual(evidence_digest(base), evidence_digest(same_evidence))
		self.assertNotEqual(evidence_digest(base), evidence_digest(different_evidence))
		self.assertEqual(len(evidence_digest(base)), 64)



class DetailRoundTripTests(unittest.TestCase):
	def test_detail_and_duration_survive_json_for_fixture_proposals(self):
		proposed = json.dumps({"law_id": "law.a", "drawn": [1, 2]})
		failing = LawResult(law_id="law.a", outcome=Outcome.FAIL, examples=3, detail=proposed, duration_s=1.5)
		verdict = aggregate(("law.a",), (failing,), tier=Tier.PR)
		restored = from_json(to_json(verdict)).results[0]
		self.assertEqual(restored.detail, proposed)
		self.assertEqual(restored.duration_s, 1.5)


if __name__ == "__main__":
	unittest.main()
