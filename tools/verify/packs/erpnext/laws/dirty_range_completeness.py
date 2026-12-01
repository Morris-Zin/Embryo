"""Oracle-profit changes reach dirty-day reads, stored Set A, or live Set B."""

from __future__ import annotations

from datetime import datetime, time, timedelta
from decimal import Decimal
from typing import Any

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import (
	Cancel,
	ProfitFilters,
	Receipt,
	Return,
	Sale,
	SaleLine,
)
from verify.packs.erpnext.world_gap import (
	SaleWithoutStockUpdate,
	ValuationMasterDataChange,
)

VALUATION_MASTER_CHANGE = "valuation_master_change"
_REQUIRED_CLASSES = frozenset(
	{
		strategies.BACKDATED,
		strategies.CANCEL,
		strategies.PARTIAL_RETURN,
		strategies.FULL_RETURN,
		strategies.VALUATION_CHANGE,
		VALUATION_MASTER_CHANGE,
	}
)
_ITEM = "ITEM-A"
_WAREHOUSES = ("SHOP-A", "SHOP-B")


def _money():
	return st.decimals(min_value=Decimal("1.00"), max_value=Decimal("99.00"), places=2)


@st.composite
def dirty_gap_operations(draw: Any):
	"""Draw a compact sequence guaranteed to exercise the dirty-range classes.

	The first invoice has no stock update, delivery, or prior receipt. Its
	Oracle cost uses the Item fallback, and Set B replays it. The backdated
	receipt changes an existing SLE-backed invoice's Set A contribution.
	"""

	warehouse = draw(st.sampled_from(_WAREHOUSES))
	start_day = draw(st.dates(min_value=datetime(2024, 1, 1).date(), max_value=datetime(2026, 11, 20).date()))
	sale_rate = draw(_money())
	first_rate = draw(_money())
	# A quarter of this rate change reaches the average; keep it above cent rounding.
	rate_delta = draw(st.decimals(min_value=Decimal("1.00"), max_value=Decimal("5.00"), places=2))
	master_rate = draw(_money())

	def line(qty: int) -> SaleLine:
		return SaleLine(_ITEM, Decimal(qty), sale_rate)

	day0 = datetime.combine(start_day, time(8))
	day1 = datetime.combine(start_day + timedelta(days=1), time(8))
	day2 = datetime.combine(start_day + timedelta(days=2), time(9))
	day3 = datetime.combine(start_day + timedelta(days=3), time(9))
	ops = (
		SaleWithoutStockUpdate("GAP-S-FALLBACK", warehouse, day0, (line(1),)),
		Receipt("GAP-R-INITIAL", warehouse, day1, _ITEM, Decimal(12), first_rate),
		Sale("GAP-S-PARTIAL", warehouse, day2, (line(2),)),
		Sale("GAP-S-FULL", warehouse, day2 + timedelta(hours=1), (line(2),)),
		Sale("GAP-S-CANCEL", warehouse, day2 + timedelta(hours=2), (line(1),)),
		Sale("GAP-S-CLEAN", warehouse, day2 + timedelta(hours=3), (line(1),)),
		Return("GAP-RT-PARTIAL", "GAP-S-PARTIAL", day3, (line(1),)),
		Return("GAP-RT-FULL", "GAP-S-FULL", day3 + timedelta(hours=1), (line(2),)),
		Cancel("GAP-S-CANCEL"),
		Receipt("GAP-R-BACKDATED", warehouse, day1 + timedelta(hours=12), _ITEM, Decimal(4), first_rate + rate_delta),
		ValuationMasterDataChange(_ITEM, master_rate),
	)
	classes = frozenset(
		{
			strategies.SALE,
			strategies.CANCEL,
			strategies.PARTIAL_RETURN,
			strategies.FULL_RETURN,
			strategies.BACKDATED,
			strategies.VALUATION_CHANGE,
			VALUATION_MASTER_CHANGE,
		}
	)
	return ops, classes


def _invoice_days(ops) -> dict[str, str]:
	days = {}
	for op in ops:
		if isinstance(op, (Sale, Return)):
			days[op.ref] = op.posting.date().isoformat()
	return days


def _oracle_rows_by_day(world, invoice_days: dict[str, str]) -> dict[str, dict[str, dict[str, Any]]]:
	if not invoice_days:
		return {}
	days = sorted(invoice_days.values())
	filters = ProfitFilters(world.company, days[0], days[-1], group_by="Invoice")
	by_day: dict[str, dict[str, dict[str, Any]]] = {}
	for row in world.oracle_profit(filters):
		invoice = row.get("sales_invoice")
		if invoice not in invoice_days:
			continue
		day = invoice_days[invoice]
		by_day.setdefault(day, {})[invoice] = dict(row)
	return by_day


def _changed_days(before, after) -> set[str]:
	days = set(before) | set(after)
	return {day for day in days if before.get(day, {}) != after.get(day, {})}


def _canonical_summary(rows) -> tuple[dict[str, Any], ...]:
	return tuple(sorted((dict(row) for row in rows), key=lambda row: (row["posting_date"], row["warehouse"])))


def dirty_range_completeness(ctx: LawContext) -> None:
	ops, classes = ctx.draw(dirty_gap_operations())
	world = ctx.world
	dirty_reader = getattr(world, "dirty_days", None)
	ctx.check(callable(dirty_reader), "erpnext.model must expose the documented dirty_days() read")

	invoice_days = _invoice_days(ops)
	before = _oracle_rows_by_day(world, invoice_days)
	for op in ops:
		world.apply(op)
		after = _oracle_rows_by_day(world, invoice_days)
		dirty_days = set(dirty_reader())
		changed_days = _changed_days(before, after)
		if isinstance(op, ValuationMasterDataChange):
			ctx.check(bool(changed_days), "the Item edit must change the historical fallback invoice's Oracle profit")
		for day in sorted(changed_days):
			if day not in dirty_days:
				stored = _canonical_summary(world.summary_rows(day, day))
				direct = _canonical_summary(world.clean_set_a_contributions(day, day))
				ctx.check_equal(
					stored,
					direct,
					f"Oracle profit changed on {day} without dirty coverage or correct stored summary after {op!r}",
				)
			filters = ProfitFilters(world.company, day, day, group_by="Warehouse")
			ctx.check_equal(
				world.profit_query(filters),
				world.oracle_profit(filters),
				f"Warehouse profit disagrees with the Oracle on {day} after {op!r}",
			)
		before = after

	for cls in sorted(classes & _REQUIRED_CLASSES):
		ctx.cover(cls)


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.dirty_range_completeness",
		LawKind.METAMORPHIC,
		world="erpnext.model",
		required_classes=_REQUIRED_CLASSES,
		description="Oracle changes are covered by dirty days, correct stored Set A, or live Set B replay",
	)(dirty_range_completeness)
