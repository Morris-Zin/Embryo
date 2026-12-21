//! Streaming full-year CSV export engine (`enqueue_export` & `prepare_export_download`)
//! mirroring `apps/khitmee_ops/khitmee_ops/api/profit_export.py` and
//! `apps/khitmee_ops/khitmee_ops/profit_summary/export_service.py`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{Duration, NaiveDate, NaiveDateTime};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, schema_catalog,
    wire::{EnqueueExportRequest, EnqueueExportResponse, ExportDownloadMeta},
};
use rand::Rng;
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{MySql, MySqlConnection, Pool, Row};

use crate::ProfitConfig;
use crate::authz::{
    ProfitAuthOutcome, authorize_profit_request, collect_link_filters,
    compute_unrestricted_permission_fingerprint,
};
use crate::invoice_detail::{
    InvoiceFilters, InvoiceOutput, InvoiceRenderedRow, LinkedReturnMode,
    build_invoice_total_row, fetch_all_day_invoice_names, fetch_unabsorbed_phase0_linked_returns,
    parse_invoice_filters,
    render_invoice_batch,
};
use crate::rounding::{
    SiteProfitFlags, format_python_float, load_site_profit_flags, resolve_site_now_fast, site_now,
    write_python_float,
};
use crate::segment_store::{
    SegmentStamp, SegmentTotals, resolve_segment_dir, try_read_verified_segment,
    write_segment_atomic,
};
use crate::sql_batch::{
    raw_execute_conn, raw_fetch_all_conn, raw_fetch_all_pool, row_i64, row_rs_tag, row_u64,
    sql_quote, sql_quote_date,
};
use crate::summary::{
    DayStateRecord, RepostSignature, build_cumulative_repost_signatures, normalize_filter_map,
};

pub const EXPORT_DIRECTORY: &str = "khitmee_profit_exports";
pub const EXPORT_TIMEOUT_SECONDS: i64 = 3600;
pub const EXPORT_RECOVERY_GRACE_SECONDS: i64 = 60;
pub const EXPORT_HEARTBEAT_INTERVAL_SECONDS: u64 = 30;
pub const EXPORT_HEARTBEAT_FAILURE_SECONDS: u64 = 90;
pub const EXPORT_HEARTBEAT_STALE_SECONDS: i64 =
    EXPORT_TIMEOUT_SECONDS + EXPORT_RECOVERY_GRACE_SECONDS;
/// Safely below MariaDB's `in_predicate_conversion_threshold = 1000` (avoids TVC derived-table blowup!).
pub const EXPORT_INVOICE_BATCH_SIZE: usize = 400;
/// Periodic `sync_data` cadence (in days) so 200 MiB CSV writes bound Linux dirty page cache.
const EXPORT_SYNC_INTERVAL_DAYS: u64 = 16;
pub const CSV_BUF_WRITER_CAPACITY: usize = 65_536;

static ACTIVE_LOCAL_EXPORTS: LazyLock<StdMutex<HashSet<String>>> =
    LazyLock::new(|| StdMutex::new(HashSet::new()));

fn register_local_export(name: &str) {
    if let Ok(mut guard) = ACTIVE_LOCAL_EXPORTS.lock() {
        guard.insert(name.to_string());
    }
}

fn unregister_local_export(name: &str) {
    if let Ok(mut guard) = ACTIVE_LOCAL_EXPORTS.lock() {
        guard.remove(name);
    }
}

fn is_local_export_active(name: &str) -> bool {
    ACTIVE_LOCAL_EXPORTS
        .lock()
        .is_ok_and(|guard| guard.contains(name))
}

pub fn needs_oracle_export_recovery(
    status: &str,
    modified: Option<NaiveDateTime>,
    now: NaiveDateTime,
    locally_active: bool,
) -> bool {
    let Some(modified) = modified else { return false };
    match status {
        "Queued" => !locally_active && now - modified >= Duration::seconds(EXPORT_RECOVERY_GRACE_SECONDS),
        "Running" => now - modified > Duration::seconds(EXPORT_HEARTBEAT_STALE_SECONDS),
        _ => false,
    }
}

/// Recursively canonicalize a JSON value matching `export_service.py::_json_value`.
fn canonicalize_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k.clone(), canonicalize_json_value(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json_value).collect()),
        other => other.clone(),
    }
}

/// Canonicalize export filters matching `export_service.py::canonical_filters`:
/// removes `invoice_page` and drops values in `(None, "", [], {})`, keeping `0` / `false`.
pub fn canonical_filters(map: &Map<String, Value>) -> Map<String, Value> {
    let mut sorted = BTreeMap::new();
    for (k, v) in map {
        if k == "invoice_page" {
            continue;
        }
        let drop_empty = match v {
            Value::Null => true,
            Value::String(s) => s.is_empty(),
            Value::Array(a) => a.is_empty(),
            Value::Object(o) => o.is_empty(),
            _ => false,
        };
        if !drop_empty {
            sorted.insert(k.clone(), canonicalize_json_value(v));
        }
    }
    let mut out = Map::new();
    for (k, v) in sorted {
        out.insert(k, v);
    }
    out
}

/// Compact sorted JSON matching `json.dumps(canonical_filters(f), sort_keys=True, separators=(",", ":"))`.
pub fn canonical_filters_json(map: &Map<String, Value>) -> String {
    let canonical = canonical_filters(map);
    crate::python_json::compact_ascii(&Value::Object(canonical))
}

pub fn compute_filters_hash(filters_json: &str) -> String {
    hex::encode(Sha256::digest(filters_json.as_bytes()))
}

/// Exact port of `profit_export.py::_safe_filename_part`.
pub fn safe_filename_part(value: Option<&str>) -> String {
    let raw = match value {
        Some(s) if !s.is_empty() => s,
        _ => "all",
    };
    let mut out = String::with_capacity(raw.len());
    let mut in_bad_run = false;
    for ch in raw.chars() {
        let allowed = ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-');
        if allowed {
            out.push(ch);
            in_bad_run = false;
        } else if !in_bad_run {
            out.push('_');
            in_bad_run = true;
        }
    }
    out
}

/// Sanitize `export_uuid` to basename only (prevent path traversal).
pub fn sanitize_export_uuid(export_uuid: &str) -> Result<String, EngineError> {
    let trimmed = export_uuid.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed == "."
    {
        return Err(EngineError::Permission("Invalid export UUID".into()));
    }
    Ok(trimmed.to_string())
}

/// Resolve `(tmp_path, final_path)` for an export artifact.
pub fn resolve_export_paths(
    config: &ProfitConfig,
    site: &str,
    export_uuid: &str,
) -> Result<(PathBuf, PathBuf), EngineError> {
    let safe_uuid = sanitize_export_uuid(export_uuid)?;
    let dir = resolve_export_dir(config, site);
    let tmp_path = dir.join(format!("{safe_uuid}.csv.tmp"));
    let final_path = dir.join(format!("{safe_uuid}.csv"));
    Ok((tmp_path, final_path))
}

pub fn resolve_export_dir(config: &ProfitConfig, site: &str) -> PathBuf {
    if let Some(ref override_dir) = config.export_dir_override {
        return override_dir.clone();
    }
    let effective_site = if !site.trim().is_empty() {
        site.trim()
    } else {
        config.site_name.as_str()
    };
    PathBuf::from(&config.sites_dir)
        .join(effective_site)
        .join("private")
        .join(EXPORT_DIRECTORY)
}

/// Exact port of `export_service.py::_neutralize_formula` (OWASP CSV injection protection).
pub fn neutralize_formula(text: &str) -> String {
    let Some(first) = text.chars().next() else {
        return String::new();
    };
    if !matches!(first, '=' | '+' | '-' | '@' | '\t' | '\r') {
        return text.to_string();
    }
    // Plain numbers such as "-12.5" are left untouched (matching Python `float(text)`).
    if text.trim().parse::<f64>().is_ok() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 1);
    out.push('\'');
    out.push_str(text);
    out
}

/// Write one CSV field with exact Python `csv.writer` (RFC 4180) quoting rules.
pub fn write_csv_field<W: Write>(writer: &mut W, field: &str) -> std::io::Result<()> {
    let needs_quote = field
        .bytes()
        .any(|b| matches!(b, b',' | b'"' | b'\r' | b'\n'));
    if !needs_quote {
        writer.write_all(field.as_bytes())
    } else {
        writer.write_all(b"\"")?;
        for b in field.bytes() {
            if b == b'"' {
                writer.write_all(b"\"\"")?;
            } else {
                writer.write_all(&[b])?;
            }
        }
        writer.write_all(b"\"")
    }
}

/// Write one complete CSV record terminated by CRLF (`\r\n`, matching Python `csv.writer`).
pub fn write_csv_record<W: Write>(writer: &mut W, fields: &[String]) -> std::io::Result<()> {
    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            writer.write_all(b",")?;
        }
        write_csv_field(writer, field)?;
    }
    writer.write_all(b"\r\n")
}

/// Exact CSV header labels for `Invoice` export matching `export_service.py::_column_headers`.
pub fn invoice_csv_headers(hide_customer_name: bool) -> Vec<String> {
    let mut headers = vec![
        "Sales Invoice".to_string(),
        "Item Name".to_string(),
        "Customer".to_string(),
        "Customer Group".to_string(),
    ];
    if !hide_customer_name {
        headers.push("Customer Name".to_string());
    }
    headers.extend([
        "Posting Date".to_string(),
        "Item Group".to_string(),
        "Brand".to_string(),
        "Description".to_string(),
        "Warehouse".to_string(),
        "Qty".to_string(),
        "Avg. Selling Rate".to_string(),
        "Valuation Rate".to_string(),
        "Selling Amount".to_string(),
        "Buying Amount".to_string(),
        "Gross Profit".to_string(),
        "Gross Profit Percent".to_string(),
        "Project".to_string(),
        "Currency".to_string(),
    ]);
    headers
}

/// Write one CSV field with OWASP formula neutralization & RFC 4180 quoting, zero heap allocation
/// in the common unquoted non-formula path!
#[inline]
fn write_csv_text_field<W: Write>(writer: &mut W, text: &str) -> std::io::Result<()> {
    let Some(first) = text.as_bytes().first().copied() else {
        return Ok(());
    };
    let needs_prefix = matches!(first, b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r')
        && text.trim().parse::<f64>().is_err();
    let needs_quote = text
        .bytes()
        .any(|b| matches!(b, b',' | b'"' | b'\r' | b'\n'));

    if !needs_quote {
        if needs_prefix {
            writer.write_all(b"'")?;
        }
        writer.write_all(text.as_bytes())
    } else {
        writer.write_all(b"\"")?;
        if needs_prefix {
            writer.write_all(b"'")?;
        }
        for b in text.bytes() {
            if b == b'"' {
                writer.write_all(b"\"\"")?;
            } else {
                writer.write_all(&[b])?;
            }
        }
        writer.write_all(b"\"")
    }
}

/// Format a Python-compatible `f64` into a reusable `String` scratch buffer and write directly
/// (zero heap allocations across 1.35M rows!).
#[inline]
fn write_csv_float_field<W: Write>(
    writer: &mut W,
    value: f64,
    scratch: &mut String,
) -> std::io::Result<()> {
    scratch.clear();
    write_python_float(scratch, value);
    writer.write_all(scratch.as_bytes())
}

/// Zero-allocation direct CSV row writer matching `invoice_row_to_csv_cells` + `write_csv_record`
/// byte-for-byte!
pub fn write_invoice_row_csv_direct<W: Write>(
    writer: &mut W,
    row: &InvoiceRenderedRow,
    hide_customer_name: bool,
    scratch: &mut String,
) -> std::io::Result<()> {
    let write_opt_text = |w: &mut W, opt: &Option<String>| -> std::io::Result<()> {
        w.write_all(b",")?;
        if let Some(s) = opt.as_deref() {
            write_csv_text_field(w, s)?;
        }
        Ok(())
    };
    let write_opt_float =
        |w: &mut W, opt: Option<f64>, buf: &mut String| -> std::io::Result<()> {
            w.write_all(b",")?;
            if let Some(v) = opt {
                write_csv_float_field(w, v, buf)?;
            }
            Ok(())
        };

    write_csv_text_field(writer, &row.sales_invoice)?;
    write_opt_text(writer, &row.item_name)?;
    write_opt_text(writer, &row.customer)?;
    write_opt_text(writer, &row.customer_group)?;
    if !hide_customer_name {
        write_opt_text(writer, &row.customer_name)?;
    }
    write_opt_text(writer, &row.posting_date)?;
    write_opt_text(writer, &row.item_group)?;
    write_opt_text(writer, &row.brand)?;
    write_opt_text(writer, &row.description)?;
    write_opt_text(writer, &row.warehouse)?;
    write_opt_float(writer, row.qty, scratch)?;
    write_opt_float(writer, row.avg_selling_rate, scratch)?;
    write_opt_float(writer, row.valuation_rate, scratch)?;

    if row.is_total && row.empty_total {
        writer.write_all(b",0,0,0.0,0")?;
    } else {
        writer.write_all(b",")?;
        write_csv_float_field(writer, row.selling_amount, scratch)?;
        writer.write_all(b",")?;
        write_csv_float_field(writer, row.buying_amount, scratch)?;
        writer.write_all(b",")?;
        write_csv_float_field(writer, row.gross_profit, scratch)?;
        writer.write_all(b",")?;
        write_csv_float_field(writer, row.gross_profit_percent, scratch)?;
    }

    write_opt_text(writer, &row.project)?;
    write_opt_text(writer, &row.currency)?;
    writer.write_all(b"\r\n")
}

/// Project one `InvoiceRenderedRow` into exact CSV cell strings matching `export_service.py::_row_values`.
pub fn invoice_row_to_csv_cells(
    row: &InvoiceRenderedRow,
    hide_customer_name: bool,
) -> Vec<String> {
    let opt_text = |v: &Option<String>| -> String {
        v.as_deref().map(neutralize_formula).unwrap_or_default()
    };
    let opt_float = |v: Option<f64>| -> String { v.map(format_python_float).unwrap_or_default() };

    let mut cells = Vec::with_capacity(if hide_customer_name { 18 } else { 19 });
    cells.push(neutralize_formula(&row.sales_invoice));
    cells.push(opt_text(&row.item_name));
    cells.push(opt_text(&row.customer));
    cells.push(opt_text(&row.customer_group));
    if !hide_customer_name {
        cells.push(opt_text(&row.customer_name));
    }
    cells.push(opt_text(&row.posting_date));
    cells.push(opt_text(&row.item_group));
    cells.push(opt_text(&row.brand));
    cells.push(opt_text(&row.description));
    cells.push(opt_text(&row.warehouse));
    cells.push(opt_float(row.qty));
    cells.push(opt_float(row.avg_selling_rate));
    cells.push(opt_float(row.valuation_rate));
    if row.is_total && row.empty_total {
        cells.push("0".to_string());
        cells.push("0".to_string());
        cells.push("0.0".to_string());
        cells.push("0".to_string());
    } else {
        cells.push(format_python_float(row.selling_amount));
        cells.push(format_python_float(row.buying_amount));
        cells.push(format_python_float(row.gross_profit));
        cells.push(format_python_float(row.gross_profit_percent));
    }
    cells.push(opt_text(&row.project));
    cells.push(opt_text(&row.currency));
    cells
}

/// Generate a 10-character lowercase alphanumeric Frappe hash name (`[a-z0-9]{10}`).
pub fn generate_frappe_hash_name() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(10);
    for _ in 0..10 {
        let idx = rng.gen_range(0..ALPHABET.len());
        out.push(ALPHABET[idx] as char);
    }
    out
}

/// Generate a standard RFC 4122 UUID v4 lowercase string (`8-4-4-4-12`).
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
        bytes[15]
    )
}

/// Fast 1-RTT batched eligibility pre-check before admitting a Rust streaming CSV export.
///
/// Natively supports:
/// - Clean Set A invoices
/// - Plain Product Bundles (`tabPacked Item` without `serial_and_batch_bundle`)
/// - Non-legacy linked returns (`is_return = 1 AND return_against IS NOT NULL` with `sales_invoice_item`)
/// - Excluded unlinked returns under `include_returned_invoices = false`
///
/// Fails closed to ERPNext Oracle on ANY uncertified edge case:
/// - Active `Repost Item Valuation` (`status NOT IN ('Completed', 'Skipped')`)
/// - `update_stock = 0` or `is_debit_note = 1`
/// - Legacy linked returns lacking `sales_invoice_item`
/// - Tracked Product Bundles (`serial_and_batch_bundle` present)
/// - Dropship (`delivered_by_supplier != 0`), `dn_detail != ''`, blank `item_code`/`warehouse`,
///   or non-bundle non-stock item (`is_stock_item != 1`)
/// - Any visible `tabKhitmee Profit Replay Candidate` that is neither a non-legacy linked return
///   nor an excluded unlinked return.
async fn check_clean_set_a_export_window(
    pool: &Pool<MySql>,
    filters: &InvoiceFilters,
) -> Result<Result<(), FallbackReason>, EngineError> {
    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);
    let expected_days = (filters.to_date - filters.from_date).num_days() + 1;

    let unlinked_rc_exclusion = if filters.include_returned_invoices {
        String::new()
    } else {
        " AND NOT (COALESCE(`si`.`is_return`, 0) = 1 AND (`si`.`return_against` IS NULL OR `si`.`return_against` = ''))".to_string()
    };

    // Fast O(days + replay_candidates) 1-RTT preflight (< 5 ms even on a 1.35M-row full year!):
    // - Clean days in `tabKhitmee Profit Day State` have already been certified by the ADR-0001
    //   rebuilder (any non_update_stock / dropship / missing_sle / non-stock / tie is recorded in
    //   `tabKhitmee Profit Replay Candidate`).
    // - Only if any day in `[from_date..=to_date]` is NOT yet clean do we run a secondary scan
    //   for non_update_stock / dropship / non-stock lines on those uncertified days.
    let sql = format!(
        "SELECT 1 AS `_rs`, 1 AS `hit` FROM `{tab_riv}` \
           WHERE `status` NOT IN ('Completed', 'Skipped') LIMIT 1; \
         SELECT 2 AS `_rs`, CAST(COUNT(*) AS SIGNED) AS `clean_days` FROM `{tab_day}` \
           WHERE `company` = {co_q} AND `posting_date` BETWEEN {from_q} AND {to_q} \
             AND `status` = 'clean' AND `built_generation` = `dirty_generation` \
             AND `is_additive_safe` = 1; \
         SELECT 3 AS `_rs`, 1 AS `hit` FROM `{tab_si}` AS `si` \
           INNER JOIN `{tab_sii}` AS `sii` ON `sii`.`parent` = `si`.`name` \
           WHERE `si`.`company` = {co_q} AND `si`.`docstatus` = 1 AND `si`.`is_opening` != 'Yes' \
             AND `si`.`is_return` = 1 AND `si`.`return_against` IS NOT NULL AND `si`.`return_against` != '' \
             AND `si`.`posting_date` BETWEEN {from_q} AND {to_q} \
             AND (`sii`.`sales_invoice_item` IS NULL OR `sii`.`sales_invoice_item` = '') LIMIT 1; \
         SELECT 4 AS `_rs`, 1 AS `hit` FROM `tabPacked Item` AS `pi` \
           STRAIGHT_JOIN `{tab_si}` AS `si` ON `si`.`name` = `pi`.`parent` \
           WHERE `pi`.`parenttype` = 'Sales Invoice' AND `pi`.`docstatus` = 1 \
             AND ((`pi`.`serial_and_batch_bundle` IS NOT NULL AND `pi`.`serial_and_batch_bundle` != '') \
                  OR COALESCE(`pi`.`item_code`, '') = '') \
             AND `si`.`company` = {co_q} AND `si`.`docstatus` = 1 \
             AND `si`.`posting_date` BETWEEN {from_q} AND {to_q} LIMIT 1; \
         SELECT 5 AS `_rs`, 1 AS `hit` FROM `{tab_rc}` AS `rc` \
           LEFT JOIN `{tab_si}` AS `si` ON `si`.`name` = `rc`.`sales_invoice` \
           WHERE `rc`.`company` = {co_q} AND `rc`.`posting_date` BETWEEN {from_q} AND {to_q} \
             AND ( \
               (`rc`.`reason` NOT IN ('linked_return', 'linked_return_original') {unlinked_rc_exclusion}) \
               OR COALESCE(`si`.`update_stock`, 1) = 0 \
               OR COALESCE(`si`.`is_debit_note`, 0) = 1 \
             ) \
           LIMIT 1; \
         SELECT 6 AS `_rs`, 1 AS `hit` FROM `{tab_dirty}` \
           WHERE `company` = {co_q} AND `processed` = 0 \
             AND COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`) <= {to_q} \
           LIMIT 1",
        tab_riv = schema_catalog::TAB_REPOST_ITEM_VALUATION,
        tab_day = schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE,
        tab_si = schema_catalog::TAB_SALES_INVOICE,
        tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM,
        tab_rc = schema_catalog::TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE,
        tab_dirty = schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE,
    );

    let rows = raw_fetch_all_pool(pool, &sql).await?;
    let mut clean_days: i64 = 0;
    for row in rows {
        match row_rs_tag(&row) {
            1 => return Ok(Err(FallbackReason::BlockingRepostActive)),
            2 => clean_days = row_i64(&row, "clean_days"),
            3 => return Ok(Err(FallbackReason::ReturnOrDebitNote)),
            4 => return Ok(Err(FallbackReason::ProductBundle)),
            5 | 6 => return Ok(Err(FallbackReason::SetBReplayRequired)),
            _ => {}
        }
    }

    if clean_days < expected_days {
        let uncertified_sql = format!(
            "SELECT 1 AS `_rs`, 1 AS `hit` FROM `{tab_si}` AS `si` \
               LEFT JOIN `{tab_day}` AS `ds` \
                 ON `ds`.`company` = `si`.`company` AND `ds`.`posting_date` = `si`.`posting_date` \
               WHERE `si`.`company` = {co_q} AND `si`.`docstatus` = 1 AND `si`.`is_opening` != 'Yes' \
                 AND `si`.`posting_date` BETWEEN {from_q} AND {to_q} \
                 AND (`ds`.`status` IS NULL OR `ds`.`status` != 'clean' OR `ds`.`built_generation` != `ds`.`dirty_generation` OR `ds`.`is_additive_safe` != 1) \
                 AND (`si`.`update_stock` = 0 OR COALESCE(`si`.`is_debit_note`, 0) = 1) LIMIT 1; \
             SELECT 2 AS `_rs`, 1 AS `hit` FROM `{tab_si}` AS `si` \
               INNER JOIN `{tab_sii}` AS `sii` ON `sii`.`parent` = `si`.`name` \
               LEFT JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code` \
               LEFT JOIN `{tab_day}` AS `ds` \
                 ON `ds`.`company` = `si`.`company` AND `ds`.`posting_date` = `si`.`posting_date` \
               WHERE `si`.`company` = {co_q} AND `si`.`docstatus` = 1 AND `si`.`is_opening` != 'Yes' \
                 AND `si`.`posting_date` BETWEEN {from_q} AND {to_q} \
                 AND (`ds`.`status` IS NULL OR `ds`.`status` != 'clean' OR `ds`.`built_generation` != `ds`.`dirty_generation` OR `ds`.`is_additive_safe` != 1) \
                 AND ( \
                     COALESCE(`sii`.`delivered_by_supplier`, 0) != 0 \
                     OR COALESCE(`sii`.`dn_detail`, '') != '' \
                     OR COALESCE(`sii`.`item_code`, '') = '' \
                     OR COALESCE(`sii`.`warehouse`, '') = '' \
                     OR COALESCE(`item`.`has_serial_no`, 0) != 0 \
                     OR COALESCE(`item`.`has_batch_no`, 0) != 0 \
                     OR COALESCE(`sii`.`serial_and_batch_bundle`, '') != '' \
                     OR COALESCE(`sii`.`serial_no`, '') != '' \
                     OR COALESCE(`sii`.`batch_no`, '') != '' \
                     OR (COALESCE(`item`.`is_stock_item`, 1) != 1 AND NOT EXISTS ( \
                         SELECT 1 FROM `tabPacked Item` AS `pi` \
                         WHERE `pi`.`parent` = `si`.`name` \
                           AND `pi`.`parenttype` = 'Sales Invoice' \
                           AND `pi`.`parent_item` = `sii`.`item_code` \
                           AND `pi`.`docstatus` = 1 \
                     )) \
                 ) LIMIT 1",
            tab_si = schema_catalog::TAB_SALES_INVOICE,
            tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM,
            tab_item = schema_catalog::TAB_ITEM,
            tab_day = schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE,
        );
        if !raw_fetch_all_pool(pool, &uncertified_sql).await?.is_empty() {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        }
    }

    Ok(Ok(()))
}

/// Entrypoint for `POST /api/method/khitmee_ops.api.profit_export.enqueue_export`.
pub async fn enqueue_export(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    auth: &AuthContext,
    req: &EnqueueExportRequest,
) -> EngineResult<EnqueueExportResponse> {
    let raw_map = normalize_filter_map(&req.filters)?;
    let normalized_map = canonical_filters(&raw_map);

    let filters = match parse_invoice_filters(&normalized_map, false)? {
        Ok(f) => f,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };

    let from_str = filters.from_date.format("%Y-%m-%d").to_string();
    let to_str = filters.to_date.format("%Y-%m-%d").to_string();

    let link_filters = collect_link_filters(&normalized_map);
    match authorize_profit_request(
        pool,
        auth,
        &filters.company,
        &from_str,
        &to_str,
        &link_filters,
        true,
    )
    .await?
    {
        ProfitAuthOutcome::Unrestricted => {}
        ProfitAuthOutcome::CompanyOnlySafe | ProfitAuthOutcome::Fallback(_) => {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
    }

    // Fail closed if the export window contains Set B invoices (linked returns, bundles, etc.).
    if let Err(reason) = check_clean_set_a_export_window(pool, &filters).await? {
        return Ok(EngineOutcome::fallback(reason));
    }

    let filters_json = canonical_filters_json(&normalized_map);
    let filters_hash = compute_filters_hash(&filters_json);
    let active_dedupe_key = format!("{}:{filters_hash}", auth.user);
    let permission_fingerprint =
        compute_unrestricted_permission_fingerprint(pool, auth, true).await?;

    let (now_dt, _today) = site_now(pool).await?;
    let mut conn = pool.acquire().await?;

    // Acquire MariaDB advisory lock matching `export_service.py::_lock_export_admission`.
    let acquired: Option<i64> = sqlx::query_scalar(
        "SELECT GET_LOCK(CONCAT(DATABASE(), ':khitmee-profit-export-admission'), 0)",
    )
    .fetch_one(&mut *conn)
    .await?;
    if acquired != Some(1) {
        return Err(EngineError::RateLimited {
            code: "busy".to_string(),
            message: "A profit export is being queued. Retry shortly.".to_string(),
            retry_after_seconds: 2,
        });
    }

    let admission_res = admit_export_under_lock(
        &mut conn,
        &auth.user,
        &filters_json,
        &filters_hash,
        &active_dedupe_key,
        &permission_fingerprint,
        now_dt,
    )
    .await;

    let _ = sqlx::query(
        "SELECT RELEASE_LOCK(CONCAT(DATABASE(), ':khitmee-profit-export-admission'))",
    )
    .execute(&mut *conn)
    .await;
    drop(conn);

    let (response, newly_queued_name) = match admission_res? {
        EngineOutcome::Handled(admission) => admission,
        EngineOutcome::Fallback(reason) => return Ok(EngineOutcome::Fallback(reason)),
    };

    if let Some(export_log_name) = newly_queued_name {
        register_local_export(&export_log_name);
        let job_pool = pool.clone();
        let job_config = config.clone();
        let job_site = auth.site.clone();
        let job_filters = filters.clone();
        tokio::spawn(async move {
            struct LocalExportGuard(String);
            impl Drop for LocalExportGuard {
                fn drop(&mut self) {
                    unregister_local_export(&self.0);
                }
            }
            let _guard = LocalExportGuard(export_log_name.clone());
            let res = run_streaming_csv_export_job(
                job_pool,
                job_config,
                job_site,
                export_log_name.clone(),
                job_filters,
            )
            .await;
            if let Err(err) = res {
                tracing::error!(
                    export_log_name = %export_log_name,
                    error = %err,
                    "streaming profit CSV export job failed"
                );
            }
        });
    }

    Ok(EngineOutcome::handled(response))
}

async fn admit_export_under_lock(
    conn: &mut MySqlConnection,
    user: &str,
    filters_json: &str,
    filters_hash: &str,
    active_dedupe_key: &str,
    permission_fingerprint: &str,
    now_dt: NaiveDateTime,
) -> EngineResult<(EnqueueExportResponse, Option<String>)> {
    sqlx::query("START TRANSACTION").execute(&mut *conn).await?;

    let outcome = async {
        let row = sqlx::query(&format!(
            "SELECT `name`, `status`, `expires_at`, `artifact_published`, \
                    `active_dedupe_key`, `permission_fingerprint`, `modified` \
             FROM `{}` \
             WHERE `active_dedupe_key` IS NOT NULL AND `status` IN ('Queued', 'Running') \
             ORDER BY (`active_dedupe_key` = ?) DESC \
             LIMIT 1 FOR UPDATE",
            schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
        ))
        .bind(active_dedupe_key)
        .fetch_optional(&mut *conn)
        .await?;

        if let Some(existing) = row {
            let name: String = existing.try_get("name")?;
            let status: String = existing.try_get("status")?;
            let modified: Option<NaiveDateTime> = existing.try_get("modified")?;

            if needs_oracle_export_recovery(&status, modified, now_dt, is_local_export_active(&name)) {
                return Ok(EngineOutcome::Fallback(FallbackReason::BackgroundQueueEnabled));
            }

            let existing_key: String = existing
                .try_get::<Option<String>, _>("active_dedupe_key")
                .ok()
                .flatten()
                .unwrap_or_default();
            if existing_key != active_dedupe_key {
                return Err(EngineError::RateLimited {
                    code: "busy".to_string(),
                    message:
                        "A profit export is already queued or running. Retry after it finishes."
                            .to_string(),
                    retry_after_seconds: 2,
                });
            }
            let existing_fp: String = existing
                .try_get::<Option<String>, _>("permission_fingerprint")
                .ok()
                .flatten()
                .unwrap_or_default();
            if existing_fp != permission_fingerprint {
                return Err(EngineError::Permission(
                    "Profit export permission fingerprint changed".to_string(),
                ));
            }
            let expires_at: Option<NaiveDateTime> = existing
                .try_get::<Option<NaiveDateTime>, _>("expires_at")
                .ok()
                .flatten();
            let resp = EnqueueExportResponse {
                export_log_name: name,
                status,
                deduplicated: true,
                expires_at: format_datetime_iso(expires_at.unwrap_or(now_dt)),
                artifact_published: i32::from(
                    existing.try_get::<i8, _>("artifact_published").unwrap_or(0),
                ),
            };
            return Ok(EngineOutcome::Handled((resp, None)));
        }

        // Insert new Queued export log row.
        let export_log_name = generate_frappe_hash_name();
        let export_uuid = generate_uuid_v4();
        let expires_at = now_dt + Duration::hours(24);

        sqlx::query(&format!(
            "INSERT INTO `{}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `requested_by`, `filters_json`, `filters_hash`, `source`, `status`, \
                `active_dedupe_key`, `export_uuid`, `permission_fingerprint`, \
                `artifact_published`, `exported_invoice_sha256`, `row_count`, `expires_at`, `error` \
             ) VALUES ( \
                ?, ?, ?, ?, ?, 0, 0, \
                ?, ?, ?, 'ui', 'Queued', \
                ?, ?, ?, \
                0, NULL, 0, ?, NULL \
             )",
            schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
        ))
        .bind(&export_log_name)
        .bind(now_dt)
        .bind(now_dt)
        .bind(user)
        .bind(user)
        .bind(user)
        .bind(filters_json)
        .bind(filters_hash)
        .bind(active_dedupe_key)
        .bind(&export_uuid)
        .bind(permission_fingerprint)
        .bind(expires_at)
        .execute(&mut *conn)
        .await?;

        let resp = EnqueueExportResponse {
            export_log_name: export_log_name.clone(),
            status: "Queued".to_string(),
            deduplicated: false,
            expires_at: format_datetime_iso(expires_at),
            artifact_published: 0,
        };
        Ok(EngineOutcome::Handled((resp, Some(export_log_name))))
    }
    .await;

    match &outcome {
        Ok(EngineOutcome::Handled(_)) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
        }
        Ok(EngineOutcome::Fallback(_)) => {
            sqlx::query("ROLLBACK").execute(&mut *conn).await?;
        }
        Err(_) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
        }
    }
    outcome
}

fn format_datetime_iso(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d %H:%M:%S%.f").to_string()
}

/// Entrypoint for `GET /api/method/khitmee_ops.api.profit_export.download_export`.
pub async fn prepare_export_download(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    auth: &AuthContext,
    export_log_name: &str,
) -> EngineResult<ExportDownloadMeta> {
    if auth.is_guest() || !auth.enabled {
        return Err(EngineError::Permission("Forbidden".into()));
    }

    let row = sqlx::query(&format!(
        "SELECT `name`, `requested_by`, `filters_json`, `status`, `export_uuid`, \
                `permission_fingerprint`, `artifact_published`, `expires_at` \
         FROM `{}` \
         WHERE `name` = ? LIMIT 1",
        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
    ))
    .bind(export_log_name)
    .fetch_optional(pool)
    .await?;

    let Some(doc) = row else {
        return Err(EngineError::NotFound("Not Found".into()));
    };

    let requested_by: String = doc
        .try_get::<Option<String>, _>("requested_by")
        .ok()
        .flatten()
        .unwrap_or_default();
    if auth.user != requested_by {
        return Err(EngineError::Permission("Forbidden".into()));
    }

    let filters_json: String = doc
        .try_get::<Option<String>, _>("filters_json")
        .ok()
        .flatten()
        .unwrap_or_else(|| "{}".to_string());
    let parsed_filters: Value = serde_json::from_str(&filters_json)
        .map_err(|_| EngineError::Permission("Forbidden".into()))?;
    let filter_map = normalize_filter_map(&parsed_filters)
        .map_err(|_| EngineError::Permission("Forbidden".into()))?;

    let company = filter_map
        .get("company")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let from_date = filter_map
        .get("from_date")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let to_date = filter_map
        .get("to_date")
        .and_then(Value::as_str)
        .unwrap_or_default();

    // Verify authorization & unrestricted scope; restricted downloads fail closed to Oracle
    // so the HMAC scope manifest is validated identically to `profit_export.py`.
    let link_filters = collect_link_filters(&filter_map);
    match authorize_profit_request(
        pool,
        auth,
        company,
        from_date,
        to_date,
        &link_filters,
        true,
    )
    .await
    {
        Ok(ProfitAuthOutcome::Unrestricted) => {}
        Ok(ProfitAuthOutcome::CompanyOnlySafe | ProfitAuthOutcome::Fallback(_)) => {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
        Err(_) => return Err(EngineError::Permission("Forbidden".into())),
    }

    let live_fp = compute_unrestricted_permission_fingerprint(pool, auth, true).await?;
    let stored_fp: String = doc
        .try_get::<Option<String>, _>("permission_fingerprint")
        .ok()
        .flatten()
        .unwrap_or_default();
    if live_fp != stored_fp {
        return Err(EngineError::Permission("Forbidden".into()));
    }

    let status: String = doc
        .try_get::<Option<String>, _>("status")
        .ok()
        .flatten()
        .unwrap_or_default();
    let expires_at: Option<NaiveDateTime> = doc
        .try_get::<Option<NaiveDateTime>, _>("expires_at")
        .ok()
        .flatten();
    let (now_dt, _) = site_now(pool).await?;
    if status == "Expired" || expires_at.is_none_or(|exp| now_dt >= exp) {
        return Err(EngineError::Gone("Gone".into()));
    }

    let artifact_published: i8 = doc.try_get("artifact_published").unwrap_or(0);
    if status != "Completed" || artifact_published != 1 {
        return Err(EngineError::Conflict {
            code: "not_ready".into(),
            message: "Conflict".into(),
        });
    }

    let export_uuid: String = doc
        .try_get::<Option<String>, _>("export_uuid")
        .ok()
        .flatten()
        .unwrap_or_default();
    let (_tmp_path, final_path) = resolve_export_paths(config, &auth.site, &export_uuid)?;

    if tokio::fs::metadata(&final_path).await.is_err() {
        return Err(EngineError::Conflict {
            code: "missing_artifact".into(),
            message: "Conflict".into(),
        });
    }

    let filename = format!(
        "fast-gross-profit-{}-to-{}.csv",
        safe_filename_part(Some(from_date).filter(|s| !s.is_empty())),
        safe_filename_part(Some(to_date).filter(|s| !s.is_empty())),
    );

    Ok(EngineOutcome::handled(ExportDownloadMeta {
        file_path: final_path.to_string_lossy().into_owned(),
        filename,
        content_type: "text/csv; charset=utf-8".to_string(),
    }))
}

/// Streaming background worker for one queued `Khitmee Profit Export Log` row.
///
/// Opens ONE `REPEATABLE READ` read-only snapshot, spawns a 30s heartbeat updater,
/// streams 500-invoice keyset batches straight into a 64 KiB `BufWriter`, atomically
/// publishes `{export_uuid}.csv`, and updates `tabKhitmee Profit Export Log`.
pub async fn run_streaming_csv_export_job(
    pool: Pool<MySql>,
    config: ProfitConfig,
    site: String,
    export_log_name: String,
    filters: InvoiceFilters,
) -> Result<u64, EngineError> {
    let started = Instant::now();

    // 1. Atomically claim `Queued` -> `Running`.
    let Some(export_uuid) = claim_export_job(&pool, &export_log_name).await? else {
        return Ok(0);
    };

    let (tmp_path, final_path) = resolve_export_paths(&config, &site, &export_uuid)?;
    if let Some(parent) = tmp_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| EngineError::Internal(format!("create export dir failed: {e}")))?;
    }

    let heartbeat_failed = Arc::new(AtomicBool::new(false));
    let heartbeat_stop = Arc::new(tokio::sync::Notify::new());
    let hb_handle = spawn_export_heartbeat(
        pool.clone(),
        export_log_name.clone(),
        Arc::clone(&heartbeat_failed),
        Arc::clone(&heartbeat_stop),
    );
    struct HeartbeatAndTmpGuard {
        stop: Arc<tokio::sync::Notify>,
        abort: tokio::task::AbortHandle,
        tmp_path: Option<PathBuf>,
    }
    impl Drop for HeartbeatAndTmpGuard {
        fn drop(&mut self) {
            self.stop.notify_one();
            self.abort.abort();
            if let Some(path) = self.tmp_path.take() {
                remove_file_quietly(&path);
            }
        }
    }
    let mut cleanup_guard = HeartbeatAndTmpGuard {
        stop: Arc::clone(&heartbeat_stop),
        abort: hb_handle.abort_handle(),
        tmp_path: Some(tmp_path.clone()),
    };

    let result = stream_export_to_tmp(
        &pool,
        &config,
        &site,
        &filters,
        &tmp_path,
        &heartbeat_failed,
    )
    .await;

    heartbeat_stop.notify_one();
    let _ = hb_handle.await;
    cleanup_guard.tmp_path = None;
    drop(cleanup_guard);

    match result {
        Ok(row_count) => {
            if heartbeat_failed.load(Ordering::SeqCst) {
                remove_file_quietly(&tmp_path);
                mark_export_failed(&pool, &export_log_name, "export heartbeat lost").await;
                return Err(EngineError::Internal("export heartbeat lost".into()));
            }
            match publish_completed_export(
                &pool,
                &export_log_name,
                &tmp_path,
                &final_path,
                row_count,
            )
            .await
            {
                Ok(true) => {
                    tracing::info!(
                        export_log_name = %export_log_name,
                        rows = row_count,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "streaming profit CSV export completed"
                    );
                    Ok(row_count)
                }
                Ok(false) => {
                    remove_file_quietly(&tmp_path);
                    remove_file_quietly(&final_path);
                    Ok(0)
                }
                Err(err) => {
                    remove_file_quietly(&tmp_path);
                    remove_file_quietly(&final_path);
                    mark_export_failed(&pool, &export_log_name, &err.to_string()).await;
                    Err(err)
                }
            }
        }
        Err(err) => {
            remove_file_quietly(&tmp_path);
            mark_export_failed(&pool, &export_log_name, &err.to_string()).await;
            Err(err)
        }
    }
}

async fn claim_export_job(
    pool: &Pool<MySql>,
    export_log_name: &str,
) -> Result<Option<String>, EngineError> {
    let (now_dt, _) = site_now(pool).await?;
    let mut tx = pool.begin().await?;
    let row = sqlx::query(&format!(
        "SELECT `status`, `expires_at`, `export_uuid` \
         FROM `{}` WHERE `name` = ? FOR UPDATE",
        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
    ))
    .bind(export_log_name)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(state) = row else {
        tx.rollback().await?;
        return Ok(None);
    };
    let status: String = state
        .try_get::<Option<String>, _>("status")
        .ok()
        .flatten()
        .unwrap_or_default();
    let expires_at: Option<NaiveDateTime> = state
        .try_get::<Option<NaiveDateTime>, _>("expires_at")
        .ok()
        .flatten();
    if status != "Queued" || expires_at.is_none_or(|exp| exp <= now_dt) {
        tx.rollback().await?;
        return Ok(None);
    }
    let export_uuid: String = state
        .try_get::<Option<String>, _>("export_uuid")
        .ok()
        .flatten()
        .unwrap_or_default();

    sqlx::query(&format!(
        "UPDATE `{}` SET `status` = 'Running', `error` = NULL, `modified` = ? WHERE `name` = ?",
        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
    ))
    .bind(now_dt)
    .bind(export_log_name)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(export_uuid))
}

fn spawn_export_heartbeat(
    pool: Pool<MySql>,
    export_log_name: String,
    failed: Arc<AtomicBool>,
    stop: Arc<tokio::sync::Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_ok = Instant::now();
        let interval = StdDuration::from_secs(EXPORT_HEARTBEAT_INTERVAL_SECONDS);
        let failure_limit = StdDuration::from_secs(EXPORT_HEARTBEAT_FAILURE_SECONDS);

        loop {
            // Wait first (claim_export_job just stamped `modified`!) or exit immediately on stop!
            tokio::select! {
                _ = stop.notified() => return,
                _ = tokio::time::sleep(interval) => {}
            }

            match site_now(&pool).await {
                Ok((now_dt, _)) => {
                    let res = sqlx::query(&format!(
                        "UPDATE `{}` SET `modified` = ? WHERE `name` = ? AND `status` = 'Running'",
                        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
                    ))
                    .bind(now_dt)
                    .bind(&export_log_name)
                    .execute(&pool)
                    .await;

                    match res {
                        Ok(done) if done.rows_affected() == 1 => {
                            last_ok = Instant::now();
                        }
                        Ok(_) => {
                            // Ownership lost (status no longer Running).
                            failed.store(true, Ordering::SeqCst);
                            return;
                        }
                        Err(err) => {
                            tracing::warn!(
                                export_log_name = %export_log_name,
                                error = %err,
                                "export heartbeat update failed"
                            );
                            if last_ok.elapsed() > failure_limit {
                                failed.store(true, Ordering::SeqCst);
                                return;
                            }
                        }
                    }
                }
                Err(_) => {
                    if last_ok.elapsed() > failure_limit {
                        failed.store(true, Ordering::SeqCst);
                        return;
                    }
                }
            }
        }
    })
}

/// Stream a full invoice-detail CSV export into `tmp_path` inside one `REPEATABLE READ`
/// snapshot. Exposed for **trusted offline verification only**: the caller must authorize
/// the export itself and must reserve a fresh output path. Production job calls are unchanged.
pub async fn stream_export_to_tmp(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    site: &str,
    filters: &InvoiceFilters,
    tmp_path: &Path,
    heartbeat_failed: &AtomicBool,
) -> Result<u64, EngineError> {
    let flags: SiteProfitFlags = load_site_profit_flags(pool).await?;
    let company_currency = sqlx::query_scalar::<_, Option<String>>(&format!(
        "SELECT `default_currency` FROM `{}` WHERE `name` = ? LIMIT 1",
        schema_catalog::TAB_COMPANY
    ))
    .bind(&filters.company)
    .fetch_optional(pool)
    .await?
    .flatten()
    .filter(|s| !s.is_empty());
    let currency = company_currency.or_else(|| filters.currency.clone());

    let mut conn = pool.acquire().await?;
    raw_execute_conn(
        &mut conn,
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; \
         START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
    )
    .await?;

    let stream_res = stream_export_batches_in_snapshot(
        &mut conn,
        config,
        site,
        filters,
        &flags,
        currency.as_deref(),
        tmp_path,
        heartbeat_failed,
    )
    .await;

    let _ = raw_execute_conn(&mut conn, "ROLLBACK").await;
    stream_res
}

#[allow(clippy::too_many_arguments)]
async fn stream_export_batches_in_snapshot(
    conn: &mut MySqlConnection,
    config: &ProfitConfig,
    site: &str,
    filters: &InvoiceFilters,
    flags: &SiteProfitFlags,
    currency: Option<&str>,
    tmp_path: &Path,
    heartbeat_failed: &AtomicBool,
) -> Result<u64, EngineError> {
    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);

    let wh_stmt = match filters.warehouse.as_deref() {
        Some(wh) => {
            let wh_q = sql_quote(wh);
            format!(
                "SELECT 8 AS `_rs`, `child`.`name` \
                 FROM `{tab}` AS `parent` \
                 INNER JOIN `{tab}` AS `child` \
                   ON `child`.`lft` >= `parent`.`lft` AND `child`.`rgt` <= `parent`.`rgt` \
                 WHERE `parent`.`name` = {wh_q} \
                 ORDER BY `child`.`name` ASC; ",
                tab = schema_catalog::TAB_WAREHOUSE
            )
        }
        None => String::new(),
    };

    // Single batched metadata + ADR-0001 clean-day proof inside the REPEATABLE READ snapshot!
    let meta_sql = format!(
        "SELECT 1 AS `_rs`, `doctype`, `field`, `value` FROM `{tab_singles}` \
           WHERE (`doctype` = 'Buying Settings' AND `field` = 'supp_master_name') \
              OR (`doctype` = 'Selling Settings' AND `field` = 'cust_master_name') \
              OR (`doctype` = 'System Settings' AND `field` = 'time_zone'); \
         SELECT 2 AS `_rs`, CAST(COUNT(*) AS SIGNED) AS `cnt`, \
                CAST(MAX(`modified`) AS CHAR(32)) AS `max_mod`, \
                CAST(UTC_TIMESTAMP(6) AS DATETIME(6)) AS `utc_now`, \
                CAST(NOW(6) AS DATETIME(6)) AS `db_now` \
           FROM `{tab_item}`; \
         SELECT 3 AS `_rs`, \
                (SELECT MIN(`posting_date`) FROM `{tab_riv}` \
                 WHERE `company` = {co_q} AND `docstatus` = 1 \
                   AND `status` IN ('Queued', 'In Progress', 'Failed') \
                   AND `posting_date` <= {to_q}) AS `min_blocking`, \
                (SELECT MIN(COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`)) \
                 FROM `{tab_dirty}` \
                 WHERE `company` = {co_q} AND `processed` = 0 \
                   AND COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`) <= {to_q}) AS `min_dirty_eff`; \
         SELECT 4 AS `_rs`, `posting_date`, `status`, `dirty_generation`, `built_generation`, \
                `calc_version`, `currency_precision`, `float_precision`, `rounding_method`, \
                `is_additive_safe`, `repost_completed_count`, `repost_watermark`, `repost_set_digest` \
           FROM `{tab_day}` \
           WHERE `company` = {co_q} AND `posting_date` BETWEEN {from_q} AND {to_q} \
           ORDER BY `posting_date` ASC; \
         SELECT 5 AS `_rs`, `posting_date`, `modified`, \
                CRC32(CONCAT(`name`, '|', UNIX_TIMESTAMP(`modified`))) AS `entry_crc` \
           FROM `{tab_riv}` \
           WHERE `company` = {co_q} AND `docstatus` = 1 AND `status` = 'Completed' \
             AND `posting_date` <= {to_q} \
           ORDER BY `posting_date` ASC; \
         SELECT 6 AS `_rs`, `ret`.`posting_date` AS `ret_date`, `orig`.`posting_date` AS `orig_date` \
           FROM `{tab_si}` AS `ret` \
           LEFT JOIN `{tab_si}` AS `orig` ON `orig`.`name` = `ret`.`return_against` \
           WHERE `ret`.`company` = {co_q} AND `ret`.`docstatus` = 1 AND `ret`.`is_opening` != 'Yes' \
             AND `ret`.`is_return` = 1 AND `ret`.`return_against` IS NOT NULL AND `ret`.`return_against` != '' \
             AND `ret`.`posting_date` BETWEEN {from_q} AND {to_q}; \
         {wh_stmt}\
         SELECT 9 AS `_rs`, 1 AS `done`",
        tab_singles = schema_catalog::TAB_SINGLES,
        tab_item = schema_catalog::TAB_ITEM,
        tab_riv = schema_catalog::TAB_REPOST_ITEM_VALUATION,
        tab_dirty = schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE,
        tab_day = schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE,
        tab_si = schema_catalog::TAB_SALES_INVOICE,
    );

    let meta_rows = raw_fetch_all_conn(conn, &meta_sql).await?;
    let mut supp_master_name = String::new();
    let mut cust_master_name = String::new();
    let mut tz_name: Option<String> = None;
    let mut item_catalog_count: i64 = 0;
    let mut item_catalog_max_modified: Option<String> = None;
    let mut utc_now: Option<NaiveDateTime> = None;
    let mut db_now: Option<NaiveDateTime> = None;
    let mut min_blocking: Option<NaiveDate> = None;
    let mut min_dirty_eff: Option<NaiveDate> = None;
    let mut day_states: HashMap<NaiveDate, DayStateRecord> = HashMap::new();
    let mut completed_reposts: Vec<(NaiveDate, Option<NaiveDateTime>, u64)> = Vec::new();
    let mut linked_return_days: HashSet<NaiveDate> = HashSet::new();
    let mut has_any_linked_returns = false;
    let mut wh_scope_rows: Vec<String> = Vec::new();

    for row in meta_rows {
        match row_rs_tag(&row) {
            1 => {
                let dt: String = row.try_get("doctype").unwrap_or_default();
                let val: Option<String> = row.try_get("value").ok().flatten();
                if dt == "Buying Settings" {
                    supp_master_name = val.unwrap_or_default();
                } else if dt == "Selling Settings" {
                    cust_master_name = val.unwrap_or_default();
                } else if dt == "System Settings" {
                    tz_name = val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                }
            }
            2 => {
                item_catalog_count = row_i64(&row, "cnt");
                item_catalog_max_modified = row
                    .try_get::<Option<String>, _>("max_mod")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty());
                utc_now = row.try_get::<Option<NaiveDateTime>, _>("utc_now").ok().flatten();
                db_now = row.try_get::<Option<NaiveDateTime>, _>("db_now").ok().flatten();
            }
            3 => {
                min_blocking = row.try_get::<Option<NaiveDate>, _>("min_blocking").ok().flatten();
                min_dirty_eff = row.try_get::<Option<NaiveDate>, _>("min_dirty_eff").ok().flatten();
            }
            4 => {
                let posting_date: NaiveDate = row.try_get("posting_date")?;
                day_states.insert(
                    posting_date,
                    DayStateRecord {
                        posting_date,
                        status: row.try_get::<String, _>("status").unwrap_or_default(),
                        dirty_generation: row.try_get::<Option<i64>, _>("dirty_generation")?.unwrap_or(0),
                        built_generation: row.try_get::<Option<i64>, _>("built_generation")?.unwrap_or(0),
                        calc_version: row_i64(&row, "calc_version") as i32,
                        currency_precision: row_i64(&row, "currency_precision") as i32,
                        float_precision: row_i64(&row, "float_precision") as i32,
                        rounding_method: row
                            .try_get::<Option<String>, _>("rounding_method")
                            .ok()
                            .flatten()
                            .unwrap_or_default(),
                        is_additive_safe: row_i64(&row, "is_additive_safe") != 0,
                        repost_completed_count: row_i64(&row, "repost_completed_count") as i32,
                        repost_watermark: row
                            .try_get::<Option<NaiveDateTime>, _>("repost_watermark")
                            .ok()
                            .flatten(),
                        repost_set_digest: row_u64(&row, "repost_set_digest"),
                    },
                );
            }
            5 => {
                let row_date: NaiveDate = row.try_get("posting_date")?;
                let modified = row
                    .try_get::<Option<NaiveDateTime>, _>("modified")
                    .ok()
                    .flatten();
                let entry_crc = row_u64(&row, "entry_crc");
                completed_reposts.push((row_date, modified, entry_crc));
            }
            6 => {
                has_any_linked_returns = true;
                if let Ok(Some(rd)) = row.try_get::<Option<NaiveDate>, _>("ret_date") {
                    linked_return_days.insert(rd);
                }
                if let Ok(Some(od)) = row.try_get::<Option<NaiveDate>, _>("orig_date") {
                    linked_return_days.insert(od);
                }
            }
            8 => {
                if let Ok(name) = row.try_get::<String, _>("name")
                    && !name.is_empty()
                {
                    wh_scope_rows.push(name);
                }
            }
            _ => {}
        }
    }

    let hide_customer_name =
        supp_master_name == "Supplier Name" && cust_master_name == "Customer Name";
    let warehouse_scope = filters.warehouse.as_ref().map(|wh| {
        if wh_scope_rows.is_empty() {
            vec![wh.clone()]
        } else {
            wh_scope_rows
        }
    });
    let site_today = match (utc_now, db_now) {
        (Some(u), Some(d)) => match resolve_site_now_fast(tz_name.as_deref(), u, d) {
            Some((_, td)) => td,
            None => {
                if let Some(ref tz) = tz_name
                    && let Ok(Some(row)) = sqlx::query(
                        "SELECT CAST(CONVERT_TZ(UTC_TIMESTAMP(6), '+00:00', ?) AS DATETIME(6)) AS `local_now`",
                    )
                    .bind(tz)
                    .fetch_optional(&mut *conn)
                    .await
                    && let Ok(Some(dt)) = row.try_get::<Option<NaiveDateTime>, _>("local_now")
                {
                    dt.date()
                } else {
                    // Unresolved configured timezone: never certify segment bytes against a
                    // guessed site date.
                    return Err(EngineError::Internal(
                        "cannot certify export site date".into(),
                    ));
                }
            }
        },
        _ => {
            return Err(EngineError::Internal(
                "cannot certify export site date".into(),
            ));
        }
    };
    let repost_sigs =
        build_cumulative_repost_signatures(&completed_reposts, filters.from_date, filters.to_date);
    let expected_rounding = flags.rounding_method.as_erpnext_str();

    // Unfiltered company-wide exports are eligible for the Zero-Drift Clean-Day `lz4_flex` Segment Store!
    let can_use_segments = filters.warehouse.is_none()
        && filters.customer.is_none()
        && filters.sales_invoice.is_none()
        && filters.item_code.is_none()
        && filters.brand.is_none();
    let segment_dir = resolve_segment_dir(config, site);

    let file = open_private_tmp_file(tmp_path)?;
    let mut writer = BufWriter::with_capacity(CSV_BUF_WRITER_CAPACITY, file);

    // Header row (not counted in `row_count`, matching `export_service.py::_write_invoice_csv`).
    let headers = invoice_csv_headers(hide_customer_name);
    write_csv_record(&mut writer, &headers)
        .map_err(|e| EngineError::Internal(format!("CSV header write failed: {e}")))?;

    let mut total_base_amount = 0.0_f64;
    let mut total_buying_amount = 0.0_f64;
    let mut has_any_child = false;
    let mut row_count: u64 = 0;

    // Single reusable scratch buffers (< 2 MiB peak across a 1.35M-row year!).
    let mut day_csv_buf: Vec<u8> = Vec::with_capacity(512 * 1024);
    let mut float_scratch = String::with_capacity(32);

    let mut segment_hits: u64 = 0;
    let mut segment_misses: u64 = 0;
    let mut live_days: u64 = 0;
    let mut days_processed: u64 = 0;

    // Stream Phase 1 day-by-day descending.
    let mut day: NaiveDate = filters.to_date;
    while day >= filters.from_date {
        if heartbeat_failed.load(Ordering::SeqCst) {
            return Err(EngineError::Internal("export heartbeat lost".into()));
        }

        // Determine if `day` is provably clean & segment-cacheable under ADR-0001!
        let clean_segment_stamp: Option<SegmentStamp> = if can_use_segments
            && day < site_today
            && min_blocking.is_none_or(|b| day < b)
            && min_dirty_eff.is_none_or(|d| day < d)
            && !linked_return_days.contains(&day)
        {
            day_states.get(&day).and_then(|st| {
                let current_sig = repost_sigs.get(&day).cloned().unwrap_or_default();
                let stored_sig = RepostSignature {
                    completed_count: st.repost_completed_count,
                    watermark: st.repost_watermark,
                    set_digest: st.repost_set_digest,
                };
                let is_clean = st.status == "clean"
                    && st.built_generation == st.dirty_generation
                    && st.calc_version == flags.calc_version
                    && st.currency_precision == flags.currency_precision
                    && st.float_precision == flags.float_precision
                    && st.rounding_method == expected_rounding
                    && st.is_additive_safe
                    && stored_sig == current_sig;
                if is_clean {
                    Some(SegmentStamp::build(
                        &filters.company,
                        day,
                        filters.include_returned_invoices,
                        st.dirty_generation,
                        &current_sig,
                        flags,
                        hide_customer_name,
                        currency,
                        item_catalog_count,
                        item_catalog_max_modified.as_deref(),
                    ))
                } else {
                    None
                }
            })
        } else {
            None
        };

        if let Some(ref stamp) = clean_segment_stamp {
            // 1. Fast path: verified `lz4_flex` clean-day segment HIT (>2 GB/s, 0 DB row scans)!
            if let Some(totals) = try_read_verified_segment(&segment_dir, stamp, day, &mut day_csv_buf)
            {
                if !day_csv_buf.is_empty() {
                    writer
                        .write_all(&day_csv_buf)
                        .map_err(|e| EngineError::Internal(format!("CSV segment write failed: {e}")))?;
                }
                row_count += totals.row_count;
                has_any_child |= totals.has_any_child;
                // Ordered float fold identical to the cold row loop: per child row in stored
                // order, never the pre-summed day subtotal.
                for [base, buying] in &totals.child_amounts {
                    total_base_amount += base;
                    total_buying_amount += buying;
                }
                segment_hits += 1;
                days_processed += 1;
                if days_processed.is_multiple_of(EXPORT_SYNC_INTERVAL_DAYS) {
                    writer
                        .flush()
                        .map_err(|e| EngineError::Internal(format!("CSV flush failed: {e}")))?;
                    let _ = writer.get_ref().sync_data();
                }
                if day_csv_buf.capacity() > 4 * 1024 * 1024 {
                    day_csv_buf.shrink_to(1024 * 1024);
                }
                day -= Duration::days(1);
                continue;
            }

            // 2. Segment MISS on a certified clean day: fetch ALL invoice names for `day` in 1 query
            //    and chunk in Rust (`chunks(EXPORT_INVOICE_BATCH_SIZE)` = 400) into `day_csv_buf`,
            //    write straight to output CSV, and atomically persist the `lz4_flex` segment!
            day_csv_buf.clear();
            let mut day_row_count: u64 = 0;
            let mut day_has_child = false;
            let mut day_base = 0.0_f64;
            let mut day_buying = 0.0_f64;
            let mut day_qty = 0.0_f64;
            let mut day_amounts: Vec<[f64; 2]> = Vec::new();

            let day_names = fetch_all_day_invoice_names(conn, filters, None, day).await?;
            for chunk in day_names.chunks(EXPORT_INVOICE_BATCH_SIZE) {
                if heartbeat_failed.load(Ordering::SeqCst) {
                    return Err(EngineError::Internal("export heartbeat lost".into()));
                }

                let rendered = match render_invoice_batch(
                    conn,
                    filters,
                    None,
                    chunk,
                    flags,
                    currency,
                    LinkedReturnMode::SkipCertifiedClean,
                    InvoiceOutput::ExportCsv,
                )
                .await?
                {
                    Ok(rows) => rows,
                    Err(reason) => {
                        return Err(EngineError::Internal(format!(
                            "Set B invoice encountered during clean-day export ({})",
                            reason.code()
                        )));
                    }
                };

                for row in &rendered {
                    if row.indent == Some(1.0) {
                        day_has_child = true;
                        day_qty += row.qty.unwrap_or(0.0);
                        day_base += row.selling_amount;
                        day_buying += row.buying_amount;
                        day_amounts.push([row.selling_amount, row.buying_amount]);
                        // Ordered float fold matching Python's strict row-order summation:
                        // grand totals accumulate per child row IN ROW ORDER, never per-day.
                        total_base_amount += row.selling_amount;
                        total_buying_amount += row.buying_amount;
                    }
                    write_invoice_row_csv_direct(
                        &mut day_csv_buf,
                        row,
                        hide_customer_name,
                        &mut float_scratch,
                    )
                    .map_err(|e| EngineError::Internal(format!("CSV format failed: {e}")))?;
                    day_row_count += 1;
                }
            }

            if !day_csv_buf.is_empty() {
                writer
                    .write_all(&day_csv_buf)
                    .map_err(|e| EngineError::Internal(format!("CSV day write failed: {e}")))?;
            }
            writer
                .flush()
                .map_err(|e| EngineError::Internal(format!("CSV flush failed: {e}")))?;

            let seg_totals = SegmentTotals::from_accumulators(
                day_row_count,
                day_has_child,
                day_base,
                day_buying,
                Decimal::from_f64(day_qty).unwrap_or(Decimal::ZERO),
                Decimal::from_f64(day_base).unwrap_or(Decimal::ZERO),
                Decimal::from_f64(day_buying).unwrap_or(Decimal::ZERO),
                day_csv_buf.len() as u64,
                std::mem::take(&mut day_amounts),
            );
            if let Err(err) = write_segment_atomic(&segment_dir, stamp, &seg_totals, day, &day_csv_buf)
            {
                tracing::warn!(
                    posting_date = %day,
                    error = %err,
                    "failed to persist clean-day profit segment (export still succeeded)"
                );
            }

            row_count += day_row_count;
            has_any_child |= day_has_child;
            segment_misses += 1;
            days_processed += 1;
            if days_processed.is_multiple_of(EXPORT_SYNC_INTERVAL_DAYS) {
                let _ = writer.get_ref().sync_data();
            }
            if day_csv_buf.capacity() > 4 * 1024 * 1024 {
                day_csv_buf.shrink_to(1024 * 1024);
            }
        } else {
            // 3. Live non-cached day (linked-return day, dirty day, today, or filtered export):
            //    stream directly from MariaDB into `writer` (NEVER cached in segment store!).
            let lr_mode = if linked_return_days.contains(&day) {
                LinkedReturnMode::Fold
            } else {
                LinkedReturnMode::SkipCertifiedClean
            };
            let day_names =
                fetch_all_day_invoice_names(conn, filters, warehouse_scope.as_deref(), day)
                    .await?;
            for chunk in day_names.chunks(EXPORT_INVOICE_BATCH_SIZE) {
                if heartbeat_failed.load(Ordering::SeqCst) {
                    return Err(EngineError::Internal("export heartbeat lost".into()));
                }

                let rendered = match render_invoice_batch(
                    conn,
                    filters,
                    warehouse_scope.as_deref(),
                    chunk,
                    flags,
                    currency,
                    lr_mode,
                    InvoiceOutput::ExportCsv,
                )
                .await?
                {
                    Ok(rows) => rows,
                    Err(reason) => {
                        return Err(EngineError::Internal(format!(
                            "Set B invoice encountered during live export ({})",
                            reason.code()
                        )));
                    }
                };

                for row in &rendered {
                    if row.indent == Some(1.0) {
                        has_any_child = true;
                        total_base_amount += row.selling_amount;
                        total_buying_amount += row.buying_amount;
                    }
                    write_invoice_row_csv_direct(
                        &mut writer,
                        row,
                        hide_customer_name,
                        &mut float_scratch,
                    )
                    .map_err(|e| EngineError::Internal(format!("CSV row write failed: {e}")))?;
                    row_count += 1;
                }
                writer
                    .flush()
                    .map_err(|e| EngineError::Internal(format!("CSV flush failed: {e}")))?;
            }
            live_days += 1;
            days_processed += 1;
            if days_processed.is_multiple_of(EXPORT_SYNC_INTERVAL_DAYS) {
                let _ = writer.get_ref().sync_data();
            }
        }

        day -= Duration::days(1);
    }

    // Phase 0: Stream any unabsorbed linked returns (whose original invoice fell outside the window).
    if has_any_linked_returns {
        let phase0_names =
            fetch_unabsorbed_phase0_linked_returns(conn, filters, warehouse_scope.as_deref())
                .await?;
        for chunk in phase0_names.chunks(EXPORT_INVOICE_BATCH_SIZE) {
            let rendered = match render_invoice_batch(
                conn,
                filters,
                warehouse_scope.as_deref(),
                chunk,
                flags,
                currency,
                LinkedReturnMode::SkipCertifiedClean,
                InvoiceOutput::ExportCsv,
            )
            .await?
            {
                Ok(rows) => rows,
                Err(reason) => {
                    return Err(EngineError::Internal(format!(
                        "Set B invoice encountered during phase-0 export ({})",
                        reason.code()
                    )));
                }
            };
            for row in &rendered {
                if row.indent == Some(1.0) {
                    has_any_child = true;
                    total_base_amount += row.selling_amount;
                    total_buying_amount += row.buying_amount;
                }
                write_invoice_row_csv_direct(
                    &mut writer,
                    row,
                    hide_customer_name,
                    &mut float_scratch,
                )
                .map_err(|e| EngineError::Internal(format!("CSV phase0 write failed: {e}")))?;
                row_count += 1;
            }
        }
    }

    // Write final Total row (`row_count + 1`, matching `export_service.py:1166`).
    let total = build_invoice_total_row(
        total_base_amount,
        total_buying_amount,
        has_any_child,
        currency,
        flags.currency_precision,
        flags.rounding_method,
    );
    write_invoice_row_csv_direct(&mut writer, &total, hide_customer_name, &mut float_scratch)
        .map_err(|e| EngineError::Internal(format!("CSV total write failed: {e}")))?;
    writer
        .flush()
        .map_err(|e| EngineError::Internal(format!("CSV final flush failed: {e}")))?;
    row_count += 1;

    tracing::info!(
        segment_hits,
        segment_misses,
        live_days,
        rows = row_count,
        "streaming profit CSV snapshot completed"
    );

    Ok(row_count)
}

fn open_private_tmp_file(path: &Path) -> Result<File, EngineError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .map_err(|e| EngineError::Internal(format!("open export tmp file failed: {e}")))
}

async fn publish_completed_export(
    pool: &Pool<MySql>,
    export_log_name: &str,
    tmp_path: &Path,
    final_path: &Path,
    row_count: u64,
) -> Result<bool, EngineError> {
    let (now_dt, _) = site_now(pool).await?;
    let mut tx = pool.begin().await?;

    let status: Option<String> = sqlx::query_scalar(&format!(
        "SELECT `status` FROM `{}` WHERE `name` = ? FOR UPDATE",
        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
    ))
    .bind(export_log_name)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();

    if status.as_deref() != Some("Running") {
        tx.rollback().await?;
        return Ok(false);
    }

    // Atomic rename into final path BEFORE committing `artifact_published = 1`.
    tokio::fs::rename(tmp_path, final_path)
        .await
        .map_err(|e| EngineError::Internal(format!("atomic export rename failed: {e}")))?;

    let done = sqlx::query(&format!(
        "UPDATE `{}` \
         SET `artifact_published` = 1, \
             `exported_invoice_sha256` = NULL, \
             `active_dedupe_key` = NULL, \
             `row_count` = ?, \
             `status` = 'Completed', \
             `error` = NULL, \
             `modified` = ? \
         WHERE `name` = ? AND `status` = 'Running'",
        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
    ))
    .bind(row_count as i32)
    .bind(now_dt)
    .bind(export_log_name)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(done.rows_affected() == 1)
}

async fn mark_export_failed(pool: &Pool<MySql>, export_log_name: &str, error_msg: &str) {
    let truncated: String = error_msg.chars().take(1000).collect();
    if let Ok((now_dt, _)) = site_now(pool).await {
        let _ = sqlx::query(&format!(
            "UPDATE `{}` \
             SET `status` = 'Failed', `active_dedupe_key` = NULL, `error` = ?, `modified` = ? \
             WHERE `name` = ? AND `status` IN ('Queued', 'Running')",
            schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
        ))
        .bind(&truncated)
        .bind(now_dt)
        .bind(export_log_name)
        .execute(pool)
        .await;
    }
}

pub fn remove_file_quietly(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[test]
    fn export_csv_bytes_do_not_depend_on_report_tree_keys() {
        let row = InvoiceRenderedRow {
            is_total: false,
            indent: Some(1.0),
            parent_invoice: Some("ACC-SINV-2026-00001".to_string()),
            sales_invoice: "KM-ITEM-1".to_string(),
            customer: Some("CUST-1".to_string()),
            customer_group: Some("Retail".to_string()),
            customer_name: Some("Customer One".to_string()),
            posting_date: Some("2026-11-25".to_string()),
            item_code: Some("KM-ITEM-1".to_string()),
            item_name: Some("Tea".to_string()),
            item_group: Some("Beverages".to_string()),
            brand: Some("Brand X".to_string()),
            description: Some("Loose leaf".to_string()),
            warehouse: Some("Shop 1 - KMD".to_string()),
            qty: Some(2.0),
            avg_selling_rate: Some(6250.0),
            valuation_rate: Some(4000.25),
            selling_amount: 12500.0,
            buying_amount: 8000.5,
            gross_profit: 4499.5,
            gross_profit_percent: 35.996,
            project: Some("PRJ-1".to_string()),
            currency: Some("MMK".to_string()),
            empty_total: false,
        };
        let export_only_row = InvoiceRenderedRow {
            parent_invoice: None,
            item_code: None,
            ..row.clone()
        };
        let mut with_tree_keys = Vec::new();
        let mut without_tree_keys = Vec::new();
        let mut scratch = String::new();
        write_invoice_row_csv_direct(&mut with_tree_keys, &row, false, &mut scratch).unwrap();
        write_invoice_row_csv_direct(
            &mut without_tree_keys,
            &export_only_row,
            false,
            &mut scratch,
        )
        .unwrap();
        assert_eq!(with_tree_keys, without_tree_keys);
    }

    #[tokio::test]
    #[ignore = "requires isolated MariaDB"]
    async fn oracle_queue_handoff_preserves_active_export() {
        let url = std::env::var("KHITMEE_EXPORT_TEST_DATABASE_URL").expect("disposable MariaDB URL");
        let mut conn = MySqlConnection::connect(&url).await.expect("disposable MariaDB connect");
        sqlx::query(&format!(
            "CREATE TEMPORARY TABLE `{}` (\
                name VARCHAR(140) PRIMARY KEY,\
                status VARCHAR(30),\
                expires_at DATETIME,\
                artifact_published TINYINT,\
                active_dedupe_key VARCHAR(140),\
                permission_fingerprint VARCHAR(140),\
                modified DATETIME,\
                export_uuid VARCHAR(140),\
                error TEXT\
            )",
            schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
        ))
        .execute(&mut conn)
        .await
        .expect("create temporary export log table");
        sqlx::query(&format!(
            "INSERT INTO `{}` (\
                name, status, expires_at, artifact_published, active_dedupe_key,\
                permission_fingerprint, modified, export_uuid, error\
             ) VALUES (\
                'oracle-job', 'Queued', NULL, 0, 'other-key',\
                'original', '2026-11-26 11:58:00', 'rq-job', NULL\
             )",
            schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
        ))
        .execute(&mut conn)
        .await
        .expect("seed oracle-owned queued row");

        let now = NaiveDateTime::parse_from_str("2026-11-26 12:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
        let res = admit_export_under_lock(
            &mut conn,
            "tester",
            "{}",
            "newhash",
            "tester:newhash",
            "fp",
            now,
        )
        .await;
        assert!(
            matches!(res, Ok(EngineOutcome::Fallback(FallbackReason::BackgroundQueueEnabled))),
            "stale oracle-owned Queued row must hand off without writes: {res:?}"
        );

        let row = sqlx::query(&format!(
            "SELECT `status`, `active_dedupe_key`, `permission_fingerprint`, `error` FROM `{}` WHERE `name` = 'oracle-job'",
            schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
        ))
        .fetch_one(&mut conn)
        .await
        .expect("read back oracle row");
        assert_eq!(row.try_get::<String, _>("status").unwrap(), "Queued");
        assert_eq!(row.try_get::<String, _>("active_dedupe_key").unwrap(), "other-key");
        assert_eq!(row.try_get::<String, _>("permission_fingerprint").unwrap(), "original");
        assert_eq!(row.try_get::<Option<String>, _>("error").unwrap(), None);

        let in_tx: u64 = sqlx::query_scalar("SELECT @@in_transaction")
            .fetch_one(&mut conn)
            .await
            .expect("transaction state");
        assert_eq!(in_tx, 0, "fallback admission must roll back, never hold the row lock");
    }

    #[test]
    fn write_csv_float_field_matches_format_python_float_scientific_notation() {
        let mut scratch = String::new();
        for value in [0.0, -0.0, 40.0, 76.18, 1e-5, -1e-5, 1e16, f64::NAN] {
            let mut out = Vec::new();
            write_csv_float_field(&mut out, value, &mut scratch).unwrap();
            let rendered = String::from_utf8(out).unwrap();
            assert_eq!(rendered, format_python_float(value), "value={value:?}");
        }
        let mut out = Vec::new();
        write_csv_float_field(&mut out, 1e-5, &mut scratch).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "1e-05");
    }
}
