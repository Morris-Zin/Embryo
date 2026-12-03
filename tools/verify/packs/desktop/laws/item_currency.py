"""Compare item currency cells on the seeded USD Sales Invoice return."""

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop.protocol import (
	CapturePair,
	CaptureRequest,
	DeskRoute,
	format_route,
)
from verify.packs.desktop.worlds import LiveDesktopPairWorld


class ItemCurrencyWorld(LiveDesktopPairWorld):
	"""Reuse the live capture driver with the Items currency projection."""

	def __init__(self):
		super().__init__()
		self._item_captures: dict[CaptureRequest, CapturePair] = {}

	def _run_oracle(self, command, output, phase, timeout, *, scheduled_launch=False):
		return super()._run_oracle(
			[*command, "--item-currency"], output, phase, timeout, scheduled_launch=scheduled_launch,
		)

	def item_currency_capture_pair(self, request: CaptureRequest) -> CapturePair:
		if request not in self._item_captures:
			self._item_captures[request] = self.capture_pair(request, data_parity=True)
		return self._item_captures[request]


def item_currency_parity(ctx: LawContext) -> None:
	route = DeskRoute("form", doctype="Sales Invoice", name="ACC-SINV-RET-2026-06459")
	width, height = ctx.draw(st.sampled_from(((1600, 1000), (1920, 1080))))
	pair = ctx.world.item_currency_capture_pair(CaptureRequest(route, width, height, "light"))
	expected_route = format_route(route)
	ctx.check_equal(pair.web.route, expected_route, "web oracle did not open the return invoice")
	ctx.check_equal(pair.native.route, expected_route, "native app did not open the return invoice")
	web_values = tuple(" ".join(value.split()) for value in pair.web.values if value.strip())
	native_values = tuple(" ".join(value.split()) for value in pair.native.values if value.strip())
	ctx.check_equal(len(web_values), 2, "web oracle did not expose both Items grid currency cells")
	ctx.check_equal(
		native_values, web_values,
		f"Items grid row 1 differs: native={native_values!r}, Desk={web_values!r}",
	)


def register(registry: Registry) -> None:
	registry.register_world("desktop.item_currency", ItemCurrencyWorld)
	registry.law(
		"desktop.data_parity.item_currency",
		LawKind.DIFFERENTIAL,
		world="desktop.item_currency",
		tiers={Tier.PR, Tier.NIGHTLY},
		needs_bench=True,
		live=True,
		description="Sales Invoice Items grid Rate and Amount use the same currency as web Desk",
	)(item_currency_parity)
