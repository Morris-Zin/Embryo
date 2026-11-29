# ADR 0006 — Admit a third voucher write experimentally and preserve synchronous stock posting

**Status.** Accepted for experiments; the owner approved the conditional 200-line amendment on 2026-11-29. The current implementation fails the 200-line confirmation target. This design approves the admission change for a controlled experiment only. Production adoption depends on the whole-system measurements below. **Changing the 200-line latency target requires owner approval.**

Decision author: GPT-6.2 Astra (architecture routing). Coordinator: Claude Opus 5.5.

## Context

The seasonal workload offers 100 or 125 mixed vouchers/min for one hour on 2 vCPU and 2 GiB. It runs alongside cashier searches, managers and a full-year export.

- **Mix:** sales are 80% of vouchers. Of those sales, 75% have 10 lines, 20% have 50 and 5% have 200.
- **Budget:** confirmation p95 ≤ 1.5 s **in every basket class**. Confirmation means the cashier has received the receipt for a committed voucher.

With Legacy locks and transactional numbering, commit `6885400` produced these isolated results after warm-up, with eight confirmations per class:

| Lines | HTTP median | Cashier CPU per sale | DB CPU per sale |
|---:|---:|---:|---:|
| 10 | 0.220 s | 0.156 s | 0.049 s |
| 50 | 0.705 s | 0.491 s | 0.154 s |
| 200 | 2.493 s | 1.789 s | 0.563 s |

Every isolated 200-line observation exceeded 2.38 s.
- Reaching 1.5 s requires removing at least 0.99 s, about 40% of the median elapsed time, before allowing for contention.
- The cashier process alone used 1.79 CPU-seconds per large sale.
- A third Gunicorn thread can overlap database waits across requests, but it cannot deliver that saving to a single sale.

The earlier two-minute capacity experiments used `e012503`:
- At 80 sales/min the slice used about 0.8 cores, with a peak of roughly 1.39 GiB and negligible throttling.
- All 282 primary 429s had no upstream address or timing. The site-wide two-write cap rejected those arrivals immediately.
- Successful 10-line requests still had an HTTP p95 of 1.85–2.25 s at 80/min, and about 0.5–0.8 s at 100/min. Those percentiles describe different admitted populations. They establish neither an nginx queue nor a cause for the slow successful requests.
- Under Legacy locking, the 80/min runs observed 200-line sales holding Item locks for about 2.6 s through commit. That is long enough to delay a small sale.

## Decision

### Admission

Test site-wide limits of **3 voucher writes, 1 search, 1 general request and 4 logins** against the current **2/1/1/4**.

- Apply the write limit through the same zone to both counter methods and to Desk `savedocs`.
- Three matches the cashier pool's three threads. The general pool has one synchronous worker.
- Keep the separate login rate limit.

Three simultaneous writes can occupy every cashier thread while an admitted search waits upstream. They can also queue a third transaction behind the same Item, Bin or series holder. Fewer rejections alone do not justify adoption.

### Per-line work

Keep native Sales Invoice validation and ordered stock posting. Investigate the following changes one at a time, in this order, through supported extension points. Each candidate starts disabled, and falls back to native behavior whenever its preconditions cannot be established.

| Priority | Candidate | Scope and decision criterion |
|---|---|---|
| 1 | Reuse Item Link values from the Legacy locking read | Two native field projections took about 60 ms of cursor time at 200 lines. Return the exact fields, in native tuple order, from rows already locked. Populate only where the locking read and the native read have the same visibility. Preserve per-item permissions, and invalidate on same-transaction edits. This extends an existing ADR 0003 pattern. |
| 2 | Batch barcode reads | The 200 barcode reads took about 45 ms. Preserve the native first barcode, child ordering, missing values, permissions and visibility. If native ordering cannot be reproduced for an item with several barcodes, use the native lookup for it. |
| 3 | Cache the active Adjustment Entry existence predicate | Two hundred identical reads took about 36 ms. Evaluate at the native first consistent read, and reuse the result only within the same transaction and visibility rules. Every SLE still runs its validator, and a positive predicate still performs the native item/warehouse/lot check. Require reliable invalidation for hook writes, savepoint rollback and retry, or drop this candidate. |
| 4 | Batch further validation reads | Investigate only after re-profiling. Item details took 1.01 s of the instrumented 1.39 s invoice validation, about 209 ms of it in query intervals. Choose one demonstrated read family at a time, behind a stock-supported seam. Keep native resolution of price, date, UOM, party, currency, fallback, permissions and price updates. |

The narrow candidates target roughly 141 ms of **instrumented cursor intervals** in total. That is neither a prediction of wall-time savings nor a credible plan to recover 0.99 s.

The next substantial investigation is the native SLE valuation path, especially repeated work within current-voucher valuation. It accounted for 1.40 s inclusive under instrumentation. First identify redundant work that can be removed while each successive entry still sees the effects of the one before it.

### Large-basket contract

A synchronous 200-line p95 ≤ 1.5 s under load is infeasible on the measured path. A future parity-preserving implementation could change that conclusion, but the current evidence cannot support a delivery commitment.

**Owner decision (2026-11-29): approved as conditional.** If the original target still fails, amend only the 200-line sale class to: **p95 ≤ 4.0 s, measured both from scheduled arrival to committed confirmation and from HTTP submit to committed confirmation, in every qualifying hour at both rates.**
- Keep ≤ 1.5 s for the 10- and 50-line classes.
- Keep every existing throughput, manager, correctness and recovery requirement.
- Four seconds is a proposed business tolerance, not demonstrated capacity. Earlier Legacy runs at 100 sales/min reached a 200-line scheduled p95 of 10.33 s.

Until the owner approves an amendment, a 200-line p95 above 1.5 s fails acceptance.

### Parity-gate memory

- Run the full live oracle gate outside the timed workload, on the same pinned candidate and fixture.
- Permit the documented temporary 896 MiB MariaDB child limit for this correctness run, keep the 2 GiB application parent, and record the separate oracle sidecar's peak.
- Restore and verify the 544 MiB child limit before starting any capacity run.

The earlier 31-case pass is correctness evidence under the larger child limit. Only measurements taken at 544 MiB establish seasonal capacity.

## Alternatives rejected

- **Bulk SLE or GL persistence on the application write path.**
  - The 200-line profile attributed 2.79 s inclusive to SLE posting, 905 ms of it in `make_entry`. Across *all* doctypes, `db_insert` took only 284 ms.
  - Collecting validated SLEs for a later insert changes when valuation, Bin updates and hooks can see prior rows.
  - GL emitted six aggregated rows and took 173 ms inclusive.

  Neither profile justifies replacing the native lifecycle. Reconsider SLE persistence only if a supported upstream interface explicitly preserves ordered visibility, hooks and rollback.
- **Broader concurrency, independent numbering or early snapshot reads.**
  - A fourth write has no cashier thread to run on.
  - Independent reservation can burn numbers on rollback and invert commit order.
  - Moving reads ahead of stock acquisition can change their snapshot.

  Each of these would confound the admission experiment or change voucher semantics.
- **Asynchronous acknowledgment, or splitting a sale.**
  - An acknowledgment sent before posting changes what the cashier can promise the customer.
  - Splitting produces several invoice numbers and allows partial completion.

  The proposed owner decision keeps one atomic invoice and its receipt.

## Consequences

Admission and service time are tested separately. A third write may recover rejected arrivals while making search or confirmation latency worse.

Faster large sales have a second benefit worth measuring directly: shorter lock holds for the smaller sales queued behind them.

Even an approved four-second large-basket target would leave the observed 50-line p95 of about 2.63 s at 100 sales/min as a separate failure.

## Experiment plan

1. **Establish a matched baseline.**
   - Pin `6885400`, the runtime, the verified fixture, Legacy locks, transactional numbering, warm-up, actor permissions and open-loop schedules.
   - Use the ADR 0004 two-vCPU parent quota and affinity, a 2 GiB parent, zero swap, a 544 MiB DB and an off-guest driver.
   - Across balanced restored repeats, measure isolated HTTP time and CPU for 10-, 50- and 200-line sales without profiling. Use separate profiled runs for attribution.
   - Verify the baseline SQL change from 5,424 to 5,024 statements for the warmed 200-line case.
2. **Change only the write cap.**
   - Run at least three balanced pairs at the 80- and 100-sales/min components of the seasonal mixes, with non-sales, searches, managers and export active.
   - Record every scheduled arrival, nginx rejection, upstream delay, thread occupancy, per-class latency, Item/Bin/series waiter and blocker, hold-to-commit, retry, CPU, memory and drain.
   - Compare 10-line latency by whether it overlapped a large lock holder.
   - Advance cap 3 only if all of these hold in target-rate runs: zero rejections, search p95 < 300 ms, both warm summaries < 500 ms, first detail page < 2 s, no new small-basket latency failure, and no accumulating backlog.
   - If both caps fail, neither qualifies. Keep the two-write baseline while shortening service time.
3. **Qualify each read change independently.**
   - From identical restores, compare the candidate on and off against the untouched stock oracle.
   - Require the targeted read family to fall as predicted, identical business outcomes and errors, and a repeatable improvement in uninstrumented CPU or latency across paired runs with no class regression.
   - Exercise duplicate items, multiple barcodes, master and hook edits, concurrent adjustments, tracked stock, denied permissions, rollback and retry.
   - Drop any candidate that lacks a supported seam or fails a differential case.
4. **Run the complete live gate.**
   - Run `python tools/perf_parity.py --require-db` with the documented memory override, outside the measurement window.
   - Require all 31 cases to pass, zero skips, zero persisted test writes and a complete annual reconciliation.
   - Record the revisions, fixture hash, effective limits, peaks and exit status.
   - Restore the fixture, and verify DB health and the 544 MiB limit before timing.
5. **Decide capacity per rate and per class.**
   - Run five independently restored, open-loop hours at **each** rate, offering 6,000 and 7,500 vouchers respectively, with the prescribed mix, manager cadence and a verified full-year export.
   - Publish counts, and both scheduled and submit-to-confirmation p95s, for each class in each repeat.
   - Every repeat must meet the operative class budgets and the manager and search targets.
   - Every scheduled voucher must reconcile to exactly one committed outcome, with zero target-rate rejections, drops, duplicates, unresolved outcomes, restarts or OOMs, and no growing backlog.
   - Verify drain, and run the separate overload and recovery checks.
   - A failed repeat leaves that rate unqualified.

## Safety and parity invariants

Stock ERPNext remains the untouched oracle.
- Use supported app or upstream seams, and register them with `verify_tooling` where applicable.
- Monkey-patching ERPNext or Frappe core symbols is prohibited.
- Every native validator, permission check and lifecycle hook runs in its original order and with its original visibility.
- Cache state belongs to one transaction attempt and is discarded on retry.

Preserve transactional naming, posting timestamps and order, idempotency, rollback, and a single durable invoice with a complete receipt.

Replay identical effective posting orders from the same restore, and compare invoice fields, ordered SLEs and valuation, GL entries, Bins, reports and exported rows. Include lost-response replay and concurrent hot-stock cases. Any of these disqualifies the candidate:
- a difference in any business field;
- an extra committed write;
- a success response without its matching committed voucher.

Evidence: the cashier per-line profile report and the worker's architecture proposals (coordinator scratch artifacts, reproduced from `6885400`), and the ADR 0004 capacity experiment.
