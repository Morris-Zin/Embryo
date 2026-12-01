"""Toy ledger reference domain pack for the verification kernel."""

from typing import Any

from verify.packs.toyledger import laws as _laws

from verify.packs.toyledger.world import (
	CancelLeaksLedger,
	FloatRoundingLedger,
	LedgerLine,
	ToyLedger,
	UnbalancedPostLedger,
	Voucher,
)

__all__ = [
	"CancelLeaksLedger",
	"FloatRoundingLedger",
	"LedgerLine",
	"ToyLedger",
	"UnbalancedPostLedger",
	"Voucher",
	"register",
]


def register(registry: Any) -> None:
	"""Register the toy ledger worlds (good and defective) and every law module."""
	registry.register_world("toyledger", ToyLedger)
	registry.register_world("toyledger.unbalanced_post", UnbalancedPostLedger)
	registry.register_world("toyledger.cancel_leaks", CancelLeaksLedger)
	registry.register_world("toyledger.float_rounding", FloatRoundingLedger)
	_laws.register(registry)
