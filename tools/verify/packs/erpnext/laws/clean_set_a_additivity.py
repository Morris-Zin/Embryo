"""Stored Clean Set A contributions are additive across days."""

from __future__ import annotations

from datetime import date, timedelta
from decimal import Decimal
from typing import Any

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import Cancel, ErpWorld

_FIELDS = tuple(
	f"{prefix}_{field}"
	for prefix in ("normal", "unlinked_return")
	for field in ("qty", "base_amount", "buying_amount")
)


def _totals(rows: tuple[dict[str, Any], ...]) -> dict[str, Decimal]:
	return {field: sum((row[field] for row in rows), Decimal(0)) for field in _FIELDS}


def _check_range(ctx: LawContext, world: ErpWorld, start: date, end: date) -> dict[str, Decimal]:
	dates = (start.isoformat(), end.isoformat())
	stored = _totals(world.summary_rows(*dates))
	direct = world.clean_set_a_contributions(*dates)
	ctx.check_equal(stored, _totals(direct), f"Clean Set A contributions for {start} through {end}")
	if any(row["normal_has_rows"] for row in direct):
		ctx.cover(strategies.SALE)
	return stored


def clean_set_a_additivity(ctx: LawContext) -> None:
	ops, _ = ctx.draw(strategies.operations())
	world: ErpWorld = ctx.world
	days = [op.posting.date() for op in ops if not isinstance(op, Cancel)]
	dates = st.dates(min_value=min(days), max_value=max(days))
	start, end = sorted(ctx.draw(st.tuples(dates, dates)))
	for op in ops:
		world.apply(op)

	whole = _check_range(ctx, world, start, end)
	if start < end:
		one_day = timedelta(days=1)
		split = ctx.draw(st.dates(min_value=start, max_value=end - one_day))
		left = _check_range(ctx, world, start, split)
		right = _check_range(ctx, world, split + one_day, end)
		ctx.check_equal(whole, {field: left[field] + right[field] for field in _FIELDS}, "Clean Set A range split")


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.clean_set_a_additivity",
		LawKind.ADDITIVITY,
		world="erpnext.model",
		required_classes={strategies.SALE},
		description="stored Clean Set A contributions match direct computation and add across days",
	)(clean_set_a_additivity)
