# ADR 0026 — Cross-engine stock-write coordination

Status: Accepted

## Context

ADR-0023 falsified the premise that Python and Rust stock writers share a database lock object during the chain-state critical section. Python stock posting can begin a repeatable-read transaction before a Rust writer commits, then compute stock-chain state from a snapshot that excludes the committed Rust rows. Ordered Bin locks do not repair that snapshot isolation. The differential overlap probe reproduced this as Bin quantity disagreeing with cumulative Stock Ledger Entry quantity while both engines returned successful writes.

## Decision

Make Edge the admission boundary for the covered Desk and generic-client stock-posting document writes, extending the ADR-0017 lane beyond its original fallback/savedocs scope, and coordinate the two execution engines before either starts its database transaction.

- Python stock writes are the fallback voucher endpoints, Desk `savedocs` submit/cancel actions and Desk cancel requests for stock-posting doctypes, and generic `frappe.client` insert, bulk insert, submit or cancel requests for those doctypes.
- Admit at most one Python stock write at a time and, for a normally completing request, hold its admission until the proxied response finishes.
- While an authenticated Python stock write is admitted, native sale and transfer writes wait for a bounded coordination turn. If the turn cannot be acquired before its deadline, the native request fails closed through the ordinary Oracle fallback path instead of executing uncoordinated.
- If an authenticated Python stock write cannot acquire the exclusive coordination turn before its deadline, reject it with the existing retryable admission response instead of proxying it uncoordinated.
- Enable the one-permit lane and five-second coordination bound by default in the radical profile. Both remain operator-configurable for rollback and measurement.
- Route generic `frappe.client.get` reads through Edge with read-class capacity so document read-back does not share the three-connection general Oracle nginx class with writes.
- Keep the nginx write connection bound above the one executing writer plus eight queued writers so Edge, rather than nginx, owns stock-write admission and ordering.

The coordination turn is not a database lock and does not replace the ADR-0003/0024 database lock ordering. It is an execution-order envelope across heterogeneous engines.

## Consequences and limits

- Overlapping Python and Rust writes trade native write latency for chain-state correctness. Native writes that do not overlap Python stock writes retain their existing fast path.
- Direct database access, backend requests that bypass the frontend, REST `/api/resource` writes, background jobs and stock reposting are outside this admission envelope. Those writers require separate participation before the invariant can be extended beyond the covered browser/API traffic.
- A client that abandons a proxied write can release Edge admission before the Oracle worker finishes its already-started transaction. Interrupted-write completion therefore remains a separate recovery envelope rather than part of this acceptance.
- Draft generic document saves do not post stock and are not serialized by the stock-write lane.
- Oracle ERPNext lanes intentionally remain unmodified; the probe can still reproduce the upstream overlap defect there. Candidate correctness therefore differs deliberately under this fault pattern.

## Validation

Rust admission classifier and coordination tests cover JSON and form generic-client writes, timeout behavior, and writer turnaround. Docker profile tests pin the Edge routes and capacity classes. Live validation uses the overlapping receipt/transfer probe, concurrent generic document reads, and paired sale replay on an isolated disposable lane.
