"""Verify that submitting and cancelling a sale restores balances and stock."""

from collections import defaultdict
from decimal import Decimal

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import Cancel, ErpWorld, Sale

_REQUIRED_CLASSES = frozenset({strategies.SALE, strategies.CANCEL})
_ZERO = Decimal(0)


def _balances(world: ErpWorld) -> dict[str, Decimal]:
	balances: dict[str, Decimal] = defaultdict(Decimal)
	for entry in world.gl_entries():
		if not entry.is_cancelled:
			balances[entry.account] += entry.debit - entry.credit
	return balances


def _stock(world: ErpWorld, sale: Sale) -> dict[tuple[str, str], Decimal]:
	keys = {(entry.item_code, entry.warehouse) for entry in world.stock_entries()}
	keys.update((line.item_code, sale.warehouse) for line in sale.lines)
	return {key: world.stock_on_hand(*key) for key in keys}


def cancel_inverse(ctx: LawContext) -> None:
	ops, classes = ctx.draw(strategies.operations())
	cancels = {op.ref: op for op in ops if isinstance(op, Cancel)}
	for op in ops:
		if isinstance(op, Cancel):
			continue
		if not isinstance(op, Sale) or op.ref not in cancels:
			ctx.world.apply(op)
			continue

		# Generated cancels have no linked returns. Pair each one with its sale
		# so unrelated postings cannot change the state between snapshots.
		before_balances = _balances(ctx.world)
		before_stock = _stock(ctx.world, op)
		ctx.world.apply(op)
		ctx.world.apply(cancels[op.ref])
		for cls in sorted(classes & _REQUIRED_CLASSES):
			ctx.cover(cls)

		after_balances = _balances(ctx.world)
		for account in sorted(before_balances.keys() | after_balances.keys()):
			ctx.check_equal(after_balances.get(account, _ZERO), before_balances.get(account, _ZERO), f"cancel {op.ref} restores {account}")
		after_stock = _stock(ctx.world, op)
		for item, warehouse in sorted(before_stock.keys() | after_stock.keys()):
			key = (item, warehouse)
			ctx.check_equal(after_stock.get(key, _ZERO), before_stock.get(key, _ZERO), f"cancel {op.ref} restores {item} in {warehouse}")


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.cancel_inverse",
		LawKind.INVERSE,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.model",
		description="submitting and cancelling a sale restores GL balances and on-hand stock",
	)(cancel_inverse)
