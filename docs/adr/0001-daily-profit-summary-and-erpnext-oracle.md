# Keep ERPNext as the profit oracle and replay exceptions

ERPNext's core profit calculation remains untouched because it is the permanent **ERPNext Oracle** for valuation, returns, permissions, precision, and report semantics. The **Daily Profit Summary** stores only clean-day **Clean Set A** invoice contributions and re-evaluates every **Replay Candidate (Set B)** as a whole invoice, instead of modifying core Gross Profit or storing naive additive cross-day deltas. This avoids false profit when linked returns, valuation reposts, precision boundaries, or request-dependent valuation make invoice contributions non-additive across days.

## Consequences

- Core ERPNext can be upgraded and compared without maintaining a forked Gross Profit implementation.
- Dirty or incomplete days cannot be treated as additive profit and must be rebuilt or evaluated live before they are trusted.

## Formal Verification

`tools/tla/specs/ProfitDayRebuild.tla` models the three-transaction dirty-day rebuild (`rebuild_claimed_day`):

- `MarkDirty`: invoice or repost trigger incrementing `dirty_generation` on a day.
- `Claim`: Tx 1 claiming a dirty day with a fresh `claim_token` lease.
- `TakeSnapshot`: Tx 2 `REPEATABLE READ` snapshot observing `dirtyGen`.
- `ExpireClaim`: claim lease expiration before Tx 3 commits, enabling re-claim.
- `Publish`: Tx 3 `FOR UPDATE` conditional CAS verifying `claim_token` and marking the day `clean` only when `dirty_generation` matches the snapshotted generation.
- `AbortStale`: worker aborting when its claim token or lease is superseded.
