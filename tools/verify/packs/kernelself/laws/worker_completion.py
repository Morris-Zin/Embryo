"""Worker process status is independent evidence from completed law rows."""

from hypothesis import strategies as st

from verify.kernel.model import ExitCode, LawKind


def register(registry):
	@registry.law("kernel.worker_completion", LawKind.INVARIANT, world="kernelself")
	def worker_completion(ctx):
		candidate = ctx.draw(st.booleans())
		timed_out = ctx.draw(st.booleans())
		ctx.check_equal(ctx.world.worker_exit(candidate, False, False), ExitCode.PASS, "valid worker control")
		ctx.check(ctx.world.worker_exit(candidate, True, timed_out) != ExitCode.PASS, "abnormal worker passed")
