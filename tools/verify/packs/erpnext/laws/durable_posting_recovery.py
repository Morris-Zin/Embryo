"""The scheduler rediscovers accepted sales from durable state after wake loss."""

from __future__ import annotations

from collections import Counter

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext.world_posting import CLAIM_SECONDS, SkipsStaleClaimsWorld

LAW_ID = "erpnext.durable_posting_recovery"
_COVERAGE = {"stale_claim", "worker_died_before_claim", "queue_flush", "enqueue_unavailable", "scheduler_restart"}


@st.composite
def _outages(draw):
	return {
		"keys": draw(st.lists(st.integers(1, 20), min_size=6, max_size=9, unique=True)),
		"scheduler_downtime": draw(st.integers(0, 2 * CLAIM_SECONDS)),
		"redis_restores_first": draw(st.booleans()),
	}


def _lose_wakes(ctx, claimed, dequeued, flushed, unwoken):
	world = ctx.world
	world.accept(claimed)
	claim = world.deliver(world.take_wake())
	ctx.check(claim is not None and claim.key == claimed, "test worker must leave a durable claim")
	ctx.cover("stale_claim")

	world.accept(dequeued)
	ctx.check_equal(world.take_wake(), dequeued, "worker must dequeue a signal before dying")
	ctx.cover("worker_died_before_claim")
	world.accept(flushed)
	world.set_queue_online(False)
	ctx.check_equal(world.take_wake(), None, "Redis loss must discard queued signals")
	ctx.cover("queue_flush")

	for key in unwoken:
		ctx.check_equal(world.accept(key), "pending", "acceptance must survive unavailable Redis")
	ctx.check_equal(world.take_wake(), None, "acceptance during Redis loss has no signal")
	ctx.cover("enqueue_unavailable")


def _restore_recovery(ctx, outage):
	world = ctx.world
	world.scheduler_online = False
	world.advance(CLAIM_SECONDS - 1)
	if outage["redis_restores_first"]:
		world.set_queue_online(True)
		world.scheduler_tick()
		ctx.check_equal(world.take_wake(), None, "Redis restoration alone must leave no wake-ups to consume")
	else:
		world.scheduler_online = True
		world.scheduler_tick()
		ctx.check_equal(world.take_wake(), None, "scheduler restoration alone cannot enqueue while Redis is down")
	world.advance(1 + outage["scheduler_downtime"])
	world.scheduler_tick()
	ctx.check_equal(world.take_wake(), None, "a single restored service must leave the lost signal unrecovered")
	world.set_queue_online(True)
	world.scheduler_online = True
	ctx.cover("scheduler_restart")


def durable_posting_recovery(ctx: LawContext) -> None:
	world = ctx.world
	outage = ctx.draw(_outages())
	posted, unknown, claimed, dequeued, flushed, *unwoken = (f"SALE-{key}" for key in outage["keys"])
	world.accept(posted)
	claim = world.deliver(world.take_wake())
	ctx.check(claim is not None and claim.key == posted, "setup must claim the already posted sale")
	ctx.check(world.post(claim) is not None, "setup must commit the already posted sale")
	prior_invoices = tuple(world.invoices)
	expected = [claimed, dequeued, flushed, *unwoken]
	_lose_wakes(ctx, claimed, dequeued, flushed, unwoken)
	_restore_recovery(ctx, outage)
	ctx.check_equal(tuple(world.invoices), prior_invoices, "invoices changed during the outage")

	# Each periodic tick can make one durable head available to a healthy worker.
	for _ in expected:
		world.scheduler_tick()
		hint = world.take_wake()
		ctx.check(hint is not None, "dispatcher failed to rediscover an accepted sale after signal loss")
		claim = world.deliver(hint)
		ctx.check(claim is not None, "recovery delivered a signal with no claimable sale")
		ctx.check(world.post(claim) is not None, "recovered valid sale failed to commit")

	world.scheduler_tick()
	ctx.check_equal(world.take_wake(), None, "dispatcher attempted to requeue a posted sale")
	ctx.check_equal(world.deliver(posted), None, "a duplicate wake must not re-claim a posted sale")
	ctx.check_equal(world.deliver(unknown), None, "a wake with no acceptance must not create a sale")
	ctx.check_equal(tuple(world.invoices[: len(prior_invoices)]), prior_invoices, "recovery changed an existing invoice")
	recovered = world.invoices[len(prior_invoices) :]
	ctx.check_equal(Counter(key for key, _ in recovered), Counter(expected), "recovery lost or duplicated accepted sales")
	ctx.check_equal(world.bindings, dict(world.invoices), "recovery must preserve durable invoice bindings")


def register(registry: Registry) -> None:
	registry.register_world("erpnext.posting.skips_stale_claims", SkipsStaleClaimsWorld)
	registry.law(
		LAW_ID,
		LawKind.INVARIANT,
		world="erpnext.posting.model",
		required_classes=_COVERAGE,
		description="model checks the dispatcher recovers exactly the unposted accepted sales after wake loss",
	)(durable_posting_recovery)
