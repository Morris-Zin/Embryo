"""Law: posting then cancelling a voucher restores every balance."""

from __future__ import annotations

from typing import Any

from verify.kernel.model import LawKind
from verify.packs.toyledger.strategies import BALANCED_VOUCHER, voucher_lines


def cancel_inverse(ctx: Any) -> None:
	voucher = ctx.draw(BALANCED_VOUCHER)
	# A balanced voucher always has at least two lines; "multi_line" means more
	# than one debit/credit pair, the case where a partial reversal can hide.
	if len(voucher_lines(voucher)) > 2:
		ctx.cover("multi_line")
	before = ctx.world.balances()
	ctx.world.post(voucher)
	ctx.world.cancel(voucher)
	ctx.cover("cancel")
	after = ctx.world.balances()
	for account in sorted(set(before) | set(after)):
		ctx.check_equal(after.get(account, 0), before.get(account, 0), f"cancel must restore {account}")


def register(registry: Any) -> None:
	registry.law(
		"toy.cancel_inverse",
		LawKind.INVERSE,
		required_classes={"multi_line", "cancel"},
		world="toyledger",
		description="posting then cancelling a voucher restores every balance",
	)(cancel_inverse)
