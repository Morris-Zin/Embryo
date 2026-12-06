//! Atomic batched MariaDB SQL builders & executors for `khitmee-core`.
//!
//! Collapses 5,000–6,147 per-voucher SQL statements in Python down to ~12–16 batched
//! statements inside ONE `REPEATABLE READ` MariaDB transaction:
//! - Exact Item-before-Bin canonical locking (`Legacy` & `Adr0003`)
//! - Batch `tabSeries` allocation (1 locked round-trip per prefix, zero gaps on rollback)
//! - Multi-row batched INSERTs (chunked safely below MariaDB's 65,535-placeholder limit)
//! - Single batched `CASE name ... END` `UPDATE tabBin`
//! - Atomic `tabKhitmee Idempotency Log` reserve & bind
//! - Mandatory in-transaction Profit Summary invalidation (`tabKhitmee Profit Day State` / `Dirty Range`)

use crate::gl_ple::{PendingGlEntry, PendingPleEntry};
use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use khitmee_proto::{
    EngineError, FallbackReason, RoundingMethod, StockLockProtocol,
    schema_catalog::{
        IDX_BIN_UNIQUE_ITEM_WAREHOUSE, TAB_BIN, TAB_GL_ENTRY, TAB_ITEM,
        TAB_KHITMEE_IDEMPOTENCY_LOG, TAB_KHITMEE_PROFIT_DAY_STATE,
        TAB_KHITMEE_PROFIT_DIRTY_RANGE, TAB_PAYMENT_LEDGER_ENTRY, TAB_SALES_INVOICE,
        TAB_SALES_INVOICE_ITEM, TAB_SALES_INVOICE_PAYMENT, TAB_SERIES, TAB_STOCK_ENTRY,
        TAB_STOCK_ENTRY_DETAIL, TAB_STOCK_LEDGER_ENTRY,
    },
};
use rand::Rng;
use rust_decimal::Decimal;
use sqlx::{MySql, QueryBuilder, Row, Transaction};
use std::collections::BTreeMap;

/// Safe chunk size for multi-row INSERTs (250 * 40 cols = 10,000 placeholders << 65,535).
pub const BATCH_INSERT_CHUNK: usize = 250;
pub const LOCK_BATCH_SIZE: usize = 500;
pub const FUTURE_SLE_UNION_CHUNK: usize = 50;

const HASH_ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// Generate a 10-character lowercase alphanumeric hash matching Frappe `generate_hash(length=10)`.
pub fn generate_frappe_hash() -> String {
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(10);
    for _ in 0..10 {
        let idx = rng.gen_range(0..36);
        out.push(HASH_ALPHABET[idx] as char);
    }
    out
}

/// Generate a standard lowercase RFC 4122 UUIDv4 string matching Python `str(uuid.uuid4())`.
pub fn generate_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

/// Format a `tabSeries` document name with 5-digit zero padding (expanding naturally past 99,999).
#[inline]
pub fn format_series_name(prefix: &str, counter: i64) -> String {
    format!("{prefix}{counter:05}")
}

/// Check if an `sqlx::Error` is a MySQL/MariaDB duplicate-key error (1062).
pub fn is_duplicate_entry(err: &sqlx::Error) -> bool {
    if let sqlx::Error::Database(db_err) = err {
        if db_err.code().as_deref() == Some("23000")
            && db_err.message().contains("Duplicate entry")
        {
            return true;
        }
        if db_err.code().as_deref() == Some("1062") {
            return true;
        }
    }
    false
}

/// Check if an `sqlx::Error` is a retryable MySQL/MariaDB deadlock (1213) or lock wait timeout (1205).
pub fn is_retryable_lock_error(err: &sqlx::Error) -> bool {
    if let sqlx::Error::Database(db_err) = err {
        let code = db_err.code().unwrap_or_default();
        if code == "40001" || code == "1213" || code == "1205" || code == "HY000" {
            let msg = db_err.message().to_ascii_lowercase();
            if code == "40001"
                || code == "1213"
                || code == "1205"
                || msg.contains("deadlock")
                || msg.contains("lock wait timeout")
            {
                return true;
            }
        }
    }
    false
}

/// Resolve fixed UTC offset (in minutes) for common non-DST IANA zones (e.g. Myanmar `Asia/Yangon`).
pub fn fixed_iana_offset_minutes(tz: &str) -> Option<i64> {
    match tz.trim() {
        "" | "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" => Some(0),
        "Asia/Yangon" | "Asia/Rangoon" => Some(6 * 60 + 30),
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" | "Asia/Saigon" | "Asia/Jakarta" | "Asia/Phnom_Penh"
        | "Asia/Vientiane" => Some(7 * 60),
        "Asia/Singapore" | "Asia/Kuala_Lumpur" | "Asia/Shanghai" | "Asia/Hong_Kong"
        | "Asia/Manila" | "Asia/Taipei" => Some(8 * 60),
        "Asia/Tokyo" | "Asia/Seoul" => Some(9 * 60),
        "Asia/Kolkata" | "Asia/Calcutta" | "Asia/Colombo" => Some(5 * 60 + 30),
        "Asia/Dhaka" => Some(6 * 60),
        "Asia/Dubai" | "Asia/Muscat" => Some(4 * 60),
        _ => None,
    }
}

/// Capture posting datetime AFTER stock locks are acquired, respecting `System Settings.time_zone`.
pub async fn capture_site_posting_datetime(
    tx: &mut Transaction<'_, MySql>,
    time_zone: Option<&str>,
) -> Result<Result<NaiveDateTime, FallbackReason>, EngineError> {
    let tz = time_zone.map(str::trim).unwrap_or("");
    if tz.is_empty() {
        // When System Settings.time_zone is NULL/empty, Frappe uses the container/DB local timezone.
        // Cast `NOW(6)` to `DATETIME(6)` so MariaDB sends wire type 12 (`MYSQL_TYPE_DATETIME`),
        // which `sqlx::mysql` decodes cleanly into `chrono::NaiveDateTime` (#64).
        let now: NaiveDateTime = sqlx::query_scalar("SELECT CAST(NOW(6) AS DATETIME(6))")
            .fetch_one(&mut **tx)
            .await?;
        return Ok(Ok(now));
    }

    if let Some(offset_min) = fixed_iana_offset_minutes(tz) {
        let utc_now: NaiveDateTime = sqlx::query_scalar("SELECT UTC_TIMESTAMP(6)")
            .fetch_one(&mut **tx)
            .await?;
        return Ok(Ok(utc_now + Duration::minutes(offset_min)));
    }

    // Attempt MariaDB CONVERT_TZ for any other IANA timezone; fail closed if tz tables are absent.
    let converted: Option<NaiveDateTime> =
        sqlx::query_scalar("SELECT CONVERT_TZ(UTC_TIMESTAMP(6), 'UTC', ?)")
            .bind(tz)
            .fetch_one(&mut **tx)
            .await?;
    match converted {
        Some(dt) => Ok(Ok(dt)),
        None => Ok(Err(FallbackReason::UnknownEdgeCase(format!(
            "unsupported_timezone:{tz}"
        )))),
    }
}

/// Capture site current datetime on a pool connection (used by read-only status endpoints),
/// respecting `System Settings.time_zone`.
pub async fn capture_site_now_pool(
    pool: &sqlx::MySqlPool,
    time_zone: Option<&str>,
) -> Result<Result<NaiveDateTime, FallbackReason>, EngineError> {
    let tz = time_zone.map(str::trim).unwrap_or("");
    if tz.is_empty() {
        let now: NaiveDateTime = sqlx::query_scalar("SELECT CAST(NOW(6) AS DATETIME(6))")
            .fetch_one(pool)
            .await?;
        return Ok(Ok(now));
    }
    if let Some(offset_min) = fixed_iana_offset_minutes(tz) {
        let utc_now: NaiveDateTime = sqlx::query_scalar("SELECT UTC_TIMESTAMP(6)")
            .fetch_one(pool)
            .await?;
        return Ok(Ok(utc_now + Duration::minutes(offset_min)));
    }
    let converted: Option<NaiveDateTime> =
        sqlx::query_scalar("SELECT CONVERT_TZ(UTC_TIMESTAMP(6), 'UTC', ?)")
            .bind(tz)
            .fetch_one(pool)
            .await?;
    match converted {
        Some(dt) => Ok(Ok(dt)),
        None => Ok(Err(FallbackReason::UnknownEdgeCase(format!(
            "unsupported_timezone:{tz}"
        )))),
    }
}

/// Acquire a MariaDB connection and explicitly set `REPEATABLE READ` isolation
/// BEFORE starting the next transaction (#53 finding #3b).
pub async fn acquire_repeatable_read_conn(
    pool: &sqlx::MySqlPool,
) -> Result<sqlx::pool::PoolConnection<MySql>, EngineError> {
    let mut conn = pool.acquire().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *conn)
        .await?;
    Ok(conn)
}

/// Batch-allocate consecutive `tabSeries` IDs inside the active transaction (zero gaps on rollback!).
///
/// Accepts `(prefix, count)` pairs, sorts prefixes deterministically to avoid `tabSeries` deadlocks,
/// locks existing rows in ONE `SELECT ... FOR UPDATE`, updates/inserts in ONE statement, and for any
/// newly inserted prefixes re-reads the committed/locked `current` counter inside the same tx to
/// compute `first_id = current - count + 1` (eliminating duplicate-ID race on concurrent new prefixes!).
pub async fn allocate_series_batch(
    tx: &mut Transaction<'_, MySql>,
    requests: &[(&str, u32)],
) -> Result<BTreeMap<String, i64>, EngineError> {
    let mut needed: BTreeMap<String, u32> = BTreeMap::new();
    for &(prefix, count) in requests {
        if count > 0 {
            *needed.entry(prefix.to_string()).or_insert(0) += count;
        }
    }
    if needed.is_empty() {
        return Ok(BTreeMap::new());
    }

    let prefixes: Vec<&String> = needed.keys().collect();
    let mut qb = QueryBuilder::<MySql>::new(format!(
        "SELECT `name`, `current` FROM `{TAB_SERIES}` WHERE `name` IN ("
    ));
    let mut sep = qb.separated(", ");
    for p in &prefixes {
        sep.push_bind(*p);
    }
    qb.push(") ORDER BY `name` FOR UPDATE");

    let rows = qb.build().fetch_all(&mut **tx).await?;
    let mut existing: BTreeMap<String, i64> = BTreeMap::new();
    for row in rows {
        let name: String = row.try_get("name")?;
        let current: i32 = row.try_get("current")?;
        existing.insert(name, i64::from(current));
    }

    let mut first_ids: BTreeMap<String, i64> = BTreeMap::new();
    let mut to_update: Vec<(&String, u32)> = Vec::new();
    let mut to_insert: Vec<(&String, u32)> = Vec::new();

    for (prefix, &count) in &needed {
        if let Some(&cur) = existing.get(prefix) {
            first_ids.insert(prefix.clone(), cur + 1);
            to_update.push((prefix, count));
        } else {
            to_insert.push((prefix, count));
        }
    }

    if !to_update.is_empty() {
        let mut uq = QueryBuilder::<MySql>::new(format!(
            "UPDATE `{TAB_SERIES}` SET `current` = CASE `name` "
        ));
        for (prefix, count) in &to_update {
            uq.push("WHEN ");
            uq.push_bind(*prefix);
            uq.push(" THEN `current` + ");
            uq.push_bind(*count as i64);
            uq.push(" ");
        }
        uq.push("END WHERE `name` IN (");
        let mut sep = uq.separated(", ");
        for (prefix, _) in &to_update {
            sep.push_bind(*prefix);
        }
        uq.push(")");
        uq.build().execute(&mut **tx).await?;
    }

    if !to_insert.is_empty() {
        let mut iq = QueryBuilder::<MySql>::new(format!(
            "INSERT INTO `{TAB_SERIES}` (`name`, `current`) "
        ));
        iq.push_values(to_insert.iter(), |mut b, (prefix, count)| {
            b.push_bind(*prefix).push_bind(*count as i64);
        });
        iq.push(" ON DUPLICATE KEY UPDATE `current` = `current` + VALUES(`current`)");
        iq.build().execute(&mut **tx).await?;

        // Re-read authoritative post-upsert `current` for all newly inserted prefixes inside the
        // same transaction so two concurrent racers on a brand-new prefix NEVER reuse ID 1!
        let mut rq = QueryBuilder::<MySql>::new(format!(
            "SELECT `name`, `current` FROM `{TAB_SERIES}` WHERE `name` IN ("
        ));
        let mut sep = rq.separated(", ");
        for (prefix, _) in &to_insert {
            sep.push_bind(*prefix);
        }
        rq.push(")");
        let post_rows = rq.build().fetch_all(&mut **tx).await?;
        for row in post_rows {
            let name: String = row.try_get("name")?;
            let current: i32 = row.try_get("current")?;
            let count = needed[&name];
            first_ids.insert(name, i64::from(current) - i64::from(count) + 1);
        }
    }

    Ok(first_ids)
}

/// Atomically insert a `tabKhitmee Idempotency Log` reservation row inside the active transaction.
/// Returns `Ok(true)` if reserved, `Ok(false)` on MySQL duplicate key (1062).
pub async fn reserve_idempotency_key(
    tx: &mut Transaction<'_, MySql>,
    user: &str,
    key: &str,
    fingerprint: &str,
) -> Result<bool, EngineError> {
    let row_name = generate_frappe_hash();
    let sql = format!(
        "INSERT INTO `{TAB_KHITMEE_IDEMPOTENCY_LOG}` \
        (`name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
         `idempotency_key`, `request_fingerprint`) \
        VALUES (?, NOW(6), NOW(6), ?, ?, 0, 0, ?, ?)"
    );
    match sqlx::query(&sql)
        .bind(&row_name)
        .bind(user)
        .bind(user)
        .bind(key)
        .bind(fingerprint)
        .execute(&mut **tx)
        .await
    {
        Ok(_) => Ok(true),
        Err(err) if is_duplicate_entry(&err) => Ok(false),
        Err(err) => Err(EngineError::Db(err)),
    }
}

/// Bind the created voucher name to the reserved `tabKhitmee Idempotency Log` row.
pub async fn bind_idempotency_reservation(
    tx: &mut Transaction<'_, MySql>,
    key: &str,
    reference_doctype: &str,
    reference_name: &str,
) -> Result<(), EngineError> {
    let sql = format!(
        "UPDATE `{TAB_KHITMEE_IDEMPOTENCY_LOG}` \
        SET `reference_doctype` = ?, `reference_name` = ?, `modified` = NOW(6) \
        WHERE `idempotency_key` = ?"
    );
    sqlx::query(&sql)
        .bind(reference_doctype)
        .bind(reference_name)
        .bind(key)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Acquire canonical sorted Item locks (`FOR UPDATE` for Legacy/transfers, `LOCK IN SHARE MODE` for Adr0003 sales)
/// and return the locked `tabItem` rows in ONE batched round-trip!
pub async fn lock_and_load_items(
    tx: &mut Transaction<'_, MySql>,
    ordered_codes: &[String],
    protocol: StockLockProtocol,
    ordinary_sale: bool,
) -> Result<Vec<sqlx::mysql::MySqlRow>, EngineError> {
    if ordered_codes.is_empty() {
        return Ok(Vec::new());
    }
    let lock_clause = if protocol == StockLockProtocol::Adr0003 && ordinary_sale {
        "LOCK IN SHARE MODE"
    } else {
        "FOR UPDATE"
    };
    let mut results = Vec::with_capacity(ordered_codes.len());
    for chunk in ordered_codes.chunks(LOCK_BATCH_SIZE) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `name`, `item_code`, `item_name`, `description`, `item_group`, `brand`, \
                    `stock_uom`, `disabled`, `has_variants`, `is_stock_item`, `is_sales_item`, \
                    `is_fixed_asset`, `has_serial_no`, `has_batch_no`, `allow_negative_stock`, \
                    `enable_deferred_revenue`, `valuation_method`, `grant_commission` \
             FROM `{TAB_ITEM}` WHERE `name` IN ("
        ));
        let mut sep = qb.separated(", ");
        for code in chunk {
            sep.push_bind(code);
        }
        qb.push(format!(") ORDER BY `name` {lock_clause}"));
        let rows = qb.build().fetch_all(&mut **tx).await?;
        results.extend(rows);
    }
    Ok(results)
}

/// Acquire canonical sorted `FOR UPDATE` Bin locks (`FORCE INDEX (unique_item_warehouse)`)
/// and return full Bin columns in ONE batched round-trip!
pub async fn lock_and_load_bins(
    tx: &mut Transaction<'_, MySql>,
    ordered_pairs: &[(String, String)],
) -> Result<Vec<sqlx::mysql::MySqlRow>, EngineError> {
    if ordered_pairs.is_empty() {
        return Ok(Vec::new());
    }
    let mut results = Vec::with_capacity(ordered_pairs.len());
    for chunk in ordered_pairs.chunks(LOCK_BATCH_SIZE) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `name`, `item_code`, `warehouse`, `actual_qty`, `ordered_qty`, `indented_qty`, \
                    `planned_qty`, `reserved_qty`, `reserved_qty_for_production`, \
                    `reserved_qty_for_sub_contract`, `reserved_qty_for_production_plan`, \
                    `valuation_rate`, `stock_value`, `stock_uom` \
             FROM `{TAB_BIN}` FORCE INDEX (`{IDX_BIN_UNIQUE_ITEM_WAREHOUSE}`) \
             WHERE (`item_code`, `warehouse`) IN ("
        ));
        let mut sep = qb.separated(", ");
        for (item_code, warehouse) in chunk {
            sep.push("(");
            sep.push_bind_unseparated(item_code);
            sep.push_unseparated(", ");
            sep.push_bind_unseparated(warehouse);
            sep.push_unseparated(")");
        }
        qb.push(") ORDER BY `item_code`, `warehouse`, `name` FOR UPDATE");
        let rows = qb.build().fetch_all(&mut **tx).await?;
        results.extend(rows);
    }
    Ok(results)
}

// ---------------------------------------------------------------------------
// Batched Ledger Row Payloads & Multi-Row INSERT / UPDATE Executors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SalesInvoiceInsert {
    pub name: String,
    pub now: NaiveDateTime,
    pub user: String,
    pub company: String,
    pub naming_series: String,
    pub customer: String,
    pub customer_name: String,
    pub title: String,
    pub customer_group: Option<String>,
    pub territory: Option<String>,
    pub posting_date: NaiveDate,
    pub posting_time: NaiveTime,
    pub due_date: NaiveDate,
    pub is_pos: i8,
    pub set_warehouse: String,
    pub cost_center: String,
    pub currency: String,
    pub selling_price_list: String,
    pub ignore_pricing_rule: i8,
    pub disable_rounded_total: i8,
    pub total_qty: Decimal,
    pub base_total: Decimal,
    pub base_net_total: Decimal,
    pub total: Decimal,
    pub net_total: Decimal,
    pub grand_total: Decimal,
    pub rounded_total: Decimal,
    pub rounding_adjustment: Decimal,
    pub base_grand_total: Decimal,
    pub base_rounded_total: Decimal,
    pub base_rounding_adjustment: Decimal,
    pub paid_amount: Decimal,
    pub base_paid_amount: Decimal,
    pub outstanding_amount: Decimal,
    pub debit_to: String,
    pub against_income_account: String,
    pub status: String,
    pub letter_head: Option<String>,
}

pub async fn insert_sales_invoice(
    tx: &mut Transaction<'_, MySql>,
    si: &SalesInvoiceInsert,
) -> Result<(), EngineError> {
    let sql = format!(
        "INSERT INTO `{TAB_SALES_INVOICE}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `naming_series`, `customer`, `customer_name`, `title`, \
            `customer_group`, `territory`, `posting_date`, `posting_time`, `set_posting_time`, \
            `due_date`, `is_pos`, `is_return`, `update_stock`, `set_warehouse`, `cost_center`, \
            `currency`, `conversion_rate`, `selling_price_list`, `price_list_currency`, \
            `plc_conversion_rate`, `ignore_pricing_rule`, `disable_rounded_total`, \
            `total_qty`, `base_total`, `base_net_total`, `total`, `net_total`, \
            `total_taxes_and_charges`, `base_total_taxes_and_charges`, \
            `discount_amount`, `base_discount_amount`, `write_off_amount`, `base_write_off_amount`, \
            `grand_total`, `rounded_total`, `rounding_adjustment`, \
            `base_grand_total`, `base_rounded_total`, `base_rounding_adjustment`, \
            `paid_amount`, `base_paid_amount`, `change_amount`, `base_change_amount`, \
            `outstanding_amount`, `debit_to`, `party_account_currency`, \
            `against_income_account`, `is_opening`, `status`, `letter_head` \
        ) VALUES ( \
            ?, ?, ?, ?, ?, 1, 0, \
            ?, ?, ?, ?, ?, \
            ?, ?, ?, ?, 1, \
            ?, ?, 0, 1, ?, ?, \
            ?, 1, ?, ?, \
            1, ?, ?, \
            ?, ?, ?, ?, ?, \
            0, 0, \
            0, 0, 0, 0, \
            ?, ?, ?, \
            ?, ?, ?, \
            ?, ?, 0, 0, \
            ?, ?, ?, \
            ?, 'No', ?, ? \
        )"
    );
    sqlx::query(&sql)
        .bind(&si.name)
        .bind(si.now)
        .bind(si.now)
        .bind(&si.user)
        .bind(&si.user)
        .bind(&si.company)
        .bind(&si.naming_series)
        .bind(&si.customer)
        .bind(&si.customer_name)
        .bind(&si.title)
        .bind(&si.customer_group)
        .bind(&si.territory)
        .bind(si.posting_date)
        .bind(si.posting_time)
        .bind(si.due_date)
        .bind(si.is_pos)
        .bind(&si.set_warehouse)
        .bind(&si.cost_center)
        .bind(&si.currency)
        .bind(&si.selling_price_list)
        .bind(&si.currency)
        .bind(si.ignore_pricing_rule)
        .bind(si.disable_rounded_total)
        .bind(si.total_qty)
        .bind(si.base_total)
        .bind(si.base_net_total)
        .bind(si.total)
        .bind(si.net_total)
        .bind(si.grand_total)
        .bind(si.rounded_total)
        .bind(si.rounding_adjustment)
        .bind(si.base_grand_total)
        .bind(si.base_rounded_total)
        .bind(si.base_rounding_adjustment)
        .bind(si.paid_amount)
        .bind(si.base_paid_amount)
        .bind(si.outstanding_amount)
        .bind(&si.debit_to)
        .bind(&si.currency)
        .bind(&si.against_income_account)
        .bind(&si.status)
        .bind(&si.letter_head)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct SalesInvoiceItemInsert {
    pub name: String,
    pub parent: String,
    pub idx: i32,
    pub barcode: Option<String>,
    pub item_code: String,
    pub item_name: String,
    pub description: String,
    pub item_group: Option<String>,
    pub brand: Option<String>,
    pub qty: Decimal,
    pub stock_uom: String,
    pub uom: String,
    pub conversion_factor: Decimal,
    pub stock_qty: Decimal,
    pub price_list_rate: Decimal,
    pub rate: Decimal,
    pub amount: Decimal,
    pub stock_uom_rate: Decimal,
    pub income_account: String,
    pub expense_account: String,
    pub warehouse: String,
    pub incoming_rate: Decimal,
    pub actual_qty: Decimal,
    pub cost_center: String,
    pub grant_commission: i8,
}

pub async fn insert_sales_invoice_items_batch(
    tx: &mut Transaction<'_, MySql>,
    now: NaiveDateTime,
    user: &str,
    rows: &[SalesInvoiceItemInsert],
) -> Result<(), EngineError> {
    for chunk in rows.chunks(BATCH_INSERT_CHUNK) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "INSERT INTO `{TAB_SALES_INVOICE_ITEM}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `parent`, `parentfield`, `parenttype`, \
                `barcode`, `item_code`, `item_name`, `description`, `item_group`, `brand`, \
                `qty`, `stock_uom`, `uom`, `conversion_factor`, `stock_qty`, \
                `price_list_rate`, `base_price_list_rate`, `rate_with_margin`, `base_rate_with_margin`, \
                `rate`, `amount`, `base_rate`, `base_amount`, `stock_uom_rate`, \
                `net_rate`, `net_amount`, `base_net_rate`, `base_net_amount`, \
                `income_account`, `expense_account`, `warehouse`, `incoming_rate`, `actual_qty`, \
                `cost_center`, `grant_commission`, `apply_tds`, `item_tax_rate` \
            ) "
        ));
        qb.push_values(chunk.iter(), |mut b, r| {
            b.push_bind(&r.name)
                .push_bind(now)
                .push_bind(now)
                .push_bind(user)
                .push_bind(user)
                .push_bind(1i8)
                .push_bind(r.idx)
                .push_bind(&r.parent)
                .push_bind("items")
                .push_bind("Sales Invoice")
                .push_bind(&r.barcode)
                .push_bind(&r.item_code)
                .push_bind(&r.item_name)
                .push_bind(&r.description)
                .push_bind(&r.item_group)
                .push_bind(&r.brand)
                .push_bind(r.qty)
                .push_bind(&r.stock_uom)
                .push_bind(&r.uom)
                .push_bind(r.conversion_factor)
                .push_bind(r.stock_qty)
                .push_bind(r.price_list_rate)
                .push_bind(r.price_list_rate)
                .push_bind(r.rate)
                .push_bind(r.rate)
                .push_bind(r.rate)
                .push_bind(r.amount)
                .push_bind(r.rate)
                .push_bind(r.amount)
                .push_bind(r.stock_uom_rate)
                .push_bind(r.rate)
                .push_bind(r.amount)
                .push_bind(r.rate)
                .push_bind(r.amount)
                .push_bind(&r.income_account)
                .push_bind(&r.expense_account)
                .push_bind(&r.warehouse)
                .push_bind(r.incoming_rate)
                .push_bind(r.actual_qty)
                .push_bind(&r.cost_center)
                .push_bind(r.grant_commission)
                .push_bind(1i8)
                .push_bind("{}");
        });
        qb.build().execute(&mut **tx).await?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct SalesInvoicePaymentInsert {
    pub name: String,
    pub parent: String,
    pub mode_of_payment: String,
    pub amount: Decimal,
    pub account: String,
    pub payment_type: Option<String>,
}

pub async fn insert_sales_invoice_payment(
    tx: &mut Transaction<'_, MySql>,
    now: NaiveDateTime,
    user: &str,
    p: &SalesInvoicePaymentInsert,
) -> Result<(), EngineError> {
    let sql = format!(
        "INSERT INTO `{TAB_SALES_INVOICE_PAYMENT}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `parent`, `parentfield`, `parenttype`, \
            `default`, `mode_of_payment`, `amount`, `base_amount`, `account`, `type` \
        ) VALUES (?, ?, ?, ?, ?, 1, 1, ?, 'payments', 'Sales Invoice', 0, ?, ?, ?, ?, ?)"
    );
    sqlx::query(&sql)
        .bind(&p.name)
        .bind(now)
        .bind(now)
        .bind(user)
        .bind(user)
        .bind(&p.parent)
        .bind(&p.mode_of_payment)
        .bind(p.amount)
        .bind(p.amount)
        .bind(&p.account)
        .bind(&p.payment_type)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct StockEntryInsert {
    pub name: String,
    pub now: NaiveDateTime,
    pub user: String,
    pub company: String,
    pub naming_series: String,
    pub posting_date: NaiveDate,
    pub posting_time: NaiveTime,
    pub from_warehouse: String,
    pub to_warehouse: String,
    pub total_outgoing_value: Decimal,
    pub total_incoming_value: Decimal,
    pub value_difference: Decimal,
    pub total_amount: Decimal,
    pub letter_head: Option<String>,
}

pub async fn insert_stock_entry(
    tx: &mut Transaction<'_, MySql>,
    se: &StockEntryInsert,
) -> Result<(), EngineError> {
    let sql = format!(
        "INSERT INTO `{TAB_STOCK_ENTRY}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `naming_series`, `stock_entry_type`, `purpose`, \
            `posting_date`, `posting_time`, `set_posting_time`, \
            `from_warehouse`, `to_warehouse`, `add_to_transit`, \
            `total_outgoing_value`, `total_incoming_value`, `value_difference`, `total_amount`, \
            `is_opening`, `letter_head` \
        ) VALUES ( \
            ?, ?, ?, ?, ?, 1, 0, \
            ?, ?, 'Material Transfer', 'Material Transfer', \
            ?, ?, 1, \
            ?, ?, 0, \
            ?, ?, ?, ?, \
            'No', ? \
        )"
    );
    sqlx::query(&sql)
        .bind(&se.name)
        .bind(se.now)
        .bind(se.now)
        .bind(&se.user)
        .bind(&se.user)
        .bind(&se.company)
        .bind(&se.naming_series)
        .bind(se.posting_date)
        .bind(se.posting_time)
        .bind(&se.from_warehouse)
        .bind(&se.to_warehouse)
        .bind(se.total_outgoing_value)
        .bind(se.total_incoming_value)
        .bind(se.value_difference)
        .bind(se.total_amount)
        .bind(&se.letter_head)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct StockEntryDetailInsert {
    pub name: String,
    pub parent: String,
    pub idx: i32,
    pub barcode: Option<String>,
    pub s_warehouse: String,
    pub t_warehouse: String,
    pub item_code: String,
    pub item_name: String,
    pub description: String,
    pub item_group: Option<String>,
    pub qty: Decimal,
    pub transfer_qty: Decimal,
    pub uom: String,
    pub stock_uom: String,
    pub conversion_factor: Decimal,
    pub basic_rate: Decimal,
    pub valuation_rate: Decimal,
    pub basic_amount: Decimal,
    pub amount: Decimal,
    pub expense_account: String,
    pub cost_center: String,
}

pub async fn insert_stock_entry_details_batch(
    tx: &mut Transaction<'_, MySql>,
    now: NaiveDateTime,
    user: &str,
    rows: &[StockEntryDetailInsert],
) -> Result<(), EngineError> {
    for chunk in rows.chunks(BATCH_INSERT_CHUNK) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "INSERT INTO `{TAB_STOCK_ENTRY_DETAIL}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `parent`, `parentfield`, `parenttype`, \
                `barcode`, `s_warehouse`, `t_warehouse`, \
                `item_code`, `item_name`, `description`, `item_group`, \
                `qty`, `transfer_qty`, `uom`, `stock_uom`, `conversion_factor`, \
                `basic_rate`, `valuation_rate`, `basic_amount`, `amount`, \
                `expense_account`, `cost_center` \
            ) "
        ));
        qb.push_values(chunk.iter(), |mut b, r| {
            b.push_bind(&r.name)
                .push_bind(now)
                .push_bind(now)
                .push_bind(user)
                .push_bind(user)
                .push_bind(1i8)
                .push_bind(r.idx)
                .push_bind(&r.parent)
                .push_bind("items")
                .push_bind("Stock Entry")
                .push_bind(&r.barcode)
                .push_bind(&r.s_warehouse)
                .push_bind(&r.t_warehouse)
                .push_bind(&r.item_code)
                .push_bind(&r.item_name)
                .push_bind(&r.description)
                .push_bind(&r.item_group)
                .push_bind(r.qty)
                .push_bind(r.transfer_qty)
                .push_bind(&r.uom)
                .push_bind(&r.stock_uom)
                .push_bind(r.conversion_factor)
                .push_bind(r.basic_rate)
                .push_bind(r.valuation_rate)
                .push_bind(r.basic_amount)
                .push_bind(r.amount)
                .push_bind(&r.expense_account)
                .push_bind(&r.cost_center);
        });
        qb.build().execute(&mut **tx).await?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct SleInsert {
    pub name: String,
    pub item_code: String,
    pub warehouse: String,
    pub posting_date: NaiveDate,
    pub posting_time: NaiveTime,
    pub posting_datetime: NaiveDateTime,
    pub voucher_type: String,
    pub voucher_no: String,
    pub voucher_detail_no: String,
    pub actual_qty: Decimal,
    pub qty_after_transaction: Decimal,
    pub incoming_rate: Decimal,
    pub outgoing_rate: Decimal,
    pub valuation_rate: Decimal,
    pub stock_value: Decimal,
    pub stock_value_difference: Decimal,
    pub stock_queue: String,
    pub company: String,
    pub stock_uom: String,
    pub fiscal_year: String,
}

pub async fn insert_sle_batch(
    tx: &mut Transaction<'_, MySql>,
    now: NaiveDateTime,
    user: &str,
    rows: &[SleInsert],
) -> Result<(), EngineError> {
    for chunk in rows.chunks(BATCH_INSERT_CHUNK) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "INSERT INTO `{TAB_STOCK_LEDGER_ENTRY}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `item_code`, `warehouse`, `posting_date`, `posting_time`, `posting_datetime`, \
                `is_adjustment_entry`, `voucher_type`, `voucher_no`, `voucher_detail_no`, \
                `actual_qty`, `qty_after_transaction`, `incoming_rate`, `outgoing_rate`, \
                `valuation_rate`, `stock_value`, `stock_value_difference`, `stock_queue`, \
                `company`, `stock_uom`, `fiscal_year`, `has_batch_no`, `has_serial_no`, \
                `is_cancelled`, `to_rename` \
            ) "
        ));
        qb.push_values(chunk.iter(), |mut b, r| {
            b.push_bind(&r.name)
                .push_bind(now)
                .push_bind(now)
                .push_bind(user)
                .push_bind(user)
                .push_bind(1i8)
                .push_bind(0i32)
                .push_bind(&r.item_code)
                .push_bind(&r.warehouse)
                .push_bind(r.posting_date)
                .push_bind(r.posting_time)
                .push_bind(r.posting_datetime)
                .push_bind(0i8)
                .push_bind(&r.voucher_type)
                .push_bind(&r.voucher_no)
                .push_bind(&r.voucher_detail_no)
                .push_bind(r.actual_qty)
                .push_bind(r.qty_after_transaction)
                .push_bind(r.incoming_rate)
                .push_bind(r.outgoing_rate)
                .push_bind(r.valuation_rate)
                .push_bind(r.stock_value)
                .push_bind(r.stock_value_difference)
                .push_bind(&r.stock_queue)
                .push_bind(&r.company)
                .push_bind(&r.stock_uom)
                .push_bind(&r.fiscal_year)
                .push_bind(0i8)
                .push_bind(0i8)
                .push_bind(0i8)
                .push_bind(1i8);
        });
        qb.build().execute(&mut **tx).await?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct BinUpdate {
    pub bin_name: String,
    pub actual_qty: Decimal,
    pub stock_value: Decimal,
    pub valuation_rate: Decimal,
    pub projected_qty: Decimal,
    pub stock_uom: String,
}

/// Single batched `UPDATE tabBin SET ... = CASE name ... END WHERE name IN (...)`.
pub async fn update_bins_batch(
    tx: &mut Transaction<'_, MySql>,
    now: NaiveDateTime,
    user: &str,
    updates: &[BinUpdate],
) -> Result<(), EngineError> {
    if updates.is_empty() {
        return Ok(());
    }
    for chunk in updates.chunks(BATCH_INSERT_CHUNK) {
        let mut qb = QueryBuilder::<MySql>::new(format!("UPDATE `{TAB_BIN}` SET `actual_qty` = CASE `name` "));
        for u in chunk {
            qb.push("WHEN ");
            qb.push_bind(&u.bin_name);
            qb.push(" THEN ");
            qb.push_bind(u.actual_qty);
            qb.push(" ");
        }
        qb.push("END, `stock_value` = CASE `name` ");
        for u in chunk {
            qb.push("WHEN ");
            qb.push_bind(&u.bin_name);
            qb.push(" THEN ");
            qb.push_bind(u.stock_value);
            qb.push(" ");
        }
        qb.push("END, `valuation_rate` = CASE `name` ");
        for u in chunk {
            qb.push("WHEN ");
            qb.push_bind(&u.bin_name);
            qb.push(" THEN ");
            qb.push_bind(u.valuation_rate);
            qb.push(" ");
        }
        qb.push("END, `projected_qty` = CASE `name` ");
        for u in chunk {
            qb.push("WHEN ");
            qb.push_bind(&u.bin_name);
            qb.push(" THEN ");
            qb.push_bind(u.projected_qty);
            qb.push(" ");
        }
        qb.push("END, `stock_uom` = CASE `name` ");
        for u in chunk {
            qb.push("WHEN ");
            qb.push_bind(&u.bin_name);
            qb.push(" THEN ");
            qb.push_bind(&u.stock_uom);
            qb.push(" ");
        }
        qb.push("END, `modified` = ");
        qb.push_bind(now);
        qb.push(", `modified_by` = ");
        qb.push_bind(user);
        qb.push(" WHERE `name` IN (");
        let mut sep = qb.separated(", ");
        for u in chunk {
            sep.push_bind(&u.bin_name);
        }
        qb.push(")");
        qb.build().execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn insert_gl_batch(
    tx: &mut Transaction<'_, MySql>,
    now: NaiveDateTime,
    user: &str,
    entries: &[(String, PendingGlEntry)],
) -> Result<(), EngineError> {
    if entries.is_empty() {
        return Ok(());
    }
    for chunk in entries.chunks(BATCH_INSERT_CHUNK) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "INSERT INTO `{TAB_GL_ENTRY}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `posting_date`, `transaction_date`, `fiscal_year`, `due_date`, \
                `account`, `account_currency`, `against`, `party_type`, `party`, \
                `voucher_type`, `voucher_no`, `voucher_subtype`, `transaction_currency`, \
                `against_voucher_type`, `against_voucher`, `voucher_detail_no`, \
                `transaction_exchange_rate`, `reporting_currency_exchange_rate`, \
                `debit_in_account_currency`, `debit`, `debit_in_transaction_currency`, `debit_in_reporting_currency`, \
                `credit_in_account_currency`, `credit`, `credit_in_transaction_currency`, `credit_in_reporting_currency`, \
                `cost_center`, `company`, `is_opening`, `is_advance`, `to_rename`, `is_cancelled`, `remarks` \
            ) "
        ));
        qb.push_values(chunk.iter(), |mut b, (name, e)| {
            b.push_bind(name)
                .push_bind(now)
                .push_bind(now)
                .push_bind(user)
                .push_bind(user)
                .push_bind(1i8)
                .push_bind(0i32)
                .push_bind(e.posting_date)
                .push_bind(e.transaction_date)
                .push_bind(&e.fiscal_year)
                .push_bind(e.due_date)
                .push_bind(&e.account)
                .push_bind(&e.account_currency)
                .push_bind(&e.against)
                .push_bind(&e.party_type)
                .push_bind(&e.party)
                .push_bind(&e.voucher_type)
                .push_bind(&e.voucher_no)
                .push_bind(&e.voucher_subtype)
                .push_bind(&e.transaction_currency)
                .push_bind(&e.against_voucher_type)
                .push_bind(&e.against_voucher)
                .push_bind(&e.voucher_detail_no)
                .push_bind(Decimal::ONE)
                .push_bind(Decimal::ONE)
                .push_bind(e.debit)
                .push_bind(e.debit)
                .push_bind(e.debit)
                .push_bind(e.debit)
                .push_bind(e.credit)
                .push_bind(e.credit)
                .push_bind(e.credit)
                .push_bind(e.credit)
                .push_bind(&e.cost_center)
                .push_bind(&e.company)
                .push_bind("No")
                .push_bind("No")
                .push_bind(1i8)
                .push_bind(0i8)
                .push_bind(&e.remarks);
        });
        qb.build().execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn insert_ple_batch(
    tx: &mut Transaction<'_, MySql>,
    now: NaiveDateTime,
    user: &str,
    entries: &[(String, PendingPleEntry)],
) -> Result<(), EngineError> {
    if entries.is_empty() {
        return Ok(());
    }
    for chunk in entries.chunks(BATCH_INSERT_CHUNK) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "INSERT INTO `{TAB_PAYMENT_LEDGER_ENTRY}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `posting_date`, `company`, `account_type`, `account`, `party_type`, `party`, \
                `due_date`, `voucher_detail_no`, `cost_center`, `voucher_type`, `voucher_no`, \
                `against_voucher_type`, `against_voucher_no`, `amount`, `account_currency`, \
                `amount_in_account_currency`, `delinked`, `remarks` \
            ) "
        ));
        qb.push_values(chunk.iter(), |mut b, (name, e)| {
            b.push_bind(name)
                .push_bind(now)
                .push_bind(now)
                .push_bind(user)
                .push_bind(user)
                .push_bind(1i8)
                .push_bind(0i32)
                .push_bind(e.posting_date)
                .push_bind(&e.company)
                .push_bind(&e.account_type)
                .push_bind(&e.account)
                .push_bind(&e.party_type)
                .push_bind(&e.party)
                .push_bind(e.due_date)
                .push_bind(Option::<String>::None)
                .push_bind(&e.cost_center)
                .push_bind(&e.voucher_type)
                .push_bind(&e.voucher_no)
                .push_bind(&e.against_voucher_type)
                .push_bind(&e.against_voucher_no)
                .push_bind(e.amount)
                .push_bind(&e.account_currency)
                .push_bind(e.amount_in_account_currency)
                .push_bind(0i8)
                .push_bind(&e.remarks);
        });
        qb.build().execute(&mut **tx).await?;
    }
    Ok(())
}

/// Exact port of `profit_summary/store.py::bump_dirty_days_ordered` for one `(company, posting_date)`.
pub async fn bump_dirty_day_ordered(
    tx: &mut Transaction<'_, MySql>,
    company: &str,
    posting_date: NaiveDate,
    currency_precision: i32,
    float_precision: i32,
    rounding_method: RoundingMethod,
) -> Result<(), EngineError> {
    let lock_sql = format!(
        "SELECT `name` FROM `{TAB_KHITMEE_PROFIT_DAY_STATE}` \
         WHERE `company` = ? AND `posting_date` = ? FOR UPDATE"
    );
    let _ = sqlx::query(&lock_sql)
        .bind(company)
        .bind(posting_date)
        .fetch_optional(&mut **tx)
        .await?;

    let upsert_sql = format!(
        "INSERT INTO `{TAB_KHITMEE_PROFIT_DAY_STATE}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `posting_date`, `dirty_generation`, `built_generation`, `status`, \
            `claim_token`, `claim_expires_at`, `repost_watermark`, `repost_completed_count`, \
            `repost_set_digest`, `calc_version`, `currency_precision`, `float_precision`, \
            `rounding_method`, `is_additive_safe`, `last_error`, `rebuilt_at` \
        ) VALUES ( \
            ?, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, \
            ?, ?, 1, 0, 'dirty', NULL, NULL, NULL, 0, 0, 2, ?, ?, ?, 1, NULL, NULL \
        ) ON DUPLICATE KEY UPDATE \
            `dirty_generation` = `dirty_generation` + 1, \
            `status` = 'dirty', \
            `claim_token` = NULL, \
            `claim_expires_at` = NULL, \
            `modified` = NOW(6)"
    );
    sqlx::query(&upsert_sql)
        .bind(generate_uuid_v4())
        .bind(company)
        .bind(posting_date)
        .bind(currency_precision)
        .bind(float_precision)
        .bind(rounding_method.as_erpnext_str())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Exact port of `profit_summary/store.py::record_dirty_range` for `Stock Entry` submit.
pub async fn record_dirty_range(
    tx: &mut Transaction<'_, MySql>,
    company: &str,
    from_date: NaiveDate,
    source_doctype: &str,
    source_docname: &str,
) -> Result<(), EngineError> {
    let sql = format!(
        "INSERT INTO `{TAB_KHITMEE_PROFIT_DIRTY_RANGE}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `from_date`, `cursor_date`, `processed`, `source_doctype`, `source_docname` \
        ) VALUES ( \
            ?, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, \
            ?, ?, NULL, 0, ?, ? \
        )"
    );
    sqlx::query(&sql)
        .bind(generate_uuid_v4())
        .bind(company)
        .bind(from_date)
        .bind(source_doctype)
        .bind(source_docname)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_formatting_pads_to_5_and_expands_naturally() {
        assert_eq!(format_series_name("ACC-SINV-2026-", 1), "ACC-SINV-2026-00001");
        assert_eq!(format_series_name("MAT-STE-2026-", 8216), "MAT-STE-2026-08216");
        assert_eq!(
            format_series_name("ACC-SINV-2026-", 317830),
            "ACC-SINV-2026-317830"
        );
        assert_eq!(
            format_series_name("ACC-GLE-2026-", 2575089),
            "ACC-GLE-2026-2575089"
        );
    }

    #[test]
    fn frappe_hash_and_uuid_formats() {
        let h = generate_frappe_hash();
        assert_eq!(h.len(), 10);
        assert!(h.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));

        let u = generate_uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn fixed_timezone_offsets_cover_yangon_and_utc() {
        assert_eq!(fixed_iana_offset_minutes("UTC"), Some(0));
        assert_eq!(fixed_iana_offset_minutes("Asia/Yangon"), Some(390));
        assert_eq!(fixed_iana_offset_minutes("Asia/Bangkok"), Some(420));
        assert_eq!(fixed_iana_offset_minutes("America/New_York"), None);
    }
}
