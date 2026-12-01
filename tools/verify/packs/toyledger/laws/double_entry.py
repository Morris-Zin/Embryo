"""Law: posting conserves double entry per voucher and across the ledger."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Any

from verify.kernel.model import LawKind
from verify.packs.toyledger.strategies import BALANCED_VOUCHER, posted_totals


def double_entry(ctx: Any) -> None:
	voucher = ctx.draw(BALANCED_VOUCHER)
	ctx.world.post(voucher)
	balances = ctx.world.balances()
	ctx.check_equal(sum(balances.values(), 0), 0, "ledger-wide debit and credit balances must sum to zero")
	snapshot = ctx.world.snapshot()
	posted_vouchers = snapshot.get("vouchers", ()) if isinstance(snapshot, Mapping) else ()
	for posted in posted_vouchers:
		debits, credits = posted_totals(posted)
		ctx.check_equal(debits, credits, "every posted voucher must be balanced")


def register(registry: Any) -> None:
	registry.law(
		"toy.double_entry",
		LawKind.INVARIANT,
		world="toyledger",
		description="posted vouchers and ledger-wide balances conserve double entry",
	)(double_entry)
