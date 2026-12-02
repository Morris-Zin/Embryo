"""Reconcile stock movements with on-hand quantity by item and warehouse."""

from collections import defaultdict
from dataclasses import dataclass
from decimal import Decimal

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import Cancel, Receipt, Sale, SaleLine

_REQUIRED_CLASSES = frozenset({strategies.SALE, strategies.PARTIAL_RETURN, strategies.FULL_RETURN})


@dataclass(frozen=True)
class _Movement:
	name: str
	warehouse: str
	quantities: dict[str, Decimal]
	coverage: str | None = None


def _stock_quantities(lines: tuple[SaleLine, ...]) -> dict[str, Decimal]:
	quantities: dict[str, Decimal] = defaultdict(Decimal)
	for line in lines:
		quantities[line.item_code] += line.qty * line.conversion_factor
	return quantities


def stock_conservation(ctx: LawContext) -> None:
	ops, _ = ctx.draw(strategies.operations())
	active: dict[str, _Movement] = {}
	touched: set[tuple[str, str]] = set()
	for op in ops:
		name = ctx.world.apply(op)
		if isinstance(op, Cancel):
			del active[op.ref]
			continue

		if isinstance(op, Receipt):
			movement = _Movement(name, op.warehouse, {op.item_code: op.qty})
		elif isinstance(op, Sale):
			sold = {item: -quantity for item, quantity in _stock_quantities(op.lines).items()}
			movement = _Movement(name, op.warehouse, sold, strategies.SALE)
		else:
			original = active[op.against_ref]
			returned = _stock_quantities(op.lines)
			is_full = returned == {item: -quantity for item, quantity in original.quantities.items()}
			coverage = strategies.FULL_RETURN if is_full else strategies.PARTIAL_RETURN
			movement = _Movement(name, original.warehouse, returned, coverage)
		active[op.ref] = movement
		touched.update((item, movement.warehouse) for item in movement.quantities)

	# The expected ledger is the signed sum of submitted operations. Deriving it
	# from stock_entries would miss defects shared by the ledger and the Bin view.
	names = {movement.name for movement in active.values()}
	ctx.check_equal(len(names), len(active), "active stock movements must have distinct document names")
	expected = {
		(movement.name, item, movement.warehouse): quantity
		for movement in active.values()
		for item, quantity in movement.quantities.items()
	}
	observed: dict[tuple[str, str, str], Decimal] = defaultdict(Decimal)
	for entry in ctx.world.stock_entries():
		if not entry.is_cancelled:
			observed[entry.voucher_ref, entry.item_code, entry.warehouse] += entry.actual_qty
	ctx.check_equal(observed, expected, "active stock movements must match submitted vouchers by item and warehouse")

	quantities: dict[tuple[str, str], Decimal] = defaultdict(Decimal)
	for (_, item, warehouse), quantity in expected.items():
		quantities[item, warehouse] += quantity
	for item, warehouse in sorted(touched):
		quantity = quantities[item, warehouse]
		ctx.check_equal(ctx.world.stock_on_hand(item, warehouse), quantity, f"stock quantity for {item} in {warehouse}")
	for movement in active.values():
		if movement.coverage is not None:
			ctx.cover(movement.coverage)


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.stock_conservation",
		LawKind.INVARIANT,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.model",
		version=2,
		description="submitted operations produce the expected stock movements and on-hand quantity per item and warehouse",
	)(stock_conservation)
