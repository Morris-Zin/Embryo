"""The complete Khitmee profit query agrees with the ERPNext Oracle."""

from __future__ import annotations

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.erpnext import strategies
from verify.packs.erpnext.protocol import Cancel, ErpWorld, ProfitFilters, Return

_RETURN_CLASSES = frozenset({strategies.PARTIAL_RETURN, strategies.FULL_RETURN})
_REQUIRED_CLASSES = _RETURN_CLASSES | {strategies.BACKDATED}


def complete_query_differential(ctx: LawContext) -> None:
	ops, classes = ctx.draw(strategies.operations())
	world: ErpWorld = ctx.world
	days = []
	required_days = []
	latest = None
	for op in ops:
		world.apply(op)
		if isinstance(op, Cancel):
			continue
		posting = op.posting
		day = posting.date()
		days.append(day)
		if isinstance(op, Return) or (latest is not None and posting < latest):
			required_days.append(day)
		latest = posting if latest is None else max(latest, posting)

	# Keep returns and backdated postings in scope while varying the range boundaries.
	first, last = min(days), max(days)
	start = st.dates(min_value=first, max_value=min(required_days, default=first))
	end = st.dates(min_value=max(required_days, default=first), max_value=last)
	filters = ctx.draw(
		st.builds(
			ProfitFilters,
			company=st.just(world.company),
			from_date=start.map(str),
			to_date=end.map(str),
			group_by=st.sampled_from(("Warehouse", "Monthly")),
		)
	)
	actual = world.profit_query(filters)
	expected = world.oracle_profit(filters)
	ctx.check_equal(actual, expected, f"complete profit query differs from Oracle for {filters!r}")
	for cls in sorted(classes & _REQUIRED_CLASSES):
		ctx.cover(cls)


def register(registry: Registry) -> None:
	registry.law(
		"erpnext.complete_query_differential",
		LawKind.DIFFERENTIAL,
		world="erpnext.model",
		required_classes=_REQUIRED_CLASSES,
		live=True,
		description="the model's complete profit query matches its reference calculation under identical filters",
	)(complete_query_differential)
	# The tier defines the obligation. An unavailable bench is a failed check.
	registry.law(
		"erpnext.complete_query_differential.live",
		LawKind.DIFFERENTIAL,
		world="erpnext.bench",
		required_classes=_REQUIRED_CLASSES,
		tiers={Tier.PR, Tier.NIGHTLY},
		needs_bench=True,
		live=True,
		description="the complete Khitmee profit query matches the ERPNext Oracle under identical filters",
	)(complete_query_differential)
