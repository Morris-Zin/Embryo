//! Atomic batched MariaDB SQL builders & executors for `khitmee-core` (Phase 4: Speed of Light).
//!
//! Eliminates `COM_STMT_PREPARE` / `COM_STMT_CLOSE` overhead via strictly-typed, injection-safe
//! text-protocol SQL (`sqlx::raw_sql`) and collapses all transactional writes into ONE pipelined
//! multi-statement MariaDB roundtrip:
//! - Exact Item-before-Bin canonical locking (`Legacy` & `Adr0003`) without filesorts
//! - Single-RTT `tabSeries` allocation (zero gaps on rollback, `#53 #1` concurrency-safe)
//! - Clustered 8+2 PK hashes (`'z'` + 7 random base36 + 2 sequential base36) for
//!   InnoDB clustered B-tree insert locality under a small buffer pool
//! - Multi-row batched INSERTs + `UPDATE tabBin JOIN (SELECT ... UNION ALL ...)`
//! - Atomic `tabKhitmee Idempotency Log` reserve & bind
//! - Mandatory in-transaction Profit Summary invalidation (`tabKhitmee Profit Day State` / `Dirty Range`)

use crate::{
    gl_ple::{PendingGlEntry, PendingPleEntry},
    sql_literal::{
        push_sql_date, push_sql_datetime, push_sql_dec, push_sql_i8, push_sql_i32, push_sql_opt_date,
        push_sql_opt_str, push_sql_pair_list, push_sql_str, push_sql_str_list, push_sql_time,
    },
};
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
use sqlx::{Executor, MySql, MySqlPool, Row, Transaction};
use std::fmt::Write;
use std::future::Future;
use std::pin::Pin;

/// Safe chunk size for multi-row INSERTs (text protocol has no 65,535 placeholder cap;
/// 250 keeps each statement compact well under `max_allowed_packet`).
pub const BATCH_INSERT_CHUNK: usize = 250;
pub const LOCK_BATCH_SIZE: usize = 500;
/// Single `UNION ALL` latest-SLE batch size (200-line sales execute in 1 single query!).
pub const SLE_UNION_CHUNK: usize = 200;

/// Execute a multi-statement `raw_sql` query on a transaction and collect all rows.
/// Calls `Executor::fetch_all` directly to avoid `RawSql::fetch_all`'s async-fn HRTB `Send` bug.
pub fn raw_fetch_all_tx<'a>(
    tx: &'a mut Transaction<'_, MySql>,
    sql: &'a str,
) -> Pin<Box<dyn Future<Output = Result<Vec<sqlx::mysql::MySqlRow>, sqlx::Error>> + Send + 'a>> {
    (&mut **tx).fetch_all(sqlx::raw_sql(sql))
}

/// Execute a multi-statement `raw_sql` DML batch on a transaction.
pub fn raw_execute_tx<'a>(
    tx: &'a mut Transaction<'_, MySql>,
    sql: &'a str,
) -> Pin<Box<dyn Future<Output = Result<sqlx::mysql::MySqlQueryResult, sqlx::Error>> + Send + 'a>> {
    (&mut **tx).execute(sqlx::raw_sql(sql))
}

/// Execute a `raw_sql` statement on a pooled connection outside an active transaction.
pub fn raw_execute_conn<'a>(
    conn: &'a mut sqlx::pool::PoolConnection<MySql>,
    sql: &'a str,
) -> Pin<Box<dyn Future<Output = Result<sqlx::mysql::MySqlQueryResult, sqlx::Error>> + Send + 'a>> {
    (&mut **conn).execute(sqlx::raw_sql(sql))
}

/// Execute a multi-statement `raw_sql` query on a `&MySqlPool` and collect all rows.
pub fn raw_fetch_all_pool<'a>(
    pool: &'a MySqlPool,
    sql: &'a str,
) -> Pin<Box<dyn Future<Output = Result<Vec<sqlx::mysql::MySqlRow>, sqlx::Error>> + Send + 'a>> {
    pool.fetch_all(sqlx::raw_sql(sql))
}

const HASH_ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const CLUSTERED_SEQ_CAP: usize = 36 * 36;

/// Generate a 10-character lowercase alphanumeric hash matching Frappe `^[a-z0-9]{10}$`.
pub fn generate_frappe_hash() -> String {
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(10);
    for _ in 0..10 {
        let idx = rng.gen_range(0..36);
        out.push(HASH_ALPHABET[idx] as char);
    }
    out
}

/// Generate `count` 10-char clustered InnoDB PK hashes (`^[a-z0-9]{10}$`):
/// `'z'` + 7 random base36 chars (78.4B prefix space) + 2 sequential base36 chars (`00`..`zz`).
///
/// Rows in a voucher batch share one right-edge prefix and sort consecutively instead of
/// scattering across `N` cold random pages. The 1,296-row sequence span covers the largest
/// native write batch (400 stock-ledger rows for a 200-line transfer).
pub fn generate_clustered_hashes(count: usize) -> Vec<String> {
    let mut rng = rand::thread_rng();
    generate_clustered_hashes_with_source(count, || rng.gen_range(0..36))
}

pub fn generate_clustered_hashes_with_source<F>(count: usize, mut next_base36: F) -> Vec<String>
where
    F: FnMut() -> usize,
{
    if count == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count);
    let mut prefix = [0u8; 8];

    for i in 0..count {
        let seq = i % CLUSTERED_SEQ_CAP;
        if seq == 0 {
            prefix[0] = b'z';
            for p in &mut prefix[1..] {
                let digit = next_base36();
                assert!(digit < 36, "base36 digit out of range");
                *p = HASH_ALPHABET[digit];
            }
        }
        let mut buf = [0u8; 10];
        buf[..8].copy_from_slice(&prefix);
        buf[8] = HASH_ALPHABET[(seq / 36) % 36];
        buf[9] = HASH_ALPHABET[seq % 36];
        // SAFETY: all bytes are ASCII `0-9` / `a-z`.
        out.push(String::from_utf8(buf.to_vec()).expect("ascii base36"));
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

const GENERATED_ROW_TABLES: &[&str] = &[
    TAB_GL_ENTRY,
    TAB_PAYMENT_LEDGER_ENTRY,
    TAB_SALES_INVOICE_ITEM,
    TAB_SALES_INVOICE_PAYMENT,
    TAB_STOCK_ENTRY_DETAIL,
    TAB_STOCK_LEDGER_ENTRY,
];

fn parse_duplicate_entry_key(message: &str) -> Option<(&str, &str)> {
    let rest = message.strip_prefix("Duplicate entry '")?;
    let sep = "' for key '";
    let value_end = rest.find(sep)?;
    let value = &rest[..value_end];
    let key_rest = &rest[value_end + sep.len()..];
    let key_end = key_rest.find('\'')?;
    Some((value, &key_rest[..key_end]))
}

fn trim_mysql_identifier(identifier: &str) -> &str {
    identifier.trim().trim_matches('`')
}

fn is_generated_row_table(table: &str) -> bool {
    GENERATED_ROW_TABLES.contains(&trim_mysql_identifier(table))
}

fn is_generated_primary_key_name(key_name: &str) -> bool {
    let key_name = key_name.trim();
    if key_name.eq_ignore_ascii_case("PRIMARY") {
        return true;
    }
    let Some((table, constraint)) = key_name.rsplit_once('.') else {
        return false;
    };
    trim_mysql_identifier(constraint).eq_ignore_ascii_case("PRIMARY")
        && is_generated_row_table(table)
}

fn is_clustered_row_name(value: &str) -> bool {
    value.len() == 10
        && value.starts_with('z')
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Return the colliding value when a duplicate-key error is a generated clustered row name on `PRIMARY`.
pub fn generated_name_primary_duplicate_value(err: &sqlx::Error) -> Option<&str> {
    if !is_duplicate_entry(err) {
        return None;
    }
    let sqlx::Error::Database(db_err) = err else {
        return None;
    };
    if let Some(table) = db_err.table() {
        if !is_generated_row_table(table) {
            return None;
        }
    }
    let (value, key_name) = parse_duplicate_entry_key(db_err.message())?;
    if is_clustered_row_name(value) && is_generated_primary_key_name(key_name) {
        Some(value)
    } else {
        None
    }
}

/// Check whether a duplicate-key error is a generated clustered row name colliding on `PRIMARY`.
pub fn is_generated_name_primary_duplicate(err: &sqlx::Error) -> bool {
    generated_name_primary_duplicate_value(err).is_some()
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
///
/// Matches Frappe `frappe.utils.data.get_system_timezone()`: when `System Settings.time_zone` is
/// `NULL` or blank (`""`), Frappe defaults to `"Asia/Kolkata"` (`UTC+05:30` = `+330` minutes).
pub fn fixed_iana_offset_minutes(tz: &str) -> Option<i64> {
    match tz.trim() {
        "" | "Asia/Kolkata" | "Asia/Calcutta" | "Asia/Colombo" => Some(5 * 60 + 30),
        "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" => Some(0),
        "Asia/Yangon" | "Asia/Rangoon" => Some(6 * 60 + 30),
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" | "Asia/Saigon" | "Asia/Jakarta" | "Asia/Phnom_Penh"
        | "Asia/Vientiane" => Some(7 * 60),
        "Asia/Singapore" | "Asia/Kuala_Lumpur" | "Asia/Shanghai" | "Asia/Hong_Kong"
        | "Asia/Manila" | "Asia/Taipei" => Some(8 * 60),
        "Asia/Tokyo" | "Asia/Seoul" => Some(9 * 60),
        "Asia/Dhaka" => Some(6 * 60),
        "Asia/Dubai" | "Asia/Muscat" => Some(4 * 60),
        _ => None,
    }
}

/// Resolve posting datetime from already-captured `utc_now` with zero extra RTTs for
/// blank/`Asia/Kolkata` (Frappe default)/UTC/fixed-offset timezones (e.g. `Asia/Yangon`),
/// falling back to `CONVERT_TZ` only for exotic DST zones.
pub async fn resolve_captured_posting_datetime(
    tx: &mut Transaction<'_, MySql>,
    time_zone: Option<&str>,
    utc_now: NaiveDateTime,
) -> Result<Result<NaiveDateTime, FallbackReason>, EngineError> {
    let tz = time_zone.map(str::trim).unwrap_or("");
    if let Some(offset_min) = fixed_iana_offset_minutes(tz) {
        return Ok(Ok(utc_now + Duration::minutes(offset_min)));
    }
    let mut sql = String::with_capacity(96);
    sql.push_str("SELECT CONVERT_TZ(");
    push_sql_datetime(&mut sql, utc_now);
    sql.push_str(", 'UTC', ");
    push_sql_str(&mut sql, tz);
    sql.push(')');
    let rows = raw_fetch_all_tx(tx, &sql).await?;
    let converted: Option<NaiveDateTime> = rows
        .first()
        .map(|r| r.try_get(0))
        .transpose()?
        .flatten();
    match converted {
        Some(dt) => Ok(Ok(dt)),
        None => Ok(Err(FallbackReason::UnknownEdgeCase(format!(
            "unsupported_timezone:{tz}"
        )))),
    }
}

/// Capture site current datetime on a pool connection (used by read-only status endpoints),
/// respecting `System Settings.time_zone` (defaulting to `"Asia/Kolkata"` when blank, matching Frappe).
pub async fn capture_site_now_pool(
    pool: &sqlx::MySqlPool,
    time_zone: Option<&str>,
) -> Result<Result<NaiveDateTime, FallbackReason>, EngineError> {
    let tz = time_zone.map(str::trim).unwrap_or("");
    if let Some(offset_min) = fixed_iana_offset_minutes(tz) {
        let rows = raw_fetch_all_pool(pool, "SELECT UTC_TIMESTAMP(6)").await?;
        let utc_now: NaiveDateTime = rows
            .first()
            .ok_or_else(|| EngineError::Internal("UTC_TIMESTAMP(6) returned no rows".to_string()))?
            .try_get(0)?;
        return Ok(Ok(utc_now + Duration::minutes(offset_min)));
    }
    let mut sql = String::with_capacity(96);
    sql.push_str("SELECT CONVERT_TZ(UTC_TIMESTAMP(6), 'UTC', ");
    push_sql_str(&mut sql, tz);
    sql.push(')');
    let rows = raw_fetch_all_pool(pool, &sql).await?;
    let converted: Option<NaiveDateTime> = rows
        .first()
        .map(|r| r.try_get(0))
        .transpose()?
        .flatten();
    match converted {
        Some(dt) => Ok(Ok(dt)),
        None => Ok(Err(FallbackReason::UnknownEdgeCase(format!(
            "unsupported_timezone:{tz}"
        )))),
    }
}

/// Allocate 1 consecutive `tabSeries` ID inside the active transaction in **ONE `raw_sql` RTT**!
///
/// Fast path (existing prefix): executes `SELECT current ... FOR UPDATE; UPDATE current = current + 1;`
/// in a single multi-statement packet and drains both statements via `fetch_all`.
/// Brand-new prefix fallback (e.g. Jan 1): atomic `INSERT ... ON DUPLICATE KEY UPDATE` + authoritative
/// re-read in 1 packet (`#53` finding #1 concurrency-safe).
pub async fn allocate_single_series_raw(
    tx: &mut Transaction<'_, MySql>,
    prefix: &str,
) -> Result<i64, EngineError> {
    let mut sql = String::with_capacity(200);
    let _ = write!(sql, "SELECT `current` FROM `{TAB_SERIES}` WHERE `name` = ");
    push_sql_str(&mut sql, prefix);
    let _ = write!(
        sql,
        " FOR UPDATE;\nUPDATE `{TAB_SERIES}` SET `current` = `current` + 1 WHERE `name` = "
    );
    push_sql_str(&mut sql, prefix);
    sql.push(';');

    let rows = raw_fetch_all_tx(tx, &sql).await?;
    if let Some(row) = rows.first() {
        let cur: i32 = row.try_get("current")?;
        return Ok(i64::from(cur) + 1);
    }

    // Prefix did not exist yet -> concurrency-safe upsert + re-read in ONE RTT (#53 finding #1).
    let mut init_sql = String::with_capacity(220);
    let _ = write!(
        init_sql,
        "INSERT INTO `{TAB_SERIES}` (`name`, `current`) VALUES ("
    );
    push_sql_str(&mut init_sql, prefix);
    let _ = write!(
        init_sql,
        ", 1) ON DUPLICATE KEY UPDATE `current` = `current` + 1;\n\
         SELECT `current` FROM `{TAB_SERIES}` WHERE `name` = "
    );
    push_sql_str(&mut init_sql, prefix);
    init_sql.push(';');

    let post_rows = raw_fetch_all_tx(tx, &init_sql).await?;
    let cur: i32 = post_rows
        .first()
        .ok_or_else(|| EngineError::Internal(format!("tabSeries upsert missing row for {prefix}")))?
        .try_get("current")?;
    Ok(i64::from(cur))
}

// ---------------------------------------------------------------------------
// Raw-SQL Multi-Statement Pipelining Appenders (Zero COM_STMT_PREPARE/CLOSE)
// ---------------------------------------------------------------------------

/// Append `INSERT INTO tabKhitmee Idempotency Log` reservation statement (semicolon-terminated).
pub fn append_reserve_idempotency(
    sql: &mut String,
    row_name: &str,
    user: &str,
    key: &str,
    fingerprint: &str,
) {
    let _ = write!(
        sql,
        "INSERT INTO `{TAB_KHITMEE_IDEMPOTENCY_LOG}` \
         (`name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
          `idempotency_key`, `request_fingerprint`) VALUES ("
    );
    push_sql_str(sql, row_name);
    sql.push_str(", NOW(6), NOW(6), ");
    push_sql_str(sql, user);
    sql.push_str(", ");
    push_sql_str(sql, user);
    sql.push_str(", 0, 0, ");
    push_sql_str(sql, key);
    sql.push_str(", ");
    push_sql_str(sql, fingerprint);
    sql.push_str(");\n");
}

/// Append canonical sorted `tabItem` lock + load SELECT(s) tagged with `1 AS __rs`.
pub fn append_lock_and_load_items(
    sql: &mut String,
    ordered_codes: &[String],
    protocol: StockLockProtocol,
    ordinary_sale: bool,
    nonlocking: bool,
) {
    if ordered_codes.is_empty() {
        return;
    }
    let lock_clause = if nonlocking {
        ""
    } else if protocol == StockLockProtocol::Adr0003 && ordinary_sale {
        " LOCK IN SHARE MODE"
    } else {
        " FOR UPDATE"
    };
    for chunk in ordered_codes.chunks(LOCK_BATCH_SIZE) {
        let _ = write!(
            sql,
            "SELECT 1 AS `__rs`, `name`, `item_code`, `item_name`, `description`, `item_group`, \
                    `brand`, `stock_uom`, `disabled`, NULLIF(CAST(`end_of_life` AS CHAR), '0000-00-00') AS `end_of_life`, `has_variants`, `is_stock_item`, \
                    `is_sales_item`, `is_fixed_asset`, `has_serial_no`, `has_batch_no`, \
                    `allow_negative_stock`, `enable_deferred_revenue`, `valuation_method`, \
                    `grant_commission`, `image`, `max_discount`, `delivered_by_supplier`, \
                    `inspection_required_before_delivery`, `is_customer_provided_item` \
             FROM `{TAB_ITEM}` WHERE `name` IN ("
        );
        push_sql_str_list(sql, chunk.iter().map(String::as_str));
        let _ = writeln!(sql, ") ORDER BY `name`{lock_clause};");
    }
}

/// Append canonical sorted `tabBin` `FOR UPDATE` lock + load SELECT(s) tagged with `2 AS __rs`.
///
/// Uses `FORCE INDEX (unique_item_warehouse)` and `ORDER BY item_code, warehouse` (omitting `, name`
/// because `(item_code, warehouse)` is already UNIQUE — eliminates MariaDB `Using filesort`!).
pub fn append_lock_and_load_bins(sql: &mut String, ordered_pairs: &[(String, String)]) {
    if ordered_pairs.is_empty() {
        return;
    }
    for chunk in ordered_pairs.chunks(LOCK_BATCH_SIZE) {
        let _ = write!(
            sql,
            "SELECT 2 AS `__rs`, `name`, `item_code`, `warehouse`, `actual_qty`, `ordered_qty`, \
                    `indented_qty`, `planned_qty`, `reserved_qty`, `reserved_qty_for_production`, \
                    `reserved_qty_for_sub_contract`, `reserved_qty_for_production_plan`, \
                    `valuation_rate`, `stock_value`, `stock_uom` \
             FROM `{TAB_BIN}` FORCE INDEX (`{IDX_BIN_UNIQUE_ITEM_WAREHOUSE}`) \
             WHERE (`item_code`, `warehouse`) IN ("
        );
        push_sql_pair_list(sql, chunk);
        sql.push_str(") ORDER BY `item_code`, `warehouse` FOR UPDATE;\n");
    }
}

// ---------------------------------------------------------------------------
// Batched Ledger Row Payloads & Pipelined Multi-Statement Write Appenders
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
    pub title: Option<String>,
    pub customer_group: Option<String>,
    pub territory: Option<String>,
    pub posting_date: NaiveDate,
    pub posting_time: NaiveTime,
    pub due_date: NaiveDate,
    pub is_pos: i8,
    pub set_warehouse: String,
    pub cost_center: Option<String>,
    pub tax_category: String,
    pub po_no: String,
    pub language: Option<String>,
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
    pub amount_eligible_for_commission: Decimal,
    pub in_words: String,
    pub base_in_words: String,
    pub paid_amount: Decimal,
    pub base_paid_amount: Decimal,
    pub outstanding_amount: Decimal,
    pub debit_to: String,
    pub against_income_account: String,
    pub status: String,
    pub letter_head: Option<String>,
}

pub fn append_sales_invoice_insert(sql: &mut String, si: &SalesInvoiceInsert) {
    let _ = write!(
        sql,
        "INSERT INTO `{TAB_SALES_INVOICE}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `naming_series`, `customer`, `customer_name`, `title`, \
            `customer_group`, `territory`, `posting_date`, `posting_time`, `set_posting_time`, \
            `due_date`, `is_pos`, `is_return`, `update_stock`, `set_warehouse`, `cost_center`, `tax_category`, `po_no`, `language`, \
            `currency`, `conversion_rate`, `selling_price_list`, `price_list_currency`, \
            `plc_conversion_rate`, `ignore_pricing_rule`, `disable_rounded_total`, \
            `total_qty`, `base_total`, `base_net_total`, `total`, `net_total`, \
            `total_taxes_and_charges`, `base_total_taxes_and_charges`, \
            `discount_amount`, `base_discount_amount`, `write_off_amount`, `base_write_off_amount`, \
            `grand_total`, `rounded_total`, `rounding_adjustment`, \
            `base_grand_total`, `base_rounded_total`, `base_rounding_adjustment`, `amount_eligible_for_commission`, `in_words`, `base_in_words`, \
            `paid_amount`, `base_paid_amount`, `change_amount`, `base_change_amount`, \
            `outstanding_amount`, `debit_to`, `party_account_currency`, \
            `against_income_account`, `is_opening`, `status`, `letter_head` \
        ) VALUES ("
    );
    push_sql_str(sql, &si.name);
    sql.push(',');
    push_sql_datetime(sql, si.now);
    sql.push(',');
    push_sql_datetime(sql, si.now);
    sql.push(',');
    push_sql_str(sql, &si.user);
    sql.push(',');
    push_sql_str(sql, &si.user);
    sql.push_str(",1,0,");
    push_sql_str(sql, &si.company);
    sql.push(',');
    push_sql_str(sql, &si.naming_series);
    sql.push(',');
    push_sql_str(sql, &si.customer);
    sql.push(',');
    push_sql_str(sql, &si.customer_name);
    sql.push(',');
    push_sql_opt_str(sql, si.title.as_deref());
    sql.push(',');
    push_sql_opt_str(sql, si.customer_group.as_deref());
    sql.push(',');
    push_sql_opt_str(sql, si.territory.as_deref());
    sql.push(',');
    push_sql_date(sql, si.posting_date);
    sql.push(',');
    push_sql_time(sql, si.posting_time);
    sql.push_str(",1,");
    push_sql_date(sql, si.due_date);
    sql.push(',');
    push_sql_i8(sql, si.is_pos);
    sql.push_str(",0,1,");
    push_sql_str(sql, &si.set_warehouse);
    sql.push(',');
    push_sql_opt_str(sql, si.cost_center.as_deref());
    sql.push(',');
    push_sql_str(sql, &si.tax_category);
    sql.push(',');
    push_sql_str(sql, &si.po_no);
    sql.push(',');
    push_sql_opt_str(sql, si.language.as_deref());
    sql.push(',');
    push_sql_str(sql, &si.currency);
    sql.push_str(",1,");
    push_sql_str(sql, &si.selling_price_list);
    sql.push(',');
    push_sql_str(sql, &si.currency);
    sql.push_str(",1,");
    push_sql_i8(sql, si.ignore_pricing_rule);
    sql.push(',');
    push_sql_i8(sql, si.disable_rounded_total);
    sql.push(',');
    push_sql_dec(sql, si.total_qty);
    sql.push(',');
    push_sql_dec(sql, si.base_total);
    sql.push(',');
    push_sql_dec(sql, si.base_net_total);
    sql.push(',');
    push_sql_dec(sql, si.total);
    sql.push(',');
    push_sql_dec(sql, si.net_total);
    sql.push_str(",0,0,0,0,0,0,");
    push_sql_dec(sql, si.grand_total);
    sql.push(',');
    push_sql_dec(sql, si.rounded_total);
    sql.push(',');
    push_sql_dec(sql, si.rounding_adjustment);
    sql.push(',');
    push_sql_dec(sql, si.base_grand_total);
    sql.push(',');
    push_sql_dec(sql, si.base_rounded_total);
    sql.push(',');
    push_sql_dec(sql, si.base_rounding_adjustment);
    sql.push(',');
    push_sql_dec(sql, si.amount_eligible_for_commission);
    sql.push(',');
    push_sql_str(sql, &si.in_words);
    sql.push(',');
    push_sql_str(sql, &si.base_in_words);
    sql.push(',');
    push_sql_dec(sql, si.paid_amount);
    sql.push(',');
    push_sql_dec(sql, si.base_paid_amount);
    sql.push_str(",0,0,");
    push_sql_dec(sql, si.outstanding_amount);
    sql.push(',');
    push_sql_str(sql, &si.debit_to);
    sql.push(',');
    push_sql_str(sql, &si.currency);
    sql.push(',');
    push_sql_str(sql, &si.against_income_account);
    sql.push_str(",'No',");
    push_sql_str(sql, &si.status);
    sql.push(',');
    push_sql_opt_str(sql, si.letter_head.as_deref());
    sql.push_str(");\n");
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
    pub image: String,
    pub qty: Decimal,
    pub stock_uom: String,
    pub uom: String,
    pub conversion_factor: Decimal,
    pub stock_qty: Decimal,
    pub price_list_rate: Decimal,
    pub margin_type: Option<String>,
    pub margin_rate_or_amount: Decimal,
    pub rate_with_margin: Decimal,
    pub discount_percentage: Decimal,
    pub discount_amount: Decimal,
    pub rate: Decimal,
    pub amount: Decimal,
    pub stock_uom_rate: Decimal,
    pub income_account: String,
    pub expense_account: String,
    pub warehouse: String,
    pub incoming_rate: Decimal,
    pub actual_qty: Decimal,
    pub company_total_stock: Decimal,
    pub cost_center: String,
    pub grant_commission: i8,
}

pub fn append_sales_invoice_items_batch(
    sql: &mut String,
    now: NaiveDateTime,
    user: &str,
    rows: &[SalesInvoiceItemInsert],
) {
    let mut now_lit = String::with_capacity(28);
    push_sql_datetime(&mut now_lit, now);
    let mut user_lit = String::with_capacity(user.len() + 4);
    push_sql_str(&mut user_lit, user);
    let mut price_list_rate_lit = String::with_capacity(32);
    let mut rate_lit = String::with_capacity(32);
    let mut amount_lit = String::with_capacity(32);
    let mut rate_with_margin_lit = String::with_capacity(32);

    for chunk in rows.chunks(BATCH_INSERT_CHUNK) {
        let _ = write!(
            sql,
            "INSERT INTO `{TAB_SALES_INVOICE_ITEM}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `parent`, `parentfield`, `parenttype`, \
                `barcode`, `item_code`, `item_name`, `description`, `item_group`, `brand`, `image`, \
                `qty`, `stock_uom`, `uom`, `conversion_factor`, `stock_qty`, \
                `price_list_rate`, `base_price_list_rate`, `margin_type`, `margin_rate_or_amount`, `rate_with_margin`, `discount_percentage`, `discount_amount`, `base_rate_with_margin`, \
                `rate`, `amount`, `base_rate`, `base_amount`, `stock_uom_rate`, \
                `net_rate`, `net_amount`, `base_net_rate`, `base_net_amount`, \
                `income_account`, `expense_account`, `warehouse`, `incoming_rate`, `actual_qty`, `company_total_stock`, \
                `cost_center`, `grant_commission`, `apply_tds`, `item_tax_rate` \
            ) VALUES "
        );
        for (i, r) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            price_list_rate_lit.clear();
            push_sql_dec(&mut price_list_rate_lit, r.price_list_rate);
            rate_lit.clear();
            push_sql_dec(&mut rate_lit, r.rate);
            amount_lit.clear();
            push_sql_dec(&mut amount_lit, r.amount);
            rate_with_margin_lit.clear();
            push_sql_dec(&mut rate_with_margin_lit, r.rate_with_margin);
            sql.push('(');
            push_sql_str(sql, &r.name);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push_str(",1,");
            push_sql_i32(sql, r.idx);
            sql.push(',');
            push_sql_str(sql, &r.parent);
            sql.push_str(",'items','Sales Invoice',");
            push_sql_opt_str(sql, r.barcode.as_deref());
            sql.push(',');
            push_sql_str(sql, &r.item_code);
            sql.push(',');
            push_sql_str(sql, &r.item_name);
            sql.push(',');
            push_sql_str(sql, &r.description);
            sql.push(',');
            push_sql_opt_str(sql, r.item_group.as_deref());
            sql.push(',');
            push_sql_opt_str(sql, r.brand.as_deref());
            sql.push(',');
            push_sql_str(sql, &r.image);
            sql.push(',');
            push_sql_dec(sql, r.qty);
            sql.push(',');
            push_sql_str(sql, &r.stock_uom);
            sql.push(',');
            push_sql_str(sql, &r.uom);
            sql.push(',');
            push_sql_dec(sql, r.conversion_factor);
            sql.push(',');
            push_sql_dec(sql, r.stock_qty);
            sql.push(',');
            sql.push_str(&price_list_rate_lit);
            sql.push(',');
            sql.push_str(&price_list_rate_lit);
            sql.push(',');
            push_sql_opt_str(sql, r.margin_type.as_deref());
            sql.push(',');
            push_sql_dec(sql, r.margin_rate_or_amount);
            sql.push(',');
            sql.push_str(&rate_with_margin_lit);
            sql.push(',');
            push_sql_dec(sql, r.discount_percentage);
            sql.push(',');
            push_sql_dec(sql, r.discount_amount);
            sql.push(',');
            sql.push_str(&rate_with_margin_lit);
            sql.push(',');
            sql.push_str(&rate_lit);
            sql.push(',');
            sql.push_str(&amount_lit);
            sql.push(',');
            sql.push_str(&rate_lit);
            sql.push(',');
            sql.push_str(&amount_lit);
            sql.push(',');
            push_sql_dec(sql, r.stock_uom_rate);
            sql.push(',');
            sql.push_str(&rate_lit);
            sql.push(',');
            sql.push_str(&amount_lit);
            sql.push(',');
            sql.push_str(&rate_lit);
            sql.push(',');
            sql.push_str(&amount_lit);
            sql.push(',');
            push_sql_str(sql, &r.income_account);
            sql.push(',');
            push_sql_str(sql, &r.expense_account);
            sql.push(',');
            push_sql_str(sql, &r.warehouse);
            sql.push(',');
            push_sql_dec(sql, r.incoming_rate);
            sql.push(',');
            push_sql_dec(sql, r.actual_qty);
            sql.push(',');
            push_sql_dec(sql, r.company_total_stock);
            sql.push(',');
            push_sql_str(sql, &r.cost_center);
            sql.push(',');
            push_sql_i8(sql, r.grant_commission);
            sql.push_str(",1,'{}')");
        }
        sql.push_str(";\n");
    }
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

pub fn append_sales_invoice_payment(
    sql: &mut String,
    now: NaiveDateTime,
    user: &str,
    p: &SalesInvoicePaymentInsert,
) {
    let _ = write!(
        sql,
        "INSERT INTO `{TAB_SALES_INVOICE_PAYMENT}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `parent`, `parentfield`, `parenttype`, \
            `default`, `mode_of_payment`, `amount`, `base_amount`, `account`, `type` \
        ) VALUES ("
    );
    push_sql_str(sql, &p.name);
    sql.push(',');
    push_sql_datetime(sql, now);
    sql.push(',');
    push_sql_datetime(sql, now);
    sql.push(',');
    push_sql_str(sql, user);
    sql.push(',');
    push_sql_str(sql, user);
    sql.push_str(",1,1,");
    push_sql_str(sql, &p.parent);
    sql.push_str(",'payments','Sales Invoice',0,");
    push_sql_str(sql, &p.mode_of_payment);
    sql.push(',');
    push_sql_dec(sql, p.amount);
    sql.push(',');
    push_sql_dec(sql, p.amount);
    sql.push(',');
    push_sql_str(sql, &p.account);
    sql.push(',');
    push_sql_opt_str(sql, p.payment_type.as_deref());
    sql.push_str(");\n");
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

pub fn append_stock_entry_insert(sql: &mut String, se: &StockEntryInsert) {
    let _ = write!(
        sql,
        "INSERT INTO `{TAB_STOCK_ENTRY}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `naming_series`, `stock_entry_type`, `purpose`, \
            `posting_date`, `posting_time`, `set_posting_time`, \
            `from_warehouse`, `to_warehouse`, `add_to_transit`, \
            `total_outgoing_value`, `total_incoming_value`, `value_difference`, `total_amount`, \
            `is_opening`, `letter_head` \
        ) VALUES ("
    );
    push_sql_str(sql, &se.name);
    sql.push(',');
    push_sql_datetime(sql, se.now);
    sql.push(',');
    push_sql_datetime(sql, se.now);
    sql.push(',');
    push_sql_str(sql, &se.user);
    sql.push(',');
    push_sql_str(sql, &se.user);
    sql.push_str(",1,0,");
    push_sql_str(sql, &se.company);
    sql.push(',');
    push_sql_str(sql, &se.naming_series);
    sql.push_str(",'Material Transfer','Material Transfer',");
    push_sql_date(sql, se.posting_date);
    sql.push(',');
    push_sql_time(sql, se.posting_time);
    sql.push_str(",1,");
    push_sql_str(sql, &se.from_warehouse);
    sql.push(',');
    push_sql_str(sql, &se.to_warehouse);
    sql.push_str(",0,");
    push_sql_dec(sql, se.total_outgoing_value);
    sql.push(',');
    push_sql_dec(sql, se.total_incoming_value);
    sql.push(',');
    push_sql_dec(sql, se.value_difference);
    sql.push(',');
    push_sql_dec(sql, se.total_amount);
    sql.push_str(",'No',");
    push_sql_opt_str(sql, se.letter_head.as_deref());
    sql.push_str(");\n");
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

pub fn append_stock_entry_details_batch(
    sql: &mut String,
    now: NaiveDateTime,
    user: &str,
    rows: &[StockEntryDetailInsert],
) {
    let mut now_lit = String::with_capacity(28);
    push_sql_datetime(&mut now_lit, now);
    let mut user_lit = String::with_capacity(user.len() + 4);
    push_sql_str(&mut user_lit, user);

    for chunk in rows.chunks(BATCH_INSERT_CHUNK) {
        let _ = write!(
            sql,
            "INSERT INTO `{TAB_STOCK_ENTRY_DETAIL}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `parent`, `parentfield`, `parenttype`, \
                `barcode`, `s_warehouse`, `t_warehouse`, \
                `item_code`, `item_name`, `description`, `item_group`, \
                `qty`, `transfer_qty`, `uom`, `stock_uom`, `conversion_factor`, \
                `basic_rate`, `valuation_rate`, `basic_amount`, `amount`, \
                `expense_account`, `cost_center` \
            ) VALUES "
        );
        for (i, r) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('(');
            push_sql_str(sql, &r.name);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push_str(",1,");
            push_sql_i32(sql, r.idx);
            sql.push(',');
            push_sql_str(sql, &r.parent);
            sql.push_str(",'items','Stock Entry',");
            push_sql_opt_str(sql, r.barcode.as_deref());
            sql.push(',');
            push_sql_str(sql, &r.s_warehouse);
            sql.push(',');
            push_sql_str(sql, &r.t_warehouse);
            sql.push(',');
            push_sql_str(sql, &r.item_code);
            sql.push(',');
            push_sql_str(sql, &r.item_name);
            sql.push(',');
            push_sql_str(sql, &r.description);
            sql.push(',');
            push_sql_opt_str(sql, r.item_group.as_deref());
            sql.push(',');
            push_sql_dec(sql, r.qty);
            sql.push(',');
            push_sql_dec(sql, r.transfer_qty);
            sql.push(',');
            push_sql_str(sql, &r.uom);
            sql.push(',');
            push_sql_str(sql, &r.stock_uom);
            sql.push(',');
            push_sql_dec(sql, r.conversion_factor);
            sql.push(',');
            push_sql_dec(sql, r.basic_rate);
            sql.push(',');
            push_sql_dec(sql, r.valuation_rate);
            sql.push(',');
            push_sql_dec(sql, r.basic_amount);
            sql.push(',');
            push_sql_dec(sql, r.amount);
            sql.push(',');
            push_sql_str(sql, &r.expense_account);
            sql.push(',');
            push_sql_str(sql, &r.cost_center);
            sql.push(')');
        }
        sql.push_str(";\n");
    }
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

pub fn append_sle_batch(
    sql: &mut String,
    now: NaiveDateTime,
    user: &str,
    rows: &[SleInsert],
) {
    let Some(first) = rows.first() else { return };
    let mut now_lit = String::with_capacity(28);
    push_sql_datetime(&mut now_lit, now);
    let mut user_lit = String::with_capacity(user.len() + 4);
    push_sql_str(&mut user_lit, user);
    let append_posting_time = |sql: &mut String, row: &SleInsert| {
        push_sql_date(sql, row.posting_date);
        sql.push(',');
        push_sql_time(sql, row.posting_time);
        sql.push(',');
        push_sql_datetime(sql, row.posting_datetime);
    };
    let mut first_posting_time = String::with_capacity(64);
    append_posting_time(&mut first_posting_time, first);

    for chunk in rows.chunks(BATCH_INSERT_CHUNK) {
        let _ = write!(
            sql,
            "INSERT INTO `{TAB_STOCK_LEDGER_ENTRY}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `item_code`, `warehouse`, `posting_date`, `posting_time`, `posting_datetime`, \
                `is_adjustment_entry`, `voucher_type`, `voucher_no`, `voucher_detail_no`, \
                `actual_qty`, `qty_after_transaction`, `incoming_rate`, `outgoing_rate`, \
                `valuation_rate`, `stock_value`, `stock_value_difference`, `stock_queue`, \
                `company`, `stock_uom`, `fiscal_year`, `has_batch_no`, `has_serial_no`, \
                `is_cancelled`, `to_rename` \
            ) VALUES "
        );
        for (i, r) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('(');
            push_sql_str(sql, &r.name);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push_str(",1,0,");
            push_sql_str(sql, &r.item_code);
            sql.push(',');
            push_sql_str(sql, &r.warehouse);
            sql.push(',');
            if first.posting_date == r.posting_date
                && first.posting_time == r.posting_time
                && first.posting_datetime == r.posting_datetime
            {
                sql.push_str(&first_posting_time);
            } else {
                append_posting_time(sql, r);
            }
            sql.push_str(",0,");
            push_sql_str(sql, &r.voucher_type);
            sql.push(',');
            push_sql_str(sql, &r.voucher_no);
            sql.push(',');
            push_sql_str(sql, &r.voucher_detail_no);
            sql.push(',');
            push_sql_dec(sql, r.actual_qty);
            sql.push(',');
            push_sql_dec(sql, r.qty_after_transaction);
            sql.push(',');
            push_sql_dec(sql, r.incoming_rate);
            sql.push(',');
            push_sql_dec(sql, r.outgoing_rate);
            sql.push(',');
            push_sql_dec(sql, r.valuation_rate);
            sql.push(',');
            push_sql_dec(sql, r.stock_value);
            sql.push(',');
            push_sql_dec(sql, r.stock_value_difference);
            sql.push(',');
            push_sql_str(sql, &r.stock_queue);
            sql.push(',');
            push_sql_str(sql, &r.company);
            sql.push(',');
            push_sql_str(sql, &r.stock_uom);
            sql.push(',');
            push_sql_str(sql, &r.fiscal_year);
            sql.push_str(",0,0,0,1)");
        }
        sql.push_str(";\n");
    }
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

/// Append batched `UPDATE tabBin` statements:
/// - For small batches (`<= 5` rows): direct `CASE name` update (no derived table overhead).
/// - For larger batches (`> 5` rows): `UPDATE tabBin b JOIN (SELECT ... UNION ALL ...) v ON b.name = v.n`
///   (O(N) PK join instead of O(N^2) 5x `CASE` evaluation; verified ~6.0 ms for 200 Bins).
pub fn append_bin_update_batch(
    sql: &mut String,
    now: NaiveDateTime,
    user: &str,
    updates: &[BinUpdate],
) {
    if updates.is_empty() {
        return;
    }
    let mut now_lit = String::with_capacity(28);
    push_sql_datetime(&mut now_lit, now);
    let mut user_lit = String::with_capacity(user.len() + 4);
    push_sql_str(&mut user_lit, user);

    for chunk in updates.chunks(BATCH_INSERT_CHUNK) {
        if chunk.len() <= 5 {
            let _ = write!(sql, "UPDATE `{TAB_BIN}` SET `actual_qty` = CASE `name` ");
            for u in chunk {
                sql.push_str("WHEN ");
                push_sql_str(sql, &u.bin_name);
                sql.push_str(" THEN ");
                push_sql_dec(sql, u.actual_qty);
                sql.push(' ');
            }
            sql.push_str("END, `stock_value` = CASE `name` ");
            for u in chunk {
                sql.push_str("WHEN ");
                push_sql_str(sql, &u.bin_name);
                sql.push_str(" THEN ");
                push_sql_dec(sql, u.stock_value);
                sql.push(' ');
            }
            sql.push_str("END, `valuation_rate` = CASE `name` ");
            for u in chunk {
                sql.push_str("WHEN ");
                push_sql_str(sql, &u.bin_name);
                sql.push_str(" THEN ");
                push_sql_dec(sql, u.valuation_rate);
                sql.push(' ');
            }
            sql.push_str("END, `projected_qty` = CASE `name` ");
            for u in chunk {
                sql.push_str("WHEN ");
                push_sql_str(sql, &u.bin_name);
                sql.push_str(" THEN ");
                push_sql_dec(sql, u.projected_qty);
                sql.push(' ');
            }
            sql.push_str("END, `stock_uom` = CASE `name` ");
            for u in chunk {
                sql.push_str("WHEN ");
                push_sql_str(sql, &u.bin_name);
                sql.push_str(" THEN ");
                push_sql_str(sql, &u.stock_uom);
                sql.push(' ');
            }
            let _ = write!(
                sql,
                "END, `modified` = {now_lit}, `modified_by` = {user_lit} WHERE `name` IN ("
            );
            push_sql_str_list(sql, chunk.iter().map(|u| u.bin_name.as_str()));
            sql.push_str(");\n");
        } else {
            let _ = write!(sql, "UPDATE `{TAB_BIN}` AS b JOIN (");
            for (i, u) in chunk.iter().enumerate() {
                if i > 0 {
                    sql.push_str(" UNION ALL ");
                }
                if i == 0 {
                    sql.push_str("SELECT ");
                    push_sql_str(sql, &u.bin_name);
                    sql.push_str(" AS n, ");
                    push_sql_dec(sql, u.actual_qty);
                    sql.push_str(" AS aq, ");
                    push_sql_dec(sql, u.stock_value);
                    sql.push_str(" AS sv, ");
                    push_sql_dec(sql, u.valuation_rate);
                    sql.push_str(" AS vr, ");
                    push_sql_dec(sql, u.projected_qty);
                    sql.push_str(" AS pq, ");
                    push_sql_str(sql, &u.stock_uom);
                    sql.push_str(" AS su");
                } else {
                    sql.push_str("SELECT ");
                    push_sql_str(sql, &u.bin_name);
                    sql.push(',');
                    push_sql_dec(sql, u.actual_qty);
                    sql.push(',');
                    push_sql_dec(sql, u.stock_value);
                    sql.push(',');
                    push_sql_dec(sql, u.valuation_rate);
                    sql.push(',');
                    push_sql_dec(sql, u.projected_qty);
                    sql.push(',');
                    push_sql_str(sql, &u.stock_uom);
                }
            }
            let _ = writeln!(
                sql,
                ") AS v ON b.`name` = v.`n` \
                 SET b.`actual_qty` = v.`aq`, b.`stock_value` = v.`sv`, \
                     b.`valuation_rate` = v.`vr`, b.`projected_qty` = v.`pq`, \
                     b.`stock_uom` = v.`su`, b.`modified` = {now_lit}, b.`modified_by` = {user_lit};"
            );
        }
    }
}

pub fn append_gl_batch(
    sql: &mut String,
    now: NaiveDateTime,
    user: &str,
    entries: &[(String, PendingGlEntry)],
) {
    if entries.is_empty() {
        return;
    }
    let mut now_lit = String::with_capacity(28);
    push_sql_datetime(&mut now_lit, now);
    let mut user_lit = String::with_capacity(user.len() + 4);
    push_sql_str(&mut user_lit, user);

    for chunk in entries.chunks(BATCH_INSERT_CHUNK) {
        let _ = write!(
            sql,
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
            ) VALUES "
        );
        for (i, (name, e)) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('(');
            push_sql_str(sql, name);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push_str(",1,0,");
            push_sql_date(sql, e.posting_date);
            sql.push(',');
            push_sql_opt_date(sql, e.transaction_date);
            sql.push(',');
            push_sql_str(sql, &e.fiscal_year);
            sql.push(',');
            push_sql_opt_date(sql, e.due_date);
            sql.push(',');
            push_sql_str(sql, &e.account);
            sql.push(',');
            push_sql_str(sql, &e.account_currency);
            sql.push(',');
            push_sql_str(sql, &e.against);
            sql.push(',');
            push_sql_opt_str(sql, e.party_type.as_deref());
            sql.push(',');
            push_sql_opt_str(sql, e.party.as_deref());
            sql.push(',');
            push_sql_str(sql, &e.voucher_type);
            sql.push(',');
            push_sql_str(sql, &e.voucher_no);
            sql.push(',');
            push_sql_str(sql, &e.voucher_subtype);
            sql.push(',');
            push_sql_str(sql, &e.transaction_currency);
            sql.push(',');
            push_sql_opt_str(sql, e.against_voucher_type.as_deref());
            sql.push(',');
            push_sql_opt_str(sql, e.against_voucher.as_deref());
            sql.push(',');
            push_sql_opt_str(sql, e.voucher_detail_no.as_deref());
            sql.push_str(",1,1,");
            push_sql_dec(sql, e.debit);
            sql.push(',');
            push_sql_dec(sql, e.debit);
            sql.push(',');
            push_sql_dec(sql, e.debit);
            sql.push(',');
            push_sql_dec(sql, e.debit);
            sql.push(',');
            push_sql_dec(sql, e.credit);
            sql.push(',');
            push_sql_dec(sql, e.credit);
            sql.push(',');
            push_sql_dec(sql, e.credit);
            sql.push(',');
            push_sql_dec(sql, e.credit);
            sql.push(',');
            push_sql_opt_str(sql, e.cost_center.as_deref());
            sql.push(',');
            push_sql_str(sql, &e.company);
            sql.push_str(",'No','No',1,0,");
            push_sql_opt_str(sql, e.remarks.as_deref());
            sql.push(')');
        }
        sql.push_str(";\n");
    }
}

pub fn append_ple_batch(
    sql: &mut String,
    now: NaiveDateTime,
    user: &str,
    entries: &[(String, PendingPleEntry)],
) {
    if entries.is_empty() {
        return;
    }
    let mut now_lit = String::with_capacity(28);
    push_sql_datetime(&mut now_lit, now);
    let mut user_lit = String::with_capacity(user.len() + 4);
    push_sql_str(&mut user_lit, user);

    for chunk in entries.chunks(BATCH_INSERT_CHUNK) {
        let _ = write!(
            sql,
            "INSERT INTO `{TAB_PAYMENT_LEDGER_ENTRY}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `posting_date`, `company`, `account_type`, `account`, `party_type`, `party`, \
                `due_date`, `voucher_detail_no`, `cost_center`, `voucher_type`, `voucher_no`, \
                `against_voucher_type`, `against_voucher_no`, `amount`, `account_currency`, \
                `amount_in_account_currency`, `delinked`, `remarks` \
            ) VALUES "
        );
        for (i, (name, e)) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push('(');
            push_sql_str(sql, name);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&now_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push(',');
            sql.push_str(&user_lit);
            sql.push_str(",1,0,");
            push_sql_date(sql, e.posting_date);
            sql.push(',');
            push_sql_str(sql, &e.company);
            sql.push(',');
            push_sql_str(sql, &e.account_type);
            sql.push(',');
            push_sql_str(sql, &e.account);
            sql.push(',');
            push_sql_str(sql, &e.party_type);
            sql.push(',');
            push_sql_str(sql, &e.party);
            sql.push(',');
            push_sql_opt_date(sql, e.due_date);
            sql.push_str(",NULL,");
            push_sql_opt_str(sql, e.cost_center.as_deref());
            sql.push(',');
            push_sql_str(sql, &e.voucher_type);
            sql.push(',');
            push_sql_str(sql, &e.voucher_no);
            sql.push(',');
            push_sql_str(sql, &e.against_voucher_type);
            sql.push(',');
            push_sql_str(sql, &e.against_voucher_no);
            sql.push(',');
            push_sql_dec(sql, e.amount);
            sql.push(',');
            push_sql_str(sql, &e.account_currency);
            sql.push(',');
            push_sql_dec(sql, e.amount_in_account_currency);
            sql.push_str(",0,");
            push_sql_opt_str(sql, e.remarks.as_deref());
            sql.push(')');
        }
        sql.push_str(";\n");
    }
}

/// Append atomic single-day Profit Day State bump (`INSERT ... ON DUPLICATE KEY UPDATE`).
/// InnoDB acquires the exclusive lock on the unique `(company, posting_date)` index entry atomically.
pub fn append_bump_dirty_day_ordered(
    sql: &mut String,
    company: &str,
    posting_date: NaiveDate,
    currency_precision: i32,
    float_precision: i32,
    rounding_method: RoundingMethod,
) {
    let row_uuid = generate_uuid_v4();
    let _ = write!(
        sql,
        "INSERT INTO `{TAB_KHITMEE_PROFIT_DAY_STATE}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `posting_date`, `dirty_generation`, `built_generation`, `status`, \
            `claim_token`, `claim_expires_at`, `repost_watermark`, `repost_completed_count`, \
            `repost_set_digest`, `calc_version`, `currency_precision`, `float_precision`, \
            `rounding_method`, `is_additive_safe`, `last_error`, `rebuilt_at` \
        ) VALUES ("
    );
    push_sql_str(sql, &row_uuid);
    sql.push_str(", NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, ");
    push_sql_str(sql, company);
    sql.push(',');
    push_sql_date(sql, posting_date);
    sql.push_str(", 1, 0, 'dirty', NULL, NULL, NULL, 0, 0, 2, ");
    push_sql_i32(sql, currency_precision);
    sql.push(',');
    push_sql_i32(sql, float_precision);
    sql.push(',');
    push_sql_str(sql, rounding_method.as_erpnext_str());
    sql.push_str(
        ", 1, NULL, NULL) ON DUPLICATE KEY UPDATE \
         `dirty_generation` = `dirty_generation` + 1, \
         `status` = 'dirty', \
         `claim_token` = NULL, \
         `claim_expires_at` = NULL, \
         `modified` = NOW(6);\n",
    );
}

/// Append `tabKhitmee Profit Dirty Range` insert for `Stock Entry` submit.
pub fn append_record_dirty_range(
    sql: &mut String,
    company: &str,
    from_date: NaiveDate,
    source_doctype: &str,
    source_docname: &str,
) {
    let row_uuid = generate_uuid_v4();
    let _ = write!(
        sql,
        "INSERT INTO `{TAB_KHITMEE_PROFIT_DIRTY_RANGE}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `from_date`, `cursor_date`, `processed`, `source_doctype`, `source_docname` \
        ) VALUES ("
    );
    push_sql_str(sql, &row_uuid);
    sql.push_str(", NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, ");
    push_sql_str(sql, company);
    sql.push(',');
    push_sql_date(sql, from_date);
    sql.push_str(", NULL, 0, ");
    push_sql_str(sql, source_doctype);
    sql.push(',');
    push_sql_str(sql, source_docname);
    sql.push_str(");\n");
}

/// Append `UPDATE tabKhitmee Idempotency Log` bind statement.
pub fn append_bind_idempotency(
    sql: &mut String,
    key: &str,
    reference_doctype: &str,
    reference_name: &str,
) {
    let _ = write!(
        sql,
        "UPDATE `{TAB_KHITMEE_IDEMPOTENCY_LOG}` SET `reference_doctype` = "
    );
    push_sql_str(sql, reference_doctype);
    sql.push_str(", `reference_name` = ");
    push_sql_str(sql, reference_name);
    sql.push_str(", `modified` = NOW(6) WHERE `idempotency_key` = ");
    push_sql_str(sql, key);
    sql.push_str(";\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use sqlx::error::{DatabaseError, ErrorKind};
    use std::borrow::Cow;
    use std::collections::BTreeSet;
    use std::error::Error as StdError;
    use std::fmt::{Display, Formatter};

    #[derive(Debug)]
    struct FakeDatabaseError {
        message: String,
        table: Option<&'static str>,
    }

    impl Display for FakeDatabaseError {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.message)
        }
    }

    impl StdError for FakeDatabaseError {}

    impl DatabaseError for FakeDatabaseError {
        fn message(&self) -> &str {
            &self.message
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed("23000"))
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn table(&self) -> Option<&str> {
            self.table
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::UniqueViolation
        }
    }

    fn fake_duplicate(message: String, table: Option<&'static str>) -> sqlx::Error {
        sqlx::Error::Database(Box::new(FakeDatabaseError { message, table }))
    }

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
    fn clustered_hashes_match_frappe_regex_and_share_right_edge_prefix() {
        assert!(generate_clustered_hashes(0).is_empty());

        let mut digit = 10usize;
        let hashes = generate_clustered_hashes_with_source(250, || {
            let out = digit;
            digit += 1;
            out
        });
        assert_eq!(hashes.len(), 250);
        assert_eq!(&hashes[0][..8], "zabcdefg");

        let mut uniq = BTreeSet::new();
        for (i, h) in hashes.iter().enumerate() {
            assert_eq!(h.len(), 10);
            assert!(h.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
            assert_eq!(&h[..8], "zabcdefg", "all 250 rows must cluster on one prefix");
            if i > 0 {
                assert!(hashes[i - 1] < *h, "must be strictly ascending for InnoDB B-tree locality");
            }
            assert!(uniq.insert(h.clone()));
        }
        assert_eq!(&hashes[0][8..], "00");
        assert_eq!(&hashes[1][8..], "01");
        assert_eq!(&hashes[35][8..], "0z");
        assert_eq!(&hashes[36][8..], "10");
    }

    #[test]
    fn clustered_hash_source_covers_base36_and_rotates_prefix_after_sequence_span() {
        let mut digit = 0usize;
        let mut seen = [false; 36];
        for _ in 0..6 {
            let hashes = generate_clustered_hashes_with_source(1, || {
                let out = digit % 36;
                digit += 1;
                out
            });
            for b in hashes[0].as_bytes()[1..8].iter().copied() {
                let idx = HASH_ALPHABET.iter().position(|c| *c == b).unwrap();
                seen[idx] = true;
            }
        }
        assert!(seen.into_iter().all(|v| v));

        let mut digit = 0usize;
        let hashes = generate_clustered_hashes_with_source(CLUSTERED_SEQ_CAP + 1, || {
            let out = digit % 36;
            digit += 1;
            out
        });
        assert_ne!(&hashes[0][..8], &hashes[CLUSTERED_SEQ_CAP][..8]);
        assert_eq!(&hashes[CLUSTERED_SEQ_CAP][8..], "00");
    }

    #[test]
    fn clustered_hash_prefix_digits_have_no_positional_bias_with_fixed_seed() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(504);
        let mut counts = [0usize; 36];
        for _ in 0..720 {
            let hashes = generate_clustered_hashes_with_source(1, || rng.gen_range(0..36));
            for b in hashes[0].as_bytes()[1..8].iter().copied() {
                let idx = HASH_ALPHABET.iter().position(|c| *c == b).unwrap();
                counts[idx] += 1;
            }
        }
        assert!(
            counts.iter().all(|count| (100..=180).contains(count)),
            "base36 digit counts diverged: {counts:?}"
        );
    }

    #[test]
    fn generated_name_duplicate_classifier_scopes_to_generated_table_primary_keys() {
        let err = fake_duplicate(
            "Duplicate entry 'zabcdefg00' for key 'PRIMARY'".to_string(),
            None,
        );
        assert!(is_generated_name_primary_duplicate(&err));
        assert_eq!(generated_name_primary_duplicate_value(&err), Some("zabcdefg00"));

        let table_key = fake_duplicate(
            "Duplicate entry 'zabcdefg00' for key 'tabSales Invoice Item.PRIMARY'".to_string(),
            None,
        );
        assert!(is_generated_name_primary_duplicate(&table_key));

        let idempotency_key = fake_duplicate(
            "Duplicate entry 'sale:abc:cashier@example.com' for key 'idempotency_key'".to_string(),
            None,
        );
        assert!(!is_generated_name_primary_duplicate(&idempotency_key));

        let idempotency_primary = fake_duplicate(
            "Duplicate entry 'zabcdefg00' for key 'tabKhitmee Idempotency Log.PRIMARY'".to_string(),
            None,
        );
        assert!(!is_generated_name_primary_duplicate(&idempotency_primary));

        let series_primary = fake_duplicate(
            "Duplicate entry 'ACC-SINV-2026-00001' for key 'PRIMARY'".to_string(),
            None,
        );
        assert!(!is_generated_name_primary_duplicate(&series_primary));

        let wrong_table_metadata = fake_duplicate(
            "Duplicate entry 'zabcdefg00' for key 'PRIMARY'".to_string(),
            Some(TAB_KHITMEE_IDEMPOTENCY_LOG),
        );
        assert!(!is_generated_name_primary_duplicate(&wrong_table_metadata));
    }

    #[test]
    fn fixed_timezone_offsets_cover_frappe_default_kolkata_yangon_and_utc() {
        assert_eq!(fixed_iana_offset_minutes(""), Some(330));
        assert_eq!(fixed_iana_offset_minutes("   "), Some(330));
        assert_eq!(fixed_iana_offset_minutes("Asia/Kolkata"), Some(330));
        assert_eq!(fixed_iana_offset_minutes("UTC"), Some(0));
        assert_eq!(fixed_iana_offset_minutes("Asia/Yangon"), Some(390));
        assert_eq!(fixed_iana_offset_minutes("Asia/Bangkok"), Some(420));
        assert_eq!(fixed_iana_offset_minutes("America/New_York"), None);
    }

    #[test]
    fn bin_update_uses_case_for_small_and_join_for_large_batches() {
        let now = NaiveDate::from_ymd_opt(2026, 12, 6)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap();
        let make_upd = |i: usize| BinUpdate {
            bin_name: format!("BIN-{i:04}"),
            actual_qty: Decimal::from(i as i64),
            stock_value: Decimal::from(i as i64 * 10),
            valuation_rate: Decimal::from(10),
            projected_qty: Decimal::from(i as i64),
            stock_uom: "Nos".to_string(),
        };

        let small: Vec<_> = (0..3).map(make_upd).collect();
        let mut s_small = String::new();
        append_bin_update_batch(&mut s_small, now, "Administrator", &small);
        assert!(s_small.contains("CASE `name`"));
        assert!(!s_small.contains("UNION ALL"));

        let large: Vec<_> = (0..10).map(make_upd).collect();
        let mut s_large = String::new();
        append_bin_update_batch(&mut s_large, now, "Administrator", &large);
        assert!(s_large.contains("JOIN (SELECT 'BIN-0000' AS n"));
        assert!(s_large.contains("UNION ALL"));
        assert!(s_large.ends_with(";\n"));
    }

    #[test]
    fn lock_bins_omits_filesort_name_suffix_and_uses_force_index() {
        let pairs = vec![("ITEM-1".to_string(), "Shop 1 - KMD".to_string())];
        let mut sql = String::new();
        append_lock_and_load_bins(&mut sql, &pairs);
        assert!(sql.contains("FORCE INDEX (`unique_item_warehouse`)"));
        assert!(sql.contains("ORDER BY `item_code`, `warehouse` FOR UPDATE;"));
        assert!(!sql.contains("ORDER BY `item_code`, `warehouse`, `name`"));
    }

    #[test]
    fn sales_invoice_items_repeat_exact_scaled_decimal_literals() {
        let rate = Decimal::new(123_400, 4);
        let amount = Decimal::new(246_800, 4);
        let row = SalesInvoiceItemInsert {
            name: "zsi0000001".to_string(),
            parent: "ACC-SINV-2026-317830".to_string(),
            idx: 1,
            barcode: None,
            item_code: "KM-00001".to_string(),
            item_name: "Scaled Item".to_string(),
            description: "Scaled Item".to_string(),
            item_group: None,
            brand: None,
            image: String::new(),
            qty: Decimal::new(2, 0),
            stock_uom: "Nos".to_string(),
            uom: "Nos".to_string(),
            conversion_factor: Decimal::ONE,
            stock_qty: Decimal::new(2, 0),
            price_list_rate: Decimal::new(98_765, 4),
            margin_type: None,
            margin_rate_or_amount: Decimal::ZERO,
            rate_with_margin: rate,
            discount_percentage: Decimal::ZERO,
            discount_amount: Decimal::ZERO,
            rate,
            amount,
            stock_uom_rate: Decimal::new(55_555, 4),
            income_account: "Sales - KMD".to_string(),
            expense_account: "Cost of Goods Sold - KMD".to_string(),
            warehouse: "Shop 1 - KMD".to_string(),
            incoming_rate: Decimal::new(44_444, 4),
            actual_qty: Decimal::new(10, 0),
            company_total_stock: Decimal::new(10, 0),
            cost_center: "Main - KMD".to_string(),
            grant_commission: 1,
        };
        let mut sql = String::new();
        append_sales_invoice_items_batch(
            &mut sql,
            NaiveDate::from_ymd_opt(2026, 12, 5)
                .unwrap()
                .and_hms_micro_opt(18, 51, 16, 156393)
                .unwrap(),
            "Administrator",
            &[row],
        );
        assert_eq!(sql.matches("12.3400").count(), 6);
        assert_eq!(sql.matches("24.6800").count(), 4);
        assert_eq!(sql.matches("9.8765").count(), 2);
        assert!(sql.contains("`image`"));
        assert!(sql.contains("`margin_type`"));
        assert!(sql.contains("`margin_rate_or_amount`"));
        assert!(sql.contains("`discount_percentage`"));
        assert!(sql.contains("`discount_amount`"));
        assert!(sql.contains("`company_total_stock`"));
        assert!(sql.contains(",10,10,'Main - KMD'"));
    }

    #[test]
    fn sales_invoice_header_print_fields_match_stock_null_and_empty_values() {
        let now = NaiveDate::from_ymd_opt(2026, 12, 5)
            .unwrap()
            .and_hms_micro_opt(18, 51, 16, 156393)
            .unwrap();
        let si = SalesInvoiceInsert {
            name: "ACC-SINV-2026-00001".to_string(),
            now,
            user: "cashier@example.com".to_string(),
            company: "Khit Me Distribution".to_string(),
            naming_series: "ACC-SINV-.YYYY.-".to_string(),
            customer: "KM-CUST-0030".to_string(),
            customer_name: "Customer 30".to_string(),
            title: None,
            customer_group: Some("Commercial".to_string()),
            territory: Some("All Territories".to_string()),
            posting_date: now.date(),
            posting_time: now.time(),
            due_date: now.date(),
            is_pos: 1,
            set_warehouse: "Shop 1 - KMD".to_string(),
            cost_center: None,
            tax_category: String::new(),
            po_no: String::new(),
            language: Some("en".to_string()),
            currency: "USD".to_string(),
            selling_price_list: "Standard Selling".to_string(),
            ignore_pricing_rule: 0,
            disable_rounded_total: 0,
            total_qty: Decimal::new(2, 0),
            base_total: Decimal::new(11506, 2),
            base_net_total: Decimal::new(11506, 2),
            total: Decimal::new(11506, 2),
            net_total: Decimal::new(11506, 2),
            grand_total: Decimal::new(11506, 2),
            rounded_total: Decimal::new(11506, 2),
            rounding_adjustment: Decimal::ZERO,
            base_grand_total: Decimal::new(11506, 2),
            base_rounded_total: Decimal::new(11506, 2),
            base_rounding_adjustment: Decimal::ZERO,
            amount_eligible_for_commission: Decimal::new(11506, 2),
            in_words: "USD One Hundred And Fifteen and Six Cent only.".to_string(),
            base_in_words: "USD One Hundred And Fifteen and Six Cent only.".to_string(),
            paid_amount: Decimal::new(11506, 2),
            base_paid_amount: Decimal::new(11506, 2),
            outstanding_amount: Decimal::ZERO,
            debit_to: "Debtors - KMD".to_string(),
            against_income_account: "Sales - KMD".to_string(),
            status: "Paid".to_string(),
            letter_head: Some("Company Letterhead - Grey".to_string()),
        };
        let mut sql = String::new();
        append_sales_invoice_insert(&mut sql, &si);

        assert!(sql.contains("`tax_category`, `po_no`, `language`"));
        assert!(sql.contains("`amount_eligible_for_commission`, `in_words`, `base_in_words`"));
        assert!(sql.contains("'Customer 30',NULL,"));
        assert!(sql.contains("'Shop 1 - KMD',NULL,'','','en','USD'"));
        assert!(sql.contains(",115.06,'USD One Hundred And Fifteen and Six Cent only.','USD One Hundred And Fifteen and Six Cent only.',"));
        assert!(sql.ends_with("'Company Letterhead - Grey');
"));
    }

    #[test]
    fn sle_batch_preserves_distinct_posting_temporal_literals() {
        let make_row = |name: &str, day: u32, hour: u32, micros: u32| {
            let posting_date = NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
            let posting_time = NaiveTime::from_hms_micro_opt(hour, 2, 3, micros).unwrap();
            SleInsert {
                name: name.to_string(),
                item_code: "KM-00001".to_string(),
                warehouse: "Shop 1 - KMD".to_string(),
                posting_date,
                posting_time,
                posting_datetime: posting_date.and_time(posting_time),
                voucher_type: "Stock Entry".to_string(),
                voucher_no: "MAT-STE-2026-08216".to_string(),
                voucher_detail_no: format!("detail-{name}"),
                actual_qty: Decimal::ONE,
                qty_after_transaction: Decimal::new(10, 0),
                incoming_rate: Decimal::new(125, 2),
                outgoing_rate: Decimal::ZERO,
                valuation_rate: Decimal::new(125, 2),
                stock_value: Decimal::new(1250, 2),
                stock_value_difference: Decimal::new(125, 2),
                stock_queue: "[]".to_string(),
                company: "Khit Me Distribution".to_string(),
                stock_uom: "Nos".to_string(),
                fiscal_year: "2026".to_string(),
            }
        };
        let rows = vec![
            make_row("zsls000001", 5, 1, 123456),
            make_row("zsls000002", 6, 4, 654321),
        ];
        let mut sql = String::new();
        append_sle_batch(
            &mut sql,
            NaiveDate::from_ymd_opt(2026, 12, 5)
                .unwrap()
                .and_hms_micro_opt(18, 51, 16, 156393)
                .unwrap(),
            "Administrator",
            &rows,
        );
        let first_tuple = "'2026-12-05','01:02:03.123456','2026-12-05 01:02:03.123456'";
        let second_tuple = "'2026-12-06','04:02:03.654321','2026-12-06 04:02:03.654321'";
        let first_pos = sql.find(first_tuple).expect("first temporal tuple");
        let second_pos = sql.find(second_tuple).expect("second temporal tuple");
        assert!(first_pos < second_pos);
    }
}
