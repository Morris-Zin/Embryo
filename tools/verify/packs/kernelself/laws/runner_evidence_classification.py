"""Only a boolean predicate violation carries a failing witness."""

from hypothesis import strategies as st

from verify.kernel.model import LawKind, Outcome

EXPECTED = {
	"caught-violation": (Outcome.FAIL, True),
	"operation-crash": (Outcome.ERROR, False),
	"non-boolean": (Outcome.ERROR, False),
}


def register(registry):
	@registry.law("kernel.runner_evidence_classification", LawKind.INVARIANT, world="kernelself")
	def runner_evidence_classification(ctx):
		case = ctx.draw(st.sampled_from(tuple(EXPECTED)))
		ctx.check_equal(ctx.world.runner_evidence(case), EXPECTED[case], case)
