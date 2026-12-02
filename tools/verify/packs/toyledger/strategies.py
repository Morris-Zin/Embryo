"""Shared Hypothesis strategies and voucher helpers for toy ledger laws."""

from __future__ import annotations

import string
from collections.abc import Mapping
from decimal import Decimal
from typing import Any

from hypothesis import strategies as st

from verify.packs.toyledger.world import ZERO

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


BALANCED_VOUCHER = _balanced_voucher()


def voucher_lines(voucher: Any) -> tuple[Any, ...]:
	if isinstance(voucher, Mapping):
		return tuple(voucher.get("lines", voucher.get("entries", ())))
	return tuple(voucher.lines)


def line_parts(line: Any) -> tuple[str, Any, Any]:
	if isinstance(line, Mapping):
		return line["account"], line.get("debit", ZERO), line.get("credit", ZERO)
	return line.account, line.debit, line.credit


def posted_totals(voucher: Any) -> tuple[Any, Any]:
	debits = 0
	credits = 0
	for line in voucher_lines(voucher):
		_, debit, credit = line_parts(line)
		debits += debit
		credits += credit
	return debits, credits


def expected_balances(voucher: Any) -> dict[str, Decimal]:
	expected: dict[str, Decimal] = {}
	for line in voucher_lines(voucher):
		account, debit, credit = line_parts(line)
		expected[account] = expected.get(account, ZERO) + debit - credit
	return expected
