"""Datetime replay must preserve the occurrence within a repeated hour."""

from datetime import datetime

from hypothesis import strategies as st

from verify.kernel.model import LawKind


def register(registry):
	@registry.law("kernel.codec_datetime_fold", LawKind.INVERSE, world="kernelself")
	def datetime_replay(ctx):
		minute = ctx.draw(st.integers(min_value=0, max_value=59))
		original = datetime(2026, 11, 1, 1, minute, fold=1)
		replayed = ctx.world.replay_datetime(original)
		ctx.check_equal(replayed.fold, original.fold, "fixture replay lost datetime.fold")
