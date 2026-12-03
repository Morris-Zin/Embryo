"""Pinned reference captures exercised through the cross-renderer visual law."""

from __future__ import annotations

from dataclasses import replace
from pathlib import Path

from verify.packs.desktop.protocol import CapturePair, CaptureRequest, CapturedScreen, DeskRoute, format_route


CAPTURES = Path(__file__).resolve().parent / "calibration" / "reference_crops"


class ReferenceCaptureWorld:
	mutation = "equivalent"
	visual_reference_request = CaptureRequest(DeskRoute("list", doctype="Sales Invoice"), 1366, 768, "light")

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


class ShiftedReferenceWorld(ReferenceCaptureWorld):
	mutation = "shift-4px"


class WrongColourReferenceWorld(ReferenceCaptureWorld):
	mutation = "wrong-colour"


class MissingElementReferenceWorld(ReferenceCaptureWorld):
	mutation = "missing-element"


class TruncatedTextReferenceWorld(ReferenceCaptureWorld):
	mutation = "truncated-text"


class SwappedColumnsReferenceWorld(ReferenceCaptureWorld):
	mutation = "swapped-columns"


REFERENCE_WORLDS = (
	ShiftedReferenceWorld, WrongColourReferenceWorld, MissingElementReferenceWorld,
	TruncatedTextReferenceWorld, SwappedColumnsReferenceWorld,
)


def register_reference_worlds(registry) -> None:
	for world in REFERENCE_WORLDS:
		registry.register_world(f"desktop.reference.{world.mutation}", world)
