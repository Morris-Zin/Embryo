"""Profit output rounding must be Decimal-exact at ERPNext currency precision."""

from __future__ import annotations

from decimal import Decimal

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import gap_defects

POSITIVE_HALF = "positive_half_boundary"
NEGATIVE_HALF = "negative_half_boundary"
NEAR_HALF = "near_half_boundary"
_REQUIRED_CLASSES = frozenset({POSITIVE_HALF})


def _boundary_amount(draw):
	whole = draw(st.integers(min_value=0, max_value=20))
	cents = draw(st.integers(min_value=0, max_value=95))
	offset = draw(st.sampled_from((Decimal("0"), Decimal("0.001"), Decimal("-0.001"))))
	amount = Decimal(f"{whole}.{cents:02d}") + Decimal("0.005") + offset
	if draw(st.booleans()):
		amount = -amount
	return amount.quantize(Decimal("0.001")), offset == 0, amount < 0


@st.composite
def rounding_cases(draw):
	rows = [
		{
			"qty": "1.000",
			"base_amount": "1.005",
			"buying_amount": "0.000",
			"tie": True,
			"negative": False,
		}
	]
	for _index in range(draw(st.integers(min_value=1, max_value=2))):
		base_amount, base_tie, base_negative = _boundary_amount(draw)
		buying_amount, buying_tie, buying_negative = _boundary_amount(draw)
		if draw(st.integers(min_value=0, max_value=3)) == 0:
			buying_amount = Decimal("0.000")
			buying_tie = False
			buying_negative = False
		qty = Decimal(draw(st.integers(min_value=1, max_value=20))).quantize(Decimal("0.001"))
		rows.append(
			{
				"qty": format(qty, "f"),
				"base_amount": format(base_amount, "f"),
				"buying_amount": format(buying_amount, "f"),
				"tie": bool(base_tie or buying_tie),
				"negative": bool(base_negative or buying_negative),
			}
		)
	return {"currency_precision": 2, "float_precision": 2, "rows": rows}


def _decimal(value) -> Decimal:
	return value if isinstance(value, Decimal) else Decimal(str(value))


def _groups(case):
	groups = {}
	for index, row in enumerate(case["rows"]):
		group_id = f"SHOP-{index}"
		groups[group_id] = {
			"group_id": group_id,
			"qty": Decimal(row["qty"]),
			"base_amount": Decimal(row["base_amount"]),
			"buying_amount": Decimal(row["buying_amount"]),
			"first_seen_key": f"1|2026-01-{index + 1:02d}|000000000000",
		}
	return groups


def _row_map(rows, group_field):
	return {str(row.get(group_field)): row for row in rows}


def _expected_money(value, precision) -> Decimal:
	return gap_defects.round_decimal_erpnext(
		_decimal(value), precision, gap_defects.LEGACY_ROUNDING
	)


def _check_money(ctx, actual, expected: Decimal, label: str) -> None:
	ctx.check_equal(_decimal(actual), expected, f"{label}: expected exact rounded {expected}, got {actual!r}")


def rounding_exactness(ctx: LawContext) -> None:
	case = ctx.draw(rounding_cases())
	currency_precision = int(case["currency_precision"])
	float_precision = int(case["float_precision"])
	filters = {"group_by": "Warehouse", "currency": "USD"}
	actual_rows = ctx.world.format_profit_groups(
		_groups(case),
		filters,
		currency_precision=currency_precision,
		float_precision=float_precision,
	)
	by_group = _row_map(actual_rows, "warehouse")

	expected_total_selling = Decimal(0)
	expected_total_buying = Decimal(0)
	for index, drawn in enumerate(case["rows"]):
		group_id = f"SHOP-{index}"
		base_amount = Decimal(drawn["base_amount"])
		buying_amount = Decimal(drawn["buying_amount"])
		gross_amount = base_amount + abs(buying_amount) if buying_amount < 0 else base_amount - buying_amount
		expected_selling = _expected_money(base_amount, currency_precision)
		expected_buying = _expected_money(buying_amount, currency_precision)
		expected_gross = _expected_money(gross_amount, currency_precision)
		row = by_group.get(group_id)
		ctx.check(row is not None, f"missing formatted group {group_id}")
		_check_money(ctx, row["selling_amount"], expected_selling, f"{group_id} selling amount")
		_check_money(ctx, row["buying_amount"], expected_buying, f"{group_id} buying amount")
		_check_money(ctx, row["gross_profit"], expected_gross, f"{group_id} gross profit")
		expected_total_selling += expected_selling
		expected_total_buying += expected_buying
		if drawn["tie"]:
			ctx.cover(NEGATIVE_HALF if drawn["negative"] else POSITIVE_HALF)
		else:
			ctx.cover(NEAR_HALF)

	total = by_group.get("Total")
	ctx.check(total is not None, "missing formatted Total row")
	expected_total_gross = _expected_money(
		expected_total_selling + abs(expected_total_buying)
		if expected_total_buying < 0
		else expected_total_selling - expected_total_buying,
		currency_precision,
	)
	_check_money(ctx, total["selling_amount"], expected_total_selling, "Total selling amount")
	_check_money(ctx, total["buying_amount"], expected_total_buying, "Total buying amount")
	_check_money(ctx, total["gross_profit"], expected_total_gross, "Total gross profit")
	ctx.cover(POSITIVE_HALF)


def register(registry: Registry) -> None:
	registry.register_world("erpnext.profit_rounding.real", gap_defects.RealProfitRoundingWorld)
	registry.register_world("erpnext.profit_rounding.float", gap_defects.FloatProfitRoundingWorld)
	registry.law(
		"erpnext.rounding_exactness",
		LawKind.ROUNDING,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.profit_rounding.real",
		description="profit rows equal Decimal-exact amounts rounded once using ERPNext legacy rounding",
	)(rounding_exactness)
