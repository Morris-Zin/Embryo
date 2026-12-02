"""Generated navigation journeys produce identical route, title and breadcrumb observations."""

from __future__ import annotations

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies

REQUIRED_CLASSES = frozenset(
	{"nav:sidebar", "nav:row", "nav:breadcrumb", "nav:back", "nav:forward", "nav:key"}
)


def nav_differential(ctx: LawContext) -> None:
	sequence = ctx.draw(strategies.nav_sequences())
	capabilities = ctx.world.navigation_capabilities()
	if not capabilities:
		return
	web, native = ctx.world.observe_navigation_pair()
	ctx.check_equal(native.route, web.route, "initial navigation route differs")
	ctx.check_equal(native.title, web.title, "initial navigation title differs")
	ctx.check_equal(native.breadcrumb, web.breadcrumb, "initial navigation breadcrumb differs")
	for index, action in enumerate(sequence):
		op = str(action.get("op", ""))
		if op not in capabilities:
			# Deliberately omit coverage for unsupported automation. With required
			# coverage classes the kernel reports VACUOUS rather than a false pass.
			continue
		web, native = ctx.world.perform_navigation_pair(action)
		ctx.check_equal(native.route, web.route, f"step {index} {op}: route differs")
		ctx.check_equal(native.title, web.title, f"step {index} {op}: title differs")
		ctx.check_equal(native.breadcrumb, web.breadcrumb, f"step {index} {op}: breadcrumb differs")
		ctx.cover(f"nav:{op}")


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
