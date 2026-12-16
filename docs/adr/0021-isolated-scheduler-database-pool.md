# ADR 0021 — Isolated dirty-range scheduler database pool

Status: Accepted

## Context

The wave-3 cashier-throughput re-attribution showed that the minute-periodic search and sale convoys were not caused primarily by overlapping native sale and transfer transactions. With the foreground Tokio scheduler enabled, Edge scheduler lanes acquire one of only two pooled MariaDB connections for the dirty-range single-flight `GET_LOCK` and then perform additional work through the same small pool. Under the end-of-minute voucher burst, foreground searches and stock writes wait for pool connections while MariaDB is often idle. The disabled-scheduler control removes the convoys in both the baseline and write-admission binaries: sale/search latency returns to normal even with no native-write admission lane.

The scheduler is still required. Dirty ranges drive native profit summaries and Stock Balance spool maintenance. Disabling it is a diagnostic control, not an acceptable production change. Raising the foreground pool is outside the experiment constraint and hides the admission defect rather than removing it.

## Decision

Run dirty-range scheduling in a dedicated scheduler-only Rust process with its own bounded MariaDB pool. The foreground Edge process serves HTTP traffic with `KHITMEE_DB_POOL_MAX` remaining at most two and its embedded scheduler disabled in the radical 2 GiB profile. The scheduler pool is capped at three because the existing scheduler design can hold its single-flight lock connection and an expansion connection while loading site profit flags on a third connection. The scheduler-only process uses the same `khitmee-edge` binary with `KHITMEE_SCHEDULER_ONLY=1`, does not bind the foreground HTTP/socket listeners, and retains the existing dirty-range scheduler semantics and SQL.

The radical profile therefore has a low-priority `khitmee-scheduler` service with a 128 MiB memory ceiling, at most three database connections, and reduced CPU shares. The 32 MiB first estimate was sufficient for idle scheduling but not for a measured year-scale dirty day: rebuilding a 109,676-item-row day reached a 106 MiB process high-water mark. The 128 MiB ceiling covers that measured working set while the radical steady-state ceiling sum remains 336 MiB below the 2 GiB application budget. Foreground database admission and background scheduler admission are isolated by process and pool rather than by increasing either pool.

## Optional foreground reservation

On a foreground Edge with embedded scheduling disabled, `KHITMEE_DB_COUNTER_RESERVE=1` and `KHITMEE_DB_POOL_MAX` of at least three reserve one connection for authentication, health and the read engine. Ledger and profit requests share the remaining connections. This bounds how much of the pool can wait on stock locks. Posting and native exports can wait longer when competing for fewer connections.

The reservation defaults off. The two-connection radical profile, search-only processes and processes running the scheduler keep a shared pool. The scheduler needs its full budget for nested acquisitions.

## Consequences

- Scheduler work can still consume MariaDB, CPU, and I/O capacity, but it cannot check out either foreground Edge connection or starve cashier requests merely by holding the scheduler single-flight lock connection.
- The deployment adds one small Rust process and at most three database connections while staying far below the 2 GiB envelope; the large Python scheduler container remains disabled.
- Voucher semantics, SQL visibility, idempotency, response bytes, lock ordering, report logic, and oracle fallback rules are unchanged.
- Embedded scheduling remains selectable through configuration for non-radical development topologies, but it is not the qualified 2 GiB foreground topology.
- Acceptance requires the paired wave-3 cashier-throughput receipt in `docs/verification/edge-wave3-cashier-throughput.json`, exact voucher parity gates, zero persisted differential writes, offline fast-check, and the locked release Rust workspace tests.
