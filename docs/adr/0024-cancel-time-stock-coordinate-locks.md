# ADR 0024 — Cancel-time stock-coordinate locks

Status: Accepted

## Context

ADR-0023 wave-5 evidence falsified the premise that Python and Edge always share mutual exclusion through `tabBin`: ERPNext computes chain state behind a `FOR UPDATE` read of the previous Stock Ledger Entry, while the Rust fast path reads that row without locking it. Issue #471 isolated the missing cancellation half of the cooperative lock envelope: `khitmee_ops` acquired ordered Item/Bin locks on `before_submit`, but not when the same voucher was cancelled.

The deterministic private-stack reproducer in `tools/stock-serialization-471/` and `docs/verification/stock-serialization-471-before-fix.json` shows why relying on the accidental lock collision is not a correctness envelope. Its source-chain receipts use one valuation rate and the audit coalesces adjacent equal-rate FIFO layers; that keeps ERPNext's legitimate future-SLE queue aggregation representation-neutral so quantity/valuation divergence reflects serialization rather than layer-layout formatting. With ERPNext paused immediately after its cancellation previous-SLE locking read, a native Edge sale on the same coordinate reached its SLE insert while still inside the pause window. The blocked insert statement already contained stale pre-cancellation chain state (`qty_after_transaction = 99`, stock value `1980`, FIFO queue `[[99.0, 20.0]]`; the correct post-cancel head for that sale was quantity `199` and stock value `3980`). It did not persist only because the Edge Bin lock and Python's uncommitted reversal insert deadlocked; Rust retried after Python committed and recomputed the correct post-cancel chain. A deadlock victim choice is not serialization.

The submit half already participates in the cooperative envelope: the same reproducer shows Edge waiting on the Item `FOR UPDATE` read installed by `before_submit`.

## Decision

Install the existing ordered stock-coordinate lock hook on `before_cancel` as well as `before_submit` for all six hook-covered stock-posting doctypes: Sales Invoice, Stock Entry, Delivery Note, Stock Reconciliation, Purchase Receipt, and Purchase Invoice.

`lock_stock_voucher_before_cancel` dispatches to the same doctype-specific lock planner used at submit time. Cancellation therefore acquires the same sorted Item/Bin rows before ERPNext creates reversal SLEs, computes valuation chains, or updates Bins. Edge native sales and transfers already acquire existing Bin rows before reading ledger state, so hook-covered Python submit/cancel writers and Edge now share the Bin coordinate as an upfront mutual-exclusion object for the chain-critical section.

This does not attempt to make Edge lock Python's exact previous-SLE row. That row depends on the voucher posting datetime, so a current-time Edge posting and a backdated cancellation can legitimately choose different previous rows. Coordinating at the already-planned stock-coordinate granularity is smaller and covers both submit and cancel uniformly.

## Consequences and limits

- Cancellation can wait behind concurrent same-coordinate stock writers earlier than stock ERPNext core did; this is the cost of correctness and mirrors the existing submit envelope.
- Repost Item Valuation, stock writers outside the six hooked doctypes, direct SQL writers, missing-Bin creation paths, tracked serial/batch cases, and other already excluded cases remain outside the certified fast-path envelope.
- The fix removes the submit/cancel asymmetry exercised by the reproducer. It does not relax any fallback gate or claim parity for unsupported stock state.
- Regression coverage is the hook wiring unit test plus the committed deterministic reproducer. The after-fix evidence in `docs/verification/stock-serialization-471-after-fix.json` shows Edge waiting on the cooperative Item/Bin lock rather than reaching a stale SLE insert during the cancellation pause.

## Validation

Required for acceptance:

1. `tools/stock-serialization-471/run_repro.sh` passed submit and cancel cases on the private `khitmee-s471-serial` stack with independent FIFO replay and Bin comparison clean;
2. the cancel-case process-list evidence no longer shows an Edge SLE insert carrying pre-cancellation chain state before release (`edge_reached_sle_insert_before_release` changed from true before the fix to false after it);
3. the cancel control, which performs the same cancellation and outgoing quantity without Edge, also replays cleanly, isolating the lock-envelope change from ERPNext's future-SLE queue-aggregation behavior;
4. no shared performance or oracle database was written by the reproducer.
