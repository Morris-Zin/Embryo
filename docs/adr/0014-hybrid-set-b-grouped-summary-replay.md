# ADR 0014: Bounded hybrid Set B replay for grouped profit summaries

Status: Proposed

## Context

ADR-0001 split Gross Profit into certified clean-day stored contributions (Set A) and whole-invoice replay candidates (Set B). The first grouped-summary implementation treated the presence of any visible Set B invoice as a whole-report Python fallback. In the one-year perf fixture, replay candidates occur on most days, so ordinary Warehouse and Monthly windows almost never used the grouped-report architecture even though nearly all invoice contributions were already certified clean data.

## Decision

Grouped Fast Gross Profit keeps the ADR-0001 clean-day proof unchanged and composes two kinds of contributions in one repeatable-read snapshot:

1. SQL-grouped stored rows for certified clean data.
2. Exactly replayed rows for visible, in-budget Set B invoices.

The replay input is fetched as a bounded multi-result batch: Sales Invoice rows with their item and valuation metadata, packed-item components, linked return rows in the visible window, and voucher-scoped Stock Ledger Entry rows. The Rust replay then applies ERPNext's whole-invoice ordering and buying-amount rules before merging the resulting decimal contributions with stored rows. Grouping, first-seen ordering, totals, precision, and response formatting are performed only after that merge.

Set B replay remains fail-closed. It delegates to the ERPNext Oracle for unsupported or ambiguous shapes, including non-update-stock rows that are not simple product-bundle lines, debit-note or dropship rows, delivery-note-backed rows, serial or batch valuation, missing item or warehouse identity, non-finite rates, exact stock-ordering ties, absent exact ledger context, and invoice or family sizes above the configured budgets.

For voucher SLE valuation, the shortcut predecessor `stock_value - stock_value_difference` is used only when ERPNext's custom report logic considers it safe. Near-zero or rounding-ambiguous keys fetch the exact predecessor in batches. Average-rate boundary rows are fetched only when the exact predecessor is absent or zero; when the matched SLE is already after the invoice line posting datetime, the boundary is derived from the immediate predecessor because no later row can participate in ERPNext's `posting_datetime <= line posting` boundary query. FIFO/LIFO queues implement ERPNext's bin consumption order and near-zero rounding, including zero-valued dilution when consumption exceeds available stock. Moving Average uses the boundary valuation rate. If that boundary does not yield a rate, the same batched context resolution applies ERPNext's last non-negative valuation-rate SLE excluding the current voucher before the item-master `valuation_rate`/`standard_rate` fallback. Because that last-rate query is a strictly filtered form of the boundary query, an absent boundary needs no second lookup, and a non-current-voucher boundary with a non-negative valuation rate is itself the required last-rate row. If the exact shape still cannot be reproduced, the report falls back rather than approximating.

Exact `(item_code, warehouse, posting_datetime, creation)` ordering ties are detected across all non-cancelled SLEs. The SQL probe uses indexed `(item_code, warehouse)` equality plus the candidate posting datetime set and filters the superset back to exact candidate tuples in Rust; this preserves the Oracle tie semantics without the row-constructor `IN` plan that scanned the large ledger inefficiently.

The grouped-report wire object follows the ERPNext/Frappe shape and key insertion order: `_link_titles`, then `message`, with `result`, `columns`, `message`, `chart`, `report_summary`, `skip_total_row`, `status`, `execution_time`, and `add_total_row`. `execution_time` remains inherently implementation-local and is excluded from canonical parity comparison.

## Consequences

- Clean grouped-report windows retain the existing native path.
- Windows with ordinary numbers of visible replay candidates no longer pay a whole-report Python fallback.
- Unsupported invoice families still take the exact Oracle path; no comparator tolerance or parity guard is widened.
- Replay cost is bounded by the invoice and family budgets. Pathological windows beyond those budgets remain Python fallback work by design.
- The response key order now depends on serde_json's `preserve_order` feature. JSON object order is not semantic for clients, but preserving it makes differential wire inspection closer to Frappe.
- Invoice-grouped detail output has separate column construction and is not claimed by this ADR beyond preserving its existing canonical parity behavior.
