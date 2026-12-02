"""Check Summary formatting against the pinned ERPNext Gross Profit rounding order.

Frappe v16.60.2 data.py:1123-1163 converts to float and delegates to
rounded() when a precision is supplied (data.py:1242-1336). System Settings
defaults to legacy (system_settings.json:573-579). flt(1.005, 2) returns 1.01
in legacy and commercial modes and 1.00 in banker's mode.
The old offline check reached the formatter's Decimal fallback, which has no
site rounding setting.

ERPNext v16.60.0 gross_profit.py:561-605 rounds selling and buying at line
extraction. Summary only formats contributions that are already at currency
precision, so the inputs here pass through that rounding step first.
Gross Profit computes group profit from those amounts before computing the
percent (gross_profit.py:701-718, 739-750). Its Total sums the group amounts
without re-rounding monetary totals (gross_profit.py:257-285).
"""

from __future__ import annotations

from decimal import Decimal
from functools import partial

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import gap_defects

POSITIVE_HALF = "positive_half_boundary"
NEGATIVE_HALF = "negative_half_boundary"
NEAR_HALF = "near_half_boundary"
_REQUIRED_CLASSES = frozenset({POSITIVE_HALF, *gap_defects.ROUNDING_METHODS})


def _boundary_amount(draw):
	whole = draw(st.integers(min_value=0, max_value=20))
	cents = draw(st.integers(min_value=0, max_value=95))
	offset = draw(st.sampled_from((Decimal("0"), Decimal("0.001"), Decimal("-0.001"))))
	amount = Decimal(f"{whole}.{cents:02d}") + Decimal("0.005") + offset
	if draw(st.booleans()):
		amount = -amount
	return format(amount, "f")


@st.composite
def rounding_cases(draw):
	rows = [
		{"qty": "1", "base_amount": "1.005", "buying_amount": "0"},
		# Gross profit of 0.11 on 1.60 selling gives a binary value just
		# below 6.875%. Frappe returns 6.88 in all three modes.
		{"qty": "1.000", "base_amount": "1.60", "buying_amount": "1.49"},
	]
	for _ in range(draw(st.integers(min_value=1, max_value=2))):
		rows.append(
			{
				"qty": str(draw(st.integers(min_value=1, max_value=20))),
				"base_amount": _boundary_amount(draw),
				"buying_amount": _boundary_amount(draw) if draw(st.booleans()) else "0",
			}
		)
	return {
		"currency_precision": 2,
		"float_precision": 2,
		"rounding_method": draw(st.sampled_from(gap_defects.ROUNDING_METHODS)),
		"rows": rows,
	}


def _decimal(value) -> Decimal:
	return value if isinstance(value, Decimal) else Decimal(str(value))


def _groups(case, flt, currency_precision):
	groups = {}
	for index, row in enumerate(case["rows"]):
		group_id = f"SHOP-{index}"
		groups[group_id] = {
			"group_id": group_id,
			"qty": Decimal(row["qty"]),
			"base_amount": _decimal(flt(row["base_amount"], currency_precision)),
			"buying_amount": _decimal(flt(row["buying_amount"], currency_precision)),
			"first_seen_key": f"1|2026-01-{index + 1:02d}|000000000000",
		}
	return groups


def _row_map(rows, group_field):
	return {str(row.get(group_field)): row for row in rows}


def _check_money(ctx, actual, expected, label: str) -> None:
	ctx.check_equal(_decimal(actual), _decimal(expected), f"{label}: expected {expected}, got {actual!r}")


def rounding_exactness(ctx: LawContext) -> None:
	case = ctx.draw(rounding_cases())
	currency_precision = case["currency_precision"]
	float_precision = case["float_precision"]
	rounding_method = case["rounding_method"]
	flt = partial(gap_defects.pinned_flt, rounding_method=rounding_method)
	groups = _groups(case, flt, currency_precision)
	filters = {"group_by": "Warehouse", "currency": "USD"}
	actual_rows = ctx.world.format_profit_groups(
		groups,
		filters,
		currency_precision=currency_precision,
		float_precision=float_precision,
		rounding_method=rounding_method,
	)
	by_group = _row_map(actual_rows, "warehouse")

	total_selling = 0.0
	total_buying = 0.0
	for group_id, group in groups.items():
		selling = flt(group["base_amount"])
		buying = flt(group["buying_amount"])
		gross = flt(selling - buying, currency_precision)
		percent = flt(gross / abs(selling) * 100, currency_precision) if selling else 0
		row = by_group.get(group_id)
		ctx.check(row is not None, f"missing formatted group {group_id}")
		_check_money(ctx, row["selling_amount"], selling, f"{group_id} selling amount")
		_check_money(ctx, row["buying_amount"], buying, f"{group_id} buying amount")
		_check_money(ctx, row["gross_profit"], gross, f"{group_id} gross profit")
		_check_money(ctx, row["gross_profit_%"], percent, f"{group_id} gross profit percent")
		total_selling += selling
		total_buying += buying

	total = by_group.get("Total")
	ctx.check(total is not None, "missing formatted Total row")
	total_gross = total_selling - total_buying
	total_percent = flt(total_gross / abs(total_selling) * 100, currency_precision) if total_selling else 0
	_check_money(ctx, total["selling_amount"], total_selling, "Total selling amount")
	_check_money(ctx, total["buying_amount"], total_buying, "Total buying amount")
	_check_money(ctx, total["gross_profit"], total_gross, "Total gross profit")
	_check_money(ctx, total["gross_profit_%"], total_percent, "Total gross profit percent")

	for drawn in case["rows"]:
		for key in ("base_amount", "buying_amount"):
			amount = Decimal(drawn[key])
			fraction = abs(amount).scaleb(currency_precision) % 1
			if fraction == Decimal("0.5"):
				ctx.cover(NEGATIVE_HALF if amount < 0 else POSITIVE_HALF)
			elif fraction:
				ctx.cover(NEAR_HALF)
	ctx.cover(rounding_method)


def register(registry: Registry) -> None:
	registry.register_world("erpnext.profit_rounding.real", gap_defects.RealProfitRoundingWorld)
	registry.register_world("erpnext.profit_rounding.float", gap_defects.FloatProfitRoundingWorld)
	registry.law(
		"erpnext.rounding_exactness",
		LawKind.ROUNDING,
		required_classes=_REQUIRED_CLASSES,
		world="erpnext.profit_rounding.real",
		description="profit amounts and percentages match ERPNext across System Settings rounding methods",
	)(rounding_exactness)
