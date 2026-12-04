"""Check bounded verdict decisions against an independent table."""

from __future__ import annotations

from dataclasses import dataclass
from itertools import product

from hypothesis import strategies as st

from verify.kernel.model import Binding, LawKind, LawResult, Level, Outcome, Tier
from verify.packs.kernelself.helpers import _pass_result

_REQUIRED = ("kernelself.alpha", "kernelself.beta")
_CANDIDATE = f"candidate:reference/{_REQUIRED[1]}"
_DIAGNOSTIC = LawResult("kernelself.diagnostic", Outcome.FAIL)
_EMPTY_BINDING = Binding()
_BINDING = Binding(
	repository="example/verify",
	run_id="finite-reference",
	pr=12,
	integration_tree="tree",
	tooling_digest="tooling",
	judge_manifest_digest="judge",
	contract_revision=2,
	contract_digest="contract",
	obligation="ledger",
	review_identity="review",
	parent_pins=("parent", "scope"),
)
_TERMINAL_OUTCOMES = ("pass", "fail", "inconclusive", "error", "skipped", "missing", "duplicate", "vacuous", "worker_death")
_PRECEDENCE = ((0, "pass"), (2, "inconclusive"), (1, "fail"), (3, "fail"))
_RANK = dict.fromkeys(_TERMINAL_OUTCOMES, 2) | {None: 0, "pass": 0, "inconclusive": 1}
_COVERAGE = {
	"duplicate", "failing", "missing", "vacuous", "terminal_outcomes", "precedence", "binding",
	"candidate_isolation", "failure_witness",
}


@dataclass(frozen=True)
class _Cell:
	label: str
	rows: tuple[LawResult, ...]
	terminal: str | None


def _cases(law_id: str, *, required: bool, legacy: bool = False) -> tuple[_Cell, ...]:
	passing = _pass_result(law_id)
	failing = LawResult(law_id, Outcome.FAIL)
	if not legacy:
		failing = LawResult(
			law_id, Outcome.FAIL, counterexample='[{"debit":2,"credit":1}]', replay=f"replay {law_id}",
		)
	cases = (
		_Cell("pass", (passing,), "pass"),
		_Cell("inconclusive", (LawResult(law_id, Outcome.INCONCLUSIVE),), "inconclusive"),
		_Cell("fail", (failing,), "fail"),
		*(
			_Cell(outcome, (LawResult(law_id, Outcome(outcome)),), outcome)
			for outcome in _TERMINAL_OUTCOMES[3:]
		),
		_Cell("unchecked", (LawResult(law_id, Outcome.PASS, examples=0, level=Level.TESTED),), "vacuous"),
		_Cell("uncovered", (LawResult(law_id, Outcome.PASS, examples=1, missing_classes=frozenset({"edge"})),), "error"),
		_Cell("reused", (LawResult(law_id, Outcome.PASS, examples=1, level=Level.TESTED, fresh=False),), "pass"),
	)
	if required:
		return (
			*cases,
			_Cell("absent", (), "missing"),
			_Cell("repeated_pass", (passing, passing), "duplicate"),
			_Cell("repeated_mixed", (passing, failing), "duplicate"),
		)
	return (*cases, _Cell("absent", (), None))


def _probe(ctx, left: _Cell, right: _Cell, extra: _Cell, *, kernel_error=False, reverse=False, legacy=False) -> None:
	errors = ("unreliable judge",) if kernel_error else ()
	binding = None if legacy else _BINDING
	diagnostics = () if legacy else (_DIAGNOSTIC,)
	base = (*left.rows, *diagnostics, *right.rows)
	actual = ctx.world.aggregate(
		_REQUIRED[::-1] if reverse and not legacy else _REQUIRED,
		tuple(reversed(base)) if reverse else base,
		tier=Tier.EDIT,
		binding=binding,
		candidate_results=extra.rows,
		kernel_errors=errors,
	)
	terminals = (left.terminal, right.terminal, extra.terminal)
	rank = 3 if kernel_error else max(_RANK[outcome] for outcome in terminals)
	label = f"required {left.label}/{right.label}, candidate {extra.label}, kernel_error={kernel_error}, reverse={reverse}"
	ctx.check_equal((int(actual.exit), actual.verdict.value), _PRECEDENCE[rank], f"{label}: exit and verdict")
	expected_base = (*zip(_REQUIRED, terminals[:2], strict=True), *((row.law_id, row.outcome.value) for row in diagnostics))
	ctx.check_equal(
		tuple((row.law_id, row.outcome.value) for row in actual.results), expected_base, f"{label}: base terminals",
	)
	expected_extra = () if extra.terminal is None else ((_CANDIDATE, extra.terminal),)
	ctx.check_equal(
		tuple((row.law_id, row.outcome.value) for row in actual.candidate_results), expected_extra, f"{label}: candidate terminals",
	)
	ctx.check_equal(actual.required_ids, _REQUIRED, f"{label}: required IDs")
	ctx.check_equal(actual.binding, _EMPTY_BINDING if legacy else _BINDING, f"{label}: binding metadata")
	ctx.check_equal(actual.tier, Tier.EDIT, f"{label}: tier")
	ctx.check_equal(actual.kernel_errors, errors, f"{label}: kernel errors")
	for rows, cell in zip((actual.results[:1], actual.results[1:2], actual.candidate_results), (left, right, extra), strict=True):
		if len(cell.rows) == 1 and cell.rows[0].outcome.value == cell.terminal:
			ctx.check_equal(rows, cell.rows, f"{label}: result metadata")


def aggregate_fail_closed(ctx) -> None:
	# Keep the single historical draw slot for saved replays from the Boolean law.
	ctx.draw(st.just(False))
	ctx.check_equal({outcome.value for outcome in Outcome}, set(_TERMINAL_OUTCOMES), "update the finite verdict reference")
	left = _cases(_REQUIRED[0], required=True)
	right = _cases(_REQUIRED[1], required=True)
	legacy_right = _cases(_REQUIRED[1], required=True, legacy=True)
	extra = _cases(_CANDIDATE, required=False)
	absent = next(cell for cell in right if cell.label == "absent")
	for reverse in (False, True):
		# Preserve the original four required-result scenarios in both orders.
		for cell in legacy_right:
			if cell.label in {"absent", "repeated_pass", "fail", "vacuous"}:
				_probe(ctx, left[0], cell, extra[-1], reverse=reverse, legacy=True)
		for cell in left:
			_probe(ctx, cell, right[0], extra[-1], reverse=reverse)
		for cell in right:
			_probe(ctx, left[0], cell, extra[-1], reverse=reverse)
		for cell in extra:
			_probe(ctx, left[0], right[0], cell, reverse=reverse)
		# A candidate with the same suffix must never satisfy a missing required law.
		_probe(ctx, left[0], absent, extra[0], reverse=reverse)

	# Cross the three decision classes. The full wire Cartesian product is
	# checked separately in test_verdict.py.
	for a, b, candidate, broken in product(left[:3], right[:3], extra[:3], (False, True)):
		_probe(ctx, a, b, candidate, kernel_error=broken)
	for obligation in sorted(_COVERAGE):
		ctx.cover(obligation)


def register(registry) -> None:
	registry.law(
		"kernel.aggregate_fail_closed",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes=_COVERAGE,
		version=2,
		description="Bounded verdict decisions preserve terminal evidence and binding and fail closed.",
	)(aggregate_fail_closed)
