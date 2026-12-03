"""Visible list/form/report values in the native app equal the web Desk oracle."""

from __future__ import annotations

import re

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies
from verify.packs.desktop.protocol import CaptureRequest, DeskRoute, format_route, route_coverage_class

REQUIRED_CLASSES = frozenset({"route:list", "route:form", "route:report"})
_WHITESPACE = re.compile(r"\s+")


def _canonical(values: tuple[str, ...]) -> tuple[str, ...]:
	return tuple(_WHITESPACE.sub(" ", value).strip() for value in values if _WHITESPACE.sub(" ", value).strip())


def data_parity(ctx: LawContext) -> None:
	invoice = getattr(ctx.world, "data_invoice", lambda: strategies.DOCUMENT_NAMES[0])()
	request = ctx.draw(strategies.data_capture_cases(invoice))
	capture = getattr(ctx.world, "data_capture_pair", ctx.world.capture_pair)
	pair = capture(request)
	expected_route = format_route(request.route)
	ctx.check_equal(pair.web.route, expected_route, "web oracle did not capture the requested route")
	ctx.check_equal(pair.native.route, expected_route, "native app did not capture the requested route")
	ctx.cover(route_coverage_class(request.route))
	web_values = _canonical(pair.web.values)
	native_values = _canonical(pair.native.values)
	ctx.check(bool(web_values), f"web oracle exposed no visible data values for {expected_route}")
	ctx.check_equal(
		native_values,
		web_values,
		f"visible values differ for {expected_route}: native={native_values!r} web={web_values!r}",
	)


def item_currency_parity(ctx: LawContext) -> None:
	route = DeskRoute("form", doctype="Sales Invoice", name="ACC-SINV-RET-2026-06459")
	width, height = ctx.draw(st.sampled_from(((1600, 1000), (1920, 1080))))
	pair = ctx.world.item_currency_capture_pair(CaptureRequest(route, width, height, "light"))
	expected_route = format_route(route)
	ctx.check_equal(pair.web.route, expected_route, "web oracle did not open the return invoice")
	ctx.check_equal(pair.native.route, expected_route, "native app did not open the return invoice")
	web_values = _canonical(pair.web.values)
	ctx.check_equal(len(web_values), 2, "web oracle did not expose both Items grid currency cells")
	ctx.check_equal(
		_canonical(pair.native.values), web_values,
		"Items grid row 1 Rate and Amount must match the rendered Desk currency values",
	)


def register(registry: Registry) -> None:
	registry.law(
		"desktop.data_parity",
		LawKind.DIFFERENTIAL,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=REQUIRED_CLASSES,
		needs_bench=True,
		live=True,
		description="visible list, form and report values equal web Desk rendered values for the same route",
	)(data_parity)
	registry.law(
		"desktop.data_parity.item_currency",
		LawKind.DIFFERENTIAL,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		needs_bench=True,
		live=True,
		description="Sales Invoice Items grid Rate and Amount use the same currency as web Desk",
	)(item_currency_parity)
