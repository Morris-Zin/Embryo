"""Laws and registration for the toy ledger reference pack."""

from __future__ import annotations

import string
from collections.abc import Mapping
from decimal import Decimal
from typing import Any

from hypothesis import strategies as st

from verify.kernel.model import LawKind
from verify.packs.toyledger.world import (
	ZERO,
	CancelLeaksLedger,
	FloatRoundingLedger,
	ToyLedger,
	UnbalancedPostLedger,
)

_ACCOUNT_NAMES = ("cash", "income", "inventory", "receivable", "payable", "tax")
_PAIR_STRATEGY = st.tuples(
	st.integers(min_value=1, max_value=9999),
	st.sampled_from(_ACCOUNT_NAMES),
	st.sampled_from(_ACCOUNT_NAMES),
).filter(lambda pair: pair[1] != pair[2])


@st.composite
def _balanced_voucher(draw: Any) -> dict[str, Any]:
	pairs = draw(st.lists(_PAIR_STRATEGY, min_size=1, max_size=2))
	voucher_id = draw(st.text(alphabet=string.ascii_lowercase + string.digits, min_size=1, max_size=8))
	lines = []
	for cents, debit_account, credit_account in pairs:
		amount = Decimal(cents) / Decimal(100)
		lines.append({"account": debit_account, "debit": amount, "credit": ZERO})
		lines.append({"account": credit_account, "debit": ZERO, "credit": amount})
	return {"voucher_id": voucher_id, "lines": tuple(lines)}


_BALANCED_VOUCHER = _balanced_voucher()


def _voucher_lines(voucher: Any) -> tuple[Any, ...]:
	if isinstance(voucher, Mapping):
		return tuple(voucher.get("lines", voucher.get("entries", ())))
	return tuple(voucher.lines)


def _line_parts(line: Any) -> tuple[str, Any, Any]:
	if isinstance(line, Mapping):
		return line["account"], line.get("debit", ZERO), line.get("credit", ZERO)
	return line.account, line.debit, line.credit


def _posted_totals(voucher: Any) -> tuple[Any, Any]:
	debits = 0
	credits = 0
	for line in _voucher_lines(voucher):
		_, debit, credit = _line_parts(line)
		debits += debit
		credits += credit
	return debits, credits


def _expected_balances(voucher: Any) -> dict[str, Decimal]:
	expected: dict[str, Decimal] = {}
	for line in _voucher_lines(voucher):
		account, debit, credit = _line_parts(line)
		expected[account] = expected.get(account, ZERO) + debit - credit
	return expected


def double_entry(ctx: Any) -> None:
	voucher = ctx.draw(_BALANCED_VOUCHER)
	ctx.world.post(voucher)
	balances = ctx.world.balances()
	ctx.check_equal(sum(balances.values(), 0), 0, "ledger-wide debit and credit balances must sum to zero")
	snapshot = ctx.world.snapshot()
	posted_vouchers = snapshot.get("vouchers", ()) if isinstance(snapshot, Mapping) else ()
	for posted in posted_vouchers:
		debits, credits = _posted_totals(posted)
		ctx.check_equal(debits, credits, "every posted voucher must be balanced")


def cancel_inverse(ctx: Any) -> None:
	voucher = ctx.draw(_BALANCED_VOUCHER)
	if len(_voucher_lines(voucher)) > 1:
		ctx.cover("multi_line")
	before = ctx.world.balances()
	ctx.world.post(voucher)
	ctx.world.cancel(voucher)
	ctx.cover("cancel")
	after = ctx.world.balances()
	for account in sorted(set(before) | set(after)):
		ctx.check_equal(after.get(account, 0), before.get(account, 0), f"cancel must restore {account}")


def no_float_money(ctx: Any) -> None:
	voucher = ctx.draw(_BALANCED_VOUCHER)
	ctx.world.post(voucher)
	expected = _expected_balances(voucher)
	actual = ctx.world.balances()
	for account in sorted(set(expected) | set(actual)):
		amount = actual.get(account, 0)
		ctx.check(isinstance(amount, Decimal), f"{account} balance must use Decimal money")
		ctx.check_equal(amount, expected.get(account, ZERO), f"{account} balance must be exact")


def register(registry: Any) -> None:
	registry.register_world("toyledger", ToyLedger)
	registry.register_world("toyledger.unbalanced_post", UnbalancedPostLedger)
	registry.register_world("toyledger.cancel_leaks", CancelLeaksLedger)
	registry.register_world("toyledger.float_rounding", FloatRoundingLedger)

	registry.law(
		"toy.double_entry",
		LawKind.INVARIANT,
		world="toyledger",
		description="posted vouchers and ledger-wide balances conserve double entry",
	)(double_entry)
	registry.law(
		"toy.cancel_inverse",
		LawKind.INVERSE,
		required_classes={"multi_line", "cancel"},
		world="toyledger",
		description="posting then cancelling a voucher restores every balance",
	)(cancel_inverse)
	registry.law(
		"toy.no_float_money",
		LawKind.ROUNDING,
		world="toyledger",
		description="ledger money remains exact Decimal rather than binary float",
	)(no_float_money)
