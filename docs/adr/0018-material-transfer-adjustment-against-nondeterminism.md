# ADR 0018 — Material Transfer stock-adjustment `against` is nondeterministic

Status: Accepted

## Context

Direct Material Transfer posting can leave a small stock-value residual between two warehouse stock accounts. ERPNext merges the residual into the company's stock-adjustment account. Before this decision, Edge detected this case when the source and target warehouse accounts differed, returned `transfer_adjustment_account_order`, and let ERPNext post the voucher.

The representational parity question is the GL `against` text on that stock-adjustment row. The field does not change the debit or credit amount, account balance, SLE, Bin, quantity, or valuation. It is nevertheless part of the exact GL row contract used by the Edge/ERPNext differential verifier.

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

## Decision

The owner approved option B: a narrow representational exception to exact-row GL comparison. Edge posts the proven shape natively and deterministically uses the source warehouse stock account as the stock-adjustment row's `against`. The comparator treats either warehouse stock account as equivalent only under all of these conditions:

1. The voucher is a submitted direct Material Transfer, not a transit dispatch or receipt.
2. Every detail row uses the same single source/target warehouse pair as the stock-entry header.
3. Warehouse resolution verifies two distinct stock accounts after applying ERPNext's nearest-parent warehouse-account inheritance and the company default; item-wise inventory accounting is not enabled.
4. The GL shape has exactly one source-account credit row, exactly one target-account debit row, and exactly one separate nonzero row on the company stock-adjustment account. The stock-adjustment account differs from both stock accounts.
5. Before any normalized copy is sorted or compared, each side's raw `against` value is independently verified to be either that side's source stock account or target stock account.
6. Every other field, every other row, row counts, and all balance checks remain exact.

The comparator records accepted cases as `against_equivalence` in the voucher report. The exception does not apply to same-account transfers because those have no representational ambiguity, nor to zero-residual transfers because no adjustment row exists. Edge keeps the `transfer_adjustment_account_order` fallback for account collisions, ambiguous mappings, extra costs, split accounting dimensions, unexpected rows, or any other shape outside the proven contract.

The guard remains minimal outside the approved exception:

- If no stock-adjustment row survives, there is no ambiguous field and native posting remains eligible.
- If both warehouses use the same stock account, the two possible counterpart strings are identical and native posting remains eligible.
- If a stock-adjustment row survives between distinct warehouse stock accounts, both counterpart values are possible oracle outputs for the same semantic input; no narrower input-only guard can distinguish them.

## Options

1. **Keep exact-row parity and the fallback.** This preserves accounting correctness and the unmodified ERPNext oracle, at the measured large-transfer latency cost.
2. **Amend the parity contract for this one field.** Selected as the owner-approved option B: Edge canonicalizes production output to the source account, while verification accepts either warehouse account only for the stock-adjustment row of the proven direct Material Transfer shape.
3. **Make ERPNext deterministic upstream.** Add an explicit ordering constraint to the stock-ledger read and implement the same rule in Edge. This changes or upgrades the oracle rather than reproducing the pinned oracle's present behavior. If this route is chosen, the ordering rule must cover the two legs of every item deterministically, and Edge must implement first-row merge semantics rather than choosing `against` from the residual sign.
4. **Treat the oracle result as a two-value equivalence class in verification.** This acknowledges upstream nondeterminism without canonicalizing production output. Option B uses this verification mechanism together with a deterministic Edge source-account counterpart.

## Consequences

- Native transfer posting is authorized only for the exact conditions in the Decision section; all other ambiguous or unexpected shapes keep the fallback.
- The comparator exception is limited to the validated residual row's `against` value. It is auditable through `against_equivalence` report events and does not relax any amount, account, cost-center, row-count, SLE, Bin, PLE, series, idempotency, rollback, or HTTP comparison.
- GL remains balanced in every acceptable option; the exception concerns representational exactness of one descriptive field, not debit/credit correctness.
- ERPNext's General Ledger excludes `against` from grouping and totals, and reposting does not use it (`erpnext accounts/report/general_ledger/general_ledger.py:498-506,606-625,801`; `erpnext accounts/utils.py:1911-1947`). The accepted values therefore have no accounting-balance or reposting effect.
- Widening the exception beyond the approved shape, changing the canonical production counterpart, or making ERPNext deterministic upstream requires a new owner decision and updated verification evidence.
