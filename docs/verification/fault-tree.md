# Fault tree analysis — wrong profit, wrong stock, lost sales

**Scope.** Khitmee ERPNext counter posting, stock locking, Fast Gross Profit, Daily Profit Summary, background posting, and profit CSV export on `origin/feat/verify-erpnext-pack`. This is an assurance-case artifact, not a claim that the system is safe. “Oracle” means the unmodified ERPNext calculation required by ADR-0001.

**Method.** Aviation/nuclear-style fault tree decomposition plus FMEA. A leaf is a *basic event* only when it is concrete enough to tie to code (`file:function`) or to an explicit operational assumption. Gates are labeled **OR**/**AND**. Unless otherwise stated, likelihood and detectability are judged for the current branch, not for the desired end state.

## Verification mapping key

Planned ERPNext-pack law IDs are derived from the law modules required by `tools/verify/packs/erpnext/CONTRACT.md`. The contract does not freeze most literal IDs; the dotted IDs below follow the toy-pack convention and are therefore provisional names for those required law modules:

| ID used here | Pack contract source | Current status |
|---|---|---|
| `erpnext.double_entry` | E5 `laws/double_entry.py` | planned, not implemented in this branch |
| `erpnext.stock_conservation` | E5 `laws/stock_conservation.py` | planned, not implemented in this branch |
| `erpnext.stock_gl_match` | E5 `laws/stock_gl_match.py` | planned, not implemented in this branch |
| `erpnext.cancel_inverse` | E5 `laws/cancel_inverse.py` | planned, not implemented in this branch |
| `erpnext.clean_set_a_additivity` | E6 `laws/clean_set_a_additivity.py` | planned, not implemented in this branch |
| `erpnext.complete_query_differential` | E6 `laws/complete_query_differential.py` | planned model-world law |
| `erpnext.complete_query_differential.live` | E6 second law id with `needs_bench=True, live=True` | planned live Oracle law |
| `erpnext.sale_return_zero_profit` | E6 `laws/sale_return_zero_profit.py` | planned, not implemented in this branch |

The same contract plans defective worlds `erpnext.model.unbalanced_gl`, `erpnext.model.stock_leak_on_return`, `erpnext.model.summary_counts_set_b`, and `erpnext.model.float_valuation`; their JSON canary case IDs are not yet frozen in this branch. This document cites the defective-world name as the planned canary evidence. Current non-kernel evidence includes `python tools/perf_parity.py --require-db` and `profit_summary.reconcile.nightly_reconcile`; these are useful gates but are not yet kernel laws.

Leaf status values:

- **LAW-PLANNED** — an existing planned pack law covers the event only if its required generators actually exercise the triggering class.
- **CANARY-PLANNED** — a planned defective world/canary directly demonstrates detection.
- **ASSUMPTION** — safety depends on a stated trust-base or operating assumption.
- **GAP** — no existing/planned law, planned canary, or explicit assumption covers the event. Every GAP has a proposed law/canary in `fmea.csv`.

## T1 — A wrong profit number reaches a user

### T1 logic tree

- **T1: A wrong profit number reaches a user (OR)**
  - **G1: Stored Clean Set A content is wrong (OR)**
    - **G1.1: Set A / Set B misclassification (OR)**
      - **BE-T1-01** `apps/khitmee_ops/khitmee_ops/profit_summary/rebuilder.py:classify_invoice_rows` certifies an invoice as Set A even though `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:_replay_reason_for_invoice` or the Oracle treats it as request-dependent. Effect: replay candidates are folded into additive storage and never re-evaluated. **Map:** `erpnext.clean_set_a_additivity` plus planned canary `erpnext.model.summary_counts_set_b` — **LAW-PLANNED + CANARY-PLANNED**.
      - **BE-T1-02** `apps/khitmee_ops/khitmee_ops/profit_summary/rebuilder.py:augment_linked_original_reasons` / `find_globally_linked_originals` misses a linked-return original (for example because the return appears after the original day was built or visibility/query shape changes). `apps/khitmee_ops/khitmee_ops/profit_summary/store.py:on_sales_invoice_change` is the compensation that must dirty both days. Effect: a return never reverses the original profit. **Map:** `erpnext.complete_query_differential.live` with partial/full return coverage — **LAW-PLANNED**.
    - **G1.2: Stored row arithmetic or ordering is wrong (OR)**
      - **BE-T1-03** `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:_build_contribution_batch` converts qty/amounts through binary `float`, while `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:_precision_safe_number` certifies safety after that conversion. Effect: sub-precision drift or a half-cent boundary is baked into `decimal(18,6)` summary rows. **Map:** GAP — no dedicated ERPNext rounding law exists in the pack contract; `erpnext.model.float_valuation` covers stock value mismatch, not profit-row rounding.
      - **BE-T1-04** `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:aggregate_summary_rows` and `format_summary_groups` combine stored Decimal rows with live float-derived rows and reproduce ERPNext's negative-buying-amount sign convention locally. Effect: group or total gross profit differs from the Oracle when returns/debit notes make buying amounts negative. **Map:** `erpnext.complete_query_differential.live` with `FULL_RETURN`, `PARTIAL_RETURN`, and `PRECISION_EDGE` coverage — **LAW-PLANNED**.
      - **BE-T1-05** `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:FastGrossProfitGenerator.process` mutates group rows in place for stock-style grouping while `row_line_values` relies on one snapshot of the first row. Effect: line contributions can be duplicated, dropped, or attributed to the wrong invoice row when group folding changes. **Map:** `erpnext.clean_set_a_additivity`; nightly `profit_summary.reconcile.compare_rows` is a partial non-Oracle canary for qty/selling amount only — **LAW-PLANNED**.
    - **G1.3: Extraction from the fast Oracle approximation is wrong (OR)**
      - **BE-T1-06** `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:FastGrossProfitGenerator.calculate_buying_amount_from_sle` uses bounded matched-SLE/predecessor rows instead of the upstream ordered ledger. Tie fallbacks in `_preload_sales_invoice_sle_by_voucher`, `_preload_sales_invoice_sle_windows`, `_stream_tied_pair_match`, and `_pair_history` can miss an ordering tie, boundary row, or predecessor. Effect: buying amount and therefore gross profit diverge from the Oracle. **Map:** `erpnext.complete_query_differential.live`; current `tools/perf_parity.py --require-db` is fresh live evidence — **LAW-PLANNED**.
      - **BE-T1-07** `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:FastGrossProfitGenerator.prepare_invoice_query` adds projections/index hints and `FastGrossProfitGenerator._run_invoice_query` rewrites the upstream SQL through warehouse-covering-drive injection, positional parameter rebinding, and `inject_sii_force_index`. A rewrite that changes predicate grouping or parameter order changes the invoice population before every downstream calculation. Effect: profit is wrong even if SLE valuation and summary arithmetic are correct. **Map:** GAP — the broad query-differential law is planned, but there is no focused query-rewrite equivalence law/canary or generator coverage for the injected warehouse shapes.
      - **BE-T1-08** `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:FastGrossProfitGenerator._preload_average_buying_rates` batches average-rate computation with locally reconstructed FIFO/LIFO/Moving-Average keys and fallbacks. Effect: a missing/late receipt or same-timestamp voucher can produce a different buying rate from upstream. **Map:** `erpnext.complete_query_differential.live` with `VALUATION_CHANGE` and `BACKDATED` — **LAW-PLANNED** for simple receipts; active-repost cases remain BE-T1-09.
      - **BE-T1-09** `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:FastGrossProfitGenerator._has_active_repost_item_valuations` switches to windowed extraction, whose boundary queries in `_preload_sle_window_batch` and `_resolve_boundary_row` are company/cancellation/tie sensitive. Effect: during or after Repost Item Valuation, a predecessor boundary is wrong and profit is wrong. **Map:** GAP — the pack generator contract has no repost operation or coverage class.
  - **G2: A dirty or stale day is trusted as clean (AND: invalidation fails AND query trust check accepts the day)**
    - **BE-T1-10** `apps/khitmee_ops/khitmee_ops/hooks.py:doc_events` records profit invalidation only for Sales Invoice, Purchase Invoice, Purchase Receipt, Stock Entry, Stock Reconciliation, Delivery Note, and Repost Item Valuation trash; `apps/khitmee_ops/khitmee_ops/profit_summary/store.py:on_stock_voucher_change` is not attached to mutable valuation master data such as Item valuation fields or stock/valuation settings whose current values can feed fallback buying-rate logic. Product-bundle and warehouse-hierarchy edits are not assumed to invalidate stored rows because historical packed rows/leaf warehouses are stored and hierarchy is query-time interpretation. Effect: a valuation-relevant master-data change after a clean summary leaves the old summary trusted even though the Oracle would recompute under current master data. **Map:** GAP — no dirty-range completeness law or master-mutation generator exists.
    - **BE-T1-11** `apps/khitmee_ops/khitmee_ops/profit_summary/store.py:get_completed_repost_signature` identifies a set of completed reposts by count, `MAX(modified)`, and `BIT_XOR(CRC32(...))`. Equal timestamps, CRC32 collisions, or XOR cancellation can make a changed repost set compare equal in `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:partition_request_days`. Effect: a day rebuilt before a repost is still treated as clean after the repost. **Map:** GAP — no repost-signature integrity law.
    - **BE-T1-12** `apps/khitmee_ops/khitmee_ops/profit_summary/store.py:on_sales_invoice_change` must dirty the invoice day and the linked original's day on submit/cancel. A missing hook invocation, cancellation path that does not pass through the ORM hook, or failure in `bump_dirty_days_ordered` leaves no durable dirty generation increment. Effect: cancellation does not reverse summary profit. **Map:** GAP for summary cancellation; `erpnext.cancel_inverse` covers balances/stock, not Daily Profit Summary state.
    - **BE-T1-13** `apps/khitmee_ops/khitmee_ops/profit_summary/store.py:record_dirty_range` is the only ingress for a new dirty range; `apps/khitmee_ops/khitmee_ops/profit_summary/rebuilder.py:expand_dirty_ranges` expands/closes existing rows but cannot create a missing initial row. Scheduler delay alone does not make a committed open range trusted because `partition_request_days` checks active ranges, but direct SQL, a restore, or an unhooked background writer can mutate SLE/GL without creating that row. Effect: a backdated entry never enters the dirty-range machinery. **Map:** ASSUMPTION — only supported ORM/API writers mutate stock/financial tables; otherwise GAP.
    - **BE-T1-14** `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:partition_request_days` uses `_site_today()` and date strings while `apps/khitmee_ops/khitmee_ops/profit_summary/rebuilder.py:enqueue_yesterday_rollover` uses its own site-date interpretation. Effect around midnight/timezone changes: a day can be classified live versus clean on a different boundary from the business day or can remain unbuilt. **Map:** `erpnext.complete_query_differential` with planned `DAY_BOUNDARY` coverage — **LAW-PLANNED**, but live timezone-change coverage is a GAP noted in FMEA.
  - **G3: Replay of Set B is incomplete or wrong (OR)**
    - **BE-T1-15** `apps/khitmee_ops/khitmee_ops/profit_summary/replay.py:collect_replay_contributions` replays invoice IDs through `collect_profit_contributions`; if candidate discovery omitted an invoice or the complete-request filter suppresses a linked row, no invariant in the query path detects that absence. Effect: whole-invoice replay is not whole. **Map:** `erpnext.complete_query_differential.live` — **LAW-PLANNED** for generated linked returns; cross-month/hidden-return coverage is not yet explicit.
    - **BE-T1-16** `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:_query_summary_in_snapshot` combines stored rows, non-Set-B live rows, and replay rows. Duplicate identity or a missing `query_phase`/`first_seen_key` can double count or reorder a family. Effect: totals differ even when individual row extraction was correct. **Map:** `erpnext.complete_query_differential` — **LAW-PLANNED**.
  - **G4: The user's visibility/request context differs from the Oracle (OR)**
    - **BE-T1-17** `apps/khitmee_ops/khitmee_ops/profit_summary/eligibility.py:evaluate_summary_eligibility` only trusts company-only match conditions; otherwise `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:_run_detail` falls back to the custom detail implementation. `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:FastGrossProfitGenerator._get_linked_return_match_conditions` and `_visible_linked_return_names` implement their own hidden-return semantics. Effect: a restricted user sees different profit from the Oracle under the same user/filters. **Map:** GAP — the pack protocol has no user/permission dimension beyond one `user` string and no permission-mutation generator.
    - **BE-T1-18** `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:expand_warehouse_scope` and `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:FastGrossProfitGenerator.apply_common_filters` independently reconstruct descendant warehouse scope. Effect: a warehouse hierarchy filter includes/excludes different rows from the Oracle, especially when a warehouse is renamed or nested hierarchy changes. **Map:** GAP — current strategies use flat `SHOP-A`/`SHOP-B` warehouses and no hierarchy mutation.
  - **G5: The output channel corrupts or misattributes otherwise correct rows (OR)**
    - **BE-T1-19** `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/invoice_batches.py:_invoice_keys` paginates invoice families by day, posting time, and binary invoice name; `_read_invoice_page` slices already-rendered families. A cursor/tie or family-splitting mistake can omit or duplicate invoice rows in paged detail and CSV. Effect: exported profit does not equal on-screen/Oracle profit. **Map:** GAP — no invoice-pagination completeness law.
    - **BE-T1-20** `apps/khitmee_ops/khitmee_ops/profit_summary/export_service.py:_write_invoice_csv` recomputes the grand total in Python float row-by-row instead of taking one Oracle total, and `run_profit_csv_export` writes artifacts outside the database transaction before `_commit_completed_export`. Effect: CSV total drift or a fenced/stale artifact can reach a user. **Map:** GAP — no export-vs-Oracle artifact law.
    - **BE-T1-21** `apps/khitmee_ops/khitmee_ops/profit_summary/export_service.py:run_profit_csv_export` impersonates `requested_by` inside a worker and checks a permission fingerprint. If the fingerprint omits a relevant permission dimension or a share is created after the fingerprint but before generation, the artifact visibility differs from live Oracle visibility. **Map:** GAP — no permission-fingerprint completeness law.

### T1 Mermaid diagram

```mermaid
flowchart TD
  T1["T1 Wrong profit reaches user"] --> G1["OR: stored Set A wrong"]
  T1 --> G2["AND: dirty day trusted<br/>(invalidation fails + trust check accepts)"]
  T1 --> G3["OR: Set B replay incomplete/wrong"]
  T1 --> G4["OR: user/filter visibility mismatch"]
  T1 --> G5["OR: output channel corrupts rows"]

  G1 --> BE101["BE-T1-01 Set B certified as Set A"]
  G1 --> BE103["BE-T1-03 float/precision drift"]
  G1 --> BE106["BE-T1-06 bounded SLE mismatch"]
  G1 --> BE107["BE-T1-07 invoice SQL rewrite mismatch"]
  G2 --> BE110["BE-T1-10 master-data writer not invalidated"]
  G2 --> BE111["BE-T1-11 repost signature collision"]
  G2 --> BE112["BE-T1-12 cancel does not dirty summary"]
  G3 --> BE115["BE-T1-15 replay family incomplete"]
  G4 --> BE117["BE-T1-17 hidden-return/user mismatch"]
  G4 --> BE118["BE-T1-18 warehouse-scope mismatch"]
  G5 --> BE119["BE-T1-19 pagination omits/duplicates"]
  G5 --> BE120["BE-T1-20 CSV total/artifact mismatch"]
```

## T2 — Stock on hand or stock value is wrong

### T2 logic tree

- **T2: Stock on hand or stock value is wrong (OR)**
  - **G1: Concurrent writers interleave inside valuation/read-modify-write (AND: a required coordinate/mode is not held AND another writer commits in the unprotected window)**
    - **BE-T2-01** `apps/khitmee_ops/khitmee_ops/api/stock_locks.py:document_bin_pairs` / `sale_bin_pairs` / `transfer_bin_pairs` under-plan the affected coordinates (packed components, both transfer legs, rejected/supplied/tracked stock, transit or a warehouse resolved later by native validation). Effect: native valuation reads and writes outside the custom lock set. **Map:** GAP — no lock-coordinate completeness/model-conformance law.
    - **BE-T2-02** `apps/khitmee_ops/khitmee_ops/api/stock_locks.py:plan_stock_locks` classifies ordinary sales eligible for shared Item locks from advisory traits/company valuation, and `acquire_stock_plan` revalidates only a narrow set of fields. ADR-0003 itself notes Item Price, settings, product bundles and child tables are not protected by shared Item locks. Effect: mutable pricing/stock metadata can change under the lock plan. **Map:** GAP — no lock-protocol linearizability/metamorphic master-edit law.
    - **BE-T2-03** `apps/khitmee_ops/khitmee_ops/hooks.py:doc_events` installs before-submit locking for selected doctypes, but cancellation, Repost Item Valuation, background repost, reservation and direct/nonparticipant writers are not proven participants; ADR-0003 §6 explicitly leaves this uncertain. Effect: a nonparticipant inserts/reposts SLE before waiting on a Bin/Item and invalidates the absence/freshness proof. **Map:** GAP — no participating-writer inventory/conformance law.
    - **BE-T2-04** `apps/khitmee_ops/khitmee_ops/api/vouchers.py:_run_idempotent` resets a write-free preflight transaction, then `apps/khitmee_ops/khitmee_ops/api/stock_locks.py:acquire_stock_plan` assumes a fresh snapshot. Any caller-owned write, hook, or read that invalidates that proof can make locking reads evaluate stale/non-fresh state. Effect: valuation reads miss a concurrent committed SLE. **Map:** GAP — no fresh-snapshot visibility law; rollback ownership is currently an API contract, not a proven invariant.
  - **G2: A fast path skips or changes upstream validation/visibility (OR)**
    - **BE-T2-05** `apps/khitmee_ops/khitmee_ops/api/voucher_fastpath.py:proven_empty_future_sle_fastpath` can skip `update_qty_in_future_sle` and emulate only negative-qty validation if enabled. Both current call sites in `apps/khitmee_ops/khitmee_ops/api/vouchers.py:_create_sales_invoice` and `_create_direct_or_dispatch_transfer` pass `enabled=False`. Effect if ever enabled incorrectly: future SLEs are not reposted, corrupting subsequent valuation. **Map:** ASSUMPTION — the optimization remains disabled unless independently qualified; no current law proves the skip.
    - **BE-T2-06** `apps/khitmee_ops/khitmee_ops/api/voucher_fastpath.py:voucher_transaction_read_cache` wraps metadata reads; `_prefetch_sre_reserved_qty` reads Stock Reservation Entry totals once, `_make_get_or_make_bin_dispatcher` reuses locked Bin names, and `_make_read_dispatcher` caches callable results by arguments. If a writer not serialized by the same locks mutates reservations, bins, settings or hooks, the cache can be stale relative to native validation. Effect: stock availability/validation and Bin valuation use the wrong state. **Map:** GAP — no read-cache-vs-Oracle mutation law.
    - **BE-T2-07** `apps/khitmee_ops/khitmee_ops/api/voucher_fastpath.py:LegacyItemLinkSeed.reuse` assumes transaction write count and cache-bucket identity prove visibility equivalence. Raw SQL, savepoint rollback, or an extra app write can invalidate that assumption without changing those signals correctly. Effect: link validation sees the wrong batch/serial traits. **Map:** GAP — same proposed read-cache equivalence law as BE-T2-06.
  - **G3: Native posting computes or reverses value incorrectly under edge input (OR)**
    - **BE-T2-08** `apps/khitmee_ops/khitmee_ops/api/vouchers.py:_prepare_receive_transfer` allocates transfer receipt quantities using `flt` and conversion-factor division; partial serial/batch input is rejected, but multi-UOM/precision edges remain. Effect: transit is under/over-received or residual quantity is stranded. **Map:** GAP in current pack coverage — `erpnext.stock_conservation` is planned, but the protocol has no transfer operation.
    - **BE-T2-09** `apps/khitmee_ops/khitmee_ops/api/vouchers.py:_create_direct_or_dispatch_transfer` relies on native transfer posting to value target legs from source legs while custom locks are pre-acquired. If lock ordering or coordinate planning disturbs native source-before-target visibility, transfer value is wrong even when quantities are right. **Map:** `erpnext.stock_conservation` and `erpnext.stock_gl_match` — **LAW-PLANNED**, but transfer coverage is a GAP as in BE-T2-08.
    - **BE-T2-10** Cancellation/reversal of a voucher does not restore item/warehouse quantity/value. Relevant custom boundary: `apps/khitmee_ops/khitmee_ops/hooks.py:doc_events` routes cancel events to profit invalidation but not a stock-lock participation proof; actual reversal is native ERPNext. **Map:** `erpnext.cancel_inverse` — **LAW-PLANNED**.
    - **BE-T2-11** Stock ledger value and GL stock control diverge because money/quantity pass through binary float or inconsistent rounding. Model evidence: `erpnext.model.float_valuation` is the planned canary. In application code the risk enters through `flt`-heavy voucher and report paths such as `apps/khitmee_ops/khitmee_ops/api/payloads.py:_money` and `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:buying_amount_from_sle_pair`. **Map:** `erpnext.stock_gl_match` plus planned canary `erpnext.model.float_valuation` — **LAW-PLANNED + CANARY-PLANNED**.
  - **G4: A posted voucher is lost/duplicated/half-posted (OR)** — see T3; stock is a downstream victim of the same atomicity failures.
  - **G5: Unsupported direct writers or restores mutate ledger state outside the protocol (AND: writer bypasses hooks AND no reconciliation detects it)**
    - **BE-T2-12** Direct SQL, restoration, or customization writes SLE/GL/Bin without passing `apps/khitmee_ops/khitmee_ops/api/stock_locks.py:lock_stock_voucher_before_submit` or profit hooks. Effect: arbitrary undetected stock drift. **Map:** ASSUMPTION — direct database writers are outside the supported trust base; production nightly `erpnext.stock_gl_match`/`stock_conservation` is the planned detection.

### T2 Mermaid diagram

```mermaid
flowchart TD
  T2["T2 Stock quantity/value wrong"] --> G1["AND: missing lock/mode + concurrent commit"]
  T2 --> G2["OR: fast path changes validation/visibility"]
  T2 --> G3["OR: edge valuation/reversal wrong"]
  T2 --> G4["OR: posting atomicity failure (see T3)"]
  T2 --> G5["AND: unsupported writer + no reconciliation"]

  G1 --> BE201["BE-T2-01 coordinates under-planned"]
  G1 --> BE202["BE-T2-02 shared-lock metadata mutation"]
  G1 --> BE203["BE-T2-03 nonparticipant writer"]
  G1 --> BE204["BE-T2-04 stale snapshot accepted as fresh"]
  G2 --> BE205["BE-T2-05 future-SLE skip (disabled assumption)"]
  G2 --> BE206["BE-T2-06 read cache stale"]
  G3 --> BE208["BE-T2-08 transfer qty/UOM edge"]
  G3 --> BE210["BE-T2-10 cancel not inverse"]
  G3 --> BE211["BE-T2-11 stock/GL value mismatch"]
```

## T3 — A posted sale is lost, duplicated, or half-posted

### T3 logic tree

- **T3: A posted sale is lost, duplicated, or half-posted (OR)**
  - **G1: Client replay/idempotency binds the wrong intent (OR)**
    - **BE-T3-01** `apps/khitmee_ops/khitmee_ops/api/payloads.py:_canonical_item` omits item rate, and `apps/khitmee_ops/khitmee_ops/api/vouchers.py:submit_sale` builds `request_fingerprint` without rate even when `override_rate` makes rate material. Effect: a retry with a different price is treated as the same sale and returns the original receipt instead of a conflict; the intended sale is lost and the wrong economic terms can be accepted. **Map:** GAP — no idempotency payload-completeness law.
    - **BE-T3-02** `apps/khitmee_ops/khitmee_ops/api/payloads.py:request_fingerprint` sorts item rows and canonicalizes qty through binary `float`. Row order can affect valuation/rounding when duplicate items or allocation order matters, and float canonicalization can collapse distinct decimal input. Effect: a materially different retry is treated as a duplicate. **Map:** GAP — same proposed idempotency law.
    - **BE-T3-03** `apps/khitmee_ops/khitmee_ops/api/payloads.py:idempotency_key` scopes keys by user. A shared client voucher ID reused under a second cashier intentionally creates a second namespace. Effect: business-level duplicate if the client assumes the ID is globally unique. **Map:** ASSUMPTION — client IDs are unique per cashier or the business accepts user-scoped deduplication.
  - **G2: Synchronous posting atomicity or recovery fails (AND: outcome becomes ambiguous AND replay does not resolve to exactly one committed invoice)**
    - **BE-T3-04** `apps/khitmee_ops/khitmee_ops/api/vouchers.py:_run_idempotent` reserves the key, creates the invoice, and binds it in one database transaction; `_execute_with_deadlock_retry` retries after rollback. A crash after commit but before response is intended to be recovered by `_lookup_idempotency`/`_wait_for_idempotent_document`, but no kernel law/fault-injection proof covers the ambiguity matrix. Effect: duplicate post, lost post, or unresolved outcome. **Map:** GAP — no exactly-once posting law with process/network fault injection.
    - **BE-T3-05** `apps/khitmee_ops/khitmee_ops/api/invoice_series.py:_reserve` uses a separate site database connection and commits independently when `khitmee_independent_invoice_series` is enabled. `counter_series_reservation` is default-off, and ADR-0003 says it must remain off absent owner approval. Effect if enabled: numbering gaps/reordered issuance; audit rows survive invoice rollback. **Map:** ASSUMPTION — flag remains off. No law qualifies the experimental numbering contract.
    - **BE-T3-06** `apps/khitmee_ops/khitmee_ops/api/vouchers.py:_create_sales_invoice` depends on `doc.insert()`/native submit remaining inside the caller's transaction. Any upstream or customization `frappe.db.commit()` inside validation/posting splits invoice, SLE, GL, idempotency binding, and series state. Effect: half-posted sale. **Map:** ASSUMPTION — ERPNext/native hooks do not commit mid-request; no runtime contract currently proves it.
    - **BE-T3-07** `apps/khitmee_ops/khitmee_ops/api/vouchers.py:sync_counter_autopay_payment` can take `_can_fast_sync_autopay_totals` and zero outstanding/change amounts without full recalculation. Effect: payment/GL state can be economically half-posted even when stock posts exactly once. **Map:** `erpnext.double_entry` — **LAW-PLANNED**, but payment/POS coverage is absent from the current operation protocol.
  - **G3: Background posting handoff loses, duplicates, or alters the sale (OR)**
    - **BE-T3-08** `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:_wake` treats Redis only as a wake-up and `dispatch_pending_sales` rediscovers committed rows once per minute. If scheduler/dispatcher stops, accepted sales remain pending indefinitely; if wake-up redelivery and claim fencing misbehave, duplicate attempts occur. Effect: lost-in-practice sale or duplicate posting. **Map:** GAP — no durable-queue recovery/liveness law.
    - **BE-T3-09** `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:_claim` and `_post` use row locks, claim tokens, and idempotency binding to fence retries. A crash before/after `_post` commit, claim expiry while the first worker still posts, or ambiguous commit is not fault-injected. Effect: duplicate invoice, missing invoice, or permanent `needs_review`. **Map:** GAP — no exactly-once/crash-recovery law.
    - **BE-T3-10** `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:_validate_terms` runs only after `doc.insert()`, and `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:_post` explicitly relies on rollback to roll back the invoice number. A native or custom naming side effect implemented through a separate connection, nontransactional cache, direct series write, or external hook can survive that rollback. Effect: failed validation leaves consumed/reordered numbering or audit state even when invoice rows roll back, and a later retry can collide or appear half-posted. **Map:** GAP — no naming-series atomicity law.
    - **BE-T3-11** `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:_post` impersonates `request.cashier`, rechecks permissions in `check_scope`, and restores the prior actor in `post_next_sale`. A missed permission dimension, disabled-role change, or incorrect restore can make the worker post as the wrong principal. Effect: unauthorized or wrongly attributed sale. **Map:** GAP — no worker user-context/permission-equivalence law.
    - **BE-T3-12** `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:accept` freezes `business_date` at acceptance and `_post.check_scope` rejects a different server posting date. Around midnight/timezone changes, a valid accepted sale terminally fails instead of posting. Effect: sale is lost operationally even though failure is intentionally conservative. **Map:** GAP — no day-boundary posting-contract law; current `DAY_BOUNDARY` generator covers profit dates, not queued business-date semantics.
    - **BE-T3-13** `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:accept` uses the `KHM-SALE-ACCEPT-` `getseries` call as the serialization device for its pending-count check. Correctness depends on upstream `getseries` row locking remaining transactional, no early commit releasing that lock, and every admission using the same serialized path; none of those properties is currently proved. Effect: concurrent acceptances can exceed the configured queue bound, making later sales lost/rejected or delayed beyond the business contract. **Map:** GAP — no queue-admission serializability law.
  - **G4: Cancellation/correction does not preserve a single logical sale (OR)**
    - **BE-T3-14** Native cancellation reversal fails to reverse exactly the original invoice rows, GL, stock, and summary effects; custom summary invalidation is BE-T1-12. **Map:** `erpnext.cancel_inverse` — **LAW-PLANNED**.
    - **BE-T3-15** `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:accept` permits `corrects_client_voucher_id` only for a failed request owned by the cashier. If a terminal failure is misclassified or the original later posts after all, correction can create a second logical sale. **Map:** GAP — no correction-linkage state-machine law.

### T3 Mermaid diagram

```mermaid
flowchart TD
  T3["T3 Sale lost/duplicated/half-posted"] --> G1["OR: replay binds wrong intent"]
  T3 --> G2["AND: ambiguous sync outcome + replay not exactly once"]
  T3 --> G3["OR: background handoff alters/loses sale"]
  T3 --> G4["OR: cancel/correction not single logical sale"]

  G1 --> BE301["BE-T3-01 override rate absent from fingerprint"]
  G1 --> BE302["BE-T3-02 rows sorted/qty floated"]
  G2 --> BE304["BE-T3-04 sync crash ambiguity unproven"]
  G2 --> BE305["BE-T3-05 independent series side-commit (off)"]
  G2 --> BE306["BE-T3-06 mid-request commit assumption"]
  G3 --> BE308["BE-T3-08 wake/scheduler loss"]
  G3 --> BE309["BE-T3-09 claim/crash fencing unproven"]
  G3 --> BE310["BE-T3-10 numbering survives rollback"]
  G3 --> BE311["BE-T3-11 wrong worker user context"]
  G3 --> BE312["BE-T3-12 midnight business-date failure"]
  G4 --> BE314["BE-T3-14 cancel not inverse"]
  G4 --> BE315["BE-T3-15 correction double-sale"]
```

## Cross-cutting assumptions explicitly relied on

1. **Supported writers only.** Stock/financial tables are mutated only through Frappe/ERPNext ORM paths and supported Khitmee APIs, never direct SQL or unreviewed customizations. This covers BE-T1-13 and BE-T2-12.
2. **Future-SLE fast path remains off.** `proven_empty_future_sle_fastpath(..., enabled=False)` remains true at every production call site until a dedicated qualification law exists. This covers BE-T2-05 only while the configuration/code invariant holds.
3. **Independent numbering remains off.** `khitmee_independent_invoice_series` remains disabled because ADR-0003 records observable numbering-contract changes. This covers BE-T3-05 only while the flag remains off.
4. **No mid-request native commit.** ERPNext/Frappe/native lifecycle hooks do not call `frappe.db.commit()` inside voucher validation/submission. This is required by ADR-0002/0006 and covers BE-T3-06 as an assumption, not evidence.
5. **Scheduler and queue workers exist in production.** The once-per-minute dispatcher is a liveness dependency for background sales; correctness under crash/redelivery is still a GAP (BE-T3-08/09).
6. **ERPNext Oracle, MariaDB transaction semantics, Python Decimal, kernel, and trusted launcher are trust base.** This is inherited from ADR-0011 §8.

## Reading the FMEA

`docs/verification/fmea.csv` ranks all basic events by RPN (`severity × likelihood × detectability`). Detectability uses the FMEA direction: **1 means current evidence almost certainly detects the event; 10 means current evidence almost certainly misses it**. Because the ERPNext pack laws are planned but not implemented on this branch, even events marked `LAW-PLANNED` do not receive low detectability scores unless an existing live gate or direct planned canary covers the exact mechanism.
