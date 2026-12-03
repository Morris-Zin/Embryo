# ADR 0009 — Write admission on the seasonal guest

Status: Proposed

## Decision and capacity model

Test a dedicated counter-read process and a third voucher-write slot in stages, keeping the approved 100-row cutoff and one ordered posting consumer. The 125/min proxy trace attributes all ~1,778 control and ~1,917 queued cashier-submit 429 responses to nginx cap 2. These count attempts including retries. A free third Gunicorn thread cannot accept a write nginx has rejected. Raising the cap alone previously left search waiting 1.6–3.3 s before handler entry.

At 125 mixed vouchers/min the offered sale counts per minute are 75 short, 20 medium and 5 large. ADR 0007 isolated median HTTP times were 0.256, 0.814 and 2.613 s respectively. Using these as approximate uncontended service costs gives the following budgets. Medians are proxies for means and exclude RQ startup, contention and mixed-load overhead.

| Routing | Posting seconds/min (one worker has 60) | Synchronous sale slot-seconds/min (two slots have 120) |
| --- | ---: | ---: |
| Approved cutoff | 5 × 2.613 = 13.1 (22%) | 75 × 0.256 + 20 × 0.814 = 35.5 (30%) |
| Queue 50+ | 29.3 (49%) | 19.2 (16%) |
| Queue every sale | 48.6 (81%) | 0 |

At 100/min multiply each demand by 0.8. Add durable ingress and 25 non-sale vouchers/min at margin, plus time holding slots during upstream dispatch, hot-stock waits and retries. Two slots allow only 0.96 s average residence per offered voucher at 125/min before retries. After the 35.5 s small-sale estimate, 84.5 slot-seconds remain for all other costs. Isolated small-sale service alone does not explain saturation. Mixed-load small-sale confirmation p95 reached 5.1–5.7 s, but substituting client p95 for mean slot residence would overstate demand. Measure admitted attempt rate times mean residence per route, slot concurrency at rejection and acquisition-to-commit waits to distinguish bursts from sustained occupancy.

The write gate is the demonstrated point of loss. Synchronous posting and lock waits plausibly extend residence. A 200-line post still holds shared stock locks about 2.5 s in the background. CPU demand from isolated sales is about 49 of 120 CPU-s/min at margin. The single consumer could nominally process ~23 large sales/min against five offered. Queue ages of 8–15 s warrant measuring claim, wait and commit separately but do not establish steady worker saturation. Only 29 and 33 of 50 large sales were accepted, with acceptance p95 5.6–6.5 s and confirmation 11.9–14.5 s. At baseline one arm accepted 30/40 at 1.19/7.47 s. Successful-request percentiles conceal losses.

## Options in priority order

1. **Isolate search and recovery GETs, then test cap 3.** Up to 50% more parallel write residence, with a separate read thread pool. Moderate deployment change, low business risk, significant RSS risk. Earlier extra-process topology cost 195–209 MiB. Timed guest peaks reached 1,618 MiB and DB 544 MiB. Configured ceilings already total 1,984 MiB. Measure proportional memory and cgroup peaks together before reallocating ceilings.
2. **Protect durable acceptance and status separately.** Small routing change, negligible proxy memory, low parity risk if the server enforces eligibility before accepting work. A separate guarded endpoint may be needed where submit paths coincide. Improves access for five large sales/min but shares upstream threads unless isolated. Bound polling and retain synchronous write limits.
3. **Repair export admission independently.** Mandatory for qualification, with no expected cashier throughput gain. Timed regrades show 429s at enqueue and download/status polling, including 0/109 and 0/100 completed at margin. CSV generation cost alone cannot explain the observed failures. Trace the rejecting limiter per stage. Test one bounded full-year job, deduplicated enqueue and separately admitted, paced status/download against the existing asynchronous export path. Preserve permission and snapshot checks. Small routing cost, potentially material worker/DB memory, moderate verification work.
4. **Lower cutoff to 50 first.** Removes ~16.3 synchronous slot-seconds/min at margin. Existing worker saves process memory but more queued records and polling add load. All-sale queueing leaves only ~11.4 worker-seconds/min for overhead. Moderate implementation, material contract and order risk. Requires owner amendment.
5. **Add Gunicorn threads or processes alone.** Small configuration change, low parity risk. Extra threads cannot bypass nginx. More concurrent writers can increase lock waits. Extra processes consume substantially more memory. Test only with measured upstream contention.
6. **Second posting worker.** Little predicted benefit at the current mix. Existing posting cgroup peaks near 169 MiB. Another consumer adds parent/child memory and introduces cross-worker ordering and deadlock risk. High proof burden.

## Paired experiment and gates

On the pinned 2-vCPU/2-GiB guest retain native validation, permissions, transaction order and no reservation. No core patches. First compare original cap 2 against isolated reads at cap 2 to establish search routing, auth parity and memory fit. Then compare isolated cap 2 versus isolated cap 3 in three balanced restored pairs per rate, identical warm-up, ten measured minutes, open-loop hot-stock mix, manager cadence and full-year export. Keep posting, retry limits and export settings fixed. Record per-class scheduled, admitted, committed, failed and outstanding IDs, ingress/dispatch and lock times, worker busy fraction, queue age/slope/drain, 429 source, guest and service memory, swap and restarts. Exercise overload and recovery.

Stop on memory pressure, unsafe ceiling allocation, any parity or ordering difference, or degraded search. Require search p95 <300 ms and isolated dispatch-to-entry materially below 100 ms. Advance to hours only if every window sustains offered commits with zero target-rate rejections or missing outcomes, synchronous cashier p95 ≤1.5 s, large acceptance/confirmation ≤1.5/10 s, both warm summaries <500 ms, detail <2 s, verified full-year CSV, drained backlog and zero swap/OOM/restart. Report submit- and scheduled-origin latency. A failed export or manager gate blocks advancement even if write admission improves.

Require offline fast-check, live perf_parity.py --require-db and identical effective-order differential replay against untouched ERPNext including retries, lost responses, hot stock, invoice and child fields, ordered SLE/valuation, GL, Bins, reports and CSV rows. Qualification requires five independently restored passing hours at each rate, 6,000/7,500 vouchers respectively.

## Owner decisions

The proposed topology experiment needs no new service-contract sign-off. Before lowering the cutoff or queueing every sale, obtain approval for the exact eligible sizes, replacement of their 1.5 s committed target with durable acceptance ≤1.5 s and confirmation ≤10 s, and extension of provisional stock availability and deferred tender/fulfilment to those sales. Existing approval covers 100+ only. No hardware, workload, export scope or parity concession is proposed.

Evidence: ADRs 0006–0008, khitmee-study-adr0007/lock-hold-trace.md, khitmee-study-search/search-path-analysis.md, and interim khitmee-study-adr0008/timed/per-repeat-results.md and per-arm regrades.
