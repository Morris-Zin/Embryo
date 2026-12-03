"""Pinned reference captures exercised through the cross-renderer visual law."""

from __future__ import annotations

from dataclasses import replace
from functools import partial
from pathlib import Path

from verify.packs.desktop.protocol import CapturePair, CaptureRequest, CapturedScreen, DeskRoute, format_route
from verify.packs.desktop.visual import REFERENCE_MUTATIONS

CAPTURES = Path(__file__).resolve().parent / "calibration" / "reference_crops"


class ReferenceCaptureWorld:
	visual_reference_request = CaptureRequest(DeskRoute("list", doctype="Sales Invoice"), 1366, 768, "light")

	def __init__(self, mutation: str = "equivalent"):
		self.mutation = mutation

	def reset(self) -> None:
		pass

	def snapshot(self) -> dict[str, str]:
		return {"reference_variant": self.mutation}

	def visual_capture_pair(self, request: CaptureRequest) -> CapturePair:
		web = CapturedScreen(
			format_route(request.route), request.width, request.height, request.theme, str(CAPTURES / f"{self.mutation}-edge.png"),
			"Sales Invoice", (), (), (),
		)
		return CapturePair(web=web, native=replace(web, screenshot_path=str(CAPTURES / "slint.png")))


def register_reference_worlds(registry) -> None:
	for mutation in REFERENCE_MUTATIONS:
		registry.register_world(f"desktop.reference.{mutation}", partial(ReferenceCaptureWorld, mutation))
