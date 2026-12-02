"""Native content-region rendering matches web Desk within calibrated SSIM noise."""

from __future__ import annotations

import subprocess
from pathlib import Path
from urllib.parse import quote

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies
from verify.packs.desktop.protocol import CaptureRequest, format_route, parse_route
from verify.packs.desktop.visual import VisualCalibration, compare_images

COVERAGE_CLASSES = {
	"home": "visual:shell",
	"page": "visual:shell",
	"list": "visual:list",
	"new": "visual:list",
	"view": "visual:list",
	"form": "visual:form",
	"report": "visual:report",
	"print": "visual:report",
}
REQUIRED_CLASSES = frozenset({
	"visual:shell", "visual:list", "visual:form", "visual:report", "visual:tree",
	"size:1366x768", "size:1920x1080", "theme:light", "theme:dark",
})


def _threshold(ctx: LawContext, route: str, width: int, height: int, theme: str) -> float:
	# Offline fixture worlds may carry their own deterministic calibration. Live worlds
	# deliberately do not: they must use the committed web-vs-web noise-floor evidence.
	override = getattr(ctx.world, "visual_threshold", None)
	if callable(override):
		return float(override(route, width, height, theme))
	calibration = VisualCalibration.load()
	return calibration.threshold(route, width, height, theme)


def visual_ssim(ctx: LawContext) -> None:
	if callable(getattr(ctx.world, "visual_threshold", None)):
		_check_capture(ctx, ctx.draw(strategies.capture_cases()))
		return
	ctx.draw(st.just("calibrated-desk-matrix"))
	calibration = VisualCalibration.load()
	latest = calibration.latest_invoice
	ctx.check(bool(latest), "visual calibration has no measured Sales Invoice document")
	routes = (
		"/app/home", "/app/sales-invoice", f"/app/sales-invoice/{quote(latest, safe='')}",
		"/app/query-report/General%20Ledger", "/app/account/view/tree",
	)
	mismatches = []
	capture_errors = []
	for route in routes:
		for width, height in strategies.SIZES:
			for theme in strategies.THEMES:
				request = CaptureRequest(parse_route(route, strategies.DEFAULT_UNIVERSE), width, height, theme)
				try:
					_check_capture(ctx, request, calibration=calibration)
				except AssertionError as exc:
					mismatches.append(str(exc))
				except (RuntimeError, subprocess.TimeoutExpired) as exc:
					capture_errors.append(f"{route} {width}x{height} {theme}: {exc}")
	if capture_errors:
		raise RuntimeError("\n".join([*capture_errors, *mismatches]))
	ctx.check(not mismatches, "\n".join(mismatches))


def _check_capture(ctx: LawContext, request: CaptureRequest, *, calibration: VisualCalibration | None = None) -> None:
	expected_route = format_route(request.route)
	threshold = (calibration.threshold(expected_route, request.width, request.height, request.theme)
		if calibration else _threshold(ctx, expected_route, request.width, request.height, request.theme))
	capture = ctx.world.visual_capture_pair if calibration is not None else ctx.world.capture_pair
	pair = capture(request)
	ctx.check_equal(pair.web.route, expected_route, "web oracle did not capture the requested route")
	ctx.check_equal(pair.native.route, expected_route, "native app did not capture the requested route")
	ctx.cover(COVERAGE_CLASSES[request.route.kind])
	if request.route.view == "tree":
		ctx.cover("visual:tree")
	ctx.cover(f"size:{request.width}x{request.height}")
	ctx.cover(f"theme:{request.theme}")

	blur_sigma = calibration.blur_sigma if calibration is not None else 1.5
	comparison = compare_images(
		pair.web.screenshot_path,
		pair.native.screenshot_path,
		reference_region=pair.web.content_region,
		native_region=pair.native.content_region,
		blur_sigma=blur_sigma,
		evidence_dir=Path(pair.native.screenshot_path).parent / "comparison" if calibration else None,
	)
	detail = (
		f"mean SSIM {comparison.mean_ssim:.6f} < calibrated threshold {threshold:.6f} "
		f"for {expected_route} {request.width}x{request.height} {request.theme}; "
		f"exact changed pixels={comparison.failed_pixel_ratio:.6f}; "
		f"regions: {', '.join(comparison.failing_regions) or 'none reported'}"
	)
	ctx.check(comparison.mean_ssim >= threshold, detail)


def register(registry: Registry) -> None:
	registry.law(
		"desktop.visual_ssim",
		LawKind.DIFFERENTIAL,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=REQUIRED_CLASSES,
		needs_bench=True,
		live=True,
		description="native content-region screenshots meet per-route blurred SSIM thresholds calibrated from web-vs-web noise",
	)(visual_ssim)
