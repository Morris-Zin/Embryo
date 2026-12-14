# Khitmee-Edge Wire, Business-Logic & Fleet-Consolidation Contract

Status: Wave 2A Specification (`perf/backend-3x-radical`, base `d19ed981`)
Scope: Authoritative implementation contract for `backend-rust/crates/{khitmee-core,khitmee-read,khitmee-profit,khitmee-edge}` and consolidated 2 GiB deployment (`profile-2gb-radical.yaml`).

---

## 1. Frappe v16 Auth, Session, CSRF & Error Wire Contract

### 1.1 Headers & Site Routing
- Clients (k6, web counter, desktop app) send:
  - `Host` or `X-Frappe-Site-Name` (e.g., `bench-loadtest.localhost`; **refuse** `khitmee.localhost` / `:18085` in perf harness).
  - `Cookie: sid=<raw_sid>` (URL-decoded; optional fallback query/form param `sid`).
  - `X-Frappe-CSRF-Token: <token>` (or form param `csrf_token`) on all unsafe HTTP methods (`POST`, `PUT`, `DELETE`, `PATCH`).
  - `Accept: application/json`, plus observability headers `X-K6-Request-Id` and `X-K6-Endpoint-Class` (must be echoed/logged by nginx/edge attribution).
- Request encoding: Frappe `/api/method/*` endpoints accept **BOTH** `application/json` (k6 default in `perf-suite/k6/lib/auth.js`) **AND** `application/x-www-form-urlencoded` / `multipart/form-data` (Frappe Desk `frappe.call` default) **AND** URL query parameters on `GET`. Note: `items`, `filters`, `displayed_terms`, `state` may arrive either as already-decoded JSON arrays/objects (in JSON body) OR as JSON-encoded strings (in form/query params) — parse both identically to `frappe.parse_json()`.

### 1.2 Session & CSRF Verification (Verified Against Live Frappe `16.60.2`)
- **`sid_hash`**:
  - If `sid` is missing, empty, or `"Guest"` -> `sid_hash = "Guest"` (unauthenticated).
  - Otherwise `sid_hash = hex(SHA-256(raw_sid.as_bytes()))` (lowercase 64-char hex, `frappe.sessions.hash_sid`).
- **Storage**:
  - Primary Rust-readable source: MariaDB `tabSessions` (`WHERE sid = ? AND status = 'Active'`), where `sessiondata` is **plain JSON** containing `user`, `csrf_token`, `session_expiry` (e.g. `"170:00:00"` -> `H*3600 + M*60 + S`), `last_updated` (`"YYYY-MM-DD HH:MM:SS.ffffff"`), `user_type` (`"System User"`), `lang`.
  - Redis cache (`redis-cache`, hash key `"{db_name}|session"`, field `sid_hash`) stores **Python `pickle`-serialized** dicts; do NOT attempt to unpickle in Rust. Instead, query `tabSessions` directly (indexed by `sid`, ~0.2 ms) and verify `tabUser.enabled = 1`. If a `sid_hash` is absent from `tabSessions` (or `sessiondata` lacks `csrf_token`), **fail closed by proxying to `backend` Oracle** (do not invent a 403 for a valid Redis-only session).
  - Never cache revoked/expired sessions across requests without re-checking `lastupdate`/expiry; on logout/revocation `tabSessions` row is deleted immediately.
- **CSRF Check (`POST`/`PUT`/`DELETE`/`PATCH`)**:
  - Unless site config has `ignore_csrf = 1`, require header `X-Frappe-CSRF-Token` (or form field `csrf_token`) `== sessiondata.csrf_token` (constant-time compare).
  - On mismatch -> HTTP `400`, `exc_type: "CSRFTokenError"`, `_server_messages` containing `"Invalid Request"`.
- **Permissions & Fail-Closed Rule**:
  - `Administrator` bypasses role/`User Permission` checks.
  - For non-`Administrator` users, load roles from `tabHas Role WHERE parent = ? AND parenttype = 'User'`, role grants from `tabDocPerm` + `tabCustom DocPerm`, `User Permission` rows from `tabUser Permission WHERE user = ?`, and `DocShare` from `tabDocShare WHERE user = ? OR everyone = 1`.
  - **Fail-Closed Rule**: If any user has `if_owner = 1` on the target DocType, custom `permission_query_conditions` / `has_permission` hooks, `User Permission` restrictions not trivially evaluable in Rust, or unknown role/permission state -> **proxy the request unchanged to `backend` Oracle**.

### 1.3 Frappe JSON Envelopes (Success & Error)
- **Normal `/api/method/*` Success** (HTTP `200`, or `202` for background sale acceptance):
  ```json
  {"message": <return_value>}
  ```
- **Binary / Streaming Download** (`download_export`): raw response bytes (`Content-Type: text/csv; charset=utf-8`), NOT wrapped in `{"message": ...}`.
- **Frappe Error Envelopes**:
  - `frappe.PermissionError` -> HTTP **403**:
    `{"exc_type": "PermissionError", "exception": "frappe.exceptions.PermissionError: <msg>", "_server_messages": "[\"{\\\"message\\\": \\\"<msg>\\\", \\\"title\\\": \\\"Message\\\", \\\"indicator\\\": \\\"red\\\", \\\"raise_exception\\\": 1}\"]"}`
  - `frappe.ValidationError` -> HTTP **417** (Frappe standard for `frappe.throw(..., frappe.ValidationError)`!):
    `{"exc_type": "ValidationError", "exception": "frappe.exceptions.ValidationError: <msg>", "_server_messages": "[...]"}`
  - `frappe.DoesNotExistError` -> HTTP **404**.
  - Custom status codes set via `frappe.local.response["http_status_code"]`: e.g. `sale_posting` returns `202` (accepted/pending replay), `404` (`{"message": {"error": {"code": "not_found", ...}}}`), `409` (`{"message": {"error": {"code": "idempotency_conflict"|"needs_review", ...}}}`), `429` (`Retry-After: 2`, `{"message": {"error": {"code": "queue_full", ...}}}`).

---

## 2. Exact HTTP Wire Contracts (Every Hot Endpoint)

### 2.1 Writes

#### A. `POST /api/method/khitmee_ops.api.vouchers.submit_sale`
- **Auth**: Logged-in non-Guest; `Sales Invoice` `create` + `submit` (+ `write` if `override_rate` truthy); `Item` `read` (and per-item if restricted); `Warehouse` `read` on `warehouse`; `Customer` `read` on `customer`; `Price List` `read` on `price_list`; `Mode of Payment` `read` on `payment_mode` (if provided); `Sales Invoice` `read` on returned doc.
- **Parameters** (JSON or form):
  - `client_voucher_id` (required, trimmed non-empty string, max length `140`)
  - `warehouse` (required, non-group, enabled `Warehouse`)
  - `customer` (required, existing `Customer`)
  - `price_list` (required, `selling=1` and `enabled=1` `Price List`)
  - `items` (required, non-empty JSON array of `{item_code: str, qty: float > 0, uom?: str|null, rate?: float|null}`)
  - `payment_mode` (optional string|null; truthy -> `is_pos=1`, falsy -> credit sale `is_pos=0`)
  - `printer_type` (optional, default `"voucher"`, must be `"voucher"` or `"a4"`)
  - `override_rate` (optional bool/int/str; truthy in `{true, 1, "1", "true", "True"}`, default `false`)
  - `displayed_terms` (optional; required only when `khitmee_background_sales=1` and `len(items) >= 100`)
  - `corrects_client_voucher_id` (optional string, max length `140`)
- **Background Routing**: If `khitmee_background_sales` is enabled AND `len(items) >= 100` (or an existing `Khitmee Sale Posting Request` exists for `key`), delegate/follow `sale_posting.py` HTTP `202` contract (or proxy to `backend` if rare; note: with Rust cutting 200-line sync submit from 2,493 ms -> ~50–100 ms, sync submit stays well below 1.5 s when `khitmee_background_sales=0`!).
- **Success Response** (HTTP `200`, wrapped in `{"message": ...}`):
  ```json
  {
    "voucher_no": "ACC-SINV-2026-317830",
    "doctype": "Sales Invoice",
    "posting_date": "2026-12-05",
    "warehouse": "Shop 1 - KMD",
    "party": "KM-CUST-0030",
    "items": [
      {"item_code": "KM-00001", "item_name": "...", "qty": 2.0, "uom": "Nos", "rate": 38.09, "amount": 76.18}
    ],
    "grand_total": 76.18,
    "receipt_payload": {
      "printer_type": "voucher",
      "voucher_no": "ACC-SINV-2026-317830",
      "title": "Sales Invoice",
      "shop_name": "Khit Me Distribution",
      "date": "2026-12-05",
      "party": "KM-CUST-0030",
      "lines": [{"name": "...", "qty": 2.0, "rate": 38.09, "amount": 76.18}],
      "total": 76.18,
      "footer": "Thank you"
    }
  }
  ```
  - Receipt rounding: `qty` keeps full float precision; `rate`, `amount`, `total` round to `currency_precision` (`_sales_invoice_rate_precision`, default `2` / `System Settings.currency_precision`). `grand_total = rounded_total or grand_total`.

#### B. `POST /api/method/khitmee_ops.api.vouchers.submit_transfer`
- **Auth**: Logged-in non-Guest; `Stock Entry` `create` + `submit` + `read`; `Item` `read`; `Warehouse` `read` on `source_warehouse` and `target_warehouse` (plus `Stock Entry` `read` on `outgoing_stock_entry` in `"receive"` mode).
- **Parameters**:
  - `client_voucher_id` (required, trimmed, max `140`)
  - `source_warehouse`, `target_warehouse` (required, enabled non-group warehouses)
  - `transfer_mode` (required: `"direct"`, `"dispatch"`, or `"receive"`)
  - `outgoing_stock_entry` (required for `"receive"` mode; **fail closed to Oracle for `"receive"` mode** if `make_stock_in_entry` / tracked partial-receipt mapping is involved!)
  - `items` (required non-empty array of `{item_code, qty > 0, uom?, rate?}`)
  - `printer_type` (optional, default `"voucher"`, `"voucher"` or `"a4"`)
- **Success Response** (HTTP `200`, wrapped in `{"message": ...}`):
  ```json
  {
    "voucher_no": "MAT-STE-2026-08216",
    "doctype": "Stock Entry",
    "posting_date": "2026-12-05",
    "source_warehouse": "Dist Hub 1 - KMD",
    "target_warehouse": "Shop 1 - KMD",
    "items": [{"item_code": "KM-00001", "item_name": "...", "qty": 1.0, "uom": "Nos"}],
    "total_qty": 1.0,
    "receipt_payload": {
      "printer_type": "voucher",
      "voucher_no": "MAT-STE-2026-08216",
      "title": "Stock Transfer",
      "shop_name": "Khit Me Distribution",
      "date": "2026-12-05",
      "party": "Shop 1 - KMD",
      "lines": [{"name": "...", "qty": 1.0, "rate": 0, "amount": 0}],
      "total": 1.0,
      "footer": ""
    }
  }
  ```
  - Note: `receipt_payload.total` is `total_qty` ONLY if all lines share the exact same non-empty `uom`, else `null`!

#### C. `POST /api/method/khitmee_ops.api.transaction_preview.recalculate`
- **Parameters**: `document` (JSON object or string, unsaved/draft doc for 8 ERPNext transaction doctypes), `item_idx` (`int|null`), `field` (`"qty"`, `"rate"`, or `"items"` for Sales Invoice).
- **Routing**: Calls ERPNext `apply_price_list`, `apply_pricing_rule`, `get_item_tax_template`, `calculate_taxes_and_totals`, `apply_fieldlevel_read_permissions`. **Proxy to `backend` Oracle** (low frequency Desk UI preview; avoids reimplementing full Pricing Rule / Tax Template engine).

#### D. `POST /api/method/frappe.desk.form.save.savedocs`
- Used for Desk Purchase Receipt & Purchase Invoice submission (`doc`, `action: "Submit"`). **Proxy to `backend` Oracle** (Set B / Desk form lifecycle).

---

### 2.2 Reads

#### A. `GET|POST /api/method/khitmee_ops.api.search.search_items`
- **Auth**: Logged-in non-Guest; `Item` `read`; `Warehouse` `read` on `warehouse`; `Price List` `read` on `price_list` (when `include_rates` truthy).
- **Parameters**: `q` (str), `warehouse` (required), `price_list` (required if `include_rates`), `limit` (default `15`, clamped `1..=25`), `customer` (optional), `uom` (optional), `include_rates` (default `true`; false if string in `{"0","false","no","off"}`).
- **Exact Text Folding (`fold_text`)**:
  - ASCII fast path: `.to_ascii_lowercase()`.
  - Non-ASCII (incl. Myanmar Unicode, accented Latin, Japanese kana, Unicode digits): Unicode **NFKD** -> Katakana-to-Hiragana + Small-Kana-to-Full-Size -> strip all Unicode combining marks (`General_Category::Nonspacing_Mark` / `combining != 0`) -> fold decimal digits of any script (e.g. Myanmar `၀-၉` U+1040..U+1049 -> `0-9`) -> Unicode `.to_lowercase()` (casefold).
- **Exact Ranking & Filtering Algorithm**:
  1. Active catalog: `tabItem WHERE disabled = 0 AND has_variants = 0 ORDER BY name ASC`, left-joined with `tabItem Barcode WHERE parentfield = 'barcodes'` (`MIN(barcode)` as `barcode`, `GROUP_CONCAT(barcode ORDER BY barcode SEPARATOR ' ')` as `barcode_text`). Cache invalidated via Redis key `"{db_name}|khitmee_ops:item_search_version"` (check raw Redis value on each request, ~0.1 ms; rebuild catalog in memory on version change!).
  2. Candidate cap = `max(limit * 4, limit)`.
  3. Order of candidates (deduplicated, preserving insertion order):
     - (1) Exact folded barcode match (`exact_barcode_map[folded_term]`, first item by `name ASC`).
     - (2) Prefix matches (up to `limit` distinct items) on `(name, item_name, item_group, brand)` in `name ASC` order.
     - (3) Substring matches (filling up to `cap`) on `(name, item_code, item_name, item_group, brand, barcode_text)` in `name ASC` order.
  4. Permission filter: If user has `Item`/`Item Group`/`Brand` `User Permission` or `permission_query_conditions` on `Item`, filter candidates (or fail-closed proxy to Oracle!).
  5. Truncate to `limit`.
  6. **Live Authoritative Rate & Qty Fetch (NEVER stale cache!)**: Single MariaDB `UNION ALL` query over `tabItem Price` (`price_list = ? AND selling = 1 AND item_code IN (...) AND (valid_from IS NULL OR valid_from <= CURDATE()) AND (valid_upto IS NULL OR valid_upto >= CURDATE()) AND (batch_no IS NULL OR batch_no = '') AND (customer IS NULL OR customer = '' OR customer = ?)`) and `tabBin` (`warehouse = ? AND item_code IN (...)`), `ORDER BY modified DESC`.
     - Price selection (`_pick_price`): prefer `customer`-specific rows if any exist, else general (`customer IS NULL OR ''`); within pool, first match by UOM precedence `[requested_uom, stock_uom]`, else blank-UOM (`""`/`NULL`), else `0`.
- **Response** (HTTP `200`, wrapped in `{"message": ...}`):
  - **SECURITY ALLOWLIST**: ONLY the 6 fields below (NEVER return cost/valuation/supplier fields!):
  ```json
  {"items": [{"item_code": "KM-00001", "item_name": "...", "stock_uom": "Nos", "barcode": "...", "rate": 38.09, "actual_qty": 11731.0}]}
  ```

#### B. `GET|POST /api/method/khitmee_ops.api.search.search_customers`
- **Auth**: Logged-in; `Item` `read` + `Customer` `read`.
- **Params**: `query` (optional substring on `customer_name`), `start` (default `0`, `>= 0`), `page_length` (default `50`, clamped `1..=100`).
- **Query**: `tabCustomer WHERE disabled = 0 [AND customer_name LIKE %query%] ORDER BY customer_name ASC LIMIT page_length+1 OFFSET start` (with `User Permission` filtering; fail-closed if restricted).
- **Response** (`{"message": ...}`):
  `{"customers": [{"name", "customer_name", "customer_group", "territory"}], "next_start": int, "has_more": bool}`.

#### C. `GET|POST /api/method/khitmee_ops.api.catalog.sync_catalog`
- **Auth**: Logged-in; `Item` `read`, `Warehouse` `read`, `Price List` `read`, optional `Customer` `read`.
- **Params**: `warehouse`, `price_list`, `state` (optional JSON token string/dict `{schema, since, permission, scope}`), `customer` (optional).
- **Delta Rules**: `SYNC_SCHEMA_VERSION = 1`, `SYNC_OVERLAP_SECONDS = 10`, `MAX_DELTA_AGE = 24h`, `MAX_CATALOG_ITEMS = 20000`. Forces `reset = true` if restricted user perms active, schema/permission/scope mismatch, `since` missing/older than 24h, calendar day rolled over (`previous_since.date() != now.date()`). After reading the server clock, the server reads `MIN(TRX_STARTED)` from `information_schema.INNODB_TRX`; when that oldest open transaction is older than the 10-second overlap, the token watermark moves back to that transaction start instead of raw server time (`server_time` still reports raw server time). If transaction inspection is denied, the watermark instead uses the bounded `now - 300s` fallback without forcing a reset; a background transaction open beyond that bound can be missed until a later full sync/reset or the authoritative submit-path rejection. Incremental delta unions `modified >= since - 10s` across `tabItem`, `tabItem Barcode`, `tabItem Price`, `tabBin` (for `warehouse`), `tabDeleted Document` (`deleted_doctype = 'Item Price'`), and `tabKhitmee Catalog Tombstone`.
- **Response** (`{"message": ...}`):
  `{"schema_version": 1, "reset": bool, "sync_token": "<compact sorted JSON>", "server_time": "YYYY-MM-DD HH:MM:SS.ffffff", "stale_after_seconds": 120, "complete": bool, "items": [public_item_row + {item_group, brand, barcode_text, modified} | {"item_code": ..., "deleted": true}]}`.

#### D. `GET|POST /api/method/khitmee_ops.api.search.get_counter_context`
- **Params**: `mode` (`"sales"` default or `"transfer"`), `customer_query`, `customer_start` (`0`).
- **Response** (`{"message": ...}`): `mode`, `warehouses` (`[{name, warehouse_name, company}]`, limit 500), `default_warehouse`, `default_company`, `print_endpoint`, `print_token`, `shop_name`; if `mode != "transfer"` also `cashier_user`, `background_sales_enabled`, `default_price_list`, `customers`, `customers_next_start`, `customers_have_more`, `modes_of_payment` (`[{name, type}]`, enabled=1, limit 100).

#### E. `GET /api/method/khitmee_ops.api.vouchers.get_sale_status` & `GET /api/method/khitmee_ops.api.sale_posting.list_open_sales`
- `get_sale_status?client_voucher_id=<id>`: Sets `Cache-Control: private, no-store`. Checks `tabKhitmee Sale Posting Request` by `idempotency_key = "{user}:sale:{id}"`; if missing, checks `tabKhitmee Idempotency Log` for a synchronous posted `Sales Invoice`. Returns HTTP `404` `{"error": {"code": "not_found", ...}}` if not found or wrong cashier/site; HTTP `200` with `{client_voucher_id, request_id, status, accepted_at, pending_age_seconds, attempts, status_url, [voucher_no, receipt], [error]}`.
- `list_open_sales`: `Cache-Control: private, no-store`. Returns array of `_status(row)` for up to 20 rows (`status IN ('pending','posting','failed','needs_review')`, `ORDER BY acceptance_sequence DESC`).

#### F. Purchase Recovery GETs: `GET /api/resource/Purchase Receipt[/:name]` & `GET /api/resource/Purchase Invoice[/:name]`
- **Params**: Frappe resource API (`fields`, `filters`, `limit_page_length`, `order_by`).
- **Response**: List `{"data": [...]}` or single doc `{"data": {..., "items": [...]}}`.
- Can be served directly in Rust for simple unrestricted read-only `GET` (or proxied to `backend` Oracle if low volume; k6 issues only ~1–3 recovery GETs per withheld purchase!).

---

### 2.3 Reports & Exports

#### A. `GET|POST /api/method/frappe.desk.query_report.run`
- **Parameters**: `report_name` (`"Fast Gross Profit"` or `"Stock Balance"`), `filters` (JSON object or JSON string), `ignore_prepared_report` (`1`/`true`), `are_default_filters` (`false`).
- **Response** (HTTP `200`, Frappe `query_report.run` envelope):
  ```json
  {
    "message": {
      "result": [...],
      "columns": [...],
      "message": null,
      "chart": null,
      "report_summary": null,
      "skip_total_row": 0,
      "status": null,
      "execution_time": 0.004,
      "add_total_row": 0
    }
  }
  ```
- **Fast Gross Profit (`khitmee-profit` target)**:
  - **Eligible Clean Summary (`group_by` in `{"Warehouse", "Monthly"}`)**:
    - Check authorization (`Fast Gross Profit` report role + `Sales Invoice` read + zero restricted `User Permission` beyond company).
    - Check `verify_repost_triggers_installed()` (active DB `information_schema.TRIGGERS` check) + `has_blocking_repost(company, to_date)`.
    - Partition `[from_date..to_date]` into clean past days (`status='clean'`, `built_generation == dirty_generation`, matching `calc_version=2`, `currency_precision`, `float_precision`, `rounding_method`, `is_additive_safe=1`, matching cumulative `tabRepost Item Valuation` signature, no active dirty range, `< today`) vs dirty/today days.
    - **If ALL days are clean AND zero `tabKhitmee Profit Replay Candidate` rows exist**: aggregate directly in Rust from `tabDaily Profit by Shop` using exact `Decimal`, applying exact ERPNext `flt()` rounding & `first_seen_key` bucket ordering -> **sub-5 ms**!
    - **If dirty days, today's invoices, or Set B replay candidates exist**: either evaluate clean days in Rust + delegate Set B/dirty subset to `backend` Oracle, OR fail-closed proxy the whole report to `backend` Oracle (guaranteeing 100% ADR-0001 parity!).
  - **Paginated `Invoice` Detail (`group_by == "Invoice"`)**:
    - Respect `invoice_page` (page size `50`), `include_returned_invoices`, and anchored cursor/existence checks; complex bundles/returns/restrictions fail closed to `backend` Oracle.
  - **`Stock Balance`**: Proxy to `backend` Oracle unless a dedicated parity-proven Rust reader is enabled.

#### B. Profit CSV Export (`enqueue_export` & `download_export`)
- **Paths** (including compatibility aliases in `nginx-admission-server.conf`):
  - `POST /api/method/khitmee_ops.api.profit_export.enqueue_export` (alias `...profit_summary.export_service.enqueue_profit_csv_export`)
  - `GET /api/method/khitmee_ops.api.profit_export.download_export?export_log_name=<name>` (alias `...download_profit_csv_export`)
- **`enqueue_export` Params**: `filters` (JSON object or string).
- **`enqueue_export` Response** (`{"message": ...}`):
  `{"export_log_name": str, "status": "Queued"|"Running"|"Completed"|"Failed"|"Expired", "deduplicated": bool, "expires_at": "ISO datetime", "artifact_published": 0|1}`.
  - Returns HTTP `429` (`ProfitExportBusyError`) if another export is active.
- **`download_export` Response**:
  - Verifies active user, `user == doc.requested_by`, `authorize_profit_request(..., require_export=True)`, exact `permission_fingerprint`, restricted scope check if restricted, expiry (`410 Gone`), completion (`409 Conflict`).
  - Streams file in 64 KiB chunks (`Content-Type: text/csv; charset=utf-8`, `Content-Disposition: attachment; filename="fast-gross-profit-{from}-to-{to}.csv"`, `Cache-Control: private, no-store`, `X-Content-Type-Options: nosniff`).
  - **Streaming Rust Export Engine (`khitmee-profit`)**: Claims `tabKhitmee Profit Export Log` job on a Tokio background task (replacing RQ `queue` worker!), opens a single `REPEATABLE READ` read-only snapshot, pages invoices in bounded batches (e.g. 500 invoices), computes exact ERPNext Gross Profit rows (falling back to Oracle for Set B/packed/return edge invoices if needed), streams CSV directly to `/home/frappe/frappe-bench/sites/{site}/private/khitmee_profit_exports/{export_uuid}.csv.tmp`, atomically renames to `{export_uuid}.csv`, updates `status = 'Completed', artifact_published = 1` — keeping peak memory **< 15 MiB** vs ~200+ MiB in Python RQ!

---

## 3. Exact Business Logic & Edge-Case Spec (`submit_sale` & `submit_transfer`)

### 3.1 Strict Set A Eligibility Gate (Fail-Closed to ERPNext Oracle)
`khitmee-core` executes direct-MariaDB posting **ONLY** when ALL of the following are verified inside the transaction after acquiring locks; ANY violation rolls back (zero writes!) and transparently proxies the original HTTP request to `backend` Oracle:
1. No active custom apps beyond `{"frappe", "erpnext", "khitmee_ops"}` (checked at startup).
2. `submit_sale`: `is_return = 0`, single currency (`company.default_currency == customer_currency == price_list_currency`, `conversion_rate = 1`, `plc_conversion_rate = 1`), zero Taxes & Charges templates (no default Sales Taxes and Charges Template, no Item Tax Template), zero active `Pricing Rule` rows (`SELECT 1 FROM tabPricing Rule WHERE disable = 0 LIMIT 1` is empty, or `override_rate = true` which sets `ignore_pricing_rule = 1`), zero `Product Bundle` matches for any line item (`tabProduct Bundle WHERE disabled = 0 AND new_item_code IN (...)`), zero `Account` / `Stock` freeze blocks (`posting_date > acc_frozen_upto` and `> stock_frozen_upto`), active `Fiscal Year` exists for `posting_date`, zero active `Stock Reservation Entry` for the `(item_code, warehouse)` coordinates, zero active `Stock Reconciliation` (`purpose = 'Stock Reconciliation'`/`ADJUSTMENT_ENTRY`), zero future non-cancelled SLEs for the locked `(item_code, warehouse)` coordinates (`posting_datetime > now` or `= now`).
3. Every item row: `is_stock_item = 1`, `disabled = 0`, `has_variants = 0`, `has_serial_no = 0`, `has_batch_no = 0`, `is_fixed_asset = 0`, `allow_negative_stock = 0` (and `Stock Settings.allow_negative_stock = 0`), valuation method in `{"FIFO", "Moving Average"}`, and `actual_qty >= stock_qty` (if insufficient stock -> either return exact `NegativeStockError` or delegate to Oracle so exact ERPNext error message/exception type matches!).
4. `submit_transfer`: `transfer_mode in {"direct", "dispatch"}` (`"receive"` delegates to Oracle), `source_warehouse != target_warehouse`, same company, all items non-tracked stock items with sufficient source stock and zero future SLEs on `(item, source)` and `(item, target)`.

### 3.2 Exact Idempotency Key & Fingerprint Algorithm (`payloads.py`)
- **Table**: `tabKhitmee Idempotency Log` (`name` = 10-char random alphanumeric, unique index on `idempotency_key`).
- **Key**: `"{user}:{voucher_kind}:{trimmed_client_voucher_id}"` where `voucher_kind` is `"sale"` or `"transfer"`.
- **Canonical Item**: `{"item_code": trimmed_str, "qty": f64, "uom": trimmed_str_or_empty}`.
- **Transfer Fingerprint (`request_fingerprint`)**:
  - Keys sorted alphabetically (`items`, `outgoing_stock_entry`, `source_warehouse`, `target_warehouse`, `transfer_mode`).
  - `items` sorted by `(item_code, uom, qty)`.
  - Strings trimmed; `None` -> JSON `null`.
  - Compact JSON (`separators=(",", ":")`, `sort_keys=True`), UTF-8 **SHA-256 lowercase hex**.
  - **Float JSON formatting parity**: Python `json.dumps(float(1))` produces `1.0`, `float(1.5)` produces `1.5`, `-0.0` in `rate` is folded via `+ 0.0` to `0.0`! Rust MUST match Python's `float` JSON formatting (e.g., whole numbers serialized with `.0`!) so hashes match byte-for-byte with Python `khitmee_ops`!
- **Sale Fingerprint (`sale_fingerprint`)**:
  - Preserves **input order** under key `"ordered_items"` (NOT `"items"`).
  - Keys: `customer`, `ordered_items`, `override_rate`, `payment_mode`, `price_list`, `warehouse`.
  - If `override_rate == true`, each item dict also includes `"rate": f64 + 0.0` (or `null` if omitted).
  - Legacy fallback: also compute `legacy_fingerprint = request_fingerprint(customer, warehouse, price_list, payment_mode, items)` and check `_legacy_sale_matches` if stored fingerprint equals `legacy_fingerprint`.
- **Reservation Protocol**:
  1. Check existing `tabKhitmee Idempotency Log` -> if `reference_name` set, verify fingerprint (else HTTP `417` `ValidationError` conflict) and return replay response.
  2. Acquire Redis lock `"{db_name}|khitmee_ops:idempotency-lock:{key}"` (60s TTL, non-blocking; proceed with DB uniqueness if Redis unavailable).
  3. Inside the ONE atomic MariaDB `REPEATABLE READ` tx: `INSERT INTO tabKhitmee Idempotency Log (...)` first; on duplicate key (MySQL 1062), release lock and wait/load winner's doc (`SELECT ... FOR UPDATE`, up to 10×200ms).
  4. After voucher creation, `UPDATE tabKhitmee Idempotency Log SET reference_doctype = ?, reference_name = ?, modified = NOW(6) WHERE idempotency_key = ?`.
  5. Release Redis lock in `after_commit` / `after_rollback`.

### 3.3 Exact Canonical Locking Order (`stock_locks.py`)
Must preserve **strict Item-before-Bin order** to stay deadlock-free with Desk `before_submit` hooks (`lock_stock_voucher_before_submit`):
1. Deduplicate and sort `item_codes` ascending (`ORDER BY name`).
2. Deduplicate and sort `(item_code, warehouse)` `pairs` ascending.
3. **Legacy protocol** (`khitmee_stock_lock_protocol != "adr0003"`, current default):
   - `SELECT name, image, grant_commission FROM tabItem WHERE name IN (...) ORDER BY name FOR UPDATE` (chunks of 500).
   - `SELECT name, item_code, warehouse FROM tabBin WHERE (item_code, warehouse) IN (...) ORDER BY item_code, warehouse, name FOR UPDATE` (chunks of 500; missing Bin allowed because Item is exclusively locked).
4. **ADR-0003 protocol** (`khitmee_stock_lock_protocol == "adr0003"`):
   - Ordinary sales with existing Bins use `LOCK IN SHARE MODE` on `tabItem` (point queries in sorted order) + `FOR UPDATE` on `tabBin FORCE INDEX (unique_item_warehouse)` (point queries in sorted `(item_code, warehouse)` order), plus `LOCK IN SHARE MODE` on `tabSingles` (`allow_negative_stock`) and `tabCompany` (`valuation_method`).
5. **Deadlock Retry**: Retry up to 3 times on MySQL error `1213` (deadlock) or `StockLockRestart` with full `ROLLBACK` + jittered exponential backoff (`20ms -> 40ms -> 80ms -> 160ms`, capped `250ms`).

### 3.4 Naming at submit and after scheduled renaming
Voucher series advance in the posting transaction. Do not confuse a DocType's configured
final naming series with the name or counter state that the installed ERPNext v16
controller actually produces during submission:
- `Sales Invoice`: `ACC-SINV-.YYYY.-` -> `tabSeries.name = "ACC-SINV-{YYYY}-"`, 5-digit zero-padded (`ACC-SINV-2026-317830`, expands naturally past 99999).
- `Stock Entry`: `MAT-STE-.YYYY.-` -> `tabSeries.name = "MAT-STE-{YYYY}-"`, 5-digit zero-padded (`MAT-STE-2026-08216`).
- `Stock Ledger Entry` and `GL Entry`: `StockLedgerEntry.autoname` and `GLEntry.autoname` assign a temporary 10-character hash. On the acceptance fixture both default `to_rename` to `1`. The ERPNext `30 * * * *` scheduler hook `rename_gle_sle_docs` later applies `MAT-SLE-.YYYY.-.#####` / `ACC-GLE-.YYYY.-.#####`. Do not allocate those final series on submit. Deployments that remove the Python scheduler must demonstrate the deferred work still completes.
- `Payment Ledger Entry`: the installed DocType has no `autoname` series or `to_rename` field. Do not introduce an `ACC-PLE-` series delta to make a synthetic test pass.
- Child/auxiliary tables (`Sales Invoice Item`, `Sales Invoice Payment`, `Stock Entry Detail`, `Bin`, `Khitmee Idempotency Log`): 10-character lowercase alphanumeric random hash (`[a-z0-9]{10}`), matching Frappe `generate_hash(length=10)`.

### 3.5 Exact Frappe Rounding (`flt()` — CRITICAL!)
Live `khitmee-perf` uses `System Settings.rounding_method = "Banker's Rounding (legacy)"` (default `currency_precision = 2` for USD if `System Settings.currency_precision` is empty; `float_precision = 3` or `2` — read `tabCurrency` / `tabSingles` at startup!).
Exact `_bankers_rounding_legacy(num: f64, precision: i32) -> f64`:
```text
multiplier = 10f64.powi(precision)
scaled = round_to_8_decimals(if precision != 0 { num * multiplier } else { num })
floor_num = scaled.floor()
decimal_part = scaled - floor_num
if precision == 0 && decimal_part == 0.5:
    out = if (floor_num as i64) % 2 == 0 { floor_num } else { floor_num + 1.0 }
else if decimal_part == 0.5:
    out = floor_num + 1.0          # <-- NOTE: rounds toward +inf for precision > 0!
else:
    out = round_half_to_even(scaled) # Python built-in round()
return if precision != 0 { out / multiplier } else { out }
```
Also support `"Banker's Rounding"` and `"Commercial Rounding"` per `frappe/utils/data.py` if configured.

### 3.6 Exact FIFO & Moving Average SLE Valuation & `stock_queue` Format
- **Batch preload**: Inside the tx after acquiring locks, load the latest non-cancelled SLE for all locked `(item_code, warehouse)` coordinates (1 query using window/lateral or tuple `IN`) AND existing `tabBin` rows.
- **FIFO (`erpnext/stock/valuation.py::FIFOValuation`)**:
  - `stock_queue` column is a JSON array of `[qty, rate]` float pairs, e.g. `[[17685.0, 26.46], [1.0, 26.46]]` (no trailing spaces required, standard `json.dumps` format `[[q, r], ...]`).
  - **Outgoing (`actual_qty < 0`, Sales Invoice or Transfer source)**:
    - Pop `abs(actual_qty)` from the head (`index = 0`) of `stock_queue`:
      - If `qty >= bin[0]`: pop bin, `qty = round_off_if_near_zero(qty - bin[0])` (threshold `1e-6`), add `bin[0] * bin[1]` to consumed value.
      - Else: `bin[0] = round_off_if_near_zero(bin[0] - qty)`, add `qty * bin[1]` to consumed value, `qty = 0`.
    - `stock_value_difference = -(consumed_value)` (or `new_stock_value - prev_stock_value`, exact to float precision).
    - `outgoing_rate = consumed_value / abs(actual_qty)` (on `Sales Invoice Item.incoming_rate` and `Stock Entry Detail.basic_rate`!). Note: on `tabStock Ledger Entry`, `outgoing_rate` is `0` for normal non-return sales/transfers; `incoming_rate = 0` for outgoing, `incoming_rate = outgoing_unit_rate` for transfer target!
    - `stock_value = sum(q * r for [q, r] in queue)`; `qty_after_transaction = prev_qty + actual_qty`; `valuation_rate = stock_value / qty_after_transaction` if `qty_after_transaction > 0` else previous `valuation_rate`.
  - **Incoming (`actual_qty > 0`, Transfer target)**:
    - If `queue` empty -> `[[qty, rate]]`.
    - Else if `queue.last().rate == rate` -> `queue.last().qty += qty`.
    - Else if `queue.last().qty > 0` -> `queue.push([qty, rate])`.
    - `stock_value_difference = qty * rate`, `incoming_rate = rate`, `stock_value = sum(q * r)`, `valuation_rate = stock_value / qty_after_transaction`.
- **Moving Average**:
  - `stock_queue = "[]"`.
  - Outgoing: `valuation_rate = prev_valuation_rate`; `stock_value_difference = actual_qty * valuation_rate`; `stock_value = qty_after_transaction * valuation_rate`.
  - Incoming: `stock_value = prev_stock_value + actual_qty * incoming_rate`; `valuation_rate = stock_value / qty_after_transaction`; `stock_value_difference = actual_qty * incoming_rate`.
- **Duplicate items within one voucher**: Process lines sequentially in `idx` order, updating in-memory `(qty, stock_value, valuation_rate, stock_queue)` per `(item_code, warehouse)` so each subsequent row sees the exact prior row's state!
- **`tabBin` Update**: Single batched `UPDATE tabBin SET actual_qty = ?, stock_value = ?, valuation_rate = ?, stock_uom = ?, projected_qty = ? + COALESCE(ordered_qty,0) + COALESCE(indented_qty,0) + COALESCE(planned_qty,0) - COALESCE(reserved_qty,0) - COALESCE(reserved_qty_for_production,0) - COALESCE(reserved_qty_for_sub_contract,0) - COALESCE(reserved_qty_for_production_plan,0), modified = NOW(6) WHERE name = ?` (or `INSERT` if missing under exclusive Item lock).

### 3.7 Exact GL Entry & Payment Ledger Entry Rows (Verified Live on `khitmee-perf`)
Company defaults (`Khit Me Distribution`): `enable_perpetual_inventory = 1`, `debit_to = "Debtors - KMD"`, `income_account = "Sales - KMD"`, `expense_account = "Cost of Goods Sold - KMD"`, `cash_account = "Cash - KMD"` (via `tabMode of Payment Account`), `cost_center = "Main - KMD"`, `round_off_account = "Round Off - KMD"`, `stock_adjustment_account = "Stock Adjustment - KMD"`. Per-warehouse stock account: `COALESCE(tabWarehouse.account, tabCompany.default_inventory_account)` (e.g. `Stock - Shop 1 - KMD`).

1. **Credit Sales Invoice (`is_pos = 0`, `update_stock = 1`) — 4 GL rows (+1 round-off if `rounding_adjustment != 0`) + 1 PLE row**:
   - **GL #1 (Receivable)**: `account = debit_to`, `party_type = "Customer"`, `party = customer`, `debit = payable_total`, `credit = 0`, `against = income_account`, `against_voucher_type = "Sales Invoice"`, `against_voucher = si.name`. ERPNext `SalesInvoice.make_customer_gl_entry` uses `self.cost_center` (the invoice header, not necessarily the company/item cost center). Compare the persisted GL field against the Oracle.
   - **GL #2 (Income)**: `account = income_account`, `party_type = NULL`, `party = NULL`, `debit = 0`, `credit = base_net_total`, `against = customer`, `cost_center = cost_center`. (If multiple income accounts/cost centers across items, aggregate per `(account, cost_center)`).
   - **GL #3 (Round-Off, only if `base_rounding_adjustment != 0`)**: `account = round_off_account`, `cost_center = round_off_cost_center`, `debit`/`credit` balancing `payable_total - base_net_total`, `against = customer`.
   - **GL #4 (Inventory Credit)**: `account = warehouse_account`, `debit = 0`, `credit = sum(-stock_value_difference)`, `against = expense_account`, `cost_center = cost_center`.
   - **GL #5 (COGS Debit)**: `account = expense_account`, `debit = sum(-stock_value_difference)`, `credit = 0`, `against = warehouse_account`, `cost_center = cost_center`.
   - **PLE #1 (Receivable)**: `account_type = "Receivable"`, `account = debit_to`, `party_type = "Customer"`, `party = customer`, `voucher_type = "Sales Invoice"`, `voucher_no = si.name`, `against_voucher_type = "Sales Invoice"`, `against_voucher = si.name`, `amount = +payable_total`, `amount_in_account_currency = +payable_total`, `delinked = 0`.
2. **POS Cash Sales Invoice (`is_pos = 1`, `payment_mode = "Cash"`, `update_stock = 1`) — 6 GL rows (+1 round-off if any) + 2 PLE rows**:
   - All rows of Credit Sale above (with `outstanding_amount = 0`, `paid_amount = payable_total`, `status = "Paid"`), **PLUS**:
   - **GL #6 (Receivable Settlement Credit)**: `account = debit_to`, `party_type = "Customer"`, `party = customer`, `debit = 0`, `credit = payable_total`, `against = mop_account`, `against_voucher_type = "Sales Invoice"`, `against_voucher = si.name`.
   - **GL #7 (Cash/MoP Debit)**: `account = mop_account` (e.g. `Cash - KMD`), `debit = payable_total`, `credit = 0`, `against = customer`.
   - **PLE #2 (Payment Settlement)**: `account_type = "Receivable"`, `account = debit_to`, `party_type = "Customer"`, `party = customer`, `voucher_type = "Sales Invoice"`, `voucher_no = si.name`, `against_voucher_type = "Sales Invoice"`, `against_voucher = si.name`, `amount = -payable_total`, `amount_in_account_currency = -payable_total`, `delinked = 0`.
   - **Invariant**: `SUM(debit) == SUM(credit)` exact!
3. **Material Transfer Stock Entry (`purpose = "Material Transfer"`) — 2 GL rows (if `source_account != target_account`) + 0 PLE rows**:
   - **GL #1 (Target Warehouse Debit)**: `account = target_warehouse_account`, `debit = total_value`, `credit = 0`, `against = company.stock_adjustment_account` (verified live: `"Stock Adjustment - KMD"`!), `cost_center = cost_center`.
   - **GL #2 (Source Warehouse Credit)**: `account = source_warehouse_account`, `debit = 0`, `credit = total_value`, `against = company.stock_adjustment_account`, `cost_center = cost_center`.
   - (If `source_warehouse_account == target_warehouse_account` and perpetual inventory merges zero-net or emits both: match ERPNext `make_gl_entries` behavior — verified on `Dist Hub 1 - KMD -> Shop 1 - KMD` where accounts differ.)

### 3.8 Exact Profit Summary Invalidation (Mandatory Inside Same Transaction!)
Every submitted voucher MUST replicate `hooks.py` `on_submit` profit hooks inside the SAME atomic transaction:
- **On `Sales Invoice` submit**: `bump_dirty_days_ordered([(company, posting_date)])`:
  1. `SELECT ... FROM tabKhitmee Profit Day State WHERE company = ? AND posting_date = ? FOR UPDATE`
  2. `INSERT INTO tabKhitmee Profit Day State (...) VALUES (UUID(), NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, company, posting_date, 1, 0, 'dirty', NULL, NULL, NULL, 0, 0, 2, currency_prec, float_prec, rounding_method, 1, NULL, NULL) ON DUPLICATE KEY UPDATE dirty_generation = dirty_generation + 1, status = 'dirty', claim_token = NULL, claim_expires_at = NULL, modified = NOW(6)`
- **On `Stock Entry` submit**: `record_dirty_range(company, posting_date, "Stock Entry", stock_entry.name)`:
  - `INSERT INTO tabKhitmee Profit Dirty Range (name, creation, modified, modified_by, owner, docstatus, idx, company, from_date, cursor_date, processed, source_doctype, source_docname) VALUES (UUID(), NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, company, posting_date, NULL, 0, 'Stock Entry', name)`.

---

## 4. Fleet Container Consolidation Audit (Target: 9 Services -> 4–5 Services, >50% RAM Cut)

### 4.1 Audit of Every `hooks.py` Background Job, Event & Container
| Current Service | Idle / Peak RAM | What It Currently Does | Safe Consolidation / Replacement in `profile-2gb-radical.yaml` |
|---|---:|---|---|
| **`cashier`** (Python Gunicorn 1×3) | 118 / 209–416 MiB | `submit_sale`, `submit_transfer`, `search_items`, `savedocs`, `get_sale_status` | **ELIMINATE.** Replaced by `khitmee-edge` (**~25–45 MiB** static Rust binary) for all counter reads/writes, with fail-closed proxy (`savedocs`, Set B) to single `backend`. Saves **~120–210 MiB**. |
| **`counter-read`** (ADR-0009 Python) | — / 224 MiB | Isolated `search_items`, `get_sale_status`, Purchase GETs | **ELIMINATE.** Fully absorbed into async Tokio `khitmee-edge` (non-blocking, zero GIL). Saves **~224 MiB**. |
| **`sale-posting`** (ADR-0008 Python RQ) | — / 192–256 MiB | Async consumer for 100+ line sales (`sale-posting` queue) | **ELIMINATE.** Sync 200-line Rust posting runs in <100 ms (well under 1.5 s); if `khitmee_background_sales=1` is ever toggled, a Tokio task inside `khitmee-edge` drains `tabKhitmee Sale Posting Request`. Saves **~192–256 MiB**. |
| **`scheduler`** (Python `bench schedule`) | **79** / 96 MiB | Runs 5 cron/hourly jobs in `hooks.py`: `dispatch_pending_sales` (`* * * * *`), `process_dirty_slices_scheduled` (`*/10`), `enqueue_yesterday_rollover` (`00:05`), `nightly_reconcile` (`02:40`), `cleanup_expired_exports` (hourly), plus Frappe periodic cleanup | **ELIMINATE** as a separate 80 MiB Python interpreter! `khitmee-edge` runs a lightweight Tokio timer loop for the 5 `khitmee_ops` schedules (executing SQL/file cleanup directly or invoking single `backend` for Set B rebuilds). Saves **~80–96 MiB**. |
| **`queue`** (Python RQ worker) | 55 / 200–256 MiB | Runs `run_profit_csv_export` (full-year CSV), `rebuilder` jobs, rare Desk background jobs | **ELIMINATE** for perf/counter stack (or keep disabled by default; `khitmee-profit` inside `khitmee-edge` directly claims and streams `Khitmee Profit Export Log` jobs in <15 MiB RSS!). Note: if a Frappe Desk job requires RQ, it can run inline/on-demand in `backend`. Saves **~55–256 MiB**. |
| **`redis-queue`** (Redis 8.6) | 7 / 32 MiB | RQ job broker + Socket.IO pub/sub | **CONSOLIDATE** into single `redis-cache` instance (separate Redis DB index `db=1` for queue if `backend` ever touches `redis_queue`, configured in `common_site_config.json` as `redis://redis-cache:6379/1`). Saves **~7–32 MiB** and 1 container. |
| **`websocket`** (Node `socketio.js`) | 39 / 72 MiB | Frappe Desk `/socket.io` realtime notifications. **Zero usage** in `apps/khitmee_ops/` (`search`, `vouchers`, `profit_summary`, `public/js/` all have 0 `socket.io`/`publish_realtime` references) and **zero usage** in `perf-suite/k6/`! | **ELIMINATE** from radical perf profile (return `404`/`503` or stub on `/socket.io` if Desk browser ever polls; optional profile toggle if full Desk realtime is needed). Saves **~39–72 MiB**. |
| **`backend`** (Python Gunicorn 1×1 sync) | 111 / 224 MiB | **KEEP (1 consolidated Oracle container, `192–208 MiB` cap).** Serves `login`, `/app`, Desk `savedocs` (PR/PI), Set B Oracle fallbacks, `transaction_preview.recalculate`, and unmodified ERPNext Oracle. | Retained as the single fail-closed ERPNext Oracle! |
| **`db`** (MariaDB 11.8 + jemalloc) | 401 / 544 MiB | Authoritative relational store. With Rust eliminating InnoDB report/export thrashing + 5,024->15 SQL/voucher, we can test keeping `320M` BP (or tuning down to `224–256M` BP if total fleet peak needs extra cut while preserving hit rate!). | Retained (`mem_limit: 448m–512m`, BP `256M–320M`). |
| **`frontend`** (Nginx 1.26) | 4 / 24 MiB | Static assets (`/assets`), gzip, `X-K6-Request-Id` attribution JSON logs (`perf-suite/seasonal/attribution.py`), TLS/proxy entrypoint | **KEEP** (only **3.9 MiB** RSS!) and point ALL hot upstreams to `khitmee-edge:8088`, preserving 100% of `perf-suite` nginx attribution logs and static asset serving! |

### 4.2 Projected Radical Fleet Memory Budget (`profile-2gb-radical.yaml`)
| Service | Ceiling (MiB) | Projected Idle (MiB) | Projected Peak Load (MiB) |
|---|---:|---:|---:|
| `db` (MariaDB 11.8, 256–320M BP) | 480–512 | ~340–400 | ~420–460 |
| `backend` (Single ERPNext Oracle 1×1 sync) | 208 | ~110 | ~150–180 |
| **`khitmee-edge`** (Unified Rust gateway + core + read + profit + scheduler) | **96** | **~20–30** | **~45–65** |
| `redis-cache` (Unified cache db0 + queue db1) | 48 | ~25–35 | ~35–42 |
| `frontend` (Nginx static + attribution logs) | 16 | ~4 | ~8 |
| **TOTAL FLEET (5 running services)** | **848–880 MiB** | **~500–575 MiB** | **~660–755 MiB** |

- **vs Current ADR-0004/0009 Baseline**: Configured ceilings drop **1,728–1,984 MiB -> 848–880 MiB (-51% to -56%)**; loaded fleet peak drops **1,270–1,726 MiB -> ~660–755 MiB (-48% to -56%)**, comfortably beating Acceptance Scorecard #6's `<= 750–900 MiB` target with >1.2 GiB of free guest RAM!

### 4.3 `perf-suite` Script & Healthcheck Compatibility Checklist
So nothing breaks when deploying `profile-2gb-radical.yaml`:
1. **`perf-suite/scripts/stats-collector.sh`**: **Already dynamic!** Discovers all containers via `docker ps --filter label=com.docker.compose.project=khitmee-perf` (line 337) — automatically measures `khitmee-edge` and all 5 services with zero changes needed!
2. **`perf-suite/scripts/up.sh`**: Currently hardcodes `PROFILE` allowlist (`2gb|2gb-adr|2gb-guest|4gb`) and `python_services=(backend scheduler cashier queue ...)`. Add `--profile 2gb-radical` cleanly so it only restarts/checks `backend` + `khitmee-edge` (and skips missing `cashier`/`scheduler`/`queue`/`websocket`).
3. **`perf-suite/scripts/verify_guest_cgroup.sh` & `perf-suite/seasonal/resource_proof.py`**: Both hardcode `expected_services` dictionaries per profile (`adr-2gb-guest`, `adr0009-control`, `adr0009-write-admission`). Register `"radical-2gb"` as a new profile entry with the exact 5 running services (+ exited `configurator`) inside `khitmeeperf.slice` (`cpu.max=200000 100000`, `memory.max=2147483648`, `memory.swap.max=0`) — **never weaken** the existing ADR-0004/0009 profile definitions!
4. **`tools/khitmee_dev.py` & `tools/perf_parity.py`**: `status` lists all `khitmee-perf-*` containers dynamically; `perf_parity.py --runner sidecar` connects to `khitmee-perf-db-1`, `khitmee-perf-redis-cache-1`, and `perf-sites` volume (all preserved unchanged!). Keep `redis_queue` in `common_site_config.json` pointing to `redis://redis-cache:6379/1` so any Frappe sidecar or `backend` call never errors on a missing `redis-queue` hostname.
5. **Nginx Attribution (`perf-suite/seasonal/attribution.py`)**: Keep `frontend` Nginx emitting the exact JSON access log format with `X-K6-Request-Id` and `$upstream_pool`, and emit a matching `X-K6-Request-Id` service-duration log line from `khitmee-edge` so `attribution.py` joins request IDs seamlessly!
