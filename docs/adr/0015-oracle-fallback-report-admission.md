# ADR 0015 — Bounded admission for Python fallback reports

Status: Proposed

## Context

The wave-2 mixed-workload measurement put the Python Oracle in the radical one-worker, two-gthread, 256 MiB envelope. Two concurrent fallback Gross Profit reports were enough to occupy both threads, drive the worker through repeated cgroup OOM kills, and leave the backend at 293.988 MiB process RSS at the whole-stack peak. Cashier correctness depends on those writes not waiting behind memory-heavy report computation. MariaDB separately approached its 384 MiB envelope, but its first-order scaling limit in the throughput measurements remained row-lock serialization rather than memory.

## Decision

Classify Oracle-bound work at the Edge before proxying it. Implement independent bounded admission lanes for classes whose Python memory or transaction lifetime scales with concurrency. The first implemented class is `python-report`: every `frappe.desk.query_report.run` request that the Rust engine has already decided must fall back to Python, including a normally native report that falls back because its inputs are outside the supported clean set.

The report lane defaults to one executing permit, three queued waiters, a 30 second queue timeout, and `Retry-After: 5`. Three slots let the two summary readers and a detail reader wait together behind an in-flight report. One executing report deliberately leaves the second Python gthread available for login, Desk, stock-write fallback, and other Oracle work. Cashier hot writes do not share the report lane, so they cannot be starved by report admission. Future Python stock-write admission must use a separate lane rather than widening this one.

Admission uses the Tokio fair semaphore order. If the bounded waiter queue is full or the wait times out, Edge returns HTTP 503 with `Retry-After`, an admission-class header, and a machine-readable rejection header. Once admitted, the request and response remain the existing transparent Oracle proxy path: method, path, query, non-hop-by-hop headers, body, upstream status, response headers, and response bytes are unchanged. The permit is held until the streamed response finishes or the client disconnects, so a slow response cannot overlap another admitted report response in the same lane.

The controls are environment-tunable for measurement (`KHITMEE_ORACLE_REPORT_PERMITS`, `KHITMEE_ORACLE_REPORT_QUEUE`, `KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS`, and `KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS`) but the radical profile pins the defaults explicitly. A rejected report is a new overload response and is not byte parity with the Oracle; an admitted report must remain byte-identical.

## Consequences and limits

- Admission caps concurrent Python report memory but cannot by itself reduce memory retained by one report or force Python/glibc to return allocator arenas.
- It does not isolate process-level collateral damage. If one admitted report still exceeds the backend cgroup, the shared Gunicorn worker and its other in-flight Oracle requests are restarted; complete isolation requires a separate report worker or native execution.
- It does not move grouped Gross Profit native; that remains the report-delivery worker's scope.
- It does not serialize Python stock-write critical sections. The lane structure is intended to admit that class later without coupling it to report latency.
- The rejection is fail-visible and retryable. It is preferable to losing the whole Python worker to an OOM kill because report throughput is already bounded by one safe execution lane.
- MariaDB durability settings are unchanged. Any MariaDB memory tuning must be justified by measured buffer-pool, temporary-table, connection, allocator, and cgroup attribution rather than by reducing durability.

## Validation required

Unit and integration tests must show bounded concurrency, bounded queue rejection, fair permit reuse, and byte-identical admitted responses. Live validation must compare the pinned baseline and candidate under the same mixed cashier/report/export workload, record backend OOM/restart counts, report statuses and latencies, admission counters, cashier success and latency, Edge memory, MariaDB memory, and exact export/report parity. Advancement requires no cashier starvation and no regression in admitted fallback response bytes.
