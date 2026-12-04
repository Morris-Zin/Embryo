"""Generated navigation journeys produce identical route, title and breadcrumb observations."""

from __future__ import annotations

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies

REQUIRED_CLASSES = frozenset(
	{"nav:sidebar", "nav:row", "nav:breadcrumb", "nav:back", "nav:forward", "nav:key", "nav:link"}
)


def _check_observation(ctx: LawContext, pair: dict, label: str) -> None:
	for field in ("route", "title", "breadcrumb", "selected"):
		ctx.check_equal(pair["native"][field], pair["web"][field], f"{label}: {field} differs")


def nav_differential(ctx: LawContext) -> None:
	sequence = ctx.draw(strategies.nav_sequences())
	probe = ctx.world.navigation_probe(sequence)
	ctx.check("initial" in probe, probe.get("error", "navigation probe omitted initial state"))
	_check_observation(ctx, probe["initial"], "initial navigation")
	for index, (action, pair) in enumerate(zip(sequence, probe["steps"], strict=False)):
		op = action["op"]
		_check_observation(ctx, pair, f"step {index} {op}")
		ctx.cover(f"nav:{op}")
	ctx.check("error" not in probe, probe.get("error", ""))
	ctx.check(len(probe["steps"]) == len(sequence), "navigation probe omitted one or more actions")


def register(registry: Registry) -> None:
	registry.law(
		"desktop.nav_differential",
		LawKind.DIFFERENTIAL,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=REQUIRED_CLASSES,
		needs_bench=True,
		live=True,
		description="short generated sidebar/row/breadcrumb/history/key journeys produce identical route, title and breadcrumb state",
	)(nav_differential)
