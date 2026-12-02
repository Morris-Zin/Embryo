"""Exercise the runner with fixed evidence while inside a kernelself law."""

import json
from unittest.mock import patch

from verify.kernel import runner
from verify.kernel.context import LawContext, LawViolation
from verify.kernel.fixtures import Fixture
from verify.kernel.model import LawKind, LawSpec, Tier


class _TruthinessContext(LawContext):
	def check(self, condition, message=""):
		super().check(bool(condition), message)


def observed_evidence(case, variant, world_factory):
	def law(ctx):
		if case == "operation-crash":
			raise AssertionError("world operation failed")
		try:
			if case == "caught-violation":
				ctx.check(False)
			else:
				ctx.check(lambda: False)
		except Exception:
			pass
		if case == "non-boolean":
			ctx.check(True)

	spec = LawSpec("runner.evidence_probe", LawKind.INVARIANT, law)
	# A fixture isolates the classification boundary without nesting Hypothesis runs.
	fixture = Fixture("probe", spec.id, spec.version, ())

	def replay(context_cls=None):
		result = runner.run_law(
			spec, world_factory, tier=Tier.EDIT, max_examples=0, fixtures=(fixture,), context_cls=context_cls
		)
		try:
			proposed_fixture = json.loads(result.detail) == {"drawn": [], "law_id": spec.id}
		except json.JSONDecodeError:
			proposed_fixture = False
		return result.outcome, proposed_fixture

	if variant == "runner-predicate-truthiness":
		return replay(_TruthinessContext)

	original = runner._call_law

	def ignore_violation(spec, ctx):
		try:
			original(spec, ctx)
		except LawViolation:
			pass

	def credit_crash(spec, ctx):
		try:
			original(spec, ctx)
		except runner._RunnerError as exc:
			raise LawViolation(str(exc)) from exc

	mutations = {
		"runner-observed-violation-forgotten": ignore_violation,
		"runner-crash-credited": credit_crash,
	}
	mutate = mutations.get(variant)
	if mutate is None:
		return replay()
	with patch.object(runner, "_call_law", mutate):
		return replay()
