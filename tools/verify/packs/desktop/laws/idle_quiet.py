"""The native app is quiet when idle: no repaints, negligible CPU, no unexpected network."""

from __future__ import annotations

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry
from verify.packs.desktop.laws.perf_budget import required_metric

REQUIRED_CLASSES = frozenset({"idle:cpu", "idle:repaint", "idle:network", "idle:memory"})
MIB = 1024 * 1024
_ALLOWED_NETWORK = frozenset({"notification-poll"})


def idle_quiet(ctx: LawContext) -> None:
	seconds = ctx.draw(st.sampled_from((60,)))
	probe = ctx.world.idle_probe(seconds)
	ctx.check("error" not in probe, probe.get("error", ""))
	ctx.check(probe.get("seconds") == 60, "idle observation did not cover 60 seconds")
	native, web = probe["native"], probe["web"]
	cpu = required_metric(ctx, native, "cpu_percent")
	web_cpu = required_metric(ctx, web, "cpu_percent")
	ctx.check(cpu <= min(0.2, web_cpu * 0.2), f"idle CPU percent native={cpu:.4f} Edge={web_cpu:.4f}")
	ctx.cover("idle:cpu")
	memory = required_metric(ctx, native, "memory_bytes")
	web_memory = required_metric(ctx, web, "memory_bytes")
	ctx.check(memory <= min(90 * MIB, web_memory * 0.25), f"idle private bytes native={memory} Edge={web_memory}")
	ctx.cover("idle:memory")
	ctx.check(native.get("endpoint_frames_differ") is not True, "native idle endpoint frames differ")
	repaints = required_metric(ctx, native, "repaints")
	ctx.check(repaints == 0, f"native idle renderer observed {repaints} frame samples with rendering")
	ctx.cover("idle:repaint")
	requests = native.get("network_requests")
	ctx.check(isinstance(requests, (tuple, list)) and all(isinstance(item, str) for item in requests),
		"missing native idle request telemetry")
	unexpected = set(requests) - _ALLOWED_NETWORK
	ctx.check(not unexpected, f"unexpected idle network requests: {sorted(unexpected)}")
	ctx.cover("idle:network")


def register(registry: Registry) -> None:
	registry.law(
		"desktop.idle_quiet",
		LawKind.INVARIANT,
		world="desktop.live",
		tiers={Tier.PR, Tier.NIGHTLY},
		required_classes=REQUIRED_CLASSES,
		needs_bench=True,
		live=True,
		description="60s idle has no repaints, CPU within budget and no network except notification polling",
	)(idle_quiet)
