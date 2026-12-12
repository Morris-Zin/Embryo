# ADR 0018 — Material Transfer stock-adjustment `against` is nondeterministic

Status: Proposed

## Context

Direct Material Transfer posting can leave a small stock-value residual between two warehouse stock accounts. ERPNext merges the residual into the company's stock-adjustment account. Edge currently detects this case when the source and target warehouse accounts differ, returns `transfer_adjustment_account_order`, and lets ERPNext post the voucher.

The unresolved parity question is the GL `against` text on that stock-adjustment row. The field does not change the debit or credit amount, account balance, SLE, Bin, quantity, or valuation. It is nevertheless part of the exact GL row contract used by the Edge/ERPNext differential verifier.

## Evidence

The pinned `frappe/erpnext:v16.60.0` oracle has this chain of behavior:

1. `StockLedgerEntry.autoname` assigns every SLE a lowercase ten-character hash name produced by `frappe.generate_hash`, which the pinned Frappe implementation derives from `secrets.token_hex`; it is deliberately random rather than derived from voucher inputs.
2. `StockController.get_stock_ledger_details` reads the voucher's SLE rows through `(voucher_type, voucher_no, is_cancelled)` with no `ORDER BY`.
3. MariaDB chooses `voucher_no_voucher_type_index` for that read. InnoDB secondary-index entries carry the primary key, so the observed row order follows the random SLE hash name for otherwise equal index keys. This order is an implementation artifact, not an SQL ordering contract.
4. GL generation iterates each item's SLE rows in that unordered result order. For a transfer leg it emits one warehouse-account row and one stock-adjustment counterpart row.
5. `merge_similar_entries` merges GL rows by account and other accounting dimensions, but its merge key excludes `against`. The first stock-adjustment row encountered therefore supplies the surviving merged row's `against`.
6. Consequently, the surviving value is the source warehouse stock account when the outward leg's random hash sorts first and the target warehouse stock account when the inward leg's random hash sorts first.

A rollback-only probe repeated identical semantic payloads without committing writes. Across 120 ERPNext postings at 3, 20, and 50 lines, the first leg returned for the first item was the lexicographically smaller random hash 120/120 times. Where an adjustment row existed, its `against` equaled the account corresponding to that first leg in 88/88 cases. Repeating seed 43 at 20 lines four times flipped between `Stock - Dist Hub 1 - KMD` and `Stock - Shop 2 - KMD` in exact correlation with the random leg names. A second probe replaced only the SLE autonames with controlled values inside the rollback transaction: with the source leg assigned the lower hash, `against` was the source account; with the target leg assigned the lower hash, `against` was the target account, in 8/8 controlled postings. The same payload therefore does not determine the oracle output.

The detailed measurements are in `docs/verification/edge-wave2-large-transfer-native-bottleneck.json`; raw probe output is under `docs/verification/raw/edge-wave2-large-transfer-native-probe-frequency.json`.

The cost is material. In the rollback-only attribution run, estimated fallback totals were 441.8 ms at 20 lines, 1,031.6 ms at the seasonal 50-line shape, and 4,310.4 ms at 200 lines. Direct ERPNext posting accounted for 98.8-99.3% of those totals; Edge pre-fallback work accounted for only 0.7-1.1%. Forced-native internal rollback measurements, inflated by parity snapshot capture, were 11.2 ms, 19.7 ms, and 78.7 ms respectively. These numbers show why native transfer posting is valuable, but they do not make an incorrect `against` value acceptable.

## Decision required from the owner

Edge must not silently select one counterpart and declare exact ERPNext parity while the oracle remains input-nondeterministic. Until one of the contract changes below is explicitly approved, Edge keeps the existing fallback for a surviving stock-adjustment row between distinct warehouse stock accounts.

The guard is already minimal under exact GL parity:

- If no stock-adjustment row survives, there is no ambiguous field and native posting remains eligible.
- If both warehouses use the same stock account, the two possible counterpart strings are identical and native posting remains eligible.
- If a stock-adjustment row survives between distinct warehouse stock accounts, both counterpart values are possible oracle outputs for the same semantic input; no narrower input-only guard can distinguish them.

## Options

1. **Keep exact-row parity and the fallback.** This preserves accounting correctness and the unmodified ERPNext oracle, at the measured large-transfer latency cost.
2. **Amend the parity contract for this one field.** The owner may define a canonical Edge counterpart, or may accept either warehouse account only for the stock-adjustment row of a direct Material Transfer. This requires an explicit comparator contract change and owner sign-off; it is not approved by this ADR.
3. **Make ERPNext deterministic upstream.** Add an explicit ordering constraint to the stock-ledger read and implement the same rule in Edge. This changes or upgrades the oracle rather than reproducing the pinned oracle's present behavior. If this route is chosen, the ordering rule must cover the two legs of every item deterministically, and Edge must implement first-row merge semantics rather than choosing `against` from the residual sign.
4. **Treat the oracle result as a two-value equivalence class in verification.** This acknowledges upstream nondeterminism without canonicalizing production output. It still weakens exact-row evidence for the affected field and requires owner approval.

## Consequences

- No Rust implementation change is authorized by this ADR.
- The comparator and its exact `against` comparison remain unchanged while this ADR is proposed.
- GL remains balanced in every acceptable option; the open question is representational exactness of one descriptive field, not debit/credit correctness.
- If option 2 or 4 is approved later, the approval must name the exact voucher type, account, field, warehouses/account distinctness condition, and comparator normalization. If option 3 is approved, the pinned upstream version and migration evidence must be updated before the Edge guard is narrowed.
