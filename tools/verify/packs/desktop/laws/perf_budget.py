"""Native performance beats the §3 absolute budgets and web ratios."""

from __future__ import annotations

import math

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry

REQUIRED_CLASSES = frozenset({"perf:startup", "perf:memory", "perf:route", "perf:input", "perf:leak"})
MIB = 1024 * 1024


def required_metric(ctx: LawContext, side, name: str) -> float:
	value = side.get(name)
	ctx.check(
		type(value) in (int, float) and math.isfinite(value) and value >= 0,
		f"missing or invalid {name} measurement",
	)
	return float(value)


def perf_budget(ctx: LawContext) -> None:
	ctx.draw(st.just("same-process-20-route-journey"))
	probe = ctx.world.perf_probe()
	ctx.check("error" not in probe, probe.get("error", ""))
	native, web = probe["native"], probe["web"]
	ctx.check("error" not in native and "error" not in web, f"native={native}; Edge={web}")

	memory = required_metric(ctx, native, "journey_memory_bytes")
	web_memory = required_metric(ctx, web, "journey_memory_bytes")
	ctx.check(memory <= min(140 * MIB, web_memory * 0.25), f"journey memory bytes native={memory} Edge={web_memory}")
	ctx.cover("perf:memory")
	growth = required_metric(ctx, native, "repeat_memory_bytes") - memory
	ctx.check(growth <= 5 * MIB, f"repeat journey memory grew by {growth} bytes")
	ctx.cover("perf:leak")
	cpu = required_metric(ctx, native, "journey_cpu_seconds")
	web_cpu = required_metric(ctx, web, "journey_cpu_seconds")
	ctx.check(cpu <= web_cpu * 0.25, f"journey CPU seconds native={cpu} Edge={web_cpu}")

	input_ms = required_metric(ctx, native, "input_latency_p95_ms")
	ctx.check(input_ms <= 16, f"native input latency p95 {input_ms}ms exceeds 16ms")
	ctx.cover("perf:input")
	route = required_metric(ctx, native, "route_change_ms")
	web_route = required_metric(ctx, web, "route_change_ms")
	ctx.check(route <= min(50, web_route * 0.25), f"route first paint p95 ms native={route} Edge={web_route}")
	network = required_metric(ctx, native, "network_data_visible_ms")
	web_network = required_metric(ctx, web, "network_data_visible_ms")
	server = required_metric(ctx, native, "server_ms")
	ctx.check(network <= min(server + 30, web_network * 0.5), f"uncached data p95 ms native={network} Edge={web_network} server={server}")
	ctx.cover("perf:route")

	startup = required_metric(ctx, native, "first_paint_ms")
	ctx.check(startup <= 400, f"native cold startup first paint {startup}ms exceeds 400ms")
	data = required_metric(ctx, native, "data_visible_ms")
	web_data = required_metric(ctx, web, "data_visible_ms")
	ctx.check(data <= min(1500, web_data * 0.5), f"cold Home data visible ms native={data} Edge={web_data}")
	ctx.cover("perf:startup")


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
