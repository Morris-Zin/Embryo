# Dimensional analysis for money and quantity

Status: design prototype, not production enforcement
Scope: Khitmee counter APIs, Fast Gross Profit, and Daily Profit Summary code paths
Related: ADR-0001 (ERPNext Oracle), ADR-0011 (verification kernel)

## Why this needs units, not just numeric types

Most financial values in the app are `float`, `Decimal`, SQL numbers, or entries in a dynamic `frappe._dict`. The Python type therefore says nothing about whether a value is a transaction-UOM quantity, a stock-UOM quantity, transaction-currency money, company-currency money, a rate, or a percentage.

The most important existing unit pun is ERPNext Gross Profit's `qty`: in the profit-report row stream it is generally `stock_qty`, not the invoice line's transaction-UOM `qty`. Khitmee intentionally preserves that behavior because the unmodified ERPNext calculation is the **ERPNext Oracle**. A unit system therefore cannot simply rename every `qty` to transaction quantity; it has to model both the counter-input meaning and the profit-report meaning explicitly.

## Dimensions

Use a product-of-powers algebra over these dimensions:

| Dimension | Meaning | Examples in the app |
|---|---|---|
| `Money[currency]` | Money parameterized by currency. Important instantiations are `Money[txn]` (document/transaction currency) and `Money[base]` (company/base currency). | `amount`, `grand_total`, payment `amount`: usually `Money[txn]`; `base_amount`, `base_net_amount`, `selling_amount`, `buying_amount`, `gross_profit`, `stock_value`, `stock_value_difference`: profit/base money |
| `Qty[uom]` | A quantity in the transaction or user-selected UOM. | Counter request `qty`, Sales Invoice Item `qty`, transfer input `qty` |
| `StockQty` | A quantity in the item's stock UOM. | `stock_qty`, `actual_qty`, `transfer_qty`, SLE `actual_qty`/quantity fields, Bin quantities |
| `Rate[currency,uom] = Money[currency] / Qty[uom]` | Transaction selling or purchase rate. | Item Price `price_list_rate`, Sales Invoice Item `rate`, `base_rate` in ordinary invoice semantics |
| `StockRate[currency] = Money[currency] / StockQty` | Valuation-style rate. This is distinct from transaction `Rate` even when both are called `rate` or `base_rate` in dynamic rows. | `valuation_rate`, `incoming_rate`, Gross Profit `buying_rate`, average buying rate |
| `ConversionFactor[uom] = StockQty / Qty[uom]` | ERPNext UOM conversion factor for one item and UOM. | `conversion_factor` from `get_conversion_factor` / Stock Entry Detail |
| `CurrencyRate = Money[base] / Money[txn]` | Currency conversion rate. This is not the same kind of conversion factor as a UOM conversion factor. | Sales Invoice `conversion_rate` |
| `Percentage` | A dimensionless ratio scaled by 100. Kept tagged so it cannot be silently added to money or quantities. | `gross_profit_%` |

`StockQty` is intentionally not item-parameterized in this first design, matching the requested simplified model. Physically, quantities of different items are not commensurable even when both are in stock UOM. ERPNext reports nevertheless aggregate numeric quantities across items in a Warehouse/Monthly row; that is Oracle report semantics, not a proof that the sum has physical meaning. The lint should treat that aggregate as a report-display quantity and should not use it as a stock-conservation quantity.

## Legal algebra

Addition and subtraction require exactly the same dimension and the same parameters:

- `Money[c] + Money[c] -> Money[c]`
- `Qty[u] + Qty[u] -> Qty[u]`
- `StockQty + StockQty -> StockQty` for the same item/reporting convention
- `Percentage + Percentage -> Percentage`

Illegal examples:

- `Money[c] + Qty[u]`
- `Money[base] + Money[txn]`
- `Qty[u] + StockQty`
- `Qty[u] + Qty[v]` when `u != v`
- `Rate[c,u] + StockRate[c]`

Multiplication and division derive dimensions:

| Expression | Result | Notes |
|---|---|---|
| `Qty[u] * Rate[c,u]` | `Money[c]` | Invoice line amount before rounding/discount allocation details |
| `Qty[u] * ConversionFactor[u]` | `StockQty` | The only valid direct conversion from transaction quantity to stock quantity |
| `StockQty / ConversionFactor[u]` | `Qty[u]` | The inverse conversion, valid only for the same item/UOM conversion factor |
| `StockQty * StockRate[base]` | `Money[base]` | Valuation and buying-amount calculations |
| `Money[base] / StockQty` | `StockRate[base]` | Gross Profit valuation/base-rate derivation when report `qty` is stock quantity |
| `Money[c] / Money[c]` | dimensionless ratio | multiplying the ratio by `100` yields `Percentage` |
| `Money[txn] * CurrencyRate` | `Money[base]` | currency conversion; the inverse is division by `CurrencyRate` |
| `Qty[u] * CurrencyRate` | invalid | currency conversion must never become a UOM conversion |
| `Qty[u] * ConversionFactor[v]` | invalid unless `u = v` | static analysis usually cannot prove equality, so it must at least require an explicit conversion-factor operand |

The oracle's SLE buying-amount shortcut has the shape

```text
abs(previous_stock_value - matched_stock_value) * qty / abs(matched_qty)
```

This is dimensionally valid only when `qty` and `matched_qty` are both `StockQty`: the quantity factors cancel and the result is `Money[base]`. Passing transaction `Qty[u]` here is exactly the class of defect dimensional checking should catch.

## Rounding rules

Rounding never changes dimension, but the precision knob must match the dimension:

1. `currency_precision` may round `Money[...]` only.
2. `float_precision` may round `Qty[...]`, `StockQty`, rates, and other non-money numeric report values only when mirroring the Oracle.
3. A percentage may be rounded for display, but calling that currency precision is an Oracle compatibility quirk, not evidence that it is money.
4. Intermediate aggregation should use exact `Decimal` values where the code already does so (`profit_summary.query` and `rebuilder`). Rounding belongs at three explicit boundaries:
   - the Oracle-compatible per-line `flt(...)` points in Fast Gross Profit,
   - the decimal(18, 6) Daily Profit Summary storage boundary,
   - final report/API display formatting.
5. Conversion factors must not be locally re-rounded before converting quantities; the ERPNext configured value is part of the Oracle input.
6. `flt(x)` and conversions such as `float(x)`/`Decimal(str(x))` preserve the input dimension; they do not make a unitless value safe to use as money or quantity.
7. Tolerances are dimensional. A money tolerance must be derived from the currency precision or an explicit Oracle compatibility rule; a quantity tolerance must not be compared with a money tolerance.

## Inventory of real unit-mistake sites

These are places where a mistake is possible, not assertions that each line is currently wrong. Several are correct because they deliberately implement Oracle semantics; those are exactly the places most needing a machine-checkable unit annotation.

| # | Location | What could go wrong |
|---|---|---|
| 1 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:146-159` | Counter input treats `qty`, `uom`, and `rate` as independent floats. A rate is meaningful only per the selected UOM; changing UOM without repricing or rejecting the client rate changes money per stock unit. |
| 2 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:499-504` | Payment and invoice totals are compared with hard-coded `0.005`. That is a currency-scale tolerance, not a dimensionless constant, and can be wrong for a different currency precision. |
| 3 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:566-573` | Invoice payload forwards transaction `qty`, `uom`, and optional override `rate`. If a stock quantity ever reaches this payload as `qty`, ERPNext will convert it again by the UOM factor. |
| 4 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:643-670` | Transaction money and base money are compared after checking `conversion_rate ~= 1`. The dimensional correctness depends entirely on that guard remaining strict. |
| 5 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:685-699` | `payable_total` (transaction money) is written to payment amount and conditionally to base paid amount. A missing or weak currency guard can merge `Money[txn]` with `Money[base]`. |
| 6 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:808-827` | Transfer receipts sum `item.qty` across rows into `total_qty`; rows may have different UOMs, and the total is then passed through a money-shaped receipt field with `currency_precision=None`. |
| 7 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:919-925` | `_requested_stock_quantities` performs the required `Qty[uom] * ConversionFactor[uom] -> StockQty` conversion. Using `qty` already converted to stock units here would double-convert. |
| 8 | `apps/khitmee_ops/khitmee_ops/api/vouchers.py:977-1003` | Receipt allocation computes stock capacity, divides by `conversion_factor`, and writes both `qty` and `transfer_qty`. A wrong factor or rounding order directly misstates stock movement. |
| 9 | `apps/khitmee_ops/khitmee_ops/api/search.py:587-592` and `:667-669` | `_pick_price` may choose a price in requested UOM, stock UOM, or blank UOM, but the public response exposes only `rate`, not the rate's UOM. A caller can accidentally treat it as a stock-UOM rate. |
| 10 | `apps/khitmee_ops/khitmee_ops/api/payloads.py:74-88` and `:111-126` | `_qty` and `_money` erase dimensional provenance. Transfer quantity totals reuse the same receipt shape as money totals, relying on `currency_precision=None` rather than a quantity type. |
| 11 | `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:75-86` | Displayed `rates` and `amounts` are parallel arrays. There is no algebraic check that `amount[i]` is consistent with `qty[i] * rate[i]` in the same UOM/currency. |
| 12 | `apps/khitmee_ops/khitmee_ops/api/sale_posting.py:456-470` | Posting validation compares decimals but not dimensions: line amount is transaction money, payment amount is transaction money, quantity is transaction-UOM quantity, and rate is money per that UOM. |
| 13 | `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:1426-1475` | Profit contributions call the line value `qty` although the report stream generally carries stock quantity. A consumer can mistake it for invoice transaction `qty`. Precision checks also use one float precision for all quantities. |
| 14 | `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:1634-1686` | `base_rate = base_amount / qty` is `Money[base] / StockQty` in this report context, while the same field name in invoice semantics normally means money per transaction UOM. This is a high-risk field-name collision. |
| 15 | `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:1701-1710` | `gross_profit_%` is a percentage derived from money/money but rounded with `currency_precision`. This mirrors Oracle behavior; a dimensional checker should require an explicit exception rather than infer it is money. |
| 16 | `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:1931-1932` | Linked-return query explicitly selects `stock_qty AS qty`. Correct for Oracle parity, but a direct unit pun that static checking must understand rather than blindly trust the alias. |
| 17 | `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2090-2092` | Packed-item SQL selects `(-1 * qty) AS total_qty` and `(rate * qty) AS base_amount`. Sign, UOM, and currency semantics are coupled; a sign or unit mismatch produces plausible-looking money. |
| 18 | `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2223-2224` | Delivery-note valuation uses `SUM(stock_qty * incoming_rate)` and `SUM(stock_qty)`. This is dimensionally valid only because both quantities are `StockQty`; substituting transaction `qty` would corrupt the weighted average. |
| 19 | `apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2281-2288` | Billed share is `row.qty / delivered_qty` and must be dimensionless. It is valid only when both sides are the same stock quantity dimension; mixing invoice transaction qty with Delivery Note `stock_qty` inflates/deflates bundle cost. |
| 20 | `apps/khitmee_ops/khitmee_ops/profit_summary/query.py:394-401` and `:546-547` | Summary aggregation adds qty and money across stored/live rows, then divides rounded money by rounded qty to display rates. The additions require identical currency/quantity conventions, and the rate derivation inherits the report `qty` unit pun. |

## Enforcement options

### (a) Runtime wrapper types

Example shape: `Money(value, currency)`, `Qty(value, uom, item)`, `StockQty(value, item)`, with arithmetic operators implementing the algebra.

Advantages:

- strongest checking because actual currency/UOM values are available at runtime;
- can reject cross-currency and cross-UOM operations that static analysis cannot prove;
- makes conversion points explicit.

Costs and risks:

- very invasive at SQL, Frappe document, `frappe._dict`, JSON, and report boundaries;
- wrappers can leak into ERPNext internals that expect plain numbers, violating the immutability/Oracle-boundary style of the app;
- runtime allocation/operator overhead in Fast Gross Profit hot paths;
- serialization/deserialization needs a complete boundary migration before the types are trustworthy.

Migration cost: **high**. Practically every production module touched by money or quantity would need boundary conversion, and ERPNext-facing payloads would need immediate unwrap/rewrap logic.

### (b) `typing.NewType` + pyright strict

Example shape: `Money = NewType("Money", Decimal)`, `Qty = NewType("Qty", Decimal)`.

Advantages:

- no runtime overhead;
- explicit at function signatures;
- better than plain `float` for direct assignment mistakes.

Limitations:

- `NewType` is not dimensional algebra: `Qty * Rate` type-checks as the underlying numeric type unless every operation is hidden behind helper functions;
- parameterization by currency/UOM is not practical with `NewType`;
- pyright strict over dynamic Frappe/ERPNext row objects would produce a large unrelated migration;
- SQL aliases and dynamic dict keys remain invisible.

Migration cost: **medium-high**, with low incremental value until strict typing is adopted broadly. It is a poor fit for the dominant dynamic row style in this repository.

### (c) AST lint inferring units from ERPNext field names

A stdlib-`ast` lint can infer dimensions from names such as `amount`, `base_amount`, `rate`, `qty`, `stock_qty`, `conversion_factor`, `valuation_rate`, `incoming_rate`, and `stock_value_difference`; propagate them through assignments and arithmetic; and flag incompatible addition or assignment. It can run offline in the same style as `tools/fast_check.py` guardrails.

Advantages:

- zero runtime cost and no production behavior change;
- works incrementally and offline, matching the edit-tier verification philosophy in ADR-0011;
- catches exactly the dangerous pattern shape: unit-punned assignments, `Money + Qty`, missing conversion factor, and money/quantity precision mismatches;
- can be tuned with a small explicit allowlist for intentional Oracle compatibility puns.

Limitations:

- cannot prove equality of runtime currencies, UOMs, or items;
- dynamic rows and SQL strings require heuristics;
- `qty` is context-sensitive, so false positives are expected around deliberate Oracle aliases;
- it is a bug-class reducer, not a proof of correctness.

Migration cost: **low to moderate**. The initial cost is one standalone lint plus tests. Production migration can be incremental: first report-only, then a fast-check gate with a reviewed baseline/allowlist, then targeted naming or helper annotations only at ambiguous boundaries.

## Recommendation

Choose **option (c), an AST unit lint**, as the first enforcement layer. It fits the repository's offline guardrail model, does not perturb Oracle-sensitive runtime code, and can be improved iteratively from measured false positives. Do not choose runtime wrappers as the first step: they are the most correct runtime model but too invasive for code that must remain close to the ERPNext Oracle. Do not rely on `NewType` alone: it cannot express multiplication/division algebra or currency/UOM parameters.

The recommended production end state is layered:

1. AST lint as a fast offline gate for broad dimensional mistakes.
2. A tiny number of explicit runtime assertions at trust boundaries where runtime UOM/currency equality matters (for example transfer conversion and autopay currency guards), without wrapping all numbers.
3. Optional typed helper functions only for conversion operations (`qty_to_stock_qty`, `stock_qty_to_qty`, `convert_currency`) if later evidence shows repeated confusion.

## Prototype output and false-positive classification

Command: `python tools/verify/units_lint.py` (exit 1 because prototype findings exist)

```text
apps/khitmee_ops/khitmee_ops/api/voucher_fastpath.py:580: unit-assign-mismatch: target expects Qty but expression is StockQty
apps/khitmee_ops/khitmee_ops/api/vouchers.py:662: unit-merge-mismatch: conditional operands have incompatible units Money[base] and Money[txn]
apps/khitmee_ops/khitmee_ops/api/vouchers.py:666: unit-add-mismatch: cannot add/subtract Money[base] and Money[txn]
apps/khitmee_ops/khitmee_ops/api/vouchers.py:692: unit-merge-mismatch: conditional operands have incompatible units Money[base] and Money[txn]
apps/khitmee_ops/khitmee_ops/api/vouchers.py:816: unit-assign-mismatch: target expects StockQty but expression is Qty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:486: unit-dict-mismatch: field 'qty' expects Qty but value is StockQty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:949: unit-assign-mismatch: target expects Money[?]/Qty but expression is Money[base]/StockQty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:1201: unit-rounding-mismatch: currency_precision rounds Percentage
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:1681: unit-assign-mismatch: target expects Money[base]/StockQty but expression is Money[base]/Qty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:1708: unit-rounding-mismatch: currency_precision rounds Percentage
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2378: unit-return-mismatch: function should return Money[base] but expression is Money[base]*Qty/StockQty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2389: unit-return-mismatch: function should return Money[base] but expression is Money[base]*Qty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2426: unit-dict-mismatch: field 'qty' expects Qty but value is StockQty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2579: unit-dict-mismatch: field 'qty' expects Qty but value is StockQty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2693: unit-assign-mismatch: target expects Money[?]/Qty but expression is Money[base]/StockQty
apps/khitmee_ops/khitmee_ops/khitmee_ops/report/fast_gross_profit/fast_gross_profit.py:2712: unit-assign-mismatch: target expects Money[?]/Qty but expression is Money[base]/StockQty
apps/khitmee_ops/khitmee_ops/profit_summary/query.py:399: unit-add-mismatch: cannot add/subtract StockQty and Qty
apps/khitmee_ops/khitmee_ops/profit_summary/query.py:546: unit-dict-mismatch: field 'avg._selling_rate' expects Money[base]/StockQty but value is Money[base]/Qty
apps/khitmee_ops/khitmee_ops/profit_summary/query.py:547: unit-dict-mismatch: field 'valuation_rate' expects Money[base]/StockQty but value is Money[base]/Qty
apps/khitmee_ops/khitmee_ops/profit_summary/rebuilder.py:129: unit-add-mismatch: cannot add/subtract StockQty and Qty
units-lint: 20 finding(s) in 24 file(s)
```

### Classification

The 20 findings split into **1 real low-severity issue candidate** and **19 false positives**. No ledger-corrupting defect was confirmed by this prototype.

| Finding(s) | Classification | Reason |
|---|---|---|
| `api/vouchers.py:816` | **Real issue candidate, low severity/display-only** | Stock-transfer receipt `total_qty` sums transaction-UOM `item.qty` across rows. Rows can use different UOMs, so the displayed total is not a well-defined physical quantity. It does not affect stock ledger quantities, which use ERPNext's row conversion logic. |
| `api/voucher_fastpath.py:580` | False positive: local naming | Local variable `qty` holds `reserved_qty`, already a stock quantity. It is only stored in the reservation map; no missing conversion was found. |
| `api/vouchers.py:662`, `:666`, `:692` | False positive: runtime currency guard | These transaction/base-money comparisons are inside the strict `conversion_rate ~= 1` fast-path guard and failure falls back to ERPNext's full totals calculation. The lint does not model that runtime proof. |
| `fast_gross_profit.py:486` | False positive: intentional SLE normalization | Compact matched-SLE rows deliberately store `actual_qty` under the oracle-shaped key `qty`. |
| `fast_gross_profit.py:1681`, `:2378`, `:2426`, `:2579`; `profit_summary/query.py:399`, `:546-547`; `profit_summary/rebuilder.py:129` | False positive: Oracle/report `qty` is `StockQty` | ERPNext v16 Gross Profit selects `SalesInvoiceItem.stock_qty.as_("qty")`. These expressions are correct once that context is known; the prototype treats every field named `qty` as transaction quantity. |
| `fast_gross_profit.py:1201`, `:1708` | False positive: intentional Oracle rounding compatibility | ERPNext rounds gross-profit percentages with `currency_precision`. This is dimensionally odd but required to match the ERPNext Oracle and should become an explicit allowlist exception. |
| `fast_gross_profit.py:949`, `:2693`, `:2712` | False positive: generic local rate names | `rate`, `in_rate`, and `fallback_rate` hold stock/valuation rates in these scopes. The calculation uses them consistently; the names are merely too generic for the lexical heuristic. |
| `fast_gross_profit.py:2389` | False positive: upstream misleading name | `incoming_amount` is named like money but `get_buying_amount_from_so_dn` returns a weighted average incoming rate (`SUM(stock_qty * incoming_rate) / SUM(stock_qty)`). Multiplying by stock quantity is therefore correct. |

False-positive root causes total 19: 9 Oracle/report `qty` aliases, 2 intentional Oracle percentage-rounding cases, 3 runtime-guarded currency comparisons, 4 overly generic local variable names, and 1 upstream misleading `incoming_amount` name.

### What the prototype missed

The prototype is deliberately incomplete:

- It does not parse SQL expressions inside string constants, so SQL-side weighted averages and aliases are only inferred when they re-enter Python row access.
- It cannot prove runtime UOM, item, or currency equality.
- It has no interprocedural type propagation beyond a few function-name return heuristics.
- It does not detect hard-coded dimensional tolerances such as the `0.005` money tolerance in `api/vouchers.py:503-504`.
- It does not check business identities such as `amount == qty * rate` because ERPNext line amounts also include discounts, taxes, and Oracle-specific allocation behavior.
- It treats all transaction UOMs as one `Qty` family, so it cannot directly prove the mixed-UOM transfer-receipt total; that finding was confirmed by reading the code, not by parameter-level UOM inference.

### Prototype verdict

The prototype is useful enough to justify the recommended path, but not yet enough to wire into `fast_check` as a hard gate. Before gating, it needs (1) a context declaration for Oracle-shaped rows where `qty` means `StockQty`, (2) a small reviewed allowlist for Oracle percentage rounding and guarded currency comparisons, and (3) tests pinned to the current false-positive classes. After that, residual findings like the transfer-receipt quantity total can be handled as either explicit display exceptions or small production fixes.
