# Khitmee-Edge Radical Backend Optimization — Session Handoff

**Branch:** `perf/backend-3x-radical` (branched from `main` at `d19ed981`) — Draft PR [#264](https://github.com/Morris-Zin/Embryo/pull/264)
**WIP Continuation Branch:** `wip/phase4-core-profit-pipeline` (pushed to `origin` — contains in-progress Phase 4B multi-statement `khitmee-core`, batched `khitmee-profit`, and `internal_scheduler.py`)
**Target:** Theoretical speed-of-light backend (`<5ms` 10L / `<45ms` 200L sales, `<0.8ms` counter reads, `<2ms` GP summaries, `<5s` full-year CSV export, `<500 MiB` loaded fleet RAM) with 100% **ERPNext Oracle** behavioral parity (zero edits to `erpnext/`, `frappe/`, frozen `profile-2gb*.yaml`, or `tools/verify/`).

---

## 0. Phase 4 Status Snapshot (Signed-Off vs In-Progress WIP)

### Phase 4A — Committed & Signed Off CLEAN on `perf/backend-3x-radical`
1. **Zero-TCP Unix Domain Sockets, Production Dockerfile & `<500 MiB` Fleet (`architect`, verified `#108`)**:
   - Added pure-Rust `lz4_flex 0.11.7` (`backend-rust/Cargo.toml` / `Cargo.lock`) for `>2 GB/s` clean-day CSV segment streaming.
   - Added 2-stage production `backend-rust/Dockerfile` (`rust:slim` + `lld` → `debian:trixie-slim`, UID `1000:1000`, GLIBC 2.41).
   - Wired dual Unix domain sockets: `MariaDB ↔ khitmee-edge` (`/run/mysqld/mysqld.sock` + `SET SESSION transaction_isolation = 'REPEATABLE-READ'` once in `after_connect`, automatic TCP fallback) and `Nginx ↔ khitmee-edge` (`unix:/run/khitmee-sock/edge.sock`, `keepalive 64`, `keepalive_requests 10000`, Docker DNS `resolver 127.0.0.11`, `TCP_NODELAY`).
   - Tuned `perf-suite/docker/profile-2gb-radical.yaml` ceiling to **784 MiB** (projected loaded peak **~450–485 MiB**, >51% below `999.6 MiB` baseline): `db` `384m` (`96M` InnoDB BP), `backend` `256m` (`PYTHONMALLOC=malloc`, `MALLOC_ARENA_MAX=2`, `MALLOC_TRIM_THRESHOLD_=65536`, `--workers=1 --threads=2`, no `--preload`), `khitmee-edge` `64m`, `redis-cache` `40m`, `redis-queue` `24m` (`noeviction`), `frontend` `16m`.
   - Verified: `khitmee-proto` + `khitmee-edge` **12/12 PASS (0 warnings)**, `test_profiles.py` **18/18 OK**, `RADICAL_COMPOSE_VALID`.
2. **Sub-Millisecond Counter Reads (`rust-read`, verified `#108`)**:
   - Added compact zero-stale `CustomerArena` (`35.4 KiB` for 500 customers, `WHERE disabled = 0` watermark, single-flight fresh watermark inside lock, fail-closed on `Customer`/`Customer Group`/`Territory` User Permissions).
   - Eliminated `COM_STMT_PREPARE`/`COM_STMT_CLOSE` across all hot read paths via strictly typed SQLi-safe `sql_escape.rs` + `sqlx::raw_sql` (`COM_QUERY`).
   - Collapsed `get_counter_context` from 6–9 sequential SQL queries → **1 single `COM_QUERY` `UNION ALL`** + `0.01 ms` `CustomerArena`; zero-alloc `CatalogArena` ranking (`0 unsafe`).
   - Verified: `khitmee-read` + `khitmee-proto` **40/40 PASS (0 warnings)**, **10/10** live `oracle_vectors.json`.
3. **Seasonal Qualification & Peak-Ceiling Harness (`verify-accel`, verified `#111`)**:
   - Wired additive `--profile 2gb-radical` / `--runtime-profile radical-2gb` into `perf-suite/scripts/up.sh` and `perf-suite/seasonal/qualify_2gb.sh` (plus diagnostic `--skip-restore`, peak stress rates `150|200|250|300` vpm, fail-closed `restarts > 0` & `seasonal-verification.json` checks, zero edits to frozen profiles).
   - Added `docker-build` to `tools/dev_fast_sync.sh` and `radical-check` / `--export-probe` to `tools/dev_loop.py`.
   - Verified: `test_qualify.py` **85/85 OK**, `test_profiles.py` **18/18 OK**, `bash -n` PASS.

### Phase 4B — Saved on WIP Branch `wip/phase4-core-profit-pipeline` (Finish Next Session!)
To keep `perf/backend-3x-radical` (PR #264) 100% green and compilable when session quota hit 15%, in-flight Phase 4B edits were saved cleanly to `origin/wip/phase4-core-profit-pipeline`:
1. **`khitmee-core` multi-statement pipelining (`sql_literal.rs`, `sql_batch.rs`, `engine.rs`)**: +1,637 lines of typed text-protocol `append_*` pipelined batch SQL builders already written; only `engine.rs` call sites need to finish switching from old `insert_*` helpers to `append_*` + `SLE_UNION_CHUNK` and `push_sql_opt_str` for `&Option<String>` remarks (`~10 min` to finish compiling & pass `cargo test -p khitmee-core` + `rust_oracle_diff.py` targeting `<5ms` 10L / `<45ms` 200L!).
2. **`khitmee-profit` batched GP + Clean-Day `lz4_flex` Segment Store (`sql_batch.rs`, `summary.rs`, `invoice_detail.rs`, `authz.rs`, `rounding.rs`)**: Batched SQL collapse already compiles cleanly; finish adding `src/segment_store.rs` using `lz4_flex` (already added to `Cargo.toml`) and wire into `export.rs` + `scheduler.rs` for `<5s` full-year CSV export!
3. **`apps/khitmee_ops/khitmee_ops/api/internal_scheduler.py` + `test_internal_scheduler_unit.py`**: Token-authenticated internal trigger endpoints for `repost_entries` & `dispatch_pending_sales` (`5/5` unit tests PASS, `ruff` 0 errors, `fast-check` **9/9 PASS in 29.48s**; ready to cherry-pick directly onto `perf/backend-3x-radical` after verifier audit).

### Critical Live Microsecond Profile Findings (`#113`, Read Before Editing Phase 4B!)
- **`khitmee-core` `COM_STMT_PREPARE` Proof (Massive Win Confirmed):**
  - Round 3 executes `13` uncached `COM_STMT_PREPARE`s on every sale (`+101.9 ms` tax on 13L, `+76.0 ms` on 47L, **`+337.2 ms` on 199L**!).
  - Direct MariaDB execution for 200 items is only **`~19 ms` total** (`lock_items_200 = 1.49 ms`, `lock_bins_200 = 2.56 ms`, `prior_sle_UNION_L1 = 14.79 ms`; `SELECT 1` TCP RTT = `68 µs`). Finishing `raw_sql` + multi-statement pipelining in `khitmee-core` will decisively hit `<5 / <15 / <45 ms`!
- **`khitmee-profit` GP & Live 1-Year CSV Export Finding (CRITICAL!):**
  - `gp_warehouse_30d` / `gp_monthly_30d` run `21` SQL statements with `1–2` on-disk temp tables (`information_schema.TRIGGERS = 0.71 ms` + ~10–12 sequential Set B replay SELECTs) — already being collapsed in `wip/phase4-core-profit-pipeline`.
  - **1-year CSV export fallback bug found live:** On `bench-loadtest.localhost`, `si_total = 360,035`, `si_returns = 7,140` (~20 unlinked returns/day → **0 return-free days in the entire year!**), `si_linked_returns = 5`, `si_debit_notes = 0`, `day_state_clean = 704/704`. Current `export.rs` rejected any window with `is_return=1` (`fallback reason=return_or_debit_note`), causing 100% of 1d/30d/1y exports to fall back! **Fix in Phase 4B:** Do NOT reject unlinked `is_return=1` (excluded when `include_returned_invoices=0`, straightforward when `=1`), and natively fold the 5 linked returns via `apply_linked_return_fold` inside `export.rs` + `segment_store.rs` so 100% of exports run natively in Rust!

> **Immediate Resume Command (Next Session):**
> ```powershell
> git checkout perf/backend-3x-radical
> git merge --no-ff wip/phase4-core-profit-pipeline   # or cherry-pick per crate
> # 1. Finish khitmee-core/src/engine.rs append_* call sites -> cargo test -p khitmee-core
> # 2. Finish khitmee-profit/src/segment_store.rs (lz4_flex) -> cargo test -p khitmee-profit
> # 3. Verify internal_scheduler.py + fast-check
> # 4. Rebuild Linux release + recreate db/khitmee-edge/frontend with UDS volumes:
> #    wsl -d KhitmeeERPNext -- bash -lc "cd /mnt/e/Khitmee-ERPNext && bash tools/dev_fast_sync.sh rust --profile release && bash perf-suite/scripts/up.sh --profile 2gb-radical"
> # 5. Run rust_oracle_diff.py (29/29) + micro_30s + live CSV export + qualify_2gb.sh --runtime-profile radical-2gb (smoke -> 100/125/250+ vpm) + perf_parity.py --require-db + verify --tier pr!
> ```

---

## 1. What We Did & Why

### Root-Cause Diagnosis (Why Incremental Python Tweaks Hit a Wall)
Profiling `d19ed981` on the 2-vCPU / 2-GiB `khitmee-perf` envelope (360k Sales Invoices, 1.2M SLEs, 2.46M GL Entries, 7.5 GiB active InnoDB tables vs 320 MiB buffer pool) exposed three structural walls:
1. **Frappe ORM & SQL Amplification on Writes:** A 200-line `submit_sale` executed **5,024–6,147 SQL statements** (`2,493 ms` HTTP / `7,561 ms` profiled sidecar), spending **~81% of Python CPU** in Frappe ORM/PyPika/`get_cached_doc`/`get_meta` plumbing and only ~6% in actual business/valuation logic.
2. **Critical-Section Lock Contention:** Holding `tabSeries` and Item/Bin row locks for 2.5s+ stalled competing 10-line sales by 1.8–2.1s (`tabSeries` accounted for 87.5% of SQL time under load).
3. **Multi-Process Python Interpreter Duplication:** Running 5–6 separate Python/Frappe containers (`cashier`, `backend`, `scheduler`, `queue`, plus ADR-0008/0009 `sale-posting`/`counter-read`) plus `websocket` and 2 Redis instances consumed **922 MiB idle peak / 999.6 MiB loaded peak** (spiking to 1,270–1,726 MiB with OOM kills under seasonal load).

### Radical Architecture Chosen: **Khitmee-Edge** (Unified Rust Engine + Consolidated 6-Service Fleet)
We chose a single stripped Linux `x86_64` Rust binary (`khitmee-edge`, **7.3 MiB ELF**, **~18–21 MiB live RSS**) backed directly by MariaDB 11.8 + **one** consolidated Python/Frappe `backend` **ERPNext Oracle** container:
- Generalizes [ADR-0001](../adr/0001-daily-profit-summary-and-erpnext-oracle.md)'s **Clean Set A** vs **Replay Candidate (Set B)** split across writes, reads, and profit reporting.
- **Fail-closed by design:** Any Set B case, custom hook, restricted permission edge case, Desk form, or Purchase (`savedocs`) transparently rolls back (0 writes) and reverse-proxies to the unmodified single `backend` **ERPNext Oracle**.
- **No dual-database CDC drift:** MariaDB remains the single transactional source of truth (`REPEATABLE READ`, `innodb_flush_log_at_trx_commit=1`), so Desk and unmodified ERPNext see Rust writes immediately with zero sync lag.

---

## 2. Verified Before vs After Results (`d19ed981` → `khitmee-edge`)

All results below were independently verified on isolated `khitmee-perf` (`:18086`, 0 persisted writes; live `khitmee-erpnext` `:18085` untouched). Evidence JSONs live locally under `perf-suite/tmp/radical-baseline/` and `perf-suite/tmp/radical-candidate/`.

### Behavioral Parity & CI Gates
| Gate | Result | Notes |
|---|---|---|
| `tools/rust_oracle_diff.py --require-rust-handled` | **29/29 PASS** | `diffs=0`, `persisted_writes=0` across all 12 MariaDB tables (`voucher` 6/6, `search` 13/13 incl. Myanmar Unicode/`%`/`_`, `gp` 7/7 incl. paginated Invoice p1 + bundles, `sb` 1/1, `permissions` 2/2) |
| `tools/perf_parity.py --require-db --gp-1y none` | **40/40 PASS** | `LIVE_PARITY_EXIT=0`, `failed_cases=0`, `skipped_cases=0`, `persisted_writes=0` |
| `python tools/khitmee_dev.py fast-check` | **9/9 PASS** | `28.6s` (`<60s` gate; core immutability, guardrails, compose, ruff, unit suites) |
| `tools/verify run --pack verify.packs.erpnext --tier edit` | **15/15 PASS** | `3.4s` on `ModelWorld` |
| Linux `cargo test --workspace --profile dev-fast` | **100/100 PASS** | `0 warnings` (`7s` incremental in `khitmee-rust-builder:local`), incl. golden `oracle_vectors.json` |
| `perf-suite/docker/test_profiles.py` | **18/18 PASS** | Frozen ADR-0004/0009 profiles untouched |

### Speedup Scorecard
| Workload | Before (`d19ed981`) | After (`khitmee-edge`) | Speedup |
|---|---:|---:|---:|
| `submit_sale` 10L (warm p50) | 1,686.7 ms sidecar / 220 ms HTTP | **19.27 ms** | **87.5× / 11.4×** |
| `submit_sale` 50L (warm p50) | 2,019.1 ms sidecar / 705 ms HTTP | **50.25 ms** | **40.2× / 14.0×** |
| `submit_sale` 200L (warm p50) | 7,561.0 ms sidecar / 2,493 ms HTTP | **184.51 ms** | **41.0× / 13.5×** |
| `submit_transfer` 50L (warm p50) | 2,866.9 ms sidecar | **54.84 ms** | **52.3×** |
| `Fast Gross Profit` Warehouse (30d) | 52.30 ms warm / 419.48 ms cold | **7.55 ms / 32.04 ms** | **6.93× / 13.09×** |
| `Fast Gross Profit` Monthly (30d) | 48.72 ms warm | **7.08 ms** | **6.88×** |
| `Fast Gross Profit` Invoice p1 (50 rows) | 54.43 ms warm | **9.40 ms** | **5.79×** |
| `search_items` warm (p50 / p95) | 5.64 / 6.55 ms | **1.67 / 2.36 ms** | **3.38× / 2.78×** |
| `get_counter_context` warm (p50 / p95) | 6.24 / 7.17 ms | **2.10 / 2.24 ms** | **2.97× / 3.20×** |
| `search_customers` warm (p50 / p95) | 4.34 / 6.22 ms | **1.50 / 1.82 ms** | **2.89× / 3.42×** |
| `micro_30s` concurrent HTTP (404 reqs, 0 err) | p50 8.04 / **p95 78.62 ms** | p50 **3.14** / **p95 13.18 ms** | **2.56× / 5.97×** |
| Loaded fleet CPU avg (`micro_30s`) | 27.58% | **6.82%** | **4.04× lower CPU** |

### Whole-Fleet Memory Scorecard (9 Services → 6 Services, 0 OOM / 0 Swap / 0 Restarts)
| Metric | Before (9 services) | After (6 services) | Delta |
|---|---:|---:|---:|
| Loaded Peak Cgroup (`memory.current`) | 999.62 MiB | **560.71 MiB** | **-43.9% (-438.9 MiB)** |
| Loaded Peak PSS | 922.82 MiB | **548.94 MiB** | **-40.5% (-373.9 MiB)** |
| Loaded Peak RSS | 1,065.16 MiB | **602.77 MiB** | **-43.4% (-462.4 MiB)** |
| Loaded Peak Private_Dirty | 810.77 MiB | **476.21 MiB** | **-41.3% (-334.6 MiB)** |
| Idle Peak Cgroup | 922.21 MiB | **558.56 MiB** | **-39.4% (-363.7 MiB)** |

**Per-container loaded headroom (all PASS):** `db` `324.4/416 MiB (78.0% < 85%)`, `backend` `175.4/256 MiB (68.5% < 75%)`, `frontend` `9.8/16 MiB (61.2% < 85%)`, `khitmee-edge` `20.7/64 MiB (32.3%)`, `redis-cache` `21.5/48 MiB`, `redis-queue` `10.1/32 MiB`.

---

## 3. Repository Map (What Lives Where)

```text
backend-rust/
├── Cargo.toml / Cargo.lock            # 5-crate Rust 2024 workspace (zero OpenSSL deps)
├── fixtures/oracle_vectors.json       # Golden ERPNext Oracle vectors for <1s offline parity tests
└── crates/
    ├── khitmee-proto/                 # Frozen DB row structs (33 tables), wire DTOs, AuthContext, 27 FallbackReasons, traits
    ├── khitmee-core/                  # Set A direct-MariaDB ledger engine: flt() rounding, fingerprints, FIFO/MA SLE, GL/PLE, batched SQL (~15-18 stmts)
    ├── khitmee-read/                  # 2.9 MiB Myanmar-folded catalog arena (15k SKUs), Redis version check, 1-query UNION ALL live price/bin, catalog sync, counter reads
    ├── khitmee-profit/                # ADR-0001 Fast Gross Profit (clean + Set B replay), paginated Invoice w/ bundles, <10 MiB streaming CSV export, Tokio scheduler + 3-tx dirty-day rebuilder
    └── khitmee-edge/                  # Axum HTTP gateway, 1-2 query zero-TTL Frappe SHA-256(sid) auth/CSRF, transparent fail-closed Oracle proxy, /internal/parity/* rollback hooks

perf-suite/
├── docker/profile-2gb-radical.yaml    # Additive 6-service low-RAM compose overlay (832 MiB total ceiling; drops cashier, scheduler, queue, websocket)
├── docker/nginx-radical.conf.template # Routes hot counter/read/report/export endpoints -> khitmee-edge:8088; Desk/login/savedocs -> backend:8000
└── k6/scenarios/micro_30s.js          # 30s concurrent mixed HTTP micro-bench + fleet memory wrapper

apps/khitmee_ops/khitmee_ops/api/
└── edge_bridge.py                     # Opt-in parity dispatch seam (OFF unless KHITMEE_EDGE_URL is set)

tools/
├── dev_fast_sync.sh                   # Cached Linux Rust Docker builder (khitmee-rust-builder:local): 7s cargo test, 17s incremental release build + hot-swap + nginx reload
├── dev_loop.py                        # Tier-0 (4.4s offline) & Tier-1 (<60s live parity + micro_30s + fleet memory)
├── extract_oracle_vectors.py          # Rollback-safe exporter regenerating backend-rust/fixtures/oracle_vectors.json
├── rust_oracle_diff.py                # Sidecar column-by-column 12-table Rust-vs-ERPNext Oracle differential verifier (0 persisted writes)
└── perf_bench_inner.py                # Fixed --runner sidecar (no OOM on 2gb-guest) + --http-url + --compare mode

docs/architecture/
├── khitmee-edge-contract.md           # Full wire, rounding, ledger, lock, and fleet consolidation specification
└── khitmee-edge-handoff.md            # This handoff document
```

---

## 4. Hard-Won ERPNext Parity Gotchas (Do Not Regress!)

1. **ERPNext `Banker's Rounding (legacy)` is asymmetric around 0 (`khitmee-core/src/rounding.rs`, `gl_ple.rs`):** For `precision == 0`, `.5` rounds half-to-even; for `precision > 0`, `.5` rounds toward `+inf` (`floor + 1`). `stock_controller.py::get_gl_entries` calls `flt(sle.stock_value_difference, prec)` on the **signed** (negative for sales/outgoing transfers) value *before* negating for COGS (`flt(-12.345, 2) == -12.34` → COGS `12.34`, not `12.35`).
2. **MariaDB `NOW(6)` wire type (`sqlx::mysql`):** MariaDB returns wire type `7` (`TIMESTAMP`) for `NOW(6)`, which fails `sqlx` `NaiveDateTime` decoding (expects wire type `12` `DATETIME`). Always write `CAST(NOW(6) AS DATETIME(6))`.
3. **ERPNext v15 `GLEntry` / `StockLedgerEntry` autoname:** Both override `autoname()` to generate a 10-char random hash (`to_rename = 1`) and do **not** touch `tabSeries` on submit. Only `ACC-SINV-YYYY-` / `MAT-STE-YYYY-` lock `tabSeries`.
4. **Balance Sheet `cost_center` & POS settlement PLE `due_date`:** ERPNext sets `cost_center = NULL` on Debtors/Cash Balance Sheet GL rows and both PLE rows, and `due_date = NULL` on the POS settlement (`-paid`) PLE row.
5. **Auth & zero TTL caching (`khitmee-edge/src/auth.rs`):** Frappe v16 stores `SHA-256(raw_sid)` in `tabSessions` (`sessiondata` is JSON; Redis session is Python pickle — do not decode Redis sessions). `System Settings.session_expiry` can be 2-part `HH:MM` (e.g. `"170:00"`). Never TTL-cache sessions or `tabUser.enabled`; if `tabSessions` looks expired, fail closed by proxying to `backend` Oracle (Frappe refreshes `last_updated` in Redis without flushing `tabSessions` every request).
6. **`tabItem` has NO index on `modified`:** Do not run `SELECT MAX(modified) FROM tabItem` on warm `search_items` (14.5k-row full scan costs ~4.2 ms). Rely on Redis `{db_name}|khitmee_ops:item_search_version` on warm hits and fall back to DB watermark only if Redis is unreachable.
7. **Fleet RAM traps (`profile-2gb-radical.yaml`):**
   - `redis-queue` MUST remain separate with `maxmemory-policy noeviction` (`maxmemory-policy` is instance-wide, not per-DB).
   - Remove `--preload` on single-worker `backend` (`--workers=1 --threads=2`) to avoid duplicating ~80 MiB of Frappe heap inside the idle Gunicorn master.
   - `configurator` MUST mount `/srv/khitmee-perf/apps/khitmee_ops` and set `PYTHONPATH`, otherwise `ls -1 apps > sites/apps.txt` strips `khitmee_ops` and breaks every Oracle fallback with `KeyError: 'khitmee_ops'`.
8. **`frappe.desk.query_report.run` wire enrichment:** Frappe injects `"fieldname": "brand"` onto `Fast Gross Profit` `Invoice` `columns[6]` (`Brand`) on the HTTP wire even though `execute()` omits it.

---

## 5. Known Limitations & Remaining Work Before Un-Drafting PR

1. **Full 60-Minute Seasonal Load Qualification Not Yet Run:** `micro_30s` and isolated write/read/report benchmarks passed easily, but full 100 & 125 mixed vouchers/min seasonal runs (`perf-suite/scripts/qualify_2gb.sh` + `evaluate_seasonal.py` + `verify_run.py`, including concurrent 200L sales + PR/PI `savedocs` + reports + exports) have **not** been executed on `profile-2gb-radical.yaml` yet.
2. **Full-Year Streaming CSV Export Live Benchmark Pending:** `khitmee-profit/src/export.rs` (`<10 MiB` `BufWriter` streaming + 30s heartbeat + OWASP neutralization) is unit-tested and audited, but needs a live timed full-year export run on `khitmee-perf` comparing wall time, `khitmee-edge` peak RSS, and logical CSV parity (`tools/rust_oracle_diff.py::diff_csv_exports`) against the `391.9s / 1,199 MiB` baseline.
3. **Full Tier-2 Long Gates Pending:**
   - Fresh `python tools/perf_parity.py --require-db` with `--gp-1y warehouse` (~60 min; `--gp-1y none` already passed 40/40).
   - Fresh `python tools/perf_parity.py --require-db` with `KHITMEE_EDGE_URL=http://khitmee-edge:8088` (+ `KHITMEE_EDGE_VOUCHER_DISPATCH=1` + `KHITMEE_EDGE_STRICT=1` on Set A sections).
   - Full `tools/verify run --pack verify.packs.erpnext --tier pr` on `khitmee-verify` (~4.7 min, includes `complete_query_differential.live`).
4. **Set A Scope Boundaries (Intentional Fail-Closed Fallbacks to Oracle):**
   - `submit_sale` falls back to `backend` Oracle for: returns, serial/batch/bundle items, pricing rules, taxes, multi-currency, credit limits, negative stock, future SLEs, `displayed_terms`, custom naming series, `auto_insert_price_list_rate_if_missing` misses, or Bin/SLE drift.
   - `submit_transfer` handles `direct` mode natively; `dispatch`/`receive` fall back to Oracle.
   - Purchases (`savedocs` PR/PI), Desk forms, login/logout, PDF/file uploads, and restricted `Item Group`/`Brand`/`DocShare` permissions stay on `backend` Oracle.
5. **Production Packaging & Ops Integration:**
   - Currently `khitmee-edge` runs from bind-mounted `/srv/khitmee-perf/bin/khitmee-edge` inside `python:3.12-slim` (GLIBC 2.41 matching `khitmee-rust-builder:local`). Before production rollout, add a multi-stage `backend-rust/Dockerfile`, CI build step, and wire `"radical-2gb"` cleanly into `perf-suite/scripts/up.sh` / `qualify_2gb.sh` / `verify_guest_cgroup.sh`.
   - `nginx-radical.conf.template` resolves `khitmee-edge` at reload time (`dev_fast_sync.sh` runs `nginx -s reload`); consider Docker DNS `resolver 127.0.0.11` with variable `proxy_pass` for restart resilience.
   - `khitmee-profit/src/scheduler.rs` triggers `repost_entries` / `dispatch_pending_sales` only when `KHITMEE_REPOST_HOOK_URL` / `KHITMEE_SALE_POSTING_HOOK_URL` are configured; add a lightweight token-authenticated internal trigger endpoint in `apps/khitmee_ops` if queued reposts or background sales must run without Python `scheduler`/`queue`.
   - Note: `perf-suite/tmp/radical-baseline/` and `perf-suite/tmp/radical-candidate/` are gitignored local benchmark artifacts on this machine.

---

## 6. Where To Start Next Session (Exact Commands)

### Step 1 — Verify Current Running Stack & Fast Inner Loop (~30s)
```powershell
# Confirm branch & clean offline CI
git status
python -B tools/dev_loop.py tier0

# Check 6-service khitmee-perf stack health (in WSL KhitmeeERPNext)
wsl -d KhitmeeERPNext -- bash -lc "docker ps --filter name=khitmee-perf --format 'table {{.Names}}\t{{.Status}}' && curl -fsS http://127.0.0.1:18088/healthz && echo && curl -fsS http://127.0.0.1:18088/metrics"
```

### Step 2 — Re-build & Hot-Swap Rust Binary Anytime (~17s)
```powershell
# Run Linux Rust unit + golden-vector tests (~7s)
wsl -d KhitmeeERPNext -- bash -lc "cd /mnt/e/Khitmee-ERPNext && bash tools/dev_fast_sync.sh rust-test"

# Incremental Linux release rebuild + hot-swap + nginx reload (~17s)
wsl -d KhitmeeERPNext -- bash -lc "cd /mnt/e/Khitmee-ERPNext && bash tools/dev_fast_sync.sh rust --profile release"
```

### Step 3 — Next Priority Milestones (In Order)
1. **Live Full-Year Streaming CSV Export Benchmark & Oracle Diff:** Enqueue a full-year `Fast Gross Profit` `Invoice` export via `http://127.0.0.1:18086`, measure wall time + `khitmee-edge` peak RSS (`<64 MiB` cap), and diff the downloaded CSV against the Oracle baseline using `tools/rust_oracle_diff.py::diff_csv_exports`.
2. **Seasonal Load Qualification (`smoke` → `100` & `125` vouchers/min):** Wire `profile-2gb-radical.yaml` into `perf-suite/scripts/qualify_2gb.sh` (without touching frozen profiles), run `--seasonal-profile smoke` first, then full 60-minute `100` and `125` vouchers/min mixed load with `evaluate_seasonal.py`, `verify_run.py`, and `stats-collector.sh` / `memory_summary.py`.
3. **Wire Authenticated Internal Repost Hook + Production Dockerfile:** Add internal token-guarded repost/dispatch hook in `apps/khitmee_ops` for `scheduler.rs`, add `backend-rust/Dockerfile` + nginx dynamic resolver, and remove dependency on host-bind-mounted binary.
4. **Final Tier-2 Sign-Off Before Un-Drafting PR:**
   - `python tools/khitmee_dev.py fast-check`
   - `python tools/rust_oracle_diff.py --edge-url http://khitmee-edge:8088 --sections voucher search gp sb permissions --sizes 10,50,200 --require-rust-handled`
   - `python tools/perf_parity.py --require-db` (full default incl. `--gp-1y warehouse`, fresh without oracle cache)
   - `python -m verify run --pack verify.packs.erpnext --tier pr` (on `khitmee-verify`).
