"""Reconcile stock values with GL and verify quantities behind return values."""

from collections import defaultdict
from decimal import Decimal

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import Receipt, Return, Sale

_REQUIRED_CLASSES = frozenset(
	{strategies.PARTIAL_RETURN, strategies.FULL_RETURN, strategies.PRECISION_EDGE, strategies.VALUATION_CHANGE}
)


def stock_gl_match(ctx: LawContext) -> None:
	ops, classes = ctx.draw(strategies.operations())
	values: dict[str, Decimal] = defaultdict(Decimal)
	returns: dict[str, Return] = {}
	for op in ops:
		ref = ctx.world.apply(op)
		if isinstance(op, (Receipt, Sale)):
			values[op.warehouse] = Decimal(0)
		elif isinstance(op, Return):
			returns[ref] = op
	for cls in sorted(classes & _REQUIRED_CLASSES):
		ctx.cover(cls)

	return_quantities: dict[str, dict[str, Decimal]] = {ref: defaultdict(Decimal) for ref in returns}
	for entry in ctx.world.stock_entries():
		if not entry.is_cancelled:
			values[entry.warehouse] += entry.stock_value_difference
			if entry.voucher_ref in returns:
				return_quantities[entry.voucher_ref][entry.item_code] += entry.actual_qty
	for warehouse, value in sorted(values.items()):
		balance = ctx.world.stock_account_balance(warehouse)
		ctx.check_equal(value, balance, f"stock value for {warehouse}: ledger {value}, GL {balance}")

	# A return can carry the right value even if the ledger drops some of its units.
	for ref, op in sorted(returns.items()):
		expected: dict[str, Decimal] = defaultdict(Decimal)
		for line in op.lines:
			expected[line.item_code] += line.qty * line.conversion_factor
		ctx.check_equal(return_quantities[ref], expected, f"stock quantities for return {ref}")


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.stock_gl_match",
		LawKind.INVARIANT,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.model",
		description="stock values reconcile to GL by warehouse and returns record the submitted quantities",
	)(stock_gl_match)
