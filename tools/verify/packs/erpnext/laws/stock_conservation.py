"""Reconcile stock movements with on-hand quantity by item and warehouse."""

from collections import defaultdict
from decimal import Decimal

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import Receipt, Sale

_REQUIRED_CLASSES = frozenset({strategies.SALE, strategies.PARTIAL_RETURN, strategies.FULL_RETURN})


def stock_conservation(ctx: LawContext) -> None:
	ops, classes = ctx.draw(strategies.operations())
	quantities: dict[tuple[str, str], Decimal] = defaultdict(Decimal)
	for op in ops:
		ctx.world.apply(op)
		if isinstance(op, Receipt):
			quantities[op.item_code, op.warehouse] = Decimal(0)
		elif isinstance(op, Sale):
			for line in op.lines:
				quantities[line.item_code, op.warehouse] = Decimal(0)
	for cls in sorted(classes & _REQUIRED_CLASSES):
		ctx.cover(cls)

	for entry in ctx.world.stock_entries():
		if not entry.is_cancelled:
			quantities[entry.item_code, entry.warehouse] += entry.actual_qty
	for (item, warehouse), quantity in sorted(quantities.items()):
		ctx.check_equal(ctx.world.stock_on_hand(item, warehouse), quantity, f"stock quantity for {item} in {warehouse}")


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.stock_conservation",
		LawKind.INVARIANT,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.model",
		description="stock movements sum to on-hand quantity per item and warehouse",
	)(stock_conservation)
