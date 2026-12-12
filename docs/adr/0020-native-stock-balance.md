# ADR 0020 — Native Stock Balance report

Status: Accepted

## Context

Stock Balance is one of the manager reports that still falls back to the Python ERPNext oracle. On the wave-2 2 vCPU / 2 GiB shape the fallback is large enough to fail under concurrent use and can contribute to Gunicorn worker memory pressure.

The wave-3 bottleneck measurement in `docs/verification/edge-wave3-stock-balance-bottleneck.json` covered both manager windows (1 day and 30 days), all six fixture warehouses, and both closing-entry modes. Measured cold core latency was 2.32-11.23 seconds. Peak process memory growth was 78.7-86.6 MiB per fresh probe process. Closing-balance and stock-ledger row retrieval alone accounted for 32.4-75.6% of core latency; in the slowest ignore-closing shape the stock-ledger scan returned about 241k rows and accounted for 75.6% of the 11.23 second report. This passes the wave-3 materiality gate.

ERPNext v16.60 computes Stock Balance by selecting closing balances when a completed Stock Closing Entry exists, streaming stock-ledger rows ordered by `(posting_datetime, creation)`, merging consecutive Adjustment Entry rows by `(voucher, item, warehouse)`, treating opening vouchers specially, resetting balances for Stock Reconciliation rows, rounding through Frappe `flt`, filtering zero-transaction rows, adding reserved stock, and appending Frappe's totals row. Correct parity includes row insertion order, column order, row-key order, floating-point behavior, the report metadata, and the fact that the current upstream implementation rounds the string `currency` field through `flt` and therefore emits `0.0` for it.

## Decision

Implement Stock Balance natively in Rust inside the reporting engine, following the `khitmee-profit` pattern. The native path is limited to the certified manager shape:

- `company`, required;
- `from_date` and `to_date`, required as ISO dates with `from_date <= to_date`;
- optional one warehouse, including the one-element array shape produced by the MultiSelectList UI;
- `ignore_closing_balance`;
- `include_zero_stock_items`;
- `valuation_field_type` absent, `Currency`, or `Float`;
- `ignore_prepared_report` when the database report still has `prepared_report = 1`.

The implementation reads the same closing-entry selection, closing-balance rows, stock-ledger rows, opening-voucher set, Stock Reconciliation counts, adjustment vouchers, warehouse nested-set range, reserved-stock totals, report metadata, permissions, precision, rounding method, and company currency from MariaDB. It streams the stock-ledger scan, preserves first-insertion row order, reproduces Adjustment Entry netting and reconciliation balance resets, applies the configured Frappe rounding method and float precision, emits the same column dictionaries and row-key order, and computes the totals row in the same column-then-row accumulation order.

The native path fails closed to ERPNext for unsupported filters, multiple warehouses, inventory dimensions, prepared-report reads, non-English translations, restricted or ambiguous permissions, masked reference-doctype fields, custom report definitions, ageing/variant/alternate-UOM/dimension-wise shapes, missing master data, and any shape it cannot prove exact. Comparators and tolerances are not widened.

## Consequences

- Oracle behavior remains the correctness reference; unsupported or uncertain inputs proxy to ERPNext.
- The Python row scan and object materialization are removed for certified manager shapes, while output rows required by the report are still produced exactly.
- `execution_time` remains implementation-local timing evidence rather than a parity field, consistent with the existing report contract.
- Accepted after the live oracle differential, Stock Balance parity gate, offline Rust tests, byte-level HTTP comparison, and paired latency/memory receipt were committed in docs/verification/edge-wave3-stock-balance.json.
