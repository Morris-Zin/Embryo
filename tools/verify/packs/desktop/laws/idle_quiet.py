"""The native app is quiet when idle: no repaints, negligible CPU, no unexpected network."""

from __future__ import annotations

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind, Tier
from verify.kernel.registry import Registry

REQUIRED_CLASSES = frozenset({"idle:cpu", "idle:repaint", "idle:network", "idle:memory"})
MIB = 1024 * 1024
_ALLOWED_NETWORK = frozenset({"notification-poll"})


def idle_quiet(ctx: LawContext) -> None:
	seconds = ctx.draw(st.sampled_from((60,)))
	probe = ctx.world.idle_probe(seconds)
	try:
		native = probe["native"]
		web = probe["web"]
		cpu = float(native["cpu_percent"])
		repaints = int(native["repaints"])
		memory = int(native["memory_bytes"])
		network = frozenset(str(item) for item in native.get("network_requests", ()))
		web_cpu = float(web["cpu_percent"])
	except (KeyError, TypeError, ValueError) as exc:
		raise RuntimeError(f"idle probe is missing required measurements: {exc}") from exc
	ctx.check(cpu <= 0.2, f"native idle CPU {cpu}% exceeds 0.2% of one core")
	ctx.check(cpu <= web_cpu * 0.2, f"native idle CPU {cpu}% is not <= 0.2x web {web_cpu}%")
	ctx.cover("idle:cpu")
	ctx.check(repaints == 0, f"native idle probe observed {repaints} repaints")
	ctx.cover("idle:repaint")
	ctx.check(network <= _ALLOWED_NETWORK, f"unexpected idle network requests: {sorted(network - _ALLOWED_NETWORK)}")
	ctx.cover("idle:network")
	ctx.check(memory <= 90 * MIB, f"native idle memory {memory} exceeds 90MiB")
	ctx.cover("idle:memory")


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
