# ADR 0013: Architecture bottleneck review after Edge wave-2 profile

Status: Proposed

## Evidence base

This review uses [edge-wave2-architecture-profile.json](../verification/edge-wave2-architecture-profile.json). The measurements are diagnostic, not ADR-0004 qualification evidence: the WSL host was shared with other wave-2 workers and had no exclusive two-vCPU/two-GiB cgroup envelope. Voucher writes were measured only through transaction-rollback parity endpoints.

The exact baseline arm was the wave-1 Linux binary for `eaca07fc` with SHA-256 `72f6cb2a29c2f7bd2318e8d5ad3ea789c06b74dae02c8cab48f933d895d57efa`. The already-deployed perf container used a different, older binary (`5fc93af51251c97623e36f6c968206ebd2090c28a4381cf389d85c8a196cc0ab`) whose behavior differs from the exact baseline: it serves grouped reports natively where the exact baseline fails closed, without proving that the older native behavior satisfies the current parity gate. Verdicts below use the exact baseline.

## Ranked architectural bottlenecks

### 1. All-or-nothing Set B gating removes the grouped-report architecture on real windows

**Evidence.** The one-year fixture contains 420 replay-candidate rows, 419 distinct invoices, spread over 255 of 365 days. The longest contiguous clean gap is five days. The tested 30-day window has 39 distinct replay invoices; the tested one-year window has 419. Exact baseline Edge therefore fell back for 100% of the measured 30-day and one-year grouped Fast Gross Profit requests with `set_b_replay_required`. The one-year Warehouse median was 3,444 ms through Edge versus 3,293 ms direct warm Python; Monthly was 3,354 ms versus 3,233 ms. A clean five-day counterfactual ran natively in 2.14 ms, and the native invoice-detail page ran in 4.69 ms versus 3,225 ms in Python. The repeated Python cost is not locking: 27 slow-log samples of the linked-return scan had median 3.272 s, 18,875 rows sent, 25,996 rows examined, and maximum lock time 0.082 ms.

**Architectural problem.** ADR-0001's intended split is stored Clean Set A plus bounded whole-invoice Set B replay. The current grouped-summary implementation turns the existence of any replay candidate in the window into a whole-report Python fallback. Since candidates are present on most days, the fast grouped architecture is effectively unreachable for ordinary 30-day or one-year manager windows even though the stored summary data are clean.

**Proposed change.** Implement the bounded hybrid composition implied by ADR-0001: use stored Clean Set A rows for certified clean days, replay only visible Set B invoice families in the same controlled snapshot/order, and fail closed only when the replay budget, family shape, permission boundary, or precision envelope is exceeded. Do not weaken the Oracle contract or silently exclude request-dependent valuation.

**Expected gain.** If the 419-invoice year stays within a practical replay budget, a reasonable target is below 250 ms rather than 3.3-3.4 s, a reduction above 90%. The clean-store counterfactual is about 2 ms, so even substantial per-invoice replay cost leaves a large win. The gain is architectural, not a SQL micro-optimization.

**Parity risk.** High. Request-dependent valuation, linked returns, hidden rows, bundle components, precision, and effective ordering are exactly the cases ADR-0001 protects. This must be proven invoice-family by invoice-family against unmodified ERPNext.

**Verification.** Extend rollback differential cases across windows containing zero, one, many, and over-budget Set B families; compare complete ordered rows and numeric values against Oracle; use paired ABBA timing with separate target directories; verify zero persisted writes and no fallback for in-budget certified windows.

### 2. The retained Python Oracle is a two-thread serialization point for slow fallback work

**Evidence.** The consolidated backend runs one Gunicorn worker with two gthread worker threads. A narrow unsupported ERPNext Gross Profit fallback did not finish within the probe client's 15.015 s timeout; an earlier same-shape request ended at 125.003 s, matching Edge's 125 s reqwest timeout. py-spy showed the Python worker inside ERPNext `GrossProfitGenerator.get_stock_ledger_entries/get_buying_amount` and MySQL execution/fetching. Fast-report fallbacks also occupy the same worker for about 3.3 s per year-scale request.

**Architectural problem.** One slow unsupported report consumes roughly half of Python request-worker capacity; two concurrent slow fallbacks can consume all of it. Login, Desk, savedocs, purchase recovery fallback, customer-pattern fallback, and report fallback share that same capacity. Edge's async proxy does not remove the downstream serialization; it only moves the wait.

**Proposed change.** Separate Oracle admission and worker capacity by class: a small bounded general/login/Desk pool, a separately bounded report/fallback pool or queue, and explicit cancellation/timeout behavior. Prefer removing hot report fallbacks through bottleneck 1 rather than adding Python memory. Until then, slow unsupported reports should not be able to starve login, savedocs, or cashier recovery.

**Expected gain.** The median of one already-running report may not improve, but tail availability changes qualitatively: one 15-125 s report no longer consumes 50% of general Python request capacity, and two no longer consume all of it. This is a capacity isolation gain, not a claim of higher total CPU.

**Parity risk.** Low for routing/admission isolation because Oracle execution remains unchanged; moderate if cancellation or queueing changes user-visible completion semantics. Any background report contract needs explicit status and recovery behavior.

**Verification.** Run paired controlled fallback storms in a private rollback-safe fixture: concurrent unsupported report, login, savedocs read, customer pattern, and Fast Gross Profit fallback. Record per-class queueing, worker occupancy, 499/502/429 counts, memory, and response completion. Confirm identical Oracle bodies for completed requests.

### 3. Cold full-year export generation is still a large cache-miss cliff

**Evidence.** The verified full-year artifact has 1,346,850 rows and 211,340,076 bytes. Wave-1 measured cold stream/generation at 481.567 s and warm generation at 1.407 s, with byte equality to Python. The cold measurement is explicitly an observation under shared database load, but the 342x difference is too large to ignore. A fresh authorized download could not be remeasured in wave 2 because existing export rows are expired and owned by a different fixture user; creating a new export row would commit state to the shared database.

**Architectural problem.** The first full-year export pays a system-wide cold read/render cost before the user can download anything. Warm segmented reuse is excellent, but the cold path has no measured user-visible service level. If cold cost is dominated by repeated historical scan work rather than immutable segment construction, the architecture is still recreating too much state on first use.

**Proposed change.** Make the export cache contract explicit: immutable certified segments by clean day/effective repost signature, bounded dirty-delta recomputation, and resumable generation progress. Prebuild or warm segments asynchronously after profit-day rebuilds where memory and CPU admission allow. Do not stream unverified partial output as final.

**Expected gain.** Potentially hours-to-minutes or minutes-to-seconds for repeat/rolling exports depending on how much of the year is already certified. The warm path demonstrates 1.4 s when the needed segments are present; the realistic target should be stated as a bounded incremental rebuild, not as every cold export becoming 1.4 s.

**Parity risk.** Medium. Segment reuse must be keyed by exact clean-day certification, repost signatures, precision flags, permissions-independent data content, and export schema/version. A stale segment is a financial correctness bug.

**Verification.** Byte-compare Python and Rust output for cold, warm, dirty-day-invalidation, repost, and linked-return cases; measure first and second generation after controlled invalidation in a private fixture; verify artifact publish atomicity, expiry, requester authorization, and zero shared-database writes during tests.

### 4. Large ambiguous transfers miss the native write architecture entirely

**Evidence.** Wave-1 differential evidence observed fallback in 100 of 100 seeds for 200-line transfer adjustment cases. The reason is structural: for distinct warehouse accounts ERPNext preserves the first adjustment counterpart from an unordered stock-ledger query, so Edge correctly rolls back before numbering and delegates the ambiguous case to Python. The original 200-line transfer therefore has no native posting speedup. This probe did not re-time public durable transfer posting because shared-environment rules prohibit committed writes.

**Architectural problem.** The largest transfer shape is exactly where posting cost is highest, yet ambiguity in Oracle effective ordering forces a try-native/rollback/proxy path. Even when the native attempt stops before numbering, the system pays Edge preflight and then the whole Python Oracle cost. This is a fallback cliff in the write path, not a small per-query inefficiency.

**Proposed change.** First make the Oracle's effective order explicit in the verification model. Then either implement a deterministic, parity-proven counterpart resolution for the ambiguous family in Edge or narrow the ambiguity through data/account scoping so fewer transfers require delegation. Do not guess an ordering that stock ERPNext cannot reproduce.

**Expected gain.** Restore the native write path for the largest transfer class. The relevant comparison is Python-scale seconds per large transfer versus Edge-scale tens of milliseconds for eligible native voucher shapes; exact transfer gain must be measured after a correct candidate exists.

**Parity risk.** Very high. GL counterpart account selection, stock ordering, numbering, and cancellation/return behavior are financially visible. The unordered Oracle behavior must be pinned by effective-order differential replay before optimization.

**Verification.** Extend `rust_oracle_diff.py --mode rollback` transfer seeds across distinct and identical warehouse accounts, hot-stock collisions, returns, and reposts. Require identical invoice/child rows, ordered SLE/GL, Bins, series behavior, zero watched writes, and paired latency medians.

### 5. Python plus MariaDB memory gravity constrains every concurrency fix

**Evidence.** In the perf fleet, MariaDB used about 230.7 MiB and the consolidated Python backend about 198.7 MiB; together they were about 87.6% of the 490.4 MiB used by the measured services. Deployed warm Edge used 37.19 MiB (7.6%), Redis instances about 19.7 MiB combined, and nginx about 4.1 MiB. The running containers nevertheless have legacy runtime ceilings: the backend container is limited to 1,408 MiB even though the current radical profile source specifies 256 MiB. The running service ceiling sum is about 2,000 MiB, while the source profile excluding the one-shot configurator sums to 848 MiB. Steady usage is much lower, but the running topology does not prove the intended envelope.

**Architectural problem.** The naive fix for bottleneck 2 — add Python workers — costs on the order of another 200 MiB per worker and increases simultaneous database connections and lock concurrency. Edge itself is not the memory problem. The architecture cannot buy isolation with Python process replication inside the 2 GiB envelope without first reducing hot fallback dependence or reclaiming memory elsewhere.

**Proposed change.** Treat memory as a routing constraint, not just a capacity metric. Prefer Rust hybrid report execution and deterministic native write coverage, then shrink or tightly cap the remaining Python Oracle. If a separate report fallback worker is needed, use one bounded worker/class with measured RSS rather than general Gunicorn scale-out. Reassess MariaDB buffer and connection ceilings only with concurrent report/export/write peaks.

**Expected gain.** Avoids an additional roughly 200 MiB Python worker while preserving isolation; creates room for the required OS/daemon reserve and prevents memory from becoming the hidden blocker for report and throughput fixes.

**Parity risk.** Low if no domain behavior moves; medium if worker lifecycle or connection count changes retry/recovery semantics. Do not reduce Oracle correctness or durability to save memory.

**Verification.** cgroup-v2 parent and per-service memory.current/peak under concurrent large sale, grouped report, unsupported report, export generation, login, and worker recycling. Include Redis fragmentation, DB temporary tables, forked children, and replacement processes. Run on the exclusive ADR-0004 envelope before using results for qualification.

## Measured costs that are not top bottlenecks

- **nginx hop:** deployed-arm client medians show roughly 0.09-0.49 ms added over direct Edge, with nginx `rt` almost entirely upstream time. This is small even for millisecond reads.
- **Administrator session lookup:** one indexed MariaDB lookup; `ANALYZE FORMAT=JSON` reported 0.034 ms in the query block. It is a dependency to watch at very high read rates, not a current top bottleneck.
- **Customer-pattern fallback overhead:** exact baseline adds about 1.42 ms over direct Python for a tiny response. The 100% fallback frequency is architecturally unfortunate, but the absolute cost is small compared with report and write cliffs.
- **Cold catalog rebuild:** the first search after invalidation cost 380 ms on exact Edge (511 ms on the deployed arm) versus 1-3 ms warm. This is a real requester-pays cost but lower frequency and smaller than the top five. A stale-while-revalidate or background double-buffered rebuild should be considered after the larger cliffs.
- **Edge transport/ allocation CPU:** under an artificial sequential burst of 6,816 native requests in 16 s, Edge consumed about 0.186 cores. Because the release binary is stripped, function attribution is unavailable; kernel syscalls/wakeups and libc allocation dominated the samples. This may matter for sustained high read rates, but the profile does not show it as a user-visible bottleneck at the target voucher mix.

## Verdicts on the five wave-2 objectives

1. **DB round trips in durable voucher posting — looks non-material as a whole-system architectural bottleneck.** Exact-baseline rollback parity medians, including large snapshot serialization, were 7.25 ms for 3 lines, 9.97 ms for 20 lines, and 56.01 ms for 200 lines, with zero row-lock waits in the diagnostic counter window. Public durable commit latency was not measured, so this verdict does not close the objective; it says remaining round-trip shaving is unlikely to rival the report/fallback cliffs.
2. **Large-transfer native fallback — material.** It is bottleneck 4. The observed 100/100 ambiguous-seed fallback rate means the largest transfer shape receives no Edge write-path benefit.
3. **Peak RAM under concurrency — material, but not because Edge is large.** It is bottleneck 5. Python and MariaDB dominate memory, the running backend ceiling is inconsistent with the radical profile, and naive Python scale-out conflicts with the envelope.
4. **End-to-end report delivery — highly material.** It is bottlenecks 1, 2, and 3. Native invoice detail proves the architecture can win by orders of magnitude, but grouped reports fall back wholesale and cold export remains a large cliff.
5. **Sustained cashier throughput on 2 vCPU / 2 GiB — not established as material by this quiet-path profile.** Read/write medians are low, but this run was not an admission or saturation test and cannot certify throughput. Keep the objective open; do not spend architecture effort there before the fallback cliffs unless a supervised load test shows write/read admission is the binding constraint.

## Challenge to prior ADR assumptions

| ADR | Assumption challenged | Current evidence | Consequence |
| --- | --- | --- | --- |
| ADR-0001 | Clean Set A plus Set B replay can make profit queries fast while preserving Oracle semantics. | The data model is clean (709 clean day states, zero unprocessed dirty ranges), but any Set B candidate makes grouped summary fall back wholesale. | The invariant remains sound; the current implementation does not realize the intended hybrid architecture on realistic windows. |
| ADR-0002 | Keep transactional numbering and shorten work inside the lock; Rust originally had no demonstrated write-path role. | Exact Edge rollback voucher medians are tens of milliseconds with no measured lock waits, versus prior Python-scale hundreds-to-thousands of milliseconds. Durable public commit was not measured here. | The numbering contract should not be weakened. The “no Rust role” premise is obsolete for eligible native vouchers, but capacity still needs a commit-inclusive proof. |
| ADR-0003 | Stock lock granularity and canonical lock order are the write-path constraint. | This quiet rollback profile saw zero row-lock waits; it did not test conflicting hot-stock concurrency. Python fallback paths still carry the old cost model. | Do not discard lock ordering. Re-evaluate it under concurrent native writes after fallback coverage and commit-inclusive measurement. |
| ADR-0004 | Qualification requires an exclusive 2 vCPU / 2 GiB guest and carefully split Python services. | This measurement was not such a guest. The radical Edge topology also no longer matches the proposed cashier/manager split: one consolidated Python worker remains behind Edge. | Keep the qualification standard. Update the topology model and memory weights to the actual consolidated Edge/Oracle architecture before any capacity claim. |
| ADR-0006 | Voucher admission, ordering, and recovery are central because large synchronous posting is expensive and fragile. | Quiet native voucher cost is now low; large ambiguous transfers still fall back. No load test was run. | The contract remains necessary for recovery and ordering, but the threshold/capacity evidence should be regenerated against Edge rather than inherited directly from Python timings. |
| ADR-0007 | Rust targets only a small portion of business arithmetic and would miss dominant ORM/SQL costs. | Exact Edge is about 3-4x faster on warm counter reads and about 688x faster on native invoice detail; grouped reports nevertheless lose those gains through wholesale fallback. | The premise is wrong where Edge actually executes. The architectural problem is coverage/fallback shape, not lack of Rust benefit. |
| ADR-0008 | Background posting at 100 rows is needed because 200-row posting holds locks for about 2.5 s. | Exact Edge rollback parity for 200 lines is 56 ms including a large snapshot payload, with no measured lock wait. This is not a durable public commit measurement. | The 100-row cutoff and queueing contract should be re-measured before implementation. Background posting may still be needed for ordering/recovery or fallback classes, but not solely on the old Python hold-time evidence. |
| ADR-0009 | Write admission is the demonstrated point of loss at the target rates. | The current radical nginx admits Edge writes at connection limit 24, far above the old Python cap-2 shape. No wave-2 open-loop admission data exist here. | Do not treat the old cap-2 evidence as proof of the current bottleneck. Re-run admission on the exact Edge topology in the ADR-0004 envelope. |

## Decision requested

Prioritize bottleneck 1 before further function-level report tuning. Pair it with bottleneck 2's isolation design so remaining Oracle fallbacks cannot starve general traffic. Treat large-transfer determinism and export cold-segment reuse as the next architecture work. Do not add Python workers or relax numbering/parity semantics until these measurements are reproduced in the ADR-0004 qualification envelope.
