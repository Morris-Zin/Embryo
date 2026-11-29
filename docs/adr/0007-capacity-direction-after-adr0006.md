# ADR 0007. Capacity direction after ADR 0006

Status **Proposed**

## Decision

The measured synchronous system fails seasonal acceptance. Aggregate CPU does not rule out either throughput target, but the current 200-line implementation cannot credibly meet 1.5 s even alone. Keep cap 2, transactional numbering, legacy locks and the Item Link candidate off. Test whether shorter application-owned critical sections can recover small-sale capacity and put durable large-sale confirmation within reach of 4 s. Retain 1.5 s as the governing target pending an explicit amendment.

## Capacity budget

Use the ADR 0003/0004 seasonal mix and the cache-off *slice* CPU observations from the three quiet pairs. Slice CPU already includes database and cashier time. Counts are scheduled per minute.

| Class | At 100 | At 125 | CPU seconds/sale in paired run order |
|---|---:|---:|---|
| 10 lines | 60 | 75 | 0.213 / 0.248 / 0.209 |
| 50 lines | 16 | 20 | 0.711 / 0.837 / 0.696 |
| 200 lines | 4 | 5 | 2.503 / 2.777 / 2.312 |
| Other vouchers | 20 | 25 | Unmeasured |

At 100/min, the first repeat costs 60 × 0.213 + 16 × 0.711 + 4 × 2.503 = 34.17 CPU-s/min for sales. Across repeats the estimate is 32.9–39.4 at 100/min and 41.2–49.2 at 125/min. Against 120 CPU-s/min, this leaves 80.6–87.1 and 70.8–78.8 respectively for transfers, purchases, search, managers, jobs, guest overhead and load-dependent costs. At peak, the conservative residual is 2.83 CPU-s per non-sale before charging those other consumers. These are extrapolations from sequential successful sales. Measure each missing class, idle-adjust the shared overhead once, and validate against whole-guest busy time and completed throughput. Neither rejected requests nor lock-wait seconds estimate the missing CPU.

An isolated large sale takes about 1.79 cashier CPU-s on one request thread, plus 0.56 DB CPU-s, with about 5,024 statements. Ordered SLE posting contributes about 14 statements/line. The admission pairs put loaded confirmation p95 at 4.91–8.91 s, search at 1.49–3.68 s, and all three cashier threads busy for 58–102 of 120 s. Both caps rejected writes at both rates and neither finished detail or export. The earlier smoke rejected 1,029/1,430 submits and accumulated 164 s of lock waits in 5.5 minutes. A fourth second of SLA allowance alone therefore cannot qualify this system.

## Options in experiment order

1. **Shorten lock occupancy.** Overlapping sales spend 1.8–2.1 s acquiring locks. In the app endpoint move measured pure payload preparation before acquiring locks. Keep permission checks, mutable reads, ordered native submit, allocation and commit inside their required transaction scopes. Preserve ADR 0003 snapshot freshness and canonical acquisition order. Low incremental memory. Moving work can free admission slots without saving CPU. Do not narrow stock lock coverage without proving all writers participate.
2. **Isolate search work.** Profile queue time versus query time. Test an indexed candidate lookup through the app search endpoint, preserving native permission, warehouse scope, ranking and current prices/availability on authoritative reads. Compare results after edits and across users. Measure DB index footprint and update CPU. This targets the 300 ms read budget independently of posting.
3. **Native queued submission for large sales.** Verify the pinned version supports submission of this DocType with the original user's permissions. An existing worker could release HTTP capacity after durable acceptance, but still consumes posting CPU, takes the same locks and competes with exports. Queue only after commit, serialize by required posting order across synchronous and queued writers, deduplicate by request ID, expose pending/failure and issue receipts only after commit. Test crash/retry, numbering and stock races. A queued draft or altered ordering can itself break parity. Acknowledgement latency would require a distinct owner-approved contract.
4. **MariaDB.** Use statement digests, buffer misses and lock traces to select an index or buffer adjustment. Assess cache residency against the DB memory ceiling. Faster execution can shorten holds, but buffer tuning cannot remove thousands of ORM calls. Preserve durability and isolation.
5. **Cashier topology.** Keep the current process count. Two processes × two threads cost about 195–209 MiB extra against a near-full 416 MiB cashier ceiling. Shared locks persist. Test only with measured runnable Python contention and sufficient child and guest headroom.
6. **Stock settings.** No evidenced supported switch removes the required ordered SLE work for this workload. Changing valuation, negative-stock handling, perpetual inventory or repost semantics changes the oracle contract. Require identical stock settings and outputs for any configuration trial. Rust targets only about 6% business arithmetic and would miss the dominant ORM and SQL costs.

## Next experiment and stopping rules

First trace acquisition-to-commit by phase and isolate all voucher classes on the pinned fixture. Record CPU and hold milliseconds separately. Stop the lock experiment before implementation if no pure preparation occurs inside the measured hold. Otherwise compare baseline and the single movement in three balanced matched pairs at each rate, same restored fixture, hot keys, arrival trace and manager cadence, on the ADR 0004 guest. Use ten measured minutes per arm after identical warm-up. Include a full-year export and first detail request in each arm. Reconcile every scheduled ID and report scheduled-to-durable-confirmation p95 by class including unresolved counts, admission, hold/wait distributions, guest CPU, backlog slope, drain and peak memory.

Advance to full hours only if every candidate window reduces p95 lock hold and wait versus its paired baseline, sustains offered throughput without growing backlog or rejection, and meets all current latency and manager gates. If only the 200-line gate misses and every repeat is ≤4.0 s, seek the owner amendment before advancing. Stop on any mismatch, missing outcome, OOM, restart, manager failure or missed gate. Separate functional manager failures from latency. Require offline fast-check, live perf_parity.py --require-db and differential replay against untouched stock on identical effective order, including permissions, retries, invoice and child fields, ordered SLE/GL, Bins, reports and exported rows. The previous 31/31 pass covers the earlier candidate only.

Acceptance requires five independent one-hour passes per rate with 6,000/7,500 committed vouchers, each cashier class within its approved p95, search <300 ms, both warm summaries <500 ms, first detail <2 s and a verified full-year export. Keep ADR 0004 overload/recovery checks. If measured demand exceeds 120 CPU-s/min at steady offered throughput, reduce workload or increase hardware capacity unless a demonstrated CPU reduction closes the gap. Relaxing latency or queueing cannot absorb sustained CPU overload. If isolated native posting still exceeds the approved target, evaluate faster per-core hardware or explicitly change the large-sale service contract.

## Owner decision

No amendment is assumed for the experiment. Only the 200-line durable-confirmation p95 may move from 1.5 to ≤4.0 s by owner approval. Neither a pending acknowledgement nor reduced traffic qualifies under that amendment. Changing either, or certifying a larger guest, requires a separate decision.

Evidence: ADRs 0002–0006, admission-pairs/admission-report.md, candidate-quiet-pairs/candidate-report.md and candidate-correctness.md in the ADR 0006 study, and perf-suite/tmp/analysis/rust-and-valuation-analysis.md in the main checkout.
