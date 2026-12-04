"""Check inconclusive aggregation in either input order."""

from __future__ import annotations

from hypothesis import strategies as st

from verify.kernel.model import ExitCode, LawKind, LawResult, Outcome, Tier, Verdict
from verify.packs.kernelself.helpers import _pass_result


def aggregate_inconclusive_never_pass(ctx) -> None:
	# Keep the historical draw slot for old Boolean replay fixtures.
	ctx.draw(st.just(False))
	required = ("kernelself.alpha", "kernelself.beta")
	results = (
		_pass_result("kernelself.alpha"),
		LawResult(law_id="kernelself.beta", outcome=Outcome.INCONCLUSIVE),
	)
	for ordered in (results, results[::-1]):
		verdict = ctx.world.aggregate(required, ordered, tier=Tier.EDIT)
		ctx.check_equal(verdict.verdict, Verdict.INCONCLUSIVE, "inconclusive must not become pass")
		ctx.check_equal(verdict.exit, ExitCode.INCONCLUSIVE, "inconclusive must use exit 2")
	ctx.cover("inconclusive")


def register(registry) -> None:
	registry.law(
		"kernel.aggregate_inconclusive_never_pass",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"inconclusive"},
		description="Inconclusive required results never become a pass.",
	)(aggregate_inconclusive_never_pass)
