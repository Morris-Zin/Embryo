# ERPNext/Khitmee domain pack — implementation contract (ADR 0011 increment 3)

Read first: `docs/adr/0011-verification-kernel.md` (sections 2, 3, 5, 11, 13), `docs/adr/0001-daily-profit-summary-and-erpnext-oracle.md`, `GLOSSARY.md`, `tools/verify/CONTRACT.md` (ground rules and "Pack layout"), and the toy pack `tools/verify/packs/toyledger/` as the reference shape.

## Ground rules

- All kernel ground rules apply (tabs, repo ruff config `--config apps/khitmee_ops/pyproject.toml`, unittest, tests < 2 s, fail closed).
- **This pack may import Frappe/ERPNext only inside `world_bench.py` and `oracle.py`, and only lazily inside functions.** Every other module (laws, generators, model world) must import cleanly on a machine without Frappe, so offline tests run in CI.
- **No live bench runs by workers.** Shards write code and offline tests against `ModelWorld` or local fakes. The orchestrator runs live validation on an isolated stack under an autoloop lease.
- Money is `Decimal`, never float. Quantities are `Decimal`.
- Pack layout: one module per law in `laws/`, one JSON per canary in `canaries/`, shared helpers elsewhere.

## World protocol — `tools/verify/packs/erpnext/protocol.py` (owned by orchestrator)

Every law talks to the system only through this protocol. Two implementations exist: `ModelWorld` (pure-Python reference model, offline) and `BenchWorld` (real Frappe site, live).

## Shards

### E1 — bench world · `world_bench.py`, `tests/test_erpnext_world_bench.py`
`BenchWorld` implementing the protocol on a **disposable** Frappe site with **isolated job state** (ADR §11): own site/database, own queue/Redis namespace, `reset()` restores a template and then **verifies** a reset fingerprint (table counts for GL Entry, Stock Ledger Entry, Sales Invoice, Daily Profit Summary doctypes, and empty queues), raising `KernelError` if it does not match. Use whitelisted Khitmee/ERPNext APIs (`khitmee_ops.api.sale_posting`, `vouchers`) to post; never monkey-patch. All Frappe imports lazy. Offline tests use a fake `frappe` module object injected via a constructor parameter. Document the live setup steps in a module docstring.

### E2 — oracle adapter · `oracle.py`, `tests/test_erpnext_oracle.py`
`profit_oracle(world, filters) -> list[dict]` returns unmodified ERPNext Gross Profit rows for the same filters, user and precision. Wraps `tools/fast_verify.py`'s `StockOracleCache` for offline/cached use **only** where ADR §5 allows; PR-tier live use must run fresh (mark results `fresh=True`, never reuse). Also `compare_profit(actual_rows, oracle_rows) -> list[str]` (differences, empty = equal) built on `fast_verify.compare_gross_profit_reports` / `compare_financial_reports`. Offline tests with recorded row fixtures.

### E3 — shop-day generators · `strategies.py`, `tests/test_erpnext_strategies.py`
Hypothesis strategies producing `Operation` sequences (see protocol): sales (1–N lines, multi-UOM, discounts), partial and full returns of earlier sales, cancels, backdated postings, valuation-rate changes (purchase receipts at new rates), day/timezone-boundary posting times, precision edge amounts. Every strategy must also emit the coverage class names it exercises (constants in `strategies.py`: `SALE`, `MULTI_LINE`, `PARTIAL_RETURN`, `FULL_RETURN`, `CANCEL`, `BACKDATED`, `VALUATION_CHANGE`, `DAY_BOUNDARY`, `PRECISION_EDGE`). Generated operations must be *valid by construction* (returns reference earlier sales, quantities available) so laws do not mostly reject.

### E4 — model world · `world_model.py`, `tests/test_erpnext_world_model.py`
`ModelWorld`: an in-memory reference implementation of the protocol (GL entries, stock ledger with moving-average valuation, sales/returns/cancels, a Daily Profit Summary that follows ADR-0001's Clean Set A / Replay Candidate / Dirty Range rules, and a `profit_query` + `oracle_profit` that compute gross profit directly). Plus defective variants for canaries: `ModelWorld.unbalanced_gl`, `.stock_leak_on_return`, `.summary_counts_set_b` (includes a replay candidate in the stored summary), `.float_valuation`. This is the offline world laws are tested against.

### E5 — ledger laws · `laws/double_entry.py`, `laws/stock_conservation.py`, `laws/stock_gl_match.py`, `laws/cancel_inverse.py`, `tests/test_erpnext_ledger_laws.py`
Invariant/inverse laws from ADR §2: Σ debit = Σ credit per voucher and overall; stock in − out = on hand per item and warehouse; stock-ledger value = GL stock account value; submit then cancel restores balances and stock. Each law declares `required_classes` from E3's constants and `world="erpnext.model"` (the orchestrator remaps to bench for live runs). Tests use local fake contexts and a tiny fake world implementing the protocol (do not import E4).

The double-entry law checks that active submitted document names match the observed GL voucher names. The stock conservation law computes expected receipt, sale, return, and cancellation effects from submitted operations. It compares both the active stock movements per voucher and the on-hand quantities with those expectations. Their coverage labels follow these checks and describe active sales or returns whose records were observed.

### E6 — profit laws · `laws/clean_set_a_additivity.py`, `laws/complete_query_differential.py`, `laws/sale_return_zero_profit.py`, `tests/test_erpnext_profit_laws.py`
Clean Set A additivity (sum of certified Clean Set A summary contributions over any day range equals the same contributions computed directly; never claims stored summaries alone equal the Oracle); complete-query differential (`world.profit_query(filters)` equals `world.oracle_profit(filters)` under identical filters, user, precision; `live=True`, `needs_bench=False` for the model world variant and a second law id `*.live` with `needs_bench=True, live=True`); a sale followed by its full return contributes zero profit. Tests as in E5.

### E7 — pack wiring and canaries · `__init__.py`, `laws/__init__.py`, `canaries/__init__.py`, `canaries/*.json`, `tests/test_erpnext_pack.py`
`register(registry)`: registers worlds `erpnext.model` (+ the defective model variants `erpnext.model.<defect>`) and, only when Frappe is importable and an env var `KHITMEE_VERIFY_BENCH_SITE` is set, `erpnext.bench`; discovers laws like the toy pack. One canary JSON per defective model variant naming the law(s) that must kill it. Tests: pack imports and registers without Frappe; every canary references an existing law id and world name.
