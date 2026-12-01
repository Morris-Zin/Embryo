"""The complete Khitmee profit query agrees with the ERPNext Oracle."""

from __future__ import annotations

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import KernelError, LawKind, Tier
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


def _has_world(registry: Registry, name: str) -> bool:
	try:
		registry.world(name)
	except KernelError:
		return False
	return True


def register(registry: Registry) -> None:
	description = "the complete profit query equals the ERPNext Oracle under identical filters"
	registry.law(
		"erpnext.complete_query_differential",
		LawKind.DIFFERENTIAL,
		world="erpnext.model",
		required_classes=_REQUIRED_CLASSES,
		live=True,
		description=description,
	)(complete_query_differential)
	# The live variant exists only where the pack registered a bench world (a
	# configured KHITMEE_VERIFY_BENCH_SITE). Offline runs therefore do not require
	# it, and the assurance report lists it as unverified there; the live lane
	# runs with the bench configured, where the law is required.
	if not _has_world(registry, "erpnext.bench"):
		return
	registry.law(
		"erpnext.complete_query_differential.live",
		LawKind.DIFFERENTIAL,
		world="erpnext.bench",
		required_classes=_REQUIRED_CLASSES,
		tiers={Tier.PR, Tier.NIGHTLY},
		needs_bench=True,
		live=True,
		description=description,
	)(complete_query_differential)
