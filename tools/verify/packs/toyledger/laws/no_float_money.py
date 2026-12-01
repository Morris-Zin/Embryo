"""Law: ledger money stays exact Decimal, never binary float."""

from __future__ import annotations

from decimal import Decimal
from typing import Any

from verify.kernel.model import LawKind
from verify.packs.toyledger.strategies import BALANCED_VOUCHER, expected_balances
from verify.packs.toyledger.world import ZERO


def no_float_money(ctx: Any) -> None:
	voucher = ctx.draw(BALANCED_VOUCHER)
	ctx.world.post(voucher)
	expected = expected_balances(voucher)
	actual = ctx.world.balances()
	for account in sorted(set(expected) | set(actual)):
		amount = actual.get(account, 0)
		ctx.check(isinstance(amount, Decimal), f"{account} balance must use Decimal money")
		ctx.check_equal(amount, expected.get(account, ZERO), f"{account} balance must be exact")


def register(registry: Any) -> None:
	registry.law(
		"toy.no_float_money",
		LawKind.ROUNDING,
		world="toyledger",
		description="ledger money remains exact Decimal rather than binary float",
	)(no_float_money)
