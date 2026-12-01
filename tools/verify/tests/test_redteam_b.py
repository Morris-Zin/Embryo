from __future__ import annotations

import io
import json
import os
import sys
import tempfile
import textwrap
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[2]
if str(TOOLS_DIR) not in sys.path:
	sys.path.insert(0, str(TOOLS_DIR))

from hypothesis import strategies as st

from verify.cli import _parse_matrix_data, main as cli_main
from verify.kernel.fixtures import load_fixtures
from verify.kernel.model import (
	ExitCode,
	KernelError,
	LawKind,
	LawResult,
	LawSpec,
	Level,
	Outcome,
	RunVerdict,
	Tier,
	Verdict,
)
from verify.kernel.registry import Registry, candidate_registry, check_no_collisions
from verify.kernel.reuse import MemoryStore, ReuseKey, law_key_digest, reuse_or_run
from verify.kernel.runner import run_law
from verify.kernel.verdict import aggregate
from verify.kernel.weakening import compare
from verify.launcher import (
	_fill_worker_death,
	_materialize_committed_fixtures,
	run_verification,
	save_proposed_fixtures,
)


class RedTeamWorld:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def law_spec(law_id: str, func, **kwargs) -> LawSpec:
	values = {
		"id": law_id,
		"kind": LawKind.INVARIANT,
		"func": func,
	}
	values.update(kwargs)
	return LawSpec(**values)


def reuse_key() -> ReuseKey:
	return ReuseKey(
		code_tree="tree",
		tooling_digest="tooling",
		judge_manifest_digest="manifest",
		argv=("python", "tools/verify", "run"),
		interpreter="python-3.11",
		deps_lock_digest="deps",
		env=(),
		platform="windows-x86_64",
		schema_version=1,
		extra_inputs=(),
	)


def passing_law(ctx):
	ctx.check(True)


def write_pack(root: Path, name: str, source: str) -> None:
	path = root / name
	path.mkdir(parents=True)
	(path / "__init__.py").write_text(textwrap.dedent(source).lstrip(), encoding="utf-8", newline="\n")


FORGED_CRASH_PACK = r'''
import json
import os
import sys

from verify.kernel.model import LawKind


class World:
	def reset(self):
		pass

	def snapshot(self):
		return {}


def register(registry):
	registry.register_world("world", World)

	@registry.law("forged.law", LawKind.INVARIANT, world="world")
	def law(ctx):
		os._exit(1)

	out = sys.argv[sys.argv.index("--out") + 1]
	payload = {
		"verdict": "pass",
		"exit": 0,
		"tier": "edit",
		"binding": {},
		"required_ids": ["forged.law"],
		"results": [
			{
				"id": "forged.law",
				"outcome": "pass",
				"level": "tested",
				"examples": 1,
				"covered_classes": [],
				"missing_classes": [],
				"evidence_sha256": None,
				"fresh": True,
				"counterexample": None,
				"replay": None,
				"detail": "",
				"duration_s": 0.0,
			}
		],
		"candidate_results": [],
		"weakened": [],
		"kernel_errors": [],
	}
	with open(out, "w", encoding="utf-8") as handle:
		json.dump(payload, handle)
'''


class RedTeamBDefectTests(unittest.TestCase):
	@unittest.expectedFailure  # B-1: defect, remove decorator when fixed
	def test_crashed_base_worker_must_not_be_able_to_leave_a_passing_verdict(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			write_pack(root, "forgedcrashpack", FORGED_CRASH_PACK)
			pythonpath = str(root)
			if os.environ.get("PYTHONPATH"):
				pythonpath += os.pathsep + os.environ["PYTHONPATH"]
			with mock.patch.dict(os.environ, {"PYTHONPATH": pythonpath}):
				verdict, _duration = run_verification(
					packs=("forgedcrashpack",),
					tier=Tier.EDIT,
					timeout_s=10,
				)

		self.assertNotEqual(verdict.exit, ExitCode.PASS)
		self.assertTrue(
			any(result.outcome is Outcome.WORKER_DEATH for result in verdict.results),
			"a crashed worker must produce worker_death, not a trusted pass",
		)

	@unittest.expectedFailure  # B-2: defect, remove decorator when fixed
	def test_generation_exhaustion_after_partial_coverage_is_not_a_pass(self):
		calls = {"count": 0}

		def law(ctx):
			calls["count"] += 1
			ctx.draw(st.integers())
			if calls["count"] == 1:
				ctx.cover("first-only")
				ctx.check(True)
			else:
				ctx.reject("the generator space is exhausted after one accepted example")

		spec = law_spec("redteam.exhaustion", law, required_classes=frozenset({"first-only"}))
		result = run_law(spec, RedTeamWorld, tier=Tier.EDIT, max_examples=8)

		self.assertNotEqual(result.outcome, Outcome.PASS)

	@unittest.expectedFailure  # B-3: defect, remove decorator when fixed
	def test_budget_expiry_must_not_rewrite_an_already_terminal_failure(self):
		clock = {"now": 0.0}
		calls = {"count": 0}

		def law(ctx):
			calls["count"] += 1
			clock["now"] = 0.5 if calls["count"] == 1 else 10.0
			ctx.check(False, "terminal failure first observed inside the budget")

		spec = law_spec("redteam.budget-masks-failure", law)
		with mock.patch("verify.kernel.runner.time.monotonic", side_effect=lambda: clock["now"]):
			result = run_law(spec, RedTeamWorld, tier=Tier.EDIT, max_examples=1, budget_s=1.0)

		self.assertGreaterEqual(calls["count"], 1)
		self.assertEqual(result.outcome, Outcome.FAIL)

	@unittest.expectedFailure  # B-4: defect, remove decorator when fixed
	def test_candidate_regression_fixture_is_replayed(self):
		def law(ctx):
			value = ctx.draw(st.integers(min_value=0, max_value=0))
			ctx.check(value != 666)

		spec = law_spec(
			"candidate.law",
			law,
			namespace="candidate:pr1",
		)
		detail = json.dumps({"law_id": "candidate:pr1/candidate.law", "drawn": [666], "law_version": 1})
		failing = LawResult(
			law_id="candidate:pr1/candidate.law",
			outcome=Outcome.FAIL,
			detail=detail,
		)
		run_verdict = RunVerdict(
			verdict=Verdict.FAIL,
			exit=ExitCode.FAIL,
			tier=Tier.EDIT,
			required_ids=(),
			results=(),
			candidate_results=(failing,),
		)
		with tempfile.TemporaryDirectory() as directory:
			saved = save_proposed_fixtures(directory, run_verdict)
			self.assertEqual(len(saved), 1)
			fixtures = load_fixtures(directory)
			result = run_law(spec, RedTeamWorld, tier=Tier.EDIT, max_examples=2, fixtures=fixtures)

		self.assertEqual(result.outcome, Outcome.FAIL)

	@unittest.expectedFailure  # B-5: defect, remove decorator when fixed
	def test_missing_duplicate_and_worker_death_cells_are_never_a_clean_weakening_report(self):
		key = ("canary.case", "law.under.test")
		for state in ("missing", "duplicate", "worker_death", "not-a-terminal-state"):
			with self.subTest(state=state):
				report = compare({key: "survived"}, {key: state}, {}, {}, {}, {})
				self.assertFalse(report.is_clean)

	@unittest.expectedFailure  # B-6: defect, remove decorator when fixed
	def test_weakening_cli_returns_nonzero_for_a_weakened_report_by_default(self):
		with tempfile.TemporaryDirectory() as directory:
			root = Path(directory)
			base_path = root / "base.json"
			candidate_path = root / "candidate.json"
			base_path.write_text(
				json.dumps({"cells": [{"case_id": "case", "law_id": "law", "state": "killed"}]}),
				encoding="utf-8",
			)
			candidate_path.write_text(
				json.dumps({"cells": [{"case_id": "case", "law_id": "law", "state": "survived"}]}),
				encoding="utf-8",
			)
			stdout = io.StringIO()
			with redirect_stdout(stdout):
				code = cli_main(
					[
						"weakening",
						"--base-matrix",
						str(base_path),
						"--cand-matrix",
						str(candidate_path),
					]
				)

		self.assertNotEqual(code, 0)

	@unittest.expectedFailure  # B-9: defect, remove decorator when fixed
	def test_duplicate_weakening_matrix_cells_are_rejected_or_nonclean(self):
		data = {
			"cells": [
				{"case_id": "case", "law_id": "law", "state": "error"},
				{"case_id": "case", "law_id": "law", "state": "killed"},
			]
		}
		try:
			matrix = _parse_matrix_data(data)
		except KernelError:
			return

		report = compare({("case", "law"): "survived"}, matrix, {}, {}, {}, {})
		self.assertFalse(report.is_clean)

	@unittest.expectedFailure  # B-7: defect, remove decorator when fixed
	def test_cached_vacuous_pass_is_never_reused(self):
		spec = law_spec("redteam.cache", passing_law, required_classes=frozenset({"required"}))
		key = reuse_key()
		key_digest = law_key_digest(spec, Tier.EDIT, key)
		cached = LawResult(
			law_id="redteam.cache",
			outcome=Outcome.PASS,
			examples=3,
			missing_classes=frozenset({"required"}),
			level=Level.TESTED,
		)
		store = MemoryStore()
		store.put(key_digest, cached)
		fresh = LawResult(
			law_id="redteam.cache",
			outcome=Outcome.PASS,
			examples=1,
			covered_classes=frozenset({"required"}),
			level=Level.TESTED,
		)
		runs = []

		def run():
			runs.append(1)
			return fresh

		returned = reuse_or_run(spec, Tier.EDIT, key, store, run)

		self.assertEqual(runs, [1])
		self.assertIs(returned, fresh)

	@unittest.expectedFailure  # B-10: defect, remove decorator when fixed
	def test_nightly_runs_never_consult_or_populate_reuse_store_even_when_tier_is_a_string(self):
		spec = law_spec("redteam.nightly-cache", passing_law)
		key = reuse_key()
		store = MemoryStore()
		runs = []

		def run():
			runs.append(1)
			return LawResult(
				law_id="redteam.nightly-cache",
				outcome=Outcome.PASS,
				examples=1,
				level=Level.TESTED,
			)

		try:
			first = reuse_or_run(spec, "nightly", key, store, run)
			second = reuse_or_run(spec, "nightly", key, store, run)
		except KernelError:
			return

		self.assertEqual(len(runs), 2)
		self.assertTrue(first.fresh)
		self.assertTrue(second.fresh)

	@unittest.expectedFailure  # B-8: defect, remove decorator when fixed
	def test_aggregate_never_accepts_a_pass_result_with_missing_coverage(self):
		vacuous_pass = LawResult(
			law_id="redteam.vacuous-pass",
			outcome=Outcome.PASS,
			examples=3,
			missing_classes=frozenset({"required"}),
			level=Level.TESTED,
		)
		try:
			verdict = aggregate(("redteam.vacuous-pass",), (vacuous_pass,), tier=Tier.EDIT)
		except KernelError:
			return

		self.assertNotEqual(verdict.exit, ExitCode.PASS)


class RedTeamBHeldTests(unittest.TestCase):
	def test_candidate_exact_collision_with_base_id_is_rejected(self):
		base = Registry()
		candidate = candidate_registry("redteam-b")
		base.register(law_spec("shared.law", passing_law))
		candidate.register(law_spec("shared.law", passing_law))

		with self.assertRaises(KernelError):
			check_no_collisions(base, candidate)

	def test_unqualified_candidate_pass_cannot_rescue_a_missing_base_law(self):
		candidate_pass = LawResult(
			law_id="base.law",
			outcome=Outcome.PASS,
			examples=3,
			level=Level.TESTED,
		)
		verdict = aggregate(
			("base.law",),
			(),
			tier=Tier.EDIT,
			candidate_results=(candidate_pass,),
		)

		self.assertEqual(verdict.exit, ExitCode.FAIL)
		self.assertEqual(verdict.results[0].outcome, Outcome.MISSING)

	def test_worker_death_is_synthesized_when_a_crashed_worker_leaves_no_output(self):
		results = _fill_worker_death(("crash.law",), (), "base judge worker exited 9")
		verdict = aggregate(("crash.law",), results, tier=Tier.EDIT)

		self.assertEqual(results[0].outcome, Outcome.WORKER_DEATH)
		self.assertEqual(verdict.exit, ExitCode.FAIL)

	def test_uncommitted_fixture_is_not_materialized(self):
		name = "zz-redteam-b-uncommitted.json"
		repo_fixture = TOOLS_DIR / "verify" / "fixtures" / name
		self.assertFalse(repo_fixture.exists())
		repo_fixture.write_text("{}\n", encoding="utf-8")
		try:
			with tempfile.TemporaryDirectory() as directory:
				materialized = Path(directory)
				_materialize_committed_fixtures(materialized)
				self.assertFalse((materialized / name).exists())
		finally:
			repo_fixture.unlink(missing_ok=True)

	def test_noncanonical_fixture_encoding_is_rejected(self):
		with tempfile.TemporaryDirectory() as directory:
			path = Path(directory) / "bad.json"
			path.write_text(
				json.dumps(
					{
						"case_id": "fx-0000000000000000",
						"law_id": "law.a",
						"law_version": 1,
						"drawn": [{"__t": "tuple", "items": [1], "extra": True}],
						"note": "",
					}
				),
				encoding="utf-8",
			)

			with self.assertRaises(KernelError):
				load_fixtures(directory)

	def test_error_and_vacuous_cells_are_not_clean_weakening_reports(self):
		key = ("canary.case", "law.under.test")
		for state in ("error", "vacuous"):
			with self.subTest(state=state):
				report = compare({key: "survived"}, {key: state}, {}, {}, {}, {})
				self.assertFalse(report.is_clean)


if __name__ == "__main__":
	unittest.main()
