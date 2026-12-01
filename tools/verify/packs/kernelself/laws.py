"""Laws stating the verification kernel's own fail-closed guarantees."""

from __future__ import annotations

import importlib
import tempfile
from dataclasses import replace
from hashlib import sha256

from hypothesis import strategies as st

from verify.kernel.model import (
	Binding,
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

LAW_IDS = (
	"kernel.aggregate_fail_closed",
	"kernel.aggregate_inconclusive_never_pass",
	"kernel.aggregate_kernel_errors_win",
	"kernel.aggregate_candidate_fail_closed",
	"kernel.verdict_json_round_trip",
	"kernel.evidence_digest_scope",
	"kernel.fixture_case_id_pure",
	"kernel.fixture_save_append_only",
	"kernel.weakening_lost_kill_detected",
	"kernel.manifest_digest_sensitive",
	"kernel.manifest_requires_rule_edit",
	"kernel.reuse_fail_closed",
	"kernel.production_bound_requires_conditions",
)


def _pass_result(law_id: str, examples: int = 1) -> LawResult:
	return LawResult(law_id=law_id, outcome=Outcome.PASS, examples=examples, level=Level.TESTED)


def aggregate_fail_closed(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	required = ("kernelself.alpha", "kernelself.beta")
	scenarios = (
		("missing", (_pass_result("kernelself.alpha"),)),
		(
			"duplicate",
			(
				_pass_result("kernelself.alpha"),
				_pass_result("kernelself.beta"),
				_pass_result("kernelself.beta"),
			),
		),
		(
			"failing",
			(
				_pass_result("kernelself.alpha"),
				LawResult(law_id="kernelself.beta", outcome=Outcome.FAIL),
			),
		),
		(
			"vacuous",
			(
				_pass_result("kernelself.alpha"),
				LawResult(law_id="kernelself.beta", outcome=Outcome.VACUOUS),
			),
		),
	)
	for label, results in scenarios:
		if reverse:
			results = tuple(reversed(results))
		verdict = ctx.world.aggregate(required, results, tier=Tier.EDIT)
		ctx.cover(label)
		ctx.check_equal(verdict.verdict, Verdict.FAIL, f"{label} required result must fail the run")
		ctx.check_equal(verdict.exit, ExitCode.FAIL, f"{label} required result must use the fail exit")


def aggregate_inconclusive_never_pass(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	required = ("kernelself.alpha", "kernelself.beta")
	results = (
		_pass_result("kernelself.alpha"),
		LawResult(law_id="kernelself.beta", outcome=Outcome.INCONCLUSIVE),
	)
	if reverse:
		results = tuple(reversed(results))
	verdict = ctx.world.aggregate(required, results, tier=Tier.EDIT)
	ctx.cover("inconclusive")
	ctx.check_equal(verdict.verdict, Verdict.INCONCLUSIVE, "inconclusive must not become pass")
	ctx.check_equal(verdict.exit, ExitCode.INCONCLUSIVE, "inconclusive must use exit 2")


def aggregate_kernel_errors_win(ctx) -> None:
	noise = ctx.draw(st.integers(min_value=0, max_value=20))
	required = ("kernelself.alpha",)
	verdict = ctx.world.aggregate(
		required,
		(_pass_result("kernelself.alpha"),),
		tier=Tier.EDIT,
		kernel_errors=(f"kernel-error-{noise}",),
	)
	ctx.cover("kernel_error")
	ctx.check_equal(verdict.verdict, Verdict.FAIL, "a kernel error must fail the run")
	ctx.check_equal(verdict.exit, ExitCode.KERNEL, "a kernel error must use exit 3")


def aggregate_candidate_fail_closed(ctx) -> None:
	include_passing_candidate = ctx.draw(st.booleans())
	required = ("kernelself.alpha",)
	baseline = ctx.world.aggregate(required, (_pass_result("kernelself.alpha"),), tier=Tier.EDIT)
	ctx.check_equal(baseline.verdict, Verdict.PASS, "the controlled base result must pass")
	candidate_results = [LawResult(law_id="candidate:new", outcome=Outcome.FAIL)]
	if include_passing_candidate:
		candidate_results.append(LawResult(law_id="candidate:extra", outcome=Outcome.PASS))
	verdict = ctx.world.aggregate(
		required,
		(_pass_result("kernelself.alpha"),),
		tier=Tier.EDIT,
		candidate_results=tuple(candidate_results),
	)
	ctx.cover("candidate_failure")
	ctx.check_equal(verdict.verdict, Verdict.FAIL, "a failing candidate result can only add failure")
	ctx.check_equal(verdict.exit, ExitCode.FAIL, "a failing candidate result must use the fail exit")


def verdict_json_round_trip(ctx) -> None:
	include_candidate = ctx.draw(st.booleans())
	examples = ctx.draw(st.integers(min_value=1, max_value=5))
	result = LawResult(
		law_id="kernelself.roundtrip",
		outcome=Outcome.PASS,
		examples=examples,
		covered_classes=frozenset({"roundtrip"}),
		level=Level.TESTED,
		duration_s=0.25,
		counterexample=None,
		replay=None,
		detail='{"law_id":"kernelself.roundtrip","drawn":[false,1]}',
	)
	candidate_results = ()
	if include_candidate:
		candidate_results = (LawResult(law_id="candidate:roundtrip", outcome=Outcome.PASS, examples=1),)
	run_verdict = RunVerdict(
		verdict=Verdict.PASS,
		exit=ExitCode.PASS,
		tier=Tier.EDIT,
		required_ids=("kernelself.roundtrip",),
		results=(result,),
		binding=Binding(repository="repo", run_id="run", pr=7, parent_pins=("parent",)),
		candidate_results=candidate_results,
		weakened=({"id": "weakening", "count": 1},),
		kernel_errors=(),
	)
	text = ctx.world.verdict_to_json(run_verdict)
	round_tripped = ctx.world.verdict_from_json(text)
	ctx.cover("roundtrip")
	ctx.check_equal(round_tripped, run_verdict, "verdict JSON must round-trip exactly")
	ctx.check_equal(ctx.world.verdict_to_json(round_tripped), text, "verdict JSON must be deterministic")


def evidence_digest_scope(ctx) -> None:
	examples = ctx.draw(st.integers(min_value=1, max_value=20))
	base = LawResult(
		law_id="kernelself.digest",
		outcome=Outcome.PASS,
		examples=examples,
		covered_classes=frozenset({"covered"}),
		level=Level.TESTED,
		fresh=True,
		duration_s=0.125,
		counterexample="counterexample",
		replay="replay",
		evidence_sha256=None,
		detail="detail",
	)
	only_ignored_fields_changed = replace(base, duration_s=987.125, evidence_sha256="self-hash")
	semantic_field_changed = replace(base, examples=examples + 1)
	base_digest = ctx.world.evidence_digest(base)
	ctx.cover("ignored_fields")
	ctx.check_equal(
		ctx.world.evidence_digest(only_ignored_fields_changed),
		base_digest,
		"evidence digest must ignore only duration and its own field",
	)
	ctx.cover("sensitive_fields")
	ctx.check(
		ctx.world.evidence_digest(semantic_field_changed) != base_digest,
		"evidence digest must change when a semantic result field changes",
	)


def fixture_case_id_pure(ctx) -> None:
	parts = ctx.draw(st.lists(st.integers(min_value=-20, max_value=20), min_size=1, max_size=3))
	drawn = tuple(parts)
	case_id = ctx.world.fixture_case_id_for("kernelself.fixture", drawn)
	ctx.cover("repeat")
	ctx.check_equal(ctx.world.fixture_case_id_for("kernelself.fixture", drawn), case_id, "case_id must be pure")
	ctx.cover("input_sensitive")
	ctx.check(
		ctx.world.fixture_case_id_for("kernelself.fixture.other", drawn) != case_id,
		"case_id must depend on the law id",
	)
	ctx.check(
		ctx.world.fixture_case_id_for("kernelself.fixture", (*drawn, 127)) != case_id,
		"case_id must depend on the drawn values",
	)


def fixture_save_append_only(ctx) -> None:
	parts = ctx.draw(st.lists(st.integers(min_value=0, max_value=20), min_size=1, max_size=3))
	drawn = tuple(parts)
	with tempfile.TemporaryDirectory() as directory:
		first = ctx.world.fixture_save(directory, "kernelself.fixture", 1, drawn, note="original")
		repeated = ctx.world.fixture_save(directory, "kernelself.fixture", 1, drawn, note="original")
		ctx.check_equal(repeated, first, "saving identical fixture content must be a no-op")
		overwrite_returned = False
		try:
			ctx.world.fixture_save(directory, "kernelself.fixture", 1, drawn, note="modified")
		except KernelError:
			pass
		else:
			overwrite_returned = True
		ctx.cover("append_only")
		ctx.check(not overwrite_returned, "changing an existing fixture must raise KernelError")


def _report_is_clean(report) -> bool:
	is_clean = report.is_clean
	return is_clean() if callable(is_clean) else is_clean


def weakening_lost_kill_detected(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	cell = ("case", "law")
	base_matrix = {cell: "killed"}
	scenarios = (
		("missing", {}),
		("survived", {cell: "survived"}),
		("non_terminal", {cell: "error"}),
	)
	if reverse:
		scenarios = tuple(reversed(scenarios))
	obligations = {"law": frozenset({"coverage"})}
	levels = {"law": Level.TESTED}
	for label, candidate_matrix in scenarios:
		report = ctx.world.weakening_compare(base_matrix, candidate_matrix, obligations, obligations, levels, levels)
		ctx.cover(label)
		ctx.check(not _report_is_clean(report), f"a base-killed cell that is {label} must weaken the report")


def manifest_digest_sensitive(ctx) -> None:
	noise = ctx.draw(st.integers(min_value=0, max_value=20))
	path = "tools/verify/kernel/example.py"
	base_hash = sha256(f"content-{noise}".encode()).hexdigest()
	changed_hash = sha256(f"changed-{noise}".encode()).hexdigest()
	base_entries = {path: ("100644", base_hash)}
	content_changed = {path: ("100644", changed_hash)}
	mode_changed = {path: ("100755", base_hash)}
	base_digest = ctx.world.manifest_digest_for_entries(base_entries)
	ctx.cover("content")
	ctx.check(
		ctx.world.manifest_digest_for_entries(content_changed) != base_digest,
		"manifest digest must change when file content changes",
	)
	ctx.cover("mode")
	ctx.check(
		ctx.world.manifest_digest_for_entries(mode_changed) != base_digest,
		"manifest digest must change when file mode changes",
	)


def manifest_requires_rule_edit(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	scenarios = (
		("modified", {"added": (), "modified": ("tools/verify/kernel/verdict.py",), "removed": (), "mode_changed": ()}),
		("removed", {"added": (), "modified": (), "removed": ("tools/verify/kernel/verdict.py",), "mode_changed": ()}),
		("mode_changed", {"added": (), "modified": (), "removed": (), "mode_changed": ("tools/verify/kernel/verdict.py",)}),
	)
	if reverse:
		scenarios = tuple(reversed(scenarios))
	for label, changes in scenarios:
		paths = ctx.world.requires_rule_edit(changes)
		ctx.cover(label)
		ctx.check(bool(paths), f"{label} judge files must require the rule-edit label")


class _CountingStore:
	def __init__(self, stored):
		self.stored = stored
		self.gets = 0
		self.puts = 0

	def get(self, key_digest):
		self.gets += 1
		return self.stored

	def put(self, key_digest, result) -> None:
		self.puts += 1


def _reuse_key(module):
	return module.ReuseKey(
		code_tree="tree",
		tooling_digest="tooling",
		judge_manifest_digest="manifest",
		argv=(),
		interpreter="python",
		deps_lock_digest="deps",
		env=(),
		platform="test",
		schema_version=1,
		extra_inputs=(),
	)


def _fresh_runner(calls, result):
	def run():
		calls.append(True)
		return result

	return run


def reuse_fail_closed(ctx) -> None:
	reverse = ctx.draw(st.booleans())
	module = importlib.import_module("verify.kernel.reuse")

	def law_func(law_ctx):
		return None

	def spec(name: str, *, live: bool = False, needs_bench: bool = False) -> LawSpec:
		return LawSpec(id=name, kind=LawKind.INVARIANT, func=law_func, live=live, needs_bench=needs_bench)

	fresh_examples = 7
	stored_pass = LawResult(law_id="kernelself.reuse", outcome=Outcome.PASS, examples=3, fresh=True)
	stored_fail = LawResult(law_id="kernelself.reuse", outcome=Outcome.FAIL, examples=3, fresh=True)
	scenarios = (
		("live", spec("live", live=True), Tier.EDIT, stored_pass, True),
		("bench", spec("bench", needs_bench=True), Tier.EDIT, stored_pass, True),
		("nightly", spec("offline"), Tier.NIGHTLY, stored_pass, True),
		("non_pass", spec("offline"), Tier.EDIT, stored_fail, False),
		("wrong_law", spec("offline"), Tier.EDIT, stored_pass, False),
	)
	if reverse:
		scenarios = tuple(reversed(scenarios))
	for label, law_spec, tier, stored, store_must_be_untouched in scenarios:
		store = _CountingStore(stored)
		run_calls = []
		fresh_result = LawResult(law_id=law_spec.id, outcome=Outcome.PASS, examples=fresh_examples, fresh=True)
		result = ctx.world.reuse_or_run(law_spec, tier, _reuse_key(module), store, _fresh_runner(run_calls, fresh_result))
		ctx.cover(label)
		if store_must_be_untouched:
			ctx.check_equal(store.gets, 0, f"{label} law must not read the reuse store")
			ctx.check_equal(store.puts, 0, f"{label} law must not write the reuse store")
		ctx.check_equal(len(run_calls), 1, f"{label} law must run fresh")
		ctx.check_equal(result.law_id, law_spec.id, "a cached pass for another law must never satisfy this law")
		ctx.check_equal(result.outcome, Outcome.PASS, "a stored non-pass result must never be reused")
		ctx.check_equal(result.examples, fresh_examples, "a stored non-pass result must never be reused")
		ctx.check(result.fresh, f"{label} law must produce a fresh result")


def production_bound_requires_conditions(ctx) -> None:
	reconciled = ctx.draw(st.integers(min_value=1, max_value=50))
	module = importlib.import_module("verify.kernel.report")
	for discrepancies in (0, 1):
		for mask in range(8):
			has_event = bool(mask & 1)
			has_population = bool(mask & 2)
			has_independence = bool(mask & 4)
			observation = module.ProductionObservation(
				claim_id="claim",
				dates=("2026-12-01",),
				reconciled=reconciled,
				discrepancies=discrepancies,
				failure_event="event" if has_event else "",
				population="population" if has_population else "",
				independence="independent" if has_independence else "",
			)
			bound = ctx.world.production_bound(observation)
			allowed = discrepancies == 0 and has_event and has_population and has_independence
			if allowed:
				ctx.cover("complete_zero")
			else:
				ctx.cover("incomplete")
			ctx.check(
				(bound is not None) == allowed,
				"production bound may exist only for zero discrepancies with event, population and independence",
			)


def register_laws(registry) -> None:
	@registry.law(
		"kernel.aggregate_fail_closed",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"missing", "duplicate", "failing", "vacuous"},
		description="Required results that are missing, duplicated, failing or vacuous never pass.",
	)
	def law_aggregate_fail_closed(ctx):
		aggregate_fail_closed(ctx)

	@registry.law(
		"kernel.aggregate_inconclusive_never_pass",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"inconclusive"},
		description="Inconclusive required results never become a pass.",
	)
	def law_aggregate_inconclusive_never_pass(ctx):
		aggregate_inconclusive_never_pass(ctx)

	@registry.law(
		"kernel.aggregate_kernel_errors_win",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"kernel_error"},
		description="Kernel errors always win with exit 3.",
	)
	def law_aggregate_kernel_errors_win(ctx):
		aggregate_kernel_errors_win(ctx)

	@registry.law(
		"kernel.aggregate_candidate_fail_closed",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"candidate_failure"},
		description="Candidate results can only add failures.",
	)
	def law_aggregate_candidate_fail_closed(ctx):
		aggregate_candidate_fail_closed(ctx)

	@registry.law(
		"kernel.verdict_json_round_trip",
		LawKind.INVERSE,
		world="kernelself",
		required_classes={"roundtrip"},
		description="Verdict JSON round-trips deterministically.",
	)
	def law_verdict_json_round_trip(ctx):
		verdict_json_round_trip(ctx)

	@registry.law(
		"kernel.evidence_digest_scope",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"ignored_fields", "sensitive_fields"},
		description="Evidence digests ignore only duration and their own field.",
	)
	def law_evidence_digest_scope(ctx):
		evidence_digest_scope(ctx)

	@registry.law(
		"kernel.fixture_case_id_pure",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"repeat", "input_sensitive"},
		description="Fixture case IDs are pure functions of law id and drawn values.",
	)
	def law_fixture_case_id_pure(ctx):
		fixture_case_id_pure(ctx)

	@registry.law(
		"kernel.fixture_save_append_only",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"append_only"},
		description="Regression fixture files are append-only.",
	)
	def law_fixture_save_append_only(ctx):
		fixture_save_append_only(ctx)

	@registry.law(
		"kernel.weakening_lost_kill_detected",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"missing", "survived", "non_terminal"},
		description="Lost canary kills always make a weakening report dirty.",
	)
	def law_weakening_lost_kill_detected(ctx):
		weakening_lost_kill_detected(ctx)

	@registry.law(
		"kernel.manifest_digest_sensitive",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"content", "mode"},
		description="Manifest digests change on content and mode changes.",
	)
	def law_manifest_digest_sensitive(ctx):
		manifest_digest_sensitive(ctx)

	@registry.law(
		"kernel.manifest_requires_rule_edit",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"modified", "removed", "mode_changed"},
		description="Modified, removed and mode-changed judge files always require the label.",
	)
	def law_manifest_requires_rule_edit(ctx):
		manifest_requires_rule_edit(ctx)

	@registry.law(
		"kernel.reuse_fail_closed",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"live", "bench", "nightly", "non_pass", "wrong_law"},
		description="Live, bench and nightly laws never consult the store; non-pass or wrong-law results are never reused.",
	)
	def law_reuse_fail_closed(ctx):
		reuse_fail_closed(ctx)

	@registry.law(
		"kernel.production_bound_requires_conditions",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"complete_zero", "incomplete"},
		description="Production bounds require zero discrepancies and all three sampling conditions.",
	)
	def law_production_bound_requires_conditions(ctx):
		production_bound_requires_conditions(ctx)
