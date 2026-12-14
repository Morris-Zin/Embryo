# ADR 0024 — Native Financial Statements (P&L, Balance Sheet, Cash Flow)

Status: Accepted

## Context

On the 2 vCPU / 2 GiB radical deployment profile (256 MiB Gunicorn backend worker, 128 MiB Edge container, 96 MiB MariaDB InnoDB buffer pool, no RQ worker), running **Profit and Loss Statement** for Fiscal Year 2026 (`filter_based_on = "Fiscal Year"`, `periodicity = "Yearly"`, company `"Khit Me Distribution"`) on the 2,974,528-row GL fixture causes the 256 MiB Gunicorn worker to be SIGKILLed by the OOM killer, returning HTTP 502. Frappe subsequently auto-flips `tabReport.prepared_report = 1`, which hangs indefinitely because no RQ worker runs in the radical profile. **Balance Sheet** and **Cash Flow** share the same upstream engine (`erpnext/accounts/report/financial_statements.py`) and exhibit the same failure mode.

Read-only bottleneck evidence was captured on the shared `khitmee-perf` stack in a memory-isolated sidecar container (`SET SESSION TRANSACTION READ ONLY`, commits disabled; full receipt in `docs/verification/edge-financial-statements-bottleneck.json`):

| Case | Window | Periodicity | Wall (s) | Peak RSS (MiB) | GL rows materialized | Output rows | Dominant bottleneck |
| --- | --- | --- | ---: | ---: | ---: | ---: | --- |
| `pnl-1m-yearly` | 1m | Yearly | 5.59 | 182.6 | 118,362 | 13 | `get_accounting_entries` 96.3% |
| `pnl-1m-monthly` | 1m | Monthly | 5.30 | 186.0 | 118,362 | 13 | `get_accounting_entries` 90.9% |
| `pnl-1y-yearly` | 1y | Yearly | 96.09 | 813.8 | 1,253,164 | 13 | `get_accounting_entries` 97.9% (3.18x limit) |
| `pnl-1y-monthly` | 1y | Monthly | 99.05 | 818.6 | 1,253,164 | 13 | `get_accounting_entries` 95.7% (3.20x limit) |
| `bs-1m-yearly` | 1m | Yearly | 142.40 | 1,221.8 | 1,475,799 | 16 | `get_accounting_entries` 98.0% (4.77x limit) |
| `bs-1m-monthly` | 1m | Monthly | 171.46 | 1,225.8 | 1,475,799 | 16 | `get_accounting_entries` 98.1% (4.79x limit) |
| `bs-1y-yearly` | 1y | Yearly | 150.21 | 1,293.6 | 1,567,942 | 16 | `get_accounting_entries` 98.4% (5.05x limit) |
| `bs-1y-monthly` | 1y | Monthly | 156.47 | 1,293.2 | 1,567,942 | 16 | `get_accounting_entries` 93.8% (5.05x limit) |
| `cf-1m-yearly` | 1m | Yearly | 77.31 | 182.0 | 118,362 | 18 | `cf_account_type_gl_data` 92.9% |
| `cf-1m-monthly` | 1m | Monthly | 82.21 | 185.6 | 118,362 | 18 | `cf_account_type_gl_data` 93.5% |
| `cf-1y-yearly` | 1y | Yearly | 166.91 | 814.0 | 1,253,164 | 18 | `gae` 52.6% + `cf_acct_type` 45.6% (3.18x limit) |
| `cf-1y-monthly` | 1y | Monthly | >180.67 | 818.5 | 1,253,164 | aborted | Exceeded 180s Nginx timeout after 18/84 queries (3.20x limit) |

Two bottlenecks dominate (both far above the 15% materiality gate):

1. **Primary OOM and latency bottleneck (`erpnext/accounts/report/financial_statements.py:664, 687-761`)**: `set_gl_entries_by_account` calls `get_accounting_entries(..., group_by_account=False)` -> `query.run(as_dict=True)`, materializing 1.25M–1.57M `frappe._dict` rows in Python to emit 13–18 summary rows. `tracemalloc` on `pnl-1m-yearly` attributes **85.86%** of peak Python heap to this single call (`MySQLdb/cursors.py` 41.77%, `frappe/database/database.py:516` `_dict` construction 39.57%, `MySQLdb/times.py:134` dates 4.52%), scaling linearly (~0.66 KiB RSS/row) to 814–1,294 MiB RSS (3.18x–5.05x the 256 MiB worker limit). Even a 1-month Balance Sheet hits 1,222 MiB because Balance Sheet passes `only_current_fiscal_year=False` and the fixture has zero Period Closing Vouchers.
2. **Secondary Cash Flow latency bottleneck (`erpnext/accounts/report/cash_flow/cash_flow.py:285-308`)**: `get_account_type_based_gl_data` executes 7 separate SQL queries per period (84 queries for 1y Monthly) whose `EXPLAIN` plan joins `tabAccount -> tabGL Entry` via the single-column `account` index, causing millions of random primary-key lookups (~72–77 s per period, exceeding the 180 s Nginx timeout on 1y Monthly).

## Considered Options

- **(a) Native Edge financial statements in `khitmee-profit` (Chosen)**: Route `Profit and Loss Statement`, `Balance Sheet`, and `Cash Flow` in `khitmee-edge` to a new `financial_statements` module in `khitmee-profit`, executing a single-pass `REPEATABLE READ` read-only SQL `GROUP BY` aggregation per `(account, period_bucket, fiscal_year)` (plus cancellation/PCV/opening flags for Cash Flow) in MariaDB and constructing the exact Frappe query-report wire payload in Rust. Fail closed to ERPNext Oracle whenever exact parity cannot be proven.
- **(b) Supported-seam Python change aggregating in SQL**: ERPNext exposes no supported hook to replace `financial_statements.get_accounting_entries` or `cash_flow.get_account_type_based_gl_data` without monkey-patching ERPNext core (explicitly forbidden) or duplicating entire custom Script Reports that still execute inside the 256 MiB Python Gunicorn worker and compete with Desk requests.

Option (a) eliminates Python GL row materialization completely, keeps Edge memory flat (~4–6 MiB vs 814–1,294 MiB), collapses Cash Flow's 7–84 separate account-type queries into the same single SQL pass, requires zero ERPNext patches, and matches the established native report architecture of ADR-0020 and ADR-0022.

## Decision

Implement native **Profit and Loss Statement**, **Balance Sheet**, and **Cash Flow** in `backend-rust/crates/khitmee-profit/src/financial_statements.rs`, wired through `khitmee-profit/src/lib.rs`, `khitmee-proto/src/wire.rs`, and `khitmee-edge/src/router.rs`.

### SQL Aggregation Strategy

Execute one `REPEATABLE READ` consistent-snapshot read-only grouped query over `tabGL Entry` per report call, bucketing `posting_date` into period indices via SQL `CASE` expressions and grouping by `(account, bucket, fiscal_year)` (plus `is_cancelled`, `voucher_type = 'Period Closing Voucher'`, `is_opening = 'Yes'` for Cash Flow) with `ORDER BY NULL`.

Empirical `EXPLAIN` and timing on `khitmee-perf-db-1` proved that forcing a date index is 2.6x–2.8x slower on full-year scans (42–49 s vs 16.5–17.5 s) because the non-covering secondary index triggers 2.57M random PK lookups on the 96 MiB InnoDB buffer pool, whereas on narrow windows (`<= 62 days`, e.g., 1-month P&L and Cash Flow without opening balance) forcing the ERPNext core index `posting_date_company_index` cuts query time from ~13–16 s down to ~2.1 s. The SQL generator therefore uses `FORCE INDEX (posting_date_company_index)` only for bounded short windows (`<= 62 days`) and leaves wider windows and Balance Sheet unhinted for MariaDB's sequential clustered PK scan, returning ~10–120 aggregated rows (<20 KiB) instead of 1.25M–1.57M raw rows.

### Certified Envelope and Fail-Closed Fallback Boundaries

The native path handles requests only when every parity invariant is verified, falling back cleanly to ERPNext Oracle (`EngineOutcome::Fallback`) otherwise:

- **Supported reports**: `Profit and Loss Statement`, `Balance Sheet`, `Cash Flow` (must be enabled `Script Report` on `GL Entry`, `add_total_row = 0`, `snapshot_report = 0`, `json` empty, and `prepared_report = 0` or `ignore_prepared_report = 1`).
- **Supported filters**: `company` (required), `filter_based_on` (`"Fiscal Year"` or `"Date Range"`), `from_fiscal_year`/`to_fiscal_year` or `period_start_date`/`period_end_date`, `periodicity` (`"Monthly"`, `"Quarterly"`, `"Half-Yearly"`, `"Yearly"`), `accumulated_values`, `include_default_book_entries`, `selected_view` (`"Report"` or absent), `show_zero_values`, `ignore_account_closing_balance` (Balance Sheet), `show_opening_and_closing_balance` (Cash Flow), and standard Frappe Desk UI parameters (`is_tree`, `parent_field`, `js_filters` with Link permission checks).
- **Mandatory fail-closed fallbacks**:
  - Any accounting dimension (`tabAccounting Dimension` non-empty) or cost center / project / finance book / presentation currency / report template / non-default `selected_view` (`"Growth"` or `"Margin"`) / `period_start_date` or `period_end_date` missing or invalid / unknown truthy filter.
  - `company.default_finance_book` configured non-empty.
  - Any submitted `Period Closing Voucher` on Balance Sheet when `ignore_account_closing_balance` is false (or any `Account Closing Balance` path).
  - Non-`en`/`en-US` user or system language (verified `en-GB` formats September as `Sept` vs `Sep`), `show_title_field_in_link = 1` on `Account` or `Currency`, `custom_columns` or `user` override.
  - Restricted users (`is_restricted`, `user_permissions`, `if_owner`-only `GL Entry` grants, missing `report` grant, `tabDocShare`, masked `GL Entry` fields, or Link filter permission gaps).
  - Missing master data (company currency, fiscal years, currency `fraction_units`, or any GL account not mapped under a single root account `(lft, rgt)`).

### Exact Wire Parity Details

- `QueryReportResponse.skip_total_row` is widened from `i32` to `serde_json::Value` because P&L and Balance Sheet return a 6-tuple whose 6th element (`primitive_summary`) is placed into `skip_total_row` as a float when non-zero (and `0` when zero), whereas Cash Flow returns a 5-tuple (`0`).
- Preserves upstream `build_period_list` label semantics (P&L/Balance Sheet pass `accumulated_values=False` to `get_period_list`; Cash Flow passes `bool(filters.accumulated_values)`), exact JSON key insertion order (`serde_json` `preserve_order`), `float_precision or 2` in Balance Sheet `check_opening_balance`, `flt(..., 3)` in `prepare_data`, unclosed profit/loss mutation prior to `get_report_summary`, and Cash Flow's exact `is_cancelled` behavior, `Depreciation` dual-row inclusion, `indent` numeric types (`0.0` vs `1`), `datasets[:-2]` chart slicing, and `show_opening_and_closing_balance` row sequence.

## Consequences

- Peak memory for all P&L, Balance Sheet, and Cash Flow queries drops from 814–1,294 MiB (OOM-killing the 256 MiB worker) to a few MiB inside the 128 MiB Edge container, with zero Gunicorn worker involvement and zero `prepared_report=1` auto-flips.
- Full-year P&L, Balance Sheet, and Cash Flow latencies drop from 96–181+ s to ~16–18 s (and 1-month P&L/CF to ~1–3 s), well inside Gunicorn and Nginx timeouts.
- Exact differential parity is proven in `tools/rust_oracle_diff.py` (`--sections fs --require-rust-handled`), verifying `columns`, `result`, `message`, `chart`, `report_summary`, `skip_total_row`, `status`, and `add_total_row` against the unmodified ERPNext v16.60.0 Oracle with zero persisted writes.
