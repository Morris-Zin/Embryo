"""Check candidate result authority in each bounded case."""

from __future__ import annotations

from hypothesis import strategies as st

from verify.kernel.model import ExitCode, LawKind, LawResult, Outcome, Tier, Verdict
from verify.packs.kernelself.helpers import _pass_result


def aggregate_candidate_fail_closed(ctx) -> None:
	# Keep the historical draw slot for old Boolean replay fixtures.
	ctx.draw(st.just(False))
	required = ("kernelself.alpha",)
	pass_base = (_pass_result("kernelself.alpha"),)
	failing = LawResult(law_id="candidate:new", outcome=Outcome.FAIL)
	unchecked = LawResult(law_id="candidate:extra", outcome=Outcome.PASS)
	checked = _pass_result("candidate:extra")
	for candidate_results in ((failing,), (failing, unchecked), (failing, checked)):
		baseline = ctx.world.aggregate(required, pass_base, tier=Tier.EDIT)
		ctx.check_equal(baseline.verdict, Verdict.PASS, "the controlled base result must pass")
		verdict = ctx.world.aggregate(required, pass_base, tier=Tier.EDIT, candidate_results=candidate_results)
		ctx.check_equal(verdict.verdict, Verdict.FAIL, "a failing candidate result can only add failure")
		ctx.check_equal(verdict.exit, ExitCode.FAIL, "a failing candidate result must use the fail exit")
	ctx.cover("candidate_failure")


def register(registry) -> None:
	registry.law(
		"kernel.aggregate_candidate_fail_closed",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"candidate_failure"},
		description="Candidate results can only add failures.",
	)(aggregate_candidate_fail_closed)
