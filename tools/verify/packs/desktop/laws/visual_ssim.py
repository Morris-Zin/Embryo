"""Native content-region rendering matches web Desk within calibrated SSIM noise."""

from __future__ import annotations

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies
from verify.packs.desktop.protocol import format_route, route_coverage_class
from verify.packs.desktop.visual import VisualCalibration, compare_images

ROUTE_CLASSES = frozenset(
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
SIZE_CLASSES = frozenset({"size:1366x768", "size:1920x1080"})
THEME_CLASSES = frozenset({"theme:light", "theme:dark"})
REQUIRED_CLASSES = ROUTE_CLASSES | SIZE_CLASSES | THEME_CLASSES


def _threshold(ctx: LawContext, route: str, width: int, height: int, theme: str) -> float:
	# Offline fixture worlds may carry their own deterministic calibration. Live worlds
	# deliberately do not: they must use the committed web-vs-web noise-floor evidence.
	override = getattr(ctx.world, "visual_threshold", None)
	if callable(override):
		return float(override(route, width, height, theme))
	calibration = VisualCalibration.load()
	return calibration.threshold(route, width, height, theme)


def visual_ssim(ctx: LawContext) -> None:
	request = ctx.draw(strategies.capture_cases())
	pair = ctx.world.capture_pair(request)
	expected_route = format_route(request.route)
	ctx.check_equal(pair.web.route, expected_route, "web oracle did not capture the requested route")
	ctx.check_equal(pair.native.route, expected_route, "native app did not capture the requested route")
	ctx.cover(route_coverage_class(request.route))
	ctx.cover(f"size:{request.width}x{request.height}")
	ctx.cover(f"theme:{request.theme}")

	threshold = _threshold(ctx, expected_route, request.width, request.height, request.theme)
	calibration = VisualCalibration.load() if not callable(getattr(ctx.world, "visual_threshold", None)) else None
	blur_sigma = calibration.blur_sigma if calibration is not None else 1.5
	comparison = compare_images(
		pair.web.screenshot_path,
		pair.native.screenshot_path,
		reference_region=pair.web.content_region,
		native_region=pair.native.content_region,
		blur_sigma=blur_sigma,
	)
	detail = (
		f"mean SSIM {comparison.mean_ssim:.6f} < calibrated threshold {threshold:.6f} "
		f"for {expected_route} {request.width}x{request.height} {request.theme}; "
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
