"""Check kernel error priority for every label in the bounded input domain."""

from __future__ import annotations

from hypothesis import strategies as st

from verify.kernel.model import ExitCode, LawKind, Tier, Verdict
from verify.packs.kernelself.helpers import _pass_result


def aggregate_kernel_errors_win(ctx) -> None:
	# Keep the historical draw slot for saved integer replay fixtures.
	ctx.draw(st.just(0))
	required = ("kernelself.alpha",)
	results = (_pass_result("kernelself.alpha"),)
	for noise in range(21):
		verdict = ctx.world.aggregate(
			required,
			results,
			tier=Tier.EDIT,
			kernel_errors=(f"kernel-error-{noise}",),
		)
		ctx.check_equal(verdict.verdict, Verdict.FAIL, "a kernel error must fail the run")
		ctx.check_equal(verdict.exit, ExitCode.KERNEL, "a kernel error must use exit 3")
	ctx.cover("kernel_error")


def register(registry) -> None:
	registry.law(
		"kernel.aggregate_kernel_errors_win",
		LawKind.INVARIANT,
		world="kernelself",
		required_classes={"kernel_error"},
		description="Kernel errors always win with exit 3.",
	)(aggregate_kernel_errors_win)
