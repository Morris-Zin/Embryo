# ADR 0023 — Fast-path Bin-first stock locking

Status: Deferred

## Context

The wave-5 200-voucher/min decomposition in `docs/verification/edge-wave5-ceiling-200-bottleneck.json` separated Python write admission from ADR-0003 lock modes. One Python stock-write permit was the only existing arm with zero dropped iterations and passing cashier/search gates, but it still accumulated 213.3 ms of InnoDB row-lock waiting per wall second. In that arm, 34 of 69 sampled lock waits were Edge Item-lock requests behind Python writers and 45 of 69 involved Edge Item locks at all. The dominant object was `tabItem` row `KM-00001`.

Python purchase documents write `last_purchase_rate` and therefore hold exclusive Item rows through long native transactions. That native write does not mutate the Item certification fields read by the Rust sale/transfer fast path (`is_stock_item`, serial/batch/negative-stock flags, valuation method, sales/fixed-asset flags, or description/master data). ADR-0003 deliberately chose conservative upfront Item locks, but the measured cost of that choice is now the largest residual cross-engine wait family.

## Decision

Add a default-off Rust fast-path mode controlled by `KHITMEE_EDGE_FASTPATH_BIN_FIRST` or site configuration `khitmee_edge_fastpath_bin_first`.

When enabled, RTT #1 for native sales and transfers:

1. reserves the idempotency key first, unchanged;
2. acquires existing `tabBin` rows exclusively in canonical `(item_code, warehouse)` order;
3. only after those Bin locks reads Item metadata without `FOR UPDATE` or `LOCK IN SHARE MODE`;
4. captures the posting clock, isolation, settings, warehouse and remaining guard data unchanged.

The mode changes Rust lock acquisition only. Python Oracle hooks, purchase writes, fallback writes, response bytes, idempotency keys, validation inputs, document contents and rollback behavior are unchanged. Legacy and ADR-0003 Python behavior remain selectable through the existing stock-lock protocol setting.

The default is off. The wave-5 candidate measurement enables it together with the evidence-selected one-permit Python stock-write admission lane.

## Correctness envelope

The Rust fast path never writes `tabItem`. It also fail-closes to Python when a required Bin or master row is missing; it does not create a missing Bin. Consequently it does not need an upfront Item lock either to serialize Bin creation or to protect an Item write of its own.

Bin-first acquisition cannot invert an Item-before-Bin cycle because this participant never subsequently waits on Item. If Python holds an Item and waits for a Bin held by Rust, Rust either completes and releases the Bin or rolls back; it cannot wait for that Python Item. If the Bin is absent, Rust validates absence and falls back without posting.

The first consistent read in the fast-path posting transaction must not precede coordinate exclusion. Bin locking reads are current reads and do not establish the REPEATABLE-READ consistent-read snapshot. In Bin-first mode, the nonlocking Item read is the first intentional consistent read and occurs only after the required existing Bin rows are locked. Later consistent reads of prior SLE and guard data therefore cannot use a snapshot from before those Bin locks. This preserves the visibility rule for the certified cooperative-writer envelope.

Item metadata is read as one consistent snapshot. Concurrent Item-master edits remain outside the stable-master qualification envelope, as they are for the Oracle comparison harness. Python purchase `last_purchase_rate` writes may lock the same row but do not change any field consumed by fast-path validation; a nonlocking read is therefore sufficient and avoids the measured artificial convoy.

## Consequences and limits

- FALSIFIED PREMISE: this ADR originally claimed same-pair stock writers still serialize on the Bin row. Wave-5 repetition evidence disproves it: Python serializes same-pair chain computation through a `FOR UPDATE` current read of the previous Stock Ledger Entry row (`get_previous_sle_of_current_voucher`), acquires Bin locks incrementally per item late in multi-second transactions, and the Rust fast path never participates in the previous-SLE row lock. There is no single mutual-exclusion object shared by Python and Rust during the chain-state critical section, so `bin_sle_qty_drift` disorder is a real cross-engine interleaving, not a transient artifact.
- Sales-series allocation is unchanged. Independent invoice numbering remains outside exact parity for this decision.
- Concurrent inserts into Stock Ledger Entry indexes can still wait. This mode targets the measured Item-lock family, not every residual lock.
- Nonparticipating writers remain outside the certified envelope. Any missing Bin, tracked/exceptional stock case, unsupported master state or visibility doubt must continue to fail closed before any committed fast-path voucher write.
- The flag is not a general relaxation of ADR-0003 for Python. Python can create missing Bins and can write Item rows, so its conservative planner is unchanged.

## Validation required

Before acceptance:

1. unit assertions must prove the normal mode remains Item-before-Bin while Bin-first mode emits Bin `FOR UPDATE` reads before a nonlocking Item metadata read;
2. `cargo test --locked --release --workspace` and offline fast-check must pass;
3. rollback voucher parity and live voucher parity must pass with zero persisted writes to shared databases;
4. paired ABBA measurement at 200 vouchers/min must compare the best existing one-permit admission arm against the same arm plus Bin-first mode, with zero dropped, rejected, duplicate or unresolved vouchers in candidate repetitions;
5. the receipt must report lock waits, fallback counts, sale/search latency, admission queue behavior, CPU, memory, restarts and the residual series/SLE limit.

## Wave-5 repetition outcome (2026-12-13)

The pre-stated adoption rule required at least 3 of 4 candidate repetitions to pass every primary gate at 200 vouchers/min and at least 3 of 4 baseline repetitions to fail. Measured across two paired C,B,B,C blocks (`docs/verification/edge-wave5-ceiling-200.json`):

- candidate: 1 of 4 pass (drops 4/0/3/17; one repetition also produced 2 unresolved vouchers); baseline: 0 of 4 pass. The adoption leg fails decisively.
- material improvement is real: row-lock wait time -60.4%, sale10 p95 -57.7%, search p95 -80.2%, fallback proxy volume -69.7% against the paired baseline.
- a diagnostic extra arm (bin-first plus retry of exact `bin_sle_qty_drift` fallbacks, commit f6b5d8c6) passed once, but all five residual fallbacks were drift that survived up to four retries, and rollback counters are indistinguishable from the non-retry candidate; the pass is consistent with mild-run variance, not retry efficacy. Only Python fallback processing heals a drifted pair, so immediate Rust retry cannot repair persistent disorder.
- end-state chain audits (1.28M SLE rows, 88k Bin rows, server-side window functions in `(posting_datetime, creation)` order) found zero chain breaks and zero Bin mismatches: transient in-run drift is healed by subsequent Python writes, but the certified-envelope premise is falsified regardless.

Decision: **Deferred**. The mode remains default-off and profile defaults are unchanged. Adoption is blocked on (a) a correctness-envelope redesign that participates in Python's actual serialization primitive (the previous-SLE row lock) or otherwise proves cross-engine chain-state exclusion, and (b) a fresh 4x4 repetition rule after that redesign. The measured bottleneck reduction means the direction retains value only as part of such a corrected design, not as proposed.
