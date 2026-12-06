//! Streaming `<10 MiB` RAM Full-Year CSV Export Engine (`enqueue_export` & `prepare_export_download`)
//! with byte-for-byte parity to `apps/khitmee_ops/khitmee_ops/api/profit_export.py` and
//! `apps/khitmee_ops/khitmee_ops/profit_summary/export_service.py`.

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, schema_catalog,
    wire::{EnqueueExportRequest, EnqueueExportResponse, ExportDownloadMeta},
};
use rand::Rng;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{MySql, MySqlConnection, Pool, Row};

use crate::ProfitConfig;
use crate::authz::{
    ProfitAuthOutcome, authorize_profit_request, collect_link_filters,
    compute_unrestricted_permission_fingerprint,
};
use crate::invoice_detail::{
    InvoiceFilters, InvoiceRenderedRow, build_invoice_total_row, fetch_day_invoice_names_keyset,
    load_hide_customer_name_setting, parse_invoice_filters, render_clean_invoice_batch,
};
use crate::rounding::{SiteProfitFlags, format_python_float, load_site_profit_flags, site_now};
use crate::summary::{expand_warehouse_scope, normalize_filter_map};

pub const EXPORT_DIRECTORY: &str = "khitmee_profit_exports";
pub const EXPORT_TIMEOUT_SECONDS: i64 = 3600;
pub const EXPORT_RECOVERY_GRACE_SECONDS: i64 = 60;
pub const EXPORT_HEARTBEAT_INTERVAL_SECONDS: u64 = 30;
pub const EXPORT_HEARTBEAT_FAILURE_SECONDS: u64 = 90;
pub const EXPORT_HEARTBEAT_STALE_SECONDS: i64 =
    EXPORT_TIMEOUT_SECONDS + EXPORT_RECOVERY_GRACE_SECONDS;
pub const EXPORT_RECOVERY_SCAN_LIMIT: usize = 8;
pub const EXPORT_INVOICE_BATCH_SIZE: usize = 500;
pub const CSV_BUF_WRITER_CAPACITY: usize = 65_536;
pub const ABANDONED_WORKER_REASON: &str = "abandoned: worker lost";
pub const ABANDONED_QUEUE_REASON: &str = "abandoned: queue job missing";

/// Tracks export_log_names currently scheduled/running in this process so orphaned
/// `Queued` rows left behind after a process restart can be safely recovered past grace.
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

/// Pure abandoned-export classifier matching `export_service.py::_abandoned_export_reason`.
pub fn abandoned_export_reason(
    status: &str,
    modified: Option<NaiveDateTime>,
    now_dt: NaiveDateTime,
    is_locally_active: bool,
) -> Option<&'static str> {
    let mod_dt = modified?;
    if status == "Running" {
        if mod_dt + Duration::seconds(EXPORT_HEARTBEAT_STALE_SECONDS) < now_dt {
            return Some(ABANDONED_WORKER_REASON);
        }
    } else if status == "Queued"
        && mod_dt + Duration::seconds(EXPORT_RECOVERY_GRACE_SECONDS) < now_dt
        && !is_locally_active
    {
        return Some(ABANDONED_QUEUE_REASON);
    }
    None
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
    serde_json::to_string(&Value::Object(canonical)).unwrap_or_else(|_| "{}".to_string())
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

/// Fast indexed Set A pre-check before admitting a Rust streaming CSV export.
/// Any Set B invoice (linked return, non-update-stock, debit note, dropship, packed bundle,
/// or active valuation repost) fails closed so the ERPNext Oracle handles it.
async fn check_clean_set_a_export_window(
    pool: &Pool<MySql>,
    filters: &InvoiceFilters,
) -> Result<Result<(), FallbackReason>, EngineError> {
    // 1. Active Repost Item Valuation.
    let active_repost: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` WHERE `status` NOT IN ('Completed', 'Skipped') LIMIT 1",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .fetch_optional(pool)
    .await?;
    if active_repost.is_some() {
        return Ok(Err(FallbackReason::BlockingRepostActive));
    }

    // 2. Linked returns (`is_return = 1 AND return_against IS NOT NULL`) in range.
    let has_linked_return: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` \
         WHERE `company` = ? AND `docstatus` = 1 AND `is_opening` != 'Yes' \
           AND `is_return` = 1 AND `return_against` IS NOT NULL \
           AND `posting_date` BETWEEN ? AND ? \
         LIMIT 1",
        schema_catalog::TAB_SALES_INVOICE
    ))
    .bind(&filters.company)
    .bind(filters.from_date)
    .bind(filters.to_date)
    .fetch_optional(pool)
    .await?;
    if has_linked_return.is_some() {
        return Ok(Err(FallbackReason::ReturnOrDebitNote));
    }

    // 3. Non-update-stock or debit-note invoices in range.
    let has_non_stock_or_debit: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` \
         WHERE `company` = ? AND `docstatus` = 1 AND `is_opening` != 'Yes' \
           AND `posting_date` BETWEEN ? AND ? \
           AND (`update_stock` = 0 OR COALESCE(`is_debit_note`, 0) = 1) \
         LIMIT 1",
        schema_catalog::TAB_SALES_INVOICE
    ))
    .bind(&filters.company)
    .bind(filters.from_date)
    .bind(filters.to_date)
    .fetch_optional(pool)
    .await?;
    if has_non_stock_or_debit.is_some() {
        return Ok(Err(FallbackReason::SetBReplayRequired));
    }

    // 4. Packed items (`Product Bundle`) on any Sales Invoice in range.
    let has_any_packed: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM `tabPacked Item` WHERE `parenttype` = 'Sales Invoice' AND `docstatus` = 1 LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    if has_any_packed.is_some() {
        let has_in_range: Option<i32> = sqlx::query_scalar(&format!(
            "SELECT 1 FROM `{}` AS `si` \
             INNER JOIN `tabPacked Item` AS `pi` \
               ON `pi`.`parent` = `si`.`name` \
              AND `pi`.`parenttype` = 'Sales Invoice' \
              AND `pi`.`docstatus` = 1 \
             WHERE `si`.`company` = ? AND `si`.`docstatus` = 1 \
               AND `si`.`posting_date` BETWEEN ? AND ? \
             LIMIT 1",
            schema_catalog::TAB_SALES_INVOICE
        ))
        .bind(&filters.company)
        .bind(filters.from_date)
        .bind(filters.to_date)
        .fetch_optional(pool)
        .await?;
        if has_in_range.is_some() {
            return Ok(Err(FallbackReason::ProductBundle));
        }
    }

    // 5. Existing Set B Replay Candidates in `[from_date..=to_date]`.
    let has_replay: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` \
         WHERE `company` = ? AND `posting_date` BETWEEN ? AND ? \
         LIMIT 1",
        schema_catalog::TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE
    ))
    .bind(&filters.company)
    .bind(filters.from_date)
    .bind(filters.to_date)
    .fetch_optional(pool)
    .await?;
    if has_replay.is_some() {
        return Ok(Err(FallbackReason::SetBReplayRequired));
    }

    // 6. Dropship (`delivered_by_supplier != 0`), blank `item_code`/`warehouse`, or
    // non-stock items (`tabItem.is_stock_item = 0`) on submitted invoice lines in range.
    let has_set_b_line: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` AS `si` \
         INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name` \
         LEFT JOIN `{}` AS `item` ON `item`.`name` = `sii`.`item_code` \
         WHERE `si`.`company` = ? AND `si`.`docstatus` = 1 AND `si`.`is_opening` != 'Yes' \
           AND `si`.`posting_date` BETWEEN ? AND ? \
           AND ( \
               COALESCE(`sii`.`delivered_by_supplier`, 0) != 0 \
               OR COALESCE(`sii`.`item_code`, '') = '' \
               OR COALESCE(`sii`.`warehouse`, '') = '' \
               OR COALESCE(`item`.`is_stock_item`, 1) != 1 \
           ) \
         LIMIT 1",
        schema_catalog::TAB_SALES_INVOICE,
        schema_catalog::TAB_SALES_INVOICE_ITEM,
        schema_catalog::TAB_ITEM
    ))
    .bind(&filters.company)
    .bind(filters.from_date)
    .bind(filters.to_date)
    .fetch_optional(pool)
    .await?;
    if has_set_b_line.is_some() {
        return Ok(Err(FallbackReason::SetBReplayRequired));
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

    // Only unrestricted actors run in Rust; restricted actors fail closed to Oracle so
    // HMAC-signed scope manifests & `build_match_conditions` are 100% Oracle-exact.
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

    let (response, newly_queued_name) = admission_res?;

    // Spawn the `<10 MiB` streaming Tokio background worker immediately!
    if let Some(export_log_name) = newly_queued_name {
        register_local_export(&export_log_name);
        let job_pool = pool.clone();
        let job_config = config.clone();
        let job_site = auth.site.clone();
        let job_filters = filters.clone();
        tokio::spawn(async move {
            let res = run_streaming_csv_export_job(
                job_pool,
                job_config,
                job_site,
                export_log_name.clone(),
                job_filters,
            )
            .await;
            unregister_local_export(&export_log_name);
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
) -> Result<(EnqueueExportResponse, Option<String>), EngineError> {
    sqlx::query("START TRANSACTION").execute(&mut *conn).await?;

    let outcome = async {
        // Scan & recover any stale abandoned exports (matching `_get_live_active_export`).
        let mut live_existing = None;
        let mut settled = false;
        for _ in 0..EXPORT_RECOVERY_SCAN_LIMIT {
            let row = sqlx::query(&format!(
                "SELECT `name`, `status`, `expires_at`, `artifact_published`, \
                        `active_dedupe_key`, `permission_fingerprint`, `modified`, `export_uuid` \
                 FROM `{}` \
                 WHERE `active_dedupe_key` IS NOT NULL AND `status` IN ('Queued', 'Running') \
                 ORDER BY (`active_dedupe_key` = ?) DESC \
                 LIMIT 1 FOR UPDATE",
                schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
            ))
            .bind(active_dedupe_key)
            .fetch_optional(&mut *conn)
            .await?;

            let Some(existing) = row else {
                settled = true;
                break;
            };

            let name: String = existing.try_get("name")?;
            let status: String = existing
                .try_get::<Option<String>, _>("status")
                .ok()
                .flatten()
                .unwrap_or_default();
            let modified: Option<NaiveDateTime> = existing
                .try_get::<Option<NaiveDateTime>, _>("modified")
                .ok()
                .flatten();

            if let Some(reason) =
                abandoned_export_reason(&status, modified, now_dt, is_local_export_active(&name))
                && let Some(mod_dt) = modified
            {
                sqlx::query(&format!(
                    "UPDATE `{}` \
                     SET `status` = 'Failed', `active_dedupe_key` = NULL, \
                         `error` = ?, `modified` = ? \
                     WHERE `name` = ? AND `status` = ? AND `modified` = ?",
                    schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
                ))
                .bind(reason)
                .bind(now_dt)
                .bind(&name)
                .bind(&status)
                .bind(mod_dt)
                .execute(&mut *conn)
                .await?;
                continue;
            }

            live_existing = Some(existing);
            settled = true;
            break;
        }

        if !settled {
            return Err(EngineError::RateLimited {
                code: "busy".to_string(),
                message: "Profit export recovery is still settling. Retry shortly.".to_string(),
                retry_after_seconds: 2,
            });
        }

        if let Some(existing) = live_existing {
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
                export_log_name: existing.try_get("name")?,
                status: existing
                    .try_get::<Option<String>, _>("status")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "Queued".to_string()),
                deduplicated: true,
                expires_at: format_datetime_iso(expires_at.unwrap_or(now_dt)),
                artifact_published: i32::from(
                    existing.try_get::<i8, _>("artifact_published").unwrap_or(0),
                ),
            };
            return Ok((resp, None));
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
        Ok((resp, Some(export_log_name)))
    }
    .await;

    match outcome {
        Ok(val) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(val)
        }
        Err(err) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(err)
        }
    }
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

/// Streaming `<10 MiB` RAM background worker for one queued `Khitmee Profit Export Log` row.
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

    // 2. Start 30-second heartbeat task (`#22` §5).
    let heartbeat_failed = Arc::new(AtomicBool::new(false));
    let heartbeat_stop = Arc::new(AtomicBool::new(false));
    let hb_handle = spawn_export_heartbeat(
        pool.clone(),
        export_log_name.clone(),
        Arc::clone(&heartbeat_failed),
        Arc::clone(&heartbeat_stop),
    );

    let result = stream_export_to_tmp(
        &pool,
        &filters,
        &tmp_path,
        &heartbeat_failed,
    )
    .await;

    // Stop heartbeat task cleanly.
    heartbeat_stop.store(true, Ordering::SeqCst);
    let _ = hb_handle.await;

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
    stop: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_ok = Instant::now();
        let interval = StdDuration::from_secs(EXPORT_HEARTBEAT_INTERVAL_SECONDS);
        let failure_limit = StdDuration::from_secs(EXPORT_HEARTBEAT_FAILURE_SECONDS);

        while !stop.load(Ordering::SeqCst) {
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

            // Sleep in 1s slices so stop signal exits quickly.
            for _ in 0..interval.as_secs() {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(StdDuration::from_secs(1)).await;
            }
        }
    })
}

async fn stream_export_to_tmp(
    pool: &Pool<MySql>,
    filters: &InvoiceFilters,
    tmp_path: &Path,
    heartbeat_failed: &AtomicBool,
) -> Result<u64, EngineError> {
    let flags: SiteProfitFlags = load_site_profit_flags(pool).await?;
    let currency = match &filters.currency {
        Some(c) => Some(c.clone()),
        None => {
            sqlx::query_scalar::<_, Option<String>>(&format!(
                "SELECT `default_currency` FROM `{}` WHERE `name` = ? LIMIT 1",
                schema_catalog::TAB_COMPANY
            ))
            .bind(&filters.company)
            .fetch_optional(pool)
            .await?
            .flatten()
            .filter(|s| !s.is_empty())
        }
    };

    let mut conn = pool.acquire().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *conn)
        .await?;
    sqlx::query("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
        .execute(&mut *conn)
        .await?;

    let stream_res = stream_export_batches_in_snapshot(
        &mut conn,
        filters,
        &flags,
        currency.as_deref(),
        tmp_path,
        heartbeat_failed,
    )
    .await;

    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
    stream_res
}

async fn stream_export_batches_in_snapshot(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    flags: &SiteProfitFlags,
    currency: Option<&str>,
    tmp_path: &Path,
    heartbeat_failed: &AtomicBool,
) -> Result<u64, EngineError> {
    let hide_customer_name = load_hide_customer_name_setting(conn).await?;
    let warehouse_scope = match &filters.warehouse {
        Some(wh) => Some(expand_warehouse_scope(conn, wh).await?),
        None => None,
    };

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

    // Stream day-by-day descending in bounded 500-invoice keyset batches (constant <5 MiB RAM!).
    let mut day: NaiveDate = filters.to_date;
    while day >= filters.from_date {
        let mut cursor: Option<(NaiveTime, String)> = None;
        loop {
            if heartbeat_failed.load(Ordering::SeqCst) {
                return Err(EngineError::Internal("export heartbeat lost".into()));
            }

            let batch_pairs = fetch_day_invoice_names_keyset(
                conn,
                filters,
                warehouse_scope.as_deref(),
                day,
                cursor.as_ref(),
                EXPORT_INVOICE_BATCH_SIZE,
            )
            .await?;

            if batch_pairs.is_empty() {
                break;
            }

            let batch_len = batch_pairs.len();
            let last_cursor = batch_pairs.last().map(|(n, t)| (*t, n.clone()));
            let names: Vec<String> = batch_pairs.into_iter().map(|(n, _)| n).collect();

            let rendered = match render_clean_invoice_batch(
                conn,
                filters,
                warehouse_scope.as_deref(),
                &names,
                flags,
                currency,
            )
            .await?
            {
                Ok(rows) => rows,
                Err(reason) => {
                    return Err(EngineError::Internal(format!(
                        "Set B invoice encountered during streaming export ({})",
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
                let cells = invoice_row_to_csv_cells(row, hide_customer_name);
                write_csv_record(&mut writer, &cells)
                    .map_err(|e| EngineError::Internal(format!("CSV row write failed: {e}")))?;
                row_count += 1;
            }
            writer
                .flush()
                .map_err(|e| EngineError::Internal(format!("CSV flush failed: {e}")))?;

            if batch_len < EXPORT_INVOICE_BATCH_SIZE {
                break;
            }
            cursor = last_cursor;
        }
        day -= Duration::days(1);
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
    let total_cells = invoice_row_to_csv_cells(&total, hide_customer_name);
    write_csv_record(&mut writer, &total_cells)
        .map_err(|e| EngineError::Internal(format!("CSV total write failed: {e}")))?;
    writer
        .flush()
        .map_err(|e| EngineError::Internal(format!("CSV final flush failed: {e}")))?;
    row_count += 1;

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
