# ADR 0019 — Native stock-write admission

Status: Rejected

## Context

The wave-3 cashier-throughput attribution in `docs/verification/edge-wave3-cashier-throughput-bottleneck.json` originally found that the inventory-valid baseline fails even 35 seasonal vouchers/min on the isolated 2 vCPU / 2 GiB topology. CPU, memory, Python fallback, container restarts and InnoDB row-lock time do not explain the failure. Native transfers are already fast in the median and fallback proxying is zero.

The failing tail forms in convoys. Slow item searches complete immediately after native sale or transfer write vouchers complete, and almost all slow searches spend most of their interval while at least two native writes overlap. Edge uses at most two MariaDB connections. When two writes occupy those connections, otherwise cheap reads wait for pool admission even though the database and CPUs are mostly idle. The same overlap inflates small-sale submit-to-confirmation latency.

## Decision

Extend the existing bounded Edge admission mechanism with a separate `native-stock-write` lane. The lane covers the native hot write routes `submit_sale` and `submit_transfer` after authentication and input parsing but before ledger execution. Its default is one executing permit, a bounded FIFO queue, a finite queue timeout and a retryable 503 rejection when full. The permit is held until the native write response is complete.

The lane is independent of Python report admission. It does not change SQL visibility, voucher semantics, idempotency keys, stock-lock ordering or response bytes for admitted requests. `KHITMEE_DB_POOL_MAX` remains at most two for the experiment. With at most one native write executing through Edge, the second pooled connection remains available to searches, status reads and authentication work.

Python purchase savedocs are not part of this lane because they do not consume the Edge database pool in the measured topology. Their residual database contention remains visible in the paired measurement and must not be hidden by changing Oracle behavior.

## Consequences and limits

- Serialization trades write/write parallelism for read isolation and shorter individual write transactions. The trade must be proven by paired measurement; it is not assumed to be a universal win.
- If sustained native write demand exceeds one lane's service capacity, bounded retryable overload is preferable to unbounded pool convoying, but any queue full or timeout at the qualification rate is a failure.
- The lane does not waive exact ERPNext parity. Rollback differential tests, live voucher parity and zero persisted writes to shared databases remain mandatory.
- The lane does not replace ADR-0003 lock-mode work or ADR-0017 Python-write admission. Those target different writers and remain independently selectable after evidence.

## Validation required

Run offline fast-check and Rust workspace tests, then paired baseline/candidate seasonal measurements on a private inventory-valid stack. Report native-write admission counts, queue waits/rejections, per-class latency, backlog, missing/duplicate vouchers, CPU, memory, row-lock time, OOMs and restarts. Acceptance requires a material throughput improvement at the measured baseline failure rate without search starvation, voucher errors, fallback regressions or parity failures.

## Rejection evidence

The pre-authentication one-permit candidate still failed 35 vouchers/min with 10-line sale/search p95 values of 7382/7529 ms while scheduler lanes reported pool-acquisition timeouts. Scheduler-disabled controls completed the same diagnostic shape with sale/search p95 values near 170-205/60 ms. The write-overlap correlation was therefore confounded by embedded scheduler work sharing the foreground pool. ADR-0021 supersedes this proposal for the measured bottleneck.
