# ADR 0017 — Python stock-write admission and ADR-0003 lock modes

Status: Proposed

## Context

The wave-2 cashier-throughput attribution in `docs/verification/edge-wave2-cashier-throughput-bottleneck.json` found the sustained knee between 70 and 85 seasonal vouchers/min on the 2 vCPU / 2 GiB radical topology. At 85/min the stack averaged only 0.6658 of 2 CPU cores while accumulating 427.200 seconds of InnoDB row-lock waiting in 322 seconds. High-frequency lock probes showed two interacting mechanisms:

1. Ordinary Rust counter sales use legacy exclusive Item locks and serialize concurrent sales of hot seasonal items even when those sales touch different warehouses.
2. Python Oracle stock writers — purchase documents and fallback counter vouchers — hold broad exclusive Item and series locks through multi-second native posting transactions. Rust sales then wait behind those Python transactions. One Python writer can occupy much of the hot-lock window; two overlapping Python writers compound it.

CPU, memory, host steal, nginx admission, search capacity, connection count and commit fsync were not the first limiter. ADR-0003 already records the narrower Item-before-Bin protocol, but that protocol alone cannot remove waits behind exclusive Python writers.

## Decision

Use two complementary controls, keeping the database visibility and lock-ordering rules from ADR-0003 unchanged.

### Ordinary-sale lock mode

Qualify the existing `adr0003` stock lock protocol for ordinary, unlinked, unpacked counter sales. Eligible Rust and Python sales acquire shared Item locks in canonical Item order, then exclusive existing Bin locks in canonical `(item_code, warehouse)` order. Missing-Bin and exceptional paths retain the conservative exclusive Item treatment and whole-transaction restart rules. The ordering remains Item before Bin; no lock is promoted in place and no lock is released before commit.

Enable the protocol through the explicit `khitmee_stock_lock_protocol` site configuration used by both Edge and the Python hooks. The legacy protocol remains selectable for rollback and paired measurement.

### Python stock-write admission

Extend the ADR-0015 Edge Oracle-admission mechanism with a separate `python-stock-write` lane. Do not reuse or widen the Python report lane. The lane covers:

- fallback `khitmee_ops.api.vouchers.submit_sale` and `submit_transfer` requests after the Rust engine has failed closed to the Oracle;
- `frappe.desk.form.save.savedocs` submit requests for stock-posting document types, conservatively including Purchase Receipt, Purchase Invoice, Stock Entry, Sales Invoice, Delivery Note and Stock Reconciliation.

Route savedocs through Edge so the same transparent fail-closed proxy and admission mechanism applies to both counter fallbacks and purchase writes. Admission is established before the Oracle request is proxied. The default lane is one executing permit, a bounded FIFO wait queue, a finite queue timeout and a retryable 503 rejection when full. Once admitted, the permit is held until the response finishes. Admitted requests and responses remain byte-transparent Oracle proxy traffic.

The lane is independent of report admission so report work cannot starve cashier writes and cashier writes cannot starve report admission. The Python worker remains one Gunicorn worker with two gthreads; one stock-write permit leaves the other thread available for login, recovery reads and an admitted report. The nginx savedocs connection cap is not the serializing mechanism once Edge admission is responsible for the class.

## Consequences and limits

- Shared Item locks do not eliminate waits behind exclusive Python writers. They only remove avoidable Rust-on-Rust serialization for eligible ordinary sales.
- One stock-write permit serializes the lock-holding part of Python writes but allows validation and non-stock Oracle work to overlap before admission. If sustained Python write demand exceeds one lane's service capacity, the correct outcome is a bounded retryable overload rather than an unbounded lock convoy.
- Queue rejection changes overload behavior. It is fail-visible and retryable; it must not occur at the target qualification rate.
- Purchases and fallback sales/transfers still execute unmodified ERPNext logic. Exact voucher, SLE, GL, PLE, Bin, numbering and idempotency parity remains mandatory.
- ADR-0003's uncertainty about nonparticipating writers is not waived. Any qualification failure, surprise Bin miss, lock-order inversion, retry duplication or oracle difference keeps the protocol disabled by default.

## Validation required

Before acceptance, run offline fast-check and Rust workspace tests; targeted Oracle differential voucher/search checks in rollback mode with zero persisted writes; live ledger reconciliation for every accepted voucher; and paired baseline/candidate seasonal measurements at the wave-2 cashier-throughput rates. Report admission counters, queue waits/rejections, per-class latency, backlog, missing/duplicate vouchers, CPU, memory, lock waits, OOMs and restarts. A passing experiment must show that the combined change materially raises the sustained knee without starving searches or producing retry duplicates.
