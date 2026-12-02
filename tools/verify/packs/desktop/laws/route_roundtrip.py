"""The Python Desk-route reference grammar round-trips generated canonical routes."""

from __future__ import annotations

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies
from verify.packs.desktop.protocol import format_route, parse_route, route_coverage_class

REQUIRED_CLASSES = frozenset(
	{
		"route:home",
		"route:list",
		"route:form",
		"route:new",
		"route:view_report",
		"route:view_kanban",
		"route:view_calendar",
		"route:view_dashboard",
		"route:view_tree",
		"route:report",
		"route:print",
		"route:page",
	}
)


def route_roundtrip(ctx: LawContext) -> None:
	cases = ctx.draw(strategies.route_case_batch())
	for universe, route in cases:
		path = format_route(route)
		parsed = parse_route(path, universe)
		ctx.check_equal(parsed, route, f"route did not round-trip through {path}")
		ctx.check_equal(format_route(parsed), path, f"formatted route is not stable for {path}")
		ctx.cover(route_coverage_class(route))


def register(registry: Registry) -> None:
	registry.law(
		"desktop.route_roundtrip",
		LawKind.INVARIANT,
		world="desktop.fake",
		required_classes=REQUIRED_CLASSES,
		description="parse(format(route)) == route for generated Desk /app routes using the Python reference grammar",
	)(route_roundtrip)
