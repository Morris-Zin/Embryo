"""Exact-cent reference for a bounded offline profit scenario.

Each warehouse has one item at a constant purchase cost. The scenario includes
a discounted Pair sale, its linked partial return across a month boundary,
a Nos sale, a break-even sale, a cancelled sale and an out-of-range sale.
Expected values come from the input terms in integer cents, without using model
reports, ledgers, grouping or precision helpers. The comparison checks group
membership, stock quantity, selling amount, buying amount and gross profit.
For the scenario's active sales and linked return it also checks the model's
Debtors and Income entries by voucher, account, debit, credit and multiplicity.
This journal projection does not check posting times, inactive entries, other
accounts, receipt journals or cancellation and reversal journals.
Changing valuation, taxes, currencies, ratios and the live bench are outside
this law's scope.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass, replace
from datetime import datetime
from decimal import Decimal

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext.protocol import Cancel, ProfitFilters, Receipt, Return, Sale, SaleLine

LAW_ID = "erpnext.constant_cost_profit_reference"
_REQUIRED_CLASSES = frozenset({
	"warehouse_groups", "month_groups", "filtered_return", "empty_report", "break_even_group", "commercial_gl_amounts",
})
_RECEIPT_DAY = "2026-01-30"
_SALE_DAY = "2026-01-31"
_RETURN_DAY = "2026-02-01"
_BREAK_EVEN_DAY = "2026-02-02"
_OUTSIDE_DAY = "2026-02-03"
_ITEM = "ITEM-A"
# These names are the offline model's observable account roles.
_RECEIVABLE = "Debtors"
_INCOME = "Income"


def _money(cents: int) -> Decimal:
	return Decimal(cents).scaleb(-2)


@dataclass(frozen=True)
class _Totals:
	stock_qty: int
	selling_cents: int
	buying_cents: int

	def __add__(self, other: _Totals) -> _Totals:
		return _Totals(
			self.stock_qty + other.stock_qty,
			self.selling_cents + other.selling_cents,
			self.buying_cents + other.buying_cents,
		)

	def row(self, label: str) -> tuple:
		return (
			label,
			Decimal(self.stock_qty),
			_money(self.selling_cents),
			_money(self.buying_cents),
			_money(self.selling_cents - self.buying_cents),
		)


@st.composite
def _terms(draw):
	paired = draw(st.integers(2, 6))
	return {
		"paired": paired,
		"returned": draw(st.integers(1, paired - 1)),
		"singles": draw(st.integers(1, 6)),
		"cost_a": draw(st.integers(101, 699)),
		"cost_b": draw(st.integers(701, 999)),
		"price_a": draw(st.integers(2001, 4999)),
		"price_b": draw(st.integers(5001, 7999)),
		"discount": draw(st.integers(11, 299)),
	}


def _apply_scenario(ctx: LawContext, terms: dict[str, int]) -> None:
	paired = SaleLine(
		_ITEM, Decimal(terms["paired"]), _money(terms["price_a"]),
		uom="Pair", conversion_factor=Decimal(2), discount_amount=_money(terms["paired"] * terms["discount"]),
	)
	returned = replace(paired, qty=Decimal(terms["returned"]), discount_amount=_money(terms["returned"] * terms["discount"]))
	single = SaleLine(_ITEM, Decimal(terms["singles"]), _money(terms["price_b"]))
	break_even = replace(single, rate=_money(terms["cost_b"]))
	opening = datetime.fromisoformat(_RECEIPT_DAY + "T08:00:00")
	midday = datetime.fromisoformat(_RETURN_DAY + "T12:00:00")
	for op in (
		Receipt("RA", "SHOP-A", opening, _ITEM, Decimal(30), _money(terms["cost_a"])),
		Receipt("RB", "SHOP-B", opening, _ITEM, Decimal(30), _money(terms["cost_b"])),
		Receipt("RC", "SHOP-C", opening, _ITEM, Decimal(30), _money(terms["cost_b"])),
		Sale("SA", "SHOP-A", datetime.fromisoformat(_SALE_DAY + "T23:59:59"), (paired,)),
		Return("RETURN", "SA", datetime.fromisoformat(_RETURN_DAY + "T00:00:00"), (returned,)),
		Sale("SB", "SHOP-B", midday, (single,)),
		Sale("CANCELLED", "SHOP-B", midday, (single,)),
		Cancel("CANCELLED"),
		Sale("SC", "SHOP-C", datetime.fromisoformat(_BREAK_EVEN_DAY + "T00:00:00"), (break_even,)),
		Sale("OUTSIDE", "SHOP-B", datetime.fromisoformat(_OUTSIDE_DAY + "T00:00:00"), (single,)),
	):
		ctx.world.apply(op)


def _check_rows(ctx: LawContext, filters: ProfitFilters, group_field: str, expected: tuple[tuple, ...]) -> None:
	actual = Counter(
		(row[group_field], row["qty"], row["selling_amount"], row["buying_amount"], row["gross_profit"])
		for row in ctx.world.profit_query(filters)
	)
	ctx.check_equal(actual, Counter(expected), f"constant-cost reference differs for {filters!r}")


def _check_commercial_journal(ctx: LawContext, sales: dict[str, int], return_cents: int) -> None:
	zero = Decimal(0)
	returned = _money(return_cents)
	expected = Counter((("RETURN", _RECEIVABLE, zero, returned), ("RETURN", _INCOME, returned, zero)))
	for ref, cents in sales.items():
		amount = _money(cents)
		expected.update(((ref, _RECEIVABLE, amount, zero), (ref, _INCOME, zero, amount)))
	actual = Counter(
		(entry.voucher_ref, entry.account, entry.debit, entry.credit)
		for entry in ctx.world.gl_entries()
		if not entry.is_cancelled
		and entry.account in {_RECEIVABLE, _INCOME}
		and (entry.voucher_ref in sales or entry.voucher_ref == "RETURN")
	)
	ctx.check_equal(actual, expected, "commercial journal differs from the submitted sale and return amounts")


def constant_cost_profit_reference(ctx: LawContext) -> None:
	terms = ctx.draw(_terms())
	_apply_scenario(ctx, terms)

	# Each sold Pair contributes two stock units at purchase cost, and its
	# selling price is per Pair. A partial return reverses the same terms.
	net_price_a = terms["price_a"] - terms["discount"]
	paired = terms["paired"]
	returned = -terms["returned"]
	singles = terms["singles"]
	a = _Totals(2 * paired, net_price_a * paired, 2 * terms["cost_a"] * paired)
	refund = _Totals(2 * returned, net_price_a * returned, 2 * terms["cost_a"] * returned)
	b = _Totals(singles, terms["price_b"] * singles, terms["cost_b"] * singles)
	c = _Totals(singles, terms["cost_b"] * singles, terms["cost_b"] * singles)
	after_return = a + refund
	total = after_return + b
	filters = ProfitFilters(ctx.world.company, _SALE_DAY, _RETURN_DAY, group_by="Warehouse")
	_check_rows(ctx, filters, "warehouse", (after_return.row("SHOP-A"), b.row("SHOP-B"), total.row("Total")))
	ctx.cover("warehouse_groups")
	_check_rows(
		ctx, replace(filters, group_by="Monthly"), "monthly",
		(a.row("Jan 2026"), (b + refund).row("Feb 2026"), total.row("Total")),
	)
	ctx.cover("month_groups")
	_check_rows(
		ctx, replace(filters, from_date=_RETURN_DAY, warehouse="SHOP-A"), "warehouse",
		(refund.row("SHOP-A"), refund.row("Total")),
	)
	ctx.cover("filtered_return")
	_check_rows(ctx, replace(filters, from_date=_RECEIPT_DAY, to_date=_RECEIPT_DAY), "warehouse", ())
	ctx.cover("empty_report")
	_check_rows(
		ctx, replace(filters, to_date=_BREAK_EVEN_DAY), "warehouse",
		(after_return.row("SHOP-A"), b.row("SHOP-B"), c.row("SHOP-C"), (total + c).row("Total")),
	)
	ctx.cover("break_even_group")
	_check_commercial_journal(
		ctx, {"SA": a.selling_cents, "SB": b.selling_cents, "SC": c.selling_cents, "OUTSIDE": b.selling_cents},
		-refund.selling_cents,
	)
	ctx.cover("commercial_gl_amounts")


def register(registry: Registry) -> None:
	registry.law(
		LAW_ID,
		LawKind.DIFFERENTIAL,
		world="erpnext.model",
		required_classes=_REQUIRED_CLASSES,
		description=(
			"offline constant-cost profit groups and active Debtors and Income entries "
			"match an independent calculation from exact-cent input terms"
		),
	)(constant_cost_profit_reference)
