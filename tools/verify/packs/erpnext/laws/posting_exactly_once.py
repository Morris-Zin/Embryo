"""A recoverable background sale commits once across retries and ambiguous outcomes."""

from __future__ import annotations

from collections import Counter

from hypothesis import strategies as st

from verify.kernel.context import LawContext
from verify.kernel.model import LawKind
from verify.kernel.registry import Registry
from verify.packs.erpnext.world_posting import CLAIM_SECONDS, PostingWorld, UnfencedClaimWorld

LAW_ID = "erpnext.posting_exactly_once"
_COVERAGE = {"precommit_crash", "ambiguous_commit", "transient_retry", "stale_claim", "duplicate_delivery"}


@st.composite
def _schedules(draw):
	return {
		"keys": draw(st.lists(st.integers(1, 20), min_size=2, max_size=5, unique=True)),
		"faults": draw(st.permutations(("crash", "retry"))),
		"stale_actions": draw(st.permutations(("post", "retry"))),
		"duplicate_count": draw(st.integers(1, 4)),
		"recovery_delay": draw(st.integers(0, 20)),
	}


def _claim(ctx, key, hint):
	claim = ctx.world.deliver(hint)
	ctx.check(claim is not None, f"accepted sale {key} never got a claim")
	ctx.check_equal(claim.key, key, "delivery must claim the durable head even when the wake hint differs")
	return claim


def _retry_first_sale(ctx, key, hint, claim, schedule):
	world = ctx.world
	for attempt, fault in enumerate(schedule["faults"], start=1):
		if fault == "crash":
			before = world.snapshot()
			ctx.check_equal(world.post(claim, crash="before_commit"), None, "the crashed worker received no receipt")
			ctx.check_equal(world.snapshot(), before, "a pre-commit crash changed durable state")
			wait = CLAIM_SECONDS
			ctx.cover("precommit_crash")
		else:
			world.retry(claim)
			wait = 2 ** attempt
			ctx.cover("transient_retry")
		world.advance(wait - 1)
		for _ in range(schedule["duplicate_count"]):
			ctx.check_equal(world.deliver(hint), None, "duplicate delivery bypassed the lease or retry backoff")
		world.advance(1 + schedule["recovery_delay"])
		retired, claim = claim, _claim(ctx, key, hint)
		for action in schedule["stale_actions"]:
			before = world.snapshot()
			if action == "post":
				world.post(retired)
			else:
				world.retry(retired)
			ctx.check_equal(world.snapshot(), before, f"stale claim modified durable state via {action}")
		ctx.cover("stale_claim")
	return claim


def posting_exactly_once(ctx: LawContext) -> None:
	world = ctx.world
	schedule = ctx.draw(_schedules())
	keys = [f"SALE-{key}" for key in schedule["keys"]]
	for key in keys:
		ctx.check_equal(world.accept(key), "pending", "valid sale must be accepted durably")

	first, last = keys[0], keys[-1]
	for key in keys:
		claim = _claim(ctx, key, last)
		if key == first:
			claim = _retry_first_sale(ctx, key, last, claim, schedule)
			ctx.check_equal(world.post(claim, crash="after_commit"), None, "commit response should be lost")
			ctx.cover("ambiguous_commit")
		else:
			ctx.check(world.post(claim) is not None, "healthy attempt must return a receipt")
		ctx.check_equal(world.accept(key), "posted", "retry of the same acceptance must resolve as posted")
		before = world.snapshot()
		world.post(claim)
		world.retry(claim)
		ctx.check_equal(world.snapshot(), before, "redelivery of a committed attempt changed durable state")

	for _ in range(schedule["duplicate_count"]):
		ctx.check_equal(world.deliver(first), None, "a duplicate wake re-claimed a posted sale")
	ctx.check_equal(Counter(key for key, _ in world.invoices), Counter(keys), "accepted sales were lost or duplicated")
	ctx.check_equal(world.bindings, dict(world.invoices), "durable bindings must reference the committed invoices")
	ctx.cover("duplicate_delivery")


def register(registry: Registry) -> None:
	registry.register_world("erpnext.posting.model", PostingWorld)
	registry.register_world("erpnext.posting.unfenced_claim", UnfencedClaimWorld)
	registry.law(
		LAW_ID,
		LawKind.INVARIANT,
		world="erpnext.posting.model",
		required_classes=_COVERAGE,
		description="model checks one commit per recoverable background sale and rejects superseded workers",
	)(posting_exactly_once)
