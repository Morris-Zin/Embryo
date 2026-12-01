"""Pinned defective-world canaries for the toy ledger pack."""

from __future__ import annotations


def canaries() -> list[dict]:
	return [
		{
			"case_id": "toyledger-unbalanced-post",
			"law_ids": ("toy.double_entry",),
			"world": "toyledger.unbalanced_post",
			"description": "posting drops one voucher line, leaving debits unequal to credits",
		},
		{
			"case_id": "toyledger-cancel-leaks",
			"law_ids": ("toy.cancel_inverse",),
			"world": "toyledger.cancel_leaks",
			"description": "cancellation under-reverses one line and leaks a residual balance",
		},
		{
			"case_id": "toyledger-float-rounding",
			"law_ids": ("toy.no_float_money",),
			"world": "toyledger.float_rounding",
			"description": "money is stored as binary floating point rather than exact Decimal",
		},
	]
