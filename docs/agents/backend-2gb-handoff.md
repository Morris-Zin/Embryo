# Handoff: make the Khitmee backend run the whole system on 2 vCPU / 2 GiB

Read this first, then work through **Hypotheses to test first** in order. Every number
below is measured on the pinned fixture. The key figures are reproduced here, so this
file stands alone.

The evidence paths (`E:\...`, `C:\...`) are local artifacts on the owner's Windows
machine, not in git. On another machine, treat them as provenance and reproduce with
the tools under **Tools**. Work that isn't on `main` yet is on these origin branches:

- `shard/docs` (`fb945f6`): **ADR 0009** (`docs/adr/0009-write-admission-capacity.md`). It is not on `main` yet; read it with `git show origin/shard/docs:docs/adr/0009-write-admission-capacity.md`.
- `shard/runtime_profile` (`883d2a3`, `d6416f4`): the ADR 0009 runtime. Run notes are in `perf-suite/docker/adr0009-write-admission.md` on that branch.
- `shard/report_paths` (`bc61fb7`): faster full-year export batching.
- `shard/seasonal_harness` (`5d8964d`): overload-segment metric tags.

## The goal and what "done" means

- **Acceptance**, per ADR 0004 step 5 and ADR 0003, on a capped **2 vCPU / 2 GiB** guest:
  - **five independent restored full hours at each of 100 and 125 mixed vouchers/min** (6,000 and 7,500 scheduled);
  - each rate is its own full hour. `SEASONAL_REGULAR_VOUCHERS_PER_MINUTE` sets only the *regular* arrivals, and the plan in `perf-suite/k6/lib/seasonal_plan.js` adds other voucher traffic on top. A value of 100 schedules about 114 mixed vouchers/min. Derive the setting that yields exactly 100 and 125 mixed/min from the plan, and verify the scheduled count per hour (6,000 and 7,500) before running. The preset's margin segment is not a full hour and cannot stand in for the 125/min hour;
  - off-guest load generation, with the exact mix (80% sales, 75/20/5 basket mix) and timestamps;
  - no accumulating backlog, drops, target-rate rejections, duplicates, unresolved outcomes, restarts or OOMs;
  - the seasonal overload and recovery checks, run separately from the steady hours;
  - a **cold, verified full-year Gross Profit export in every run**, generated during the run.

  A short smoke, the offline gate or a subset percentile cannot qualify either rate. The runner is `perf-suite/seasonal/qualify_2gb.sh`.
- **Budgets,** in every run and every basket class:
  - cashier p95 < 1.5 s;
  - search p95 < 300 ms;
  - both warm manager summaries < 500 ms;
  - first detail page < 2 s.

  Publish each class's sample count and p95, including scheduled-to-confirmation and submit-to-confirmation.
- **Large baskets:** background posting (ADR 0008) is **default-off** and stays off in the restored default; it stopped NO-GO.
  - If a qualification candidate enables it, that candidate must state so. Baskets at or above the 100-line cutoff are then graded on p95 ≤ 1.5 s to durable acceptance and ≤ 10 s to committed confirmation.
  - Enabling it in production also needs **ADR 0008's decision gates passed, the owner's explicit sign-off, and issues #29 and #31 fixed** (counter recovery behavior).
  - Otherwise every basket class, 200-line included, is graded on the < 1.5 s cashier budget.
  - The owner's conditional relaxation of the 200-line class to ≤ 4.0 s applies only as recorded in ADR 0006.
- **Export parity:** the seasonal evaluator's export gate (`perf-suite/k6/evaluate_seasonal.py`, `export_gate`) only checks that the export completed. Prove parity separately for each run: compare the exported CSV with stock using `perf-suite/seasonal/csv_export_compare.py`, under the issue #28 rule (headers exact, detail rows as a multiset, totals at currency precision). Also run the paired stock-oracle checks and `python tools/perf_parity.py --require-db`.
- **Hard rules:**
  - exact stock-ERPNext parity (`python tools/perf_parity.py --require-db` must pass);
  - **no monkey-patching** of ERPNext or Frappe core (`tools/fast_check.py` guardrail);
  - native validation and ordered stock posting stay (ADR 0006).
- **Owner preferences:**
  - least RAM and least CPU;
  - rewriting parts in **Rust is welcome where the profile shows a CPU-bound hot spot behind a seam we own**;
  - search GitHub for an existing tool before building one, and build only what is missing.

## Where it stands (measured)

| Area | Now | Budget | Evidence |
|---|---|---|---|
| Parity, live gate | 42/42 cases, 365/365 days | all | `E:\khitmee-study-adr0008\review-fixed\full-parity-ed9c453\parity.log` |
| Search p95 at write cap 2 | 74–81 ms | 300 ms | `E:\khitmee-study-search\search-path-analysis.md` |
| 200-line sale, isolated | 2.49 s median (was 2.85 s) | — | `C:\Users\User\AppData\Local\Temp\khitmee-cashier-per-line\profile-report.md` |
| 10/50-line sale p95 under the seasonal mix | ~6 s | 1.5 s | `E:\khitmee-study-adr0008\timed\per-repeat-results.md` |
| Cashier-submit 429s per 10-min window | 975–2,206 | 0 | same |
| 125/min, large basket | 5.1–6.5 s accept, 12–14.7 s confirm | 1.5 s / 10 s | same |
| **Full-year export, idle guest** | **not done after 30 min** | done within the run | `E:\khitmee-study-adr0009\interim-report.md` |
| Guest memory peak | 1.62–1.66 GiB; MariaDB needs 544 MiB (480 failed) | ≤ 2 GiB, no swap | `E:\khitmee-study-adr0009\memory-fit-results.md` |
| CPU | sales use ~41–49 of 120 CPU-s/min | — | ADR 0007 |

## Bottlenecks, ranked by what blocks acceptance

### 1. The full-year export (largest blocker, a cold build is mandatory)
- **The workload:** Fast Gross Profit, Invoice grouping, 2025-11-27 to 2026-11-26. That's 1.35 M rows and 212 MB of CSV, from 360 k invoices, 950 k items and 1.2 M SLEs.
- **How it runs:** it walks the year day by day in ≤ 128-invoice batches, about 2,813 of them. Each batch rebuilds `FastGrossProfitGenerator` and repeats its full preload.
- **Where the time goes:** the RQ worker used 15.6 CPU-s while **MariaDB used 288 CPU-s** in 600 s. It is bound by the DB access pattern, not Python or memory.
- **Already built, not yet measured on the guest:** `shard/report_paths` **`bc61fb7`** (on origin).
  - It moves to 512-invoice batches (about 704 generators), reuses the return, non-stock-item and repost preloads, and scans returns once per export.
  - It is byte-identical to the old output in offline tests.
  - It has a timing flag: `KHITMEE_PROFIT_EXPORT_TIMING=1` emits `PROFIT_EXPORT_TIMING` per phase.
- **Analysis:** `E:\khitmee-study-export\full-year-export-analysis.md`.

### 2. nginx write admission, for throughput and the small-sale tail
- **The cap:** 2 voucher-write slots on 1 Gunicorn process × 3 threads cause **all** cashier 429s at 125/min.
- **The demand:** synchronous 10/50-line sales occupy about 35.5 of 120 slot-s/min, and the posting worker is about 22% utilized.
- **Already built, not yet measured:** ADR 0009, on `shard/runtime_profile` **`883d2a3` + `d6416f4`**.
  - It adds a dedicated read pool for search, recovery and status GETs, and admission classes that take status and export traffic off the write slots.
  - The write cap is configurable as 2 or 3.
  - The memory budget is 1,936 MiB with MariaDB kept at 544 MiB.
  - Enable it with `--with-write-admission` and `KHITMEE_VOUCHER_WRITE_CAP`.

### 3. Row-lock waits and inherent per-line posting
- **Lock waits:** overlapping sales wait 1.8–2.1 s on row locks.
- **Lock hold:** a 200-line sale holds item locks for about 2.5 s. That is native ERPNext SLE posting at about 14 SQL/line and 13.8 ms/line, and it **cannot be moved**: ADR 0007's trace found 0.002% of the hold movable.
- **Background posting is not the answer for throughput:** ADR 0008 (default-off) answers in 1.2 s but posts no sooner.

### 4. Memory headroom is thin
- **MariaDB:** peaks about 3.5 MiB below its 544 MiB ceiling.
- **Guest:** about 1.66 GiB peak.
- **Rule:** any added process must be paid for elsewhere.

## Hypotheses to test first (cheapest decisive experiment first)

1. **H1, export: query shape, not Python, is the cost.**
   - Run a quiet cold benchmark of `bc61fb7` with phase timing.
   - If the SQL phase still dominates, rank statements by total time with `pt-query-digest` or the `performance_schema` digest tables.
   - Digests are normalized (literals replaced by `?`), so take **executable** text from the slow log: `long_query_time=0` and `log_slow_verbosity=query_plan,explain` for the run.
   - The 2 GiB profile runs with `performance_schema` off to save memory, so digest and statement-history tables capture nothing there. Use them only in a separate diagnostic profile that sets `performance_schema=ON` and enables the `events_statements_history_long` consumer. Never judge timing on that profile.
  - Then run MariaDB's **`ANALYZE FORMAT=JSON <statement>`** on the top 5 statements. MariaDB has no `EXPLAIN ANALYZE`; `ANALYZE` executes the statement and reports actual rows and time. Use plain `EXPLAIN` where executing the statement is too costly.
  - Look for missing composite indexes, for example on SLE `(voucher_type, voucher_no)`, `(posting_date, ...)` and Sales Invoice Item `(parent)`, and for filesort or temporary-table plans.
   - Add indexes as patches in `khitmee_ops`; that's supported, with no core patching.
   - **Expected gain:** 5–20× on the SQL phase. **Stop rule:** if a full-year cold export can't reach about 10 min idle, the next lever is one streaming pass with a server-side cursor over joined SLE and SII rows instead of per-batch preloads.
2. **H2, admission:** run the ADR 0009 balanced pairs (control vs. the read pool at cap 2, then cap 3) at 100 and 125/min.
   - **Expected:** most 429s disappear, and the small-sale p95 drops toward the lock-bound floor.
3. **H3, MariaDB tuned for 2 GiB:**
   - buffer pool sizing vs. the 544 MiB ceiling, `innodb_log_file_size`, `innodb_flush_log_at_trx_commit` (only if durability is acceptable, and ask the owner first), `thread_handling=pool-of-threads`, `tmp_table_size`;
   - re-measure lock waits.
   - This is cheap, but measure before and after.
4. **H4, Python process footprint:** preload plus copy-on-write, fewer threads per worker, `max_requests` recycling, and lazy imports in the read pool. That buys RAM for H2.
5. **H5, Rust (owner-approved where it pays):** only behind a seam we own, and only after the profile shows CPU-bound Python.
   - The best candidate is **the export's row build and CSV writer**, once SQL is fixed. That means a PyO3 module that streams DB rows into CSV with exact Decimal or `flt` rounding, proven byte-identical by the existing equivalence tests.
   - Not candidates: ERPNext posting (ORM- and DB-bound), and search (already 1 SQL in under 1 ms).
   - The earlier analysis found no Rust win in the sale path: `perf-suite/tmp/analysis/rust-and-valuation-analysis.md` in the original checkout.

## Tools: what exists, what to find, what to build

**Exists (use it, don't rebuild):**
- the k6 seasonal driver plus `qualify_2gb.sh`;
- `perf-suite/k6/evaluate_seasonal.py`, with gates for acceptance and confirmation latency, terminal correlation, queue drain and the #28 CSV rule;
- fixture restore with SHA-256 verification;
- Windows host-timing and `khitmee-perf` leases;
- `tools/perf_parity.py --require-db`;
- the cProfile hook and lock-hold tracer under `C:\Users\User\AppData\Local\Temp\khitmee-cashier-per-line\` (`profile_hook.py`, `phase_breakdown.py`);
- the export phase timing flag;
- the `khitmee-perf-ops` skill and `docs/agents/perf-tooling.md`.

**Find on GitHub before building:**
- **py-spy** (`benfred/py-spy`): sampling profiler for live Gunicorn and RQ workers, with near-zero overhead and flamegraphs. Use it under load instead of cProfile.
- **Percona Toolkit `pt-query-digest`:** ranks the slow log or `performance_schema` digests by total time. That gives H1's top statements in one command.
- **MariaDB `performance_schema` and `sys` schema views,** for lock waits and statement digests, instead of the custom 250 ms samplers.

**Build only this glue, if it's still missing:** one command that does restore → quiet cold export → one seasonal pair → scorecard table against the budgets above, so every candidate is judged the same way in one run. Most of the parts exist; wire them together.

## Constraints and gotchas (each has cost hours)

- **One timing run at a time.** The guest is shared; take both leases, and restore the fixture, cap 2, flags off and the 544 MiB rail afterwards.
- **Never set `core.worktree`** in the shared `.git/config` from WSL. It breaks git on Windows for every worktree. Use `git -C <path>`.
- **Gate order:** re-gate the `verify_tooling` and `autoloop_meta` shards first after any run reset, or the guardrail allowlist isn't loaded.
- **Approval:** owner approval is labels only (`owner-approved`, `allow-rule-edit`, `allow-auto-merge`), applied after the last push.
- **Owner decisions already made:**
  - the export must pass **cold**; a pre-built artifact doesn't count;
  - background posting stays off;
  - the large-basket cutoff is 100 lines, with 1.5 s / 10 s targets and no stock reservation;
  - minor review findings become issues (#25–#31, #34) rather than in-line fixes.
- **Parity rule for CSV:** stock's own detail-row order is nondeterministic (issue #28), so compare detail rows as a multiset and totals at currency precision. Everything else is exact.

## Start here

1. Read ADR 0006–0008 in `docs/adr/`, ADR 0009 from `origin/shard/docs` (see above), and this file.
2. Merge-test `shard/report_paths` `bc61fb7` on a clone of `main`, then run H1's quiet cold export with timing plus py-spy and `pt-query-digest`.
3. In parallel, offline: integrate ADR 0009 (`shard/runtime_profile`) and the seasonal tag fix (`shard/seasonal_harness` `5d8964d`), then run H2's pairs once the guest is free.
4. Report every experiment as a before/after table against the budgets above, with the parity result. A latency gain that breaks parity is a failure.
