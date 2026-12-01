"""A sale and its full return contribute zero gross profit."""

from __future__ import annotations

from decimal import Decimal

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import ErpWorld, ProfitFilters, Return, Sale


def sale_return_zero_profit(ctx: LawContext) -> None:
	ops, classes = ctx.draw(strategies.operations())
	if strategies.FULL_RETURN not in classes:
		ctx.reject("the operation sequence has no full return")
	world: ErpWorld = ctx.world
	sales: dict[str, tuple[Sale, str]] = {}
	full_returns: list[tuple[Return, str]] = []
	for op in ops:
		name = world.apply(op)
		if isinstance(op, Sale):
			sales[op.ref] = (op, name)
		# The generator copies all original lines for a full return.
		elif isinstance(op, Return) and op.lines == sales[op.against_ref][0].lines:
			full_returns.append((op, name))

	ctx.check(bool(full_returns), "the operation sequence marked full return has no matching sale and return")
	for returned, return_name in full_returns:
		sale, sale_name = sales[returned.against_ref]
		filters = ProfitFilters(
			company=world.company,
			from_date=sale.posting.date().isoformat(),
			to_date=returned.posting.date().isoformat(),
			warehouse=sale.warehouse,
			group_by="Invoice",
		)
		pair = {sale_name, return_name}
		rows = [row for row in world.profit_query(filters) if row.get("sales_invoice") in pair]
		ctx.check_equal({row["sales_invoice"] for row in rows}, pair, "profit query must contain the sale and return")
		gross_profit = sum((row["gross_profit"] for row in rows), Decimal(0))
		ctx.check_equal(
			gross_profit,
			Decimal(0),
			f"sale {sale_name} and full return {return_name} must net to zero gross profit, got {gross_profit}",
		)
	ctx.cover(strategies.FULL_RETURN)


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.sale_return_zero_profit",
		LawKind.INVERSE,
		world="erpnext.model",
		required_classes={strategies.FULL_RETURN},
		description="a sale and its full return contribute zero gross profit",
	)(sale_return_zero_profit)
