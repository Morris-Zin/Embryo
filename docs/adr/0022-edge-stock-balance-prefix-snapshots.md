# ADR 0022 — Edge-owned verified prefix snapshots for Stock Balance ignore-closing

Status: Accepted

## Context

Native Stock Balance (ADR-0020) eliminated Python worker overhead for certified manager shapes, bringing closing-entry shapes down to 1-3 seconds. However, `ignore_closing_balance = 1` remained the slowest completing manager report at ~15 seconds on the 2 vCPU / 2 GiB perf stack (Shop 1, 1d and 30d windows).

Phase 1 attribution (`docs/verification/n1-sb-ignore-closing-bottleneck.json`) established that 98.5% of end-to-end latency on `perf/edge-wave3` (`c9ce32cc`) comes from reading all 241,336 Shop 1 Stock Ledger Entry rows (~50k 16 KiB clustered table pages, ~800 MiB) twice per request: first in `preflight_scan_counts` (~7.06 s) and again in the main `tabStock Ledger Entry JOIN tabItem` scan (~7.91 s). Prior query-plan experiments (index forcing, item-first driving, split concurrent ranges, and MariaDB MRR/BKA) were all neutral or worse because target-warehouse rows are physically interleaved across the 726.6 MiB clustered table.

## Decision

Introduce an Edge-owned, LZ4-compressed binary prefix snapshot store (`khitmee-profit::stock_snapshot`) under `KHITMEE_STOCK_SNAPSHOT_DIR` (default `{sites_dir}/{site}/private/files/khitmee_stock_balance_snapshots`), requiring zero MariaDB DDL and zero MariaDB writes.

For a certified warehouse-scoped `ignore_closing_balance = 1` query over `[from_date, to_date]`:

1. **Mathematical exactness**: Every SLE with `posting_date <= D` (where `D < from_date` and `D < site_today`) updates only `opening_qty`, `opening_val`, `bal_qty`, `bal_val`, `val_rate`, and first-seen `(item_code, warehouse)` row insertion order — independent of `from_date` and `to_date`. Storing exact row order and raw IEEE-754 `f64` bit patterns (`to_le_bytes`) at `D` and replaying live tail SLEs in `[D + 1 ..= to_date]` reproduces full-history floating-point summation, valuation rates, and row order bit-for-bit.
2. **Fail-closed freshness proof inside one `REPEATABLE READ` consistent snapshot**: A snapshot at `D` is used only when all of the following match live MariaDB state in the same read-only snapshot transaction as the tail scan:
   - all three `Repost Item Valuation` dirty-range triggers are installed in `information_schema.TRIGGERS`;
   - zero blocking (`Queued`, `In Progress`, `Failed`) `Repost Item Valuation` rows exist on `<= D`, and the cumulative completed-repost signature `(count, max_modified, BIT_XOR(CRC32))` matches the stamp;
   - zero unprocessed `tabKhitmee Profit Dirty Range` rows cover `<= D`;
   - every calendar day from the first SLE through `D` in `tabKhitmee Profit Day State` is `clean` with `built_generation == dirty_generation` and matches the day-state count, `SUM(dirty_generation)`, and `BIT_XOR(CRC32)` digest;
   - a covering-index scan on `khitmee_sle_company_cancelled_date_wh` (`company, is_cancelled, warehouse, posting_date` + InnoDB PK suffix `name`) matches the exact non-cancelled SLE count and `BIT_XOR(CRC32(warehouse|posting_date|name))` PK digest on `<= D` (~65 ms, zero table page reads);
   - `tabItem` `(COUNT(*), MAX(modified))`, sorted warehouse descendants, `rounding_method`, `adjustment_vouchers` SHA-256 digest, and serialized `reco_counts` SHA-256 digest all match the stamp;
   - every replayed tail SLE satisfies `posting_datetime.date() == posting_date` and `posting_datetime > snapshot.max_posting_datetime`, and no adjustment-entry voucher straddles the `D -> D + 1` boundary.
3. **Resource bounds**: Tail scan rows are bounded via a covering-index count (`<= 400,000`) and distinct balance keys are bounded during replay (`<= 12,000`), replacing the 7-second full-history `preflight_scan_counts` on snapshot hits while preserving fail-closed fallback on oversized shapes.
4. **Maintenance and invalidation**: The dirty-range scheduler (`khitmee-scheduler`) proactively invalidates snapshots `>= dirty_date` on dirty-range expansion and dirty-day rebuilds, and runs a read-only incremental maintenance lane that advances target checkpoints (`site_today - 1/31` and `max_sle_date - 1/31`) from the latest prior verified snapshot. Read-through prefix capture also populates clean `from_date - 1` snapshots on cold misses. Per-scope retention is capped at 12 files (~4 MiB compressed per warehouse), and all writes are atomic (`tmp` + `rename`) and non-fatal on read-only filesystems.

Any missing snapshot, stamp drift, blocking repost, backdated entry, boundary anomaly, or file corruption fails closed to the existing full live scan with zero comparator or tolerance changes.

## Consequences

- `ignore_closing_balance = 1` latency on Shop 1 drops from 17.95 s to 0.183 s on 1d (98.0x faster, -98.98%) and from 18.00 s to 0.865 s on 30d (20.8x faster, -95.19%) in paired ABBA (8 samples/arm), with 48.1 MiB Edge RSS inside the 128 MiB ceiling and 856 KiB total on-disk snapshot storage.
- No MariaDB schema changes, triggers, or writes are added; shared read-only verification databases remain untouched (0 persisted writes).
- Closing-entry Stock Balance, company-wide fallback budgets, and all voucher/transfer/GL/PLE/invoice-detail paths are unchanged.
- Accepted on the paired ABBA, masked byte-identical HTTP parity vs the ERPNext oracle, rollback `rust_oracle_diff --sections gp sb permissions`, offline `fast-check`, and locked release Rust workspace test receipt in `docs/verification/n1-sb-ignore-closing.json`.
