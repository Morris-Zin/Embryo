"""Native performance beats the §3 absolute budgets and web ratios."""

from __future__ import annotations

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop import strategies

REQUIRED_CLASSES = frozenset({"perf:startup", "perf:memory", "perf:route", "perf:input", "perf:leak"})
MIB = 1024 * 1024


def _required_timing(capture, name: str) -> float:
	value = capture.timing(name)
	if value is None:
		raise RuntimeError(f"capture is missing required timing {name}")
	return float(value)


def perf_budget(ctx: LawContext) -> None:
	request = ctx.draw(strategies.data_capture_cases())
	first = ctx.world.capture_pair(request)
	web = first.web
	native = first.native
	for name in ("first_paint_ms", "data_visible_ms", "route_change_ms", "input_latency_p95_ms"):
		_required_timing(native, name)
	ctx.check(native.timing("first_paint_ms") <= 400.0, f"native first paint {native.timing('first_paint_ms')}ms exceeds 400ms")
	ctx.cover("perf:startup")
	ctx.check(native.timing("data_visible_ms") <= 1500.0, "native data-visible time exceeds 1.5s")
	ctx.check(native.timing("route_change_ms") <= 50.0, "native cached route paint exceeds 50ms")
	ctx.check(native.timing("input_latency_p95_ms") <= 16.0, "native input latency p95 exceeds 16ms")
	ctx.cover("perf:input")
	ctx.check(native.timing("data_visible_ms") <= web.timing("data_visible_ms") * 0.5, "native data-visible time is not <= 0.5x web")
	ctx.check(native.timing("route_change_ms") <= web.timing("route_change_ms") * 0.25, "native route paint is not <= 0.25x web")
	ctx.cover("perf:route")
	if native.memory_bytes is None or web.memory_bytes is None:
		raise RuntimeError("capture is missing process memory measurements")
	ctx.check(native.memory_bytes <= 140 * MIB, f"native journey memory {native.memory_bytes} exceeds 140MiB")
	ctx.check(native.memory_bytes <= web.memory_bytes * 0.25, "native memory is not <= 0.25x web")
	ctx.cover("perf:memory")
	second = ctx.world.capture_pair(request)
	if second.native.memory_bytes is None:
		raise RuntimeError("second capture is missing process memory measurements")
	growth = second.native.memory_bytes - native.memory_bytes
	ctx.check(growth <= 5 * MIB, f"second identical journey grew native memory by {growth} bytes")
	ctx.cover("perf:leak")


def register(registry: Registry) -> None:
	registry.law(
		"desktop.perf_budget",
		LawKind.METAMORPHIC,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=REQUIRED_CLASSES,
		needs_bench=True,
		live=True,
		description="native app satisfies §3 absolute performance budgets, web ratios and second-journey leak bound",
	)(perf_budget)
