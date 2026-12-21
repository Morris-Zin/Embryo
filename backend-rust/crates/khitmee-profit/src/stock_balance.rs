use std::collections::{HashMap, HashSet};
use std::time::{Duration as StdDuration, Instant};

use chrono::{Days, NaiveDate, NaiveDateTime};
use futures_util::TryStreamExt;
use khitmee_proto::schema_catalog;
use khitmee_proto::wire::{QueryReportRequest, QueryReportResponse, QueryReportSpool};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, RoundingMethod,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Map, Value};
use sqlx::mysql::MySqlRow;
use sqlx::{MySql, MySqlConnection, Pool, Row, Transaction};

use crate::ProfitConfig;
use crate::report_spool::QueryReportJsonSpoolWriter;
use crate::rounding::{flt, site_now_on_conn};
use crate::sql_batch::{
    raw_fetch_all_conn, raw_fetch_all_pool, row_i64, row_u64, sql_in_list, sql_quote, sql_quote_date,
};
use crate::stock_snapshot::{
    MultisetDigest, STOCK_SNAPSHOT_SCHEMA_VERSION, StockSnapshotRow, StockSnapshotStamp,
    format_timestamp, hash_adjustment_vouchers, hash_reco_counts, list_candidate_dates,
    resolve_snapshot_dir, try_read_verified_snapshot, write_snapshot_atomic,
};
use crate::summary::REQUIRED_RIV_TRIGGERS;

pub const STOCK_BALANCE_REPORT_NAME: &str = "Stock Balance";

const STOCK_NUMERIC_FIELDS: [&str; 9] = [
    "opening_qty",
    "opening_val",
    "in_qty",
    "in_val",
    "out_qty",
    "out_val",
    "bal_qty",
    "bal_val",
    "val_rate",
];

const UNSUPPORTED_FILTER_KEYS: [&str; 14] = [
    "item_code",
    "item_group",
    "brand",
    "warehouse_type",
    "include_uom",
    "show_stock_ageing_data",
    "show_variant_attributes",
    "show_alt_uom_balance",
    "show_dimension_wise_stock",
    "show_warehouse_wise_stock",
    "translate_data",
    "prepared_report_name",
    "custom_columns",
    "js_filters",
];

#[derive(Debug, Clone)]
struct StockFilters {
    company: String,
    warehouse: Option<String>,
    from_date: NaiveDate,
    to_date: NaiveDate,
    ignore_closing_balance: bool,
    include_zero_stock_items: bool,
    valuation_field_type: Option<String>,
}

#[derive(Debug, Clone)]
struct ReportMeta {
    ref_doctype: String,
    report_type: String,
    prepared_report: bool,
    add_total_row: i64,
    disabled: bool,
    snapshot_report: bool,
    custom_json: Option<String>,
}

#[derive(Debug, Clone)]
struct NumericSettings {
    float_precision: i32,
    rounding_method: RoundingMethod,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DocTypeGrants {
    pub(crate) read: bool,
    pub(crate) report: bool,
    pub(crate) select: bool,
    pub(crate) owner_only: bool,
}

#[derive(Debug, Clone)]
struct SleEntry {
    item_code: String,
    warehouse: String,
    posting_date: NaiveDate,
    posting_datetime: Option<NaiveDateTime>,
    creation: Option<NaiveDateTime>,
    actual_qty: f64,
    valuation_rate: f64,
    company: String,
    voucher_type: String,
    qty_after_transaction: f64,
    stock_value_difference: f64,
    voucher_no: String,
    stock_value: f64,
    batch_no: String,
    serial_no: String,
    serial_and_batch_bundle: String,
    voucher_detail_no: String,
    is_adjustment_entry: bool,
    item_group: Option<String>,
    stock_uom: Option<String>,
    item_name: Option<String>,
}

#[derive(Debug, Clone)]
struct BalanceRow {
    item_code: String,
    warehouse: String,
    item_group: Option<String>,
    company: String,
    currency: f64,
    stock_uom: Option<String>,
    item_name: Option<String>,
    opening_qty: f64,
    opening_val: f64,
    in_qty: f64,
    in_val: f64,
    out_qty: f64,
    out_val: f64,
    bal_qty: f64,
    bal_val: f64,
    val_rate: f64,
    reserved_stock: f64,
}

impl BalanceRow {
    fn zero_from_entry(entry: &SleEntry, currency: &str) -> Self {
        Self {
            item_code: entry.item_code.clone(),
            warehouse: entry.warehouse.clone(),
            item_group: entry.item_group.clone(),
            company: entry.company.clone(),
            currency: string_flt(currency),
            stock_uom: entry.stock_uom.clone(),
            item_name: entry.item_name.clone(),
            opening_qty: 0.0,
            opening_val: 0.0,
            in_qty: 0.0,
            in_val: 0.0,
            out_qty: 0.0,
            out_val: 0.0,
            bal_qty: 0.0,
            bal_val: 0.0,
            val_rate: 0.0,
            reserved_stock: 0.0,
        }
    }

    fn from_closing(
        item_code: String,
        warehouse: String,
        item_group: Option<String>,
        company: String,
        stock_uom: Option<String>,
        item_name: Option<String>,
        actual_qty: f64,
        stock_value_difference: f64,
        currency: &str,
    ) -> Self {
        let val_rate = if actual_qty != 0.0 {
            flt(stock_value_difference / actual_qty, None, RoundingMethod::BankersLegacy)
        } else {
            0.0
        };
        Self {
            item_code,
            warehouse,
            item_group,
            company,
            currency: string_flt(currency),
            stock_uom,
            item_name,
            opening_qty: actual_qty,
            opening_val: stock_value_difference,
            in_qty: 0.0,
            in_val: 0.0,
            out_qty: 0.0,
            out_val: 0.0,
            bal_qty: actual_qty,
            bal_val: stock_value_difference,
            val_rate,
            reserved_stock: 0.0,
        }
    }

    fn from_snapshot_row(row: StockSnapshotRow, currency: &str) -> Self {
        Self {
            item_code: row.item_code,
            warehouse: row.warehouse,
            item_group: row.item_group,
            company: row.company,
            currency: string_flt(currency),
            stock_uom: row.stock_uom,
            item_name: row.item_name,
            opening_qty: row.opening_qty,
            opening_val: row.opening_val,
            in_qty: 0.0,
            in_val: 0.0,
            out_qty: 0.0,
            out_val: 0.0,
            bal_qty: row.bal_qty,
            bal_val: row.bal_val,
            val_rate: row.val_rate,
            reserved_stock: 0.0,
        }
    }

    fn to_snapshot_row(&self) -> StockSnapshotRow {
        StockSnapshotRow {
            item_code: self.item_code.clone(),
            warehouse: self.warehouse.clone(),
            item_group: self.item_group.clone(),
            company: self.company.clone(),
            stock_uom: self.stock_uom.clone(),
            item_name: self.item_name.clone(),
            opening_qty: self.opening_qty,
            opening_val: self.opening_val,
            bal_qty: self.bal_qty,
            bal_val: self.bal_val,
            val_rate: self.val_rate,
        }
    }
}

#[derive(Default)]
struct BalanceMap {
    rows: Vec<BalanceRow>,
    index: HashMap<(String, String), usize>,
}

impl BalanceMap {
    fn from_snapshot_rows(rows: Vec<StockSnapshotRow>, currency: &str) -> Self {
        let mut map = Self {
            rows: Vec::with_capacity(rows.len()),
            index: HashMap::with_capacity(rows.len()),
        };
        for row in rows {
            let key = (row.item_code.clone(), row.warehouse.clone());
            let idx = map.rows.len();
            map.rows.push(BalanceRow::from_snapshot_row(row, currency));
            map.index.insert(key, idx);
        }
        map
    }

    fn to_snapshot_rows(&self) -> Vec<StockSnapshotRow> {
        self.rows.iter().map(BalanceRow::to_snapshot_row).collect()
    }
    fn upsert_closing(&mut self, row: BalanceRow) {
        let key = (row.item_code.clone(), row.warehouse.clone());
        if let Some(idx) = self.index.get(&key).copied() {
            self.rows[idx] = row;
        } else {
            self.index.insert(key, self.rows.len());
            self.rows.push(row);
        }
    }

    fn ensure_entry(&mut self, entry: &SleEntry, currency: &str) -> usize {
        let key = (entry.item_code.clone(), entry.warehouse.clone());
        if let Some(idx) = self.index.get(&key).copied() {
            return idx;
        }
        let idx = self.rows.len();
        self.rows.push(BalanceRow::zero_from_entry(entry, currency));
        self.index.insert(key, idx);
        idx
    }
}

type ScanPosition = (Option<NaiveDateTime>, Option<NaiveDateTime>);

#[derive(Default)]
struct FirstSeenTieDetector {
    seen_keys: HashMap<String, HashSet<String>>,
    first_keys_by_position: HashMap<ScanPosition, HashSet<(String, String)>>,
}

impl FirstSeenTieDetector {
    fn with_existing(balances: &BalanceMap) -> Self {
        let mut seen_keys: HashMap<String, HashSet<String>> = HashMap::new();
        for (item_code, warehouse) in balances.index.keys() {
            seen_keys
                .entry(item_code.clone())
                .or_default()
                .insert(warehouse.clone());
        }
        Self {
            seen_keys,
            first_keys_by_position: HashMap::new(),
        }
    }

    fn observe(&mut self, entry: &SleEntry) -> bool {
        if self
            .seen_keys
            .get(&entry.item_code)
            .is_some_and(|warehouses| warehouses.contains(&entry.warehouse))
        {
            return false;
        }
        self.seen_keys
            .entry(entry.item_code.clone())
            .or_default()
            .insert(entry.warehouse.clone());
        let key = (entry.item_code.clone(), entry.warehouse.clone());
        let position = (entry.posting_datetime, entry.creation);
        let first_keys = self.first_keys_by_position.entry(position).or_default();
        first_keys.insert(key);
        first_keys.len() > 1
    }
}

pub(crate) fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(v)) => *v,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

pub(crate) fn filter_string(filter_map: &Map<String, Value>, key: &str) -> Option<String> {
    match filter_map.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn parse_stock_filters(filter_map: &Map<String, Value>) -> Option<StockFilters> {
    for key in UNSUPPORTED_FILTER_KEYS {
        if py_truthy(filter_map.get(key)) {
            return None;
        }
    }
    for (key, value) in filter_map {
        if matches!(
            key.as_str(),
            "company"
                | "warehouse"
                | "from_date"
                | "to_date"
                | "ignore_closing_balance"
                | "include_zero_stock_items"
                | "valuation_field_type"
        ) || UNSUPPORTED_FILTER_KEYS.contains(&key.as_str())
        {
            continue;
        }
        if py_truthy(Some(value)) {
            return None;
        }
    }

    let company = filter_string(filter_map, "company")?;
    let warehouse = match filter_map.get("warehouse") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::String(_)) => None,
        Some(Value::Array(items)) if items.is_empty() => None,
        Some(Value::Array(items)) if items.len() == 1 => match items.first() {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => return None,
        },
        _ => return None,
    };
    let from_raw = filter_string(filter_map, "from_date")?;
    let to_raw = filter_string(filter_map, "to_date")?;
    let from_date = NaiveDate::parse_from_str(&from_raw, "%Y-%m-%d").ok()?;
    let to_date = NaiveDate::parse_from_str(&to_raw, "%Y-%m-%d").ok()?;
    if from_date > to_date {
        return None;
    }
    let valuation_field_type = match filter_map.get("valuation_field_type") {
        Some(Value::String(s)) if matches!(s.as_str(), "Currency" | "Float") => Some(s.clone()),
        Some(Value::String(s)) if s.is_empty() => None,
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        _ => return None,
    };
    Some(StockFilters {
        company,
        warehouse,
        from_date,
        to_date,
        ignore_closing_balance: py_truthy(filter_map.get("ignore_closing_balance")),
        include_zero_stock_items: py_truthy(filter_map.get("include_zero_stock_items")),
        valuation_field_type,
    })
}

pub(crate) fn decimal_opt(row: &MySqlRow, col: &str) -> Option<f64> {
    if let Ok(value) = row.try_get::<Option<Decimal>, _>(col) {
        return value.and_then(|v| v.to_f64());
    }
    row.try_get::<Option<f64>, _>(col).ok().flatten()
}

pub(crate) fn decimal_val(row: &MySqlRow, col: &str) -> f64 {
    decimal_opt(row, col).unwrap_or(0.0)
}

pub(crate) fn string_opt(row: &MySqlRow, col: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(col).ok().flatten()
}

pub(crate) fn string_val(row: &MySqlRow, col: &str) -> String {
    row.try_get::<Option<String>, _>(col)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn string_flt(value: &str) -> f64 {
    let normalized = value.replace(',', "");
    normalized.parse::<f64>().unwrap_or(0.0)
}

pub(crate) fn parse_cint(value: Option<&str>) -> i32 {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if let Ok(parsed) = raw.parse::<i64>() {
        return parsed as i32;
    }
    raw.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.trunc() as i32)
        .unwrap_or(0)
}

async fn load_report_meta(pool: &Pool<MySql>) -> Result<Option<ReportMeta>, EngineError> {
    let row = sqlx::query(
        "SELECT `ref_doctype`, `report_type`, `prepared_report`, `add_total_row`, `disabled`, `snapshot_report`, `json` \
         FROM `tabReport` WHERE `name` = ? LIMIT 1",
    )
    .bind(STOCK_BALANCE_REPORT_NAME)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| ReportMeta {
        ref_doctype: string_val(&row, "ref_doctype"),
        report_type: string_val(&row, "report_type"),
        prepared_report: row_i64(&row, "prepared_report") != 0,
        add_total_row: row_i64(&row, "add_total_row"),
        disabled: row_i64(&row, "disabled") != 0,
        snapshot_report: row_i64(&row, "snapshot_report") != 0,
        custom_json: row.try_get::<Option<String>, _>("json").ok().flatten(),
    }))
}

pub(crate) async fn begin_repeatable_read_ro(
    pool: &Pool<MySql>,
) -> Result<Transaction<'static, MySql>, EngineError> {
    Ok(pool
        .begin_with(
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; \
             START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
        )
        .await?)
}

async fn load_numeric_settings_on_conn(
    conn: &mut MySqlConnection,
) -> Result<Option<NumericSettings>, EngineError> {
    let row = sqlx::query(
        "SELECT \
           (SELECT `defvalue` FROM `tabDefaultValue` WHERE `parent` = '__default' AND `defkey` = 'float_precision' ORDER BY `creation` LIMIT 1) AS `float_precision`, \
           (SELECT `value` FROM `tabSingles` WHERE `doctype` = 'System Settings' AND `field` = 'rounding_method' LIMIT 1) AS `rounding_method`",
    )
    .fetch_one(conn)
    .await?;
    let precision_raw = row
        .try_get::<Option<String>, _>("float_precision")
        .ok()
        .flatten();
    let precision = parse_cint(precision_raw.as_deref());
    let rounding_raw = row
        .try_get::<Option<String>, _>("rounding_method")
        .ok()
        .flatten();
    if let Some(raw) = rounding_raw.as_deref().map(str::trim).filter(|v| !v.is_empty())
        && !matches!(
            raw,
            "Banker's Rounding (legacy)" | "Banker's Rounding" | "Commercial Rounding"
        )
    {
        return Ok(None);
    }
    Ok(Some(NumericSettings {
        float_precision: if precision == 0 { 3 } else { precision },
        rounding_method: RoundingMethod::from_erpnext_str(rounding_raw.as_deref()),
    }))
}

pub(crate) const STOCK_BALANCE_LINK_DOCTYPES: &[&str] = &["Item", "Item Group", "Warehouse", "UOM", "Company"];
pub(crate) const GP_SUMMARY_LINK_DOCTYPES: &[&str] = &["Warehouse", "Currency"];
pub(crate) const GP_INVOICE_LINK_DOCTYPES: &[&str] = &[
    "Item",
    "Customer",
    "Customer Group",
    "Item Group",
    "Brand",
    "Warehouse",
    "Project",
    "Currency",
];

pub(crate) async fn link_titles_may_apply(pool: &Pool<MySql>, doctypes: &[&str]) -> Result<bool, EngineError> {
    let placeholders = vec!["?"; doctypes.len()].join(", ");
    let sql = format!(
        "SELECT `dt`.`name` FROM `tabDocType` AS `dt`          WHERE `dt`.`name` IN ({placeholders})            AND (`dt`.`show_title_field_in_link` = 1 OR EXISTS(              SELECT 1 FROM `tabProperty Setter` AS `ps`              WHERE `ps`.`doc_type` = `dt`.`name`                AND `ps`.`property` = 'show_title_field_in_link'                AND COALESCE(`ps`.`value`, '') NOT IN ('', '0')))"
    );
    let mut query = sqlx::query_scalar::<_, String>(&sql);
    for doctype in doctypes {
        query = query.bind(*doctype);
    }
    let titled: Vec<String> = query.fetch_all(pool).await?;
    for doctype in titled {
        if doctype != "Project" {
            return Ok(true);
        }
        let has_projects: i64 = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM `tabProject` LIMIT 1)")
            .fetch_one(pool)
            .await?;
        if has_projects != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) async fn language_is_english(pool: &Pool<MySql>, auth: &AuthContext) -> Result<bool, EngineError> {
    let user_language: Option<String> = sqlx::query_scalar("SELECT `language` FROM `tabUser` WHERE `name` = ? LIMIT 1")
        .bind(&auth.user)
        .fetch_optional(pool)
        .await?
        .flatten();
    let system_language: Option<String> = sqlx::query_scalar(
        "SELECT `value` FROM `tabSingles` WHERE `doctype` = 'System Settings' AND `field` = 'language' LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    .flatten();
    let language = user_language
        .filter(|s| !s.trim().is_empty())
        .or(system_language)
        .unwrap_or_else(|| "en".to_string());
    Ok(matches!(language.as_str(), "en" | "en-US" | "en-GB"))
}

async fn role_rows_for_report(
    pool: &Pool<MySql>,
) -> Result<Result<Vec<String>, FallbackReason>, EngineError> {
    let custom_names: Vec<String> = sqlx::query_scalar(
        "SELECT `name` FROM `tabCustom Role` WHERE `report` = ? LIMIT 2",
    )
    .bind(STOCK_BALANCE_REPORT_NAME)
    .fetch_all(pool)
    .await?;
    if custom_names.len() > 1 {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }
    if let Some(custom_name) = custom_names.first() {
        let custom_roles: Vec<String> = sqlx::query_scalar(
            "SELECT `role` FROM `tabHas Role` WHERE `parent` = ? AND `parenttype` = 'Custom Role' ORDER BY `idx`",
        )
        .bind(custom_name)
        .fetch_all(pool)
        .await?;
        if !custom_roles.is_empty() {
            return Ok(Ok(custom_roles));
        }
    }
    Ok(Ok(sqlx::query_scalar(
        "SELECT `role` FROM `tabHas Role` WHERE `parent` = ? ORDER BY `creation` DESC",
    )
    .bind(STOCK_BALANCE_REPORT_NAME)
    .fetch_all(pool)
    .await?))
}

pub(crate) fn merge_doctype_grants(rows: &[(bool, bool, bool, bool)]) -> DocTypeGrants {
    let mut grants = DocTypeGrants::default();
    let mut owner_only_read = false;
    let mut unconditional_read = false;
    let mut owner_only_report = false;
    let mut unconditional_report = false;
    let mut owner_only_select = false;
    let mut unconditional_select = false;

    for &(read, report, select, if_owner) in rows {
        if read {
            grants.read = true;
            if if_owner {
                owner_only_read = true;
            } else {
                unconditional_read = true;
            }
        }
        if report {
            grants.report = true;
            if if_owner {
                owner_only_report = true;
            } else {
                unconditional_report = true;
            }
        }
        if select {
            grants.select = true;
            if if_owner {
                owner_only_select = true;
            } else {
                unconditional_select = true;
            }
        }
    }
    grants.owner_only = (owner_only_read && !unconditional_read)
        || (owner_only_report && !unconditional_report)
        || (owner_only_select && !unconditional_select);
    grants
}

pub(crate) async fn doctype_grants(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    doctype: &str,
) -> Result<DocTypeGrants, EngineError> {
    let custom_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM `tabCustom DocPerm` WHERE `parent` = ? AND `permlevel` = 0",
    )
    .bind(doctype)
    .fetch_one(pool)
    .await?;
    let table = if custom_count > 0 {
        "tabCustom DocPerm"
    } else {
        "tabDocPerm"
    };
    let sql = format!(
        "SELECT `role`, `read`, `report`, `select`, `if_owner` FROM `{table}` WHERE `parent` = ? AND `permlevel` = 0"
    );
    let rows = sqlx::query(&sql).bind(doctype).fetch_all(pool).await?;
    let mut matched_rows = Vec::with_capacity(rows.len());
    for row in rows {
        let role = string_val(&row, "role");
        if !auth.roles.contains(&role) {
            continue;
        }
        matched_rows.push((
            row_i64(&row, "read") != 0,
            row_i64(&row, "report") != 0,
            row_i64(&row, "select") != 0,
            row_i64(&row, "if_owner") != 0,
        ));
    }
    Ok(merge_doctype_grants(&matched_rows))
}

async fn validate_report_filter_permissions(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    filter_map: &Map<String, Value>,
) -> Result<Result<(), FallbackReason>, EngineError> {
    let rows = sqlx::query(
        "SELECT `fieldname`, `fieldtype`, `options` FROM `tabReport Filter` WHERE `parent` = ? ORDER BY `idx`",
    )
    .bind(STOCK_BALANCE_REPORT_NAME)
    .fetch_all(pool)
    .await?;
    for row in rows {
        let fieldname = string_val(&row, "fieldname");
        if string_val(&row, "fieldtype") != "Link" || !filter_map.contains_key(&fieldname) {
            continue;
        }
        let doctype = string_val(&row, "options");
        if doctype.is_empty() {
            return Ok(Err(FallbackReason::UnsupportedEndpoint));
        }
        let grants = doctype_grants(pool, auth, &doctype).await?;
        if grants.owner_only {
            return Ok(Err(FallbackReason::RestrictedUserPermissions));
        }
        if !grants.read && !grants.select {
            return Ok(Err(FallbackReason::RestrictedUserPermissions));
        }
    }
    Ok(Ok(()))
}

async fn authorize_stock_balance(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    filter_map: &Map<String, Value>,
) -> Result<Result<(), FallbackReason>, EngineError> {
    if auth.is_guest() || !auth.enabled {
        return Err(EngineError::Permission("Not permitted".to_string()));
    }
    if auth.is_administrator() {
        return Ok(Ok(()));
    }
    if auth.is_restricted || !auth.user_permissions.is_empty() {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }

    let masked_field_rows: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM `tabDocField` WHERE `parent` = 'Stock Ledger Entry' AND `mask` = 1) \
         + (SELECT COUNT(*) FROM `tabCustom Field` WHERE `dt` = 'Stock Ledger Entry' AND `mask` = 1) \
         + (SELECT COUNT(*) FROM `tabProperty Setter` WHERE `doc_type` = 'Stock Ledger Entry' \
            AND `doctype_or_field` = 'DocField' AND `property` = 'mask')",
    )
    .fetch_one(pool)
    .await?;
    if masked_field_rows > 0 {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    let perm_query_scripts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM `tabServer Script` \
         WHERE `disabled` = 0 AND `script_type` = 'Permission Query' \
           AND `reference_doctype` = 'Stock Ledger Entry'",
    )
    .fetch_one(pool)
    .await?;
    if perm_query_scripts > 0 {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }

    let allowed_roles = match role_rows_for_report(pool).await? {
        Ok(roles) => roles,
        Err(reason) => return Ok(Err(reason)),
    };
    if !allowed_roles.is_empty()
        && !allowed_roles.iter().any(|role| auth.roles.contains(role))
    {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    let sle_grants = doctype_grants(pool, auth, "Stock Ledger Entry").await?;
    if sle_grants.owner_only {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }
    if !sle_grants.report {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    validate_report_filter_permissions(pool, auth, filter_map).await
}

async fn warehouse_range_on_conn(
    conn: &mut MySqlConnection,
    warehouse: Option<&str>,
) -> Result<Option<(i64, i64)>, EngineError> {
    let Some(warehouse) = warehouse else {
        return Ok(None);
    };
    let row = sqlx::query("SELECT `lft`, `rgt` FROM `tabWarehouse` WHERE `name` = ? LIMIT 1")
        .bind(warehouse)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(|row| (row_i64(&row, "lft"), row_i64(&row, "rgt"))))
}

async fn warehouse_descendants_on_conn(
    conn: &mut MySqlConnection,
    range: Option<(i64, i64)>,
) -> Result<Vec<String>, EngineError> {
    let Some((lft, rgt)) = range else {
        return Ok(Vec::new());
    };
    Ok(sqlx::query_scalar(
        "SELECT `name` FROM `tabWarehouse` WHERE `lft` >= ? AND `rgt` <= ?",
    )
    .bind(lft)
    .bind(rgt)
    .fetch_all(conn)
    .await?)
}

async fn inventory_dimensions_empty(pool: &Pool<MySql>) -> Result<bool, EngineError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM `tabInventory Dimension`")
        .fetch_one(pool)
        .await?;
    Ok(count == 0)
}

async fn company_currency_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
) -> Result<Option<String>, EngineError> {
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "SELECT `default_currency` FROM `tabCompany` WHERE `name` = ? LIMIT 1",
    )
    .bind(company)
    .fetch_optional(conn)
    .await?
    .flatten())
}

async fn closing_entry_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
    from_date: NaiveDate,
) -> Result<Option<(String, NaiveDate)>, EngineError> {
    let row = sqlx::query(
        "SELECT `name`, `to_date` FROM `tabStock Closing Entry` \
         WHERE `company` = ? AND `to_date` < ? AND `docstatus` = 1 AND `status` = 'Completed' \
         ORDER BY `to_date` DESC, `creation` DESC LIMIT 1",
    )
    .bind(company)
    .bind(from_date)
    .fetch_optional(conn)
    .await?;
    Ok(row.and_then(|row| {
        let name = string_val(&row, "name");
        row.try_get::<NaiveDate, _>("to_date")
            .ok()
            .map(|to_date| (name, to_date))
    }))
}

async fn load_opening_vouchers_on_conn(
    conn: &mut MySqlConnection,
    to_date: NaiveDate,
) -> Result<HashMap<String, HashSet<String>>, EngineError> {
    let rows = sqlx::query(
        "SELECT `sq0`.`voucher_type`, `sq0`.`name` FROM (\
           (SELECT `name`, COALESCE(?) AS `voucher_type` FROM `tabStock Entry` \
            WHERE `docstatus` = 1 AND `posting_date` <= ? AND `is_opening` = ?) \
           UNION \
           (SELECT `name`, COALESCE(?) AS `voucher_type` FROM `tabStock Reconciliation` \
            WHERE `docstatus` = 1 AND `posting_date` <= ? AND `purpose` = ?)\
         ) `sq0`",
    )
    .bind("Stock Entry")
    .bind(to_date)
    .bind("Yes")
    .bind("Stock Reconciliation")
    .bind(to_date)
    .bind("Opening Stock")
    .fetch_all(conn)
    .await?;
    let mut out = HashMap::new();
    for row in rows {
        out.entry(string_val(&row, "voucher_type"))
            .or_insert_with(HashSet::new)
            .insert(string_val(&row, "name"));
    }
    Ok(out)
}

async fn load_adjustment_vouchers_on_conn(
    conn: &mut MySqlConnection,
) -> Result<HashSet<String>, EngineError> {
    Ok(sqlx::query_scalar(
        "SELECT `name` FROM `tabStock Reconciliation` WHERE `purpose` = 'Adjustment Entry' AND `docstatus` != 0",
    )
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect())
}

async fn load_stock_reco_counts_on_conn(
    conn: &mut MySqlConnection,
    descendants: &[String],
) -> Result<HashMap<String, f64>, EngineError> {
    let mut sql = String::from(
        "SELECT `tabStock Ledger Entry`.`voucher_detail_no`, COUNT(`tabStock Ledger Entry`.`name`) AS `count` \
         FROM `tabStock Ledger Entry` JOIN `tabItem` ON `tabStock Ledger Entry`.`item_code` = `tabItem`.`name` \
         WHERE `tabStock Ledger Entry`.`voucher_type` = 'Stock Reconciliation' \
           AND `tabStock Ledger Entry`.`docstatus` < 2 \
           AND `tabStock Ledger Entry`.`is_cancelled` = 0 \
           AND `tabItem`.`has_serial_no` = 1",
    );
    if !descendants.is_empty() {
        sql.push_str(" AND `tabStock Ledger Entry`.`warehouse` IN (");
        for (idx, _) in descendants.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
        }
        sql.push(')');
    }
    sql.push_str(" GROUP BY `tabStock Ledger Entry`.`voucher_detail_no`");
    let mut query = sqlx::query(&sql);
    for warehouse in descendants {
        query = query.bind(warehouse);
    }
    let rows = query.fetch_all(&mut *conn).await?;
    let mut detail_names = Vec::new();
    for row in rows {
        if row_i64(&row, "count") == 1 {
            let detail = string_val(&row, "voucher_detail_no");
            if !detail.is_empty() {
                detail_names.push(detail);
            }
        }
    }
    if detail_names.is_empty() {
        return Ok(HashMap::new());
    }
    let mut detail_sql = String::from(
        "SELECT `name`, `current_qty`, `qty` FROM `tabStock Reconciliation Item` WHERE `name` IN (",
    );
    for idx in 0..detail_names.len() {
        if idx > 0 {
            detail_sql.push(',');
        }
        detail_sql.push('?');
    }
    detail_sql.push(')');
    let mut detail_query = sqlx::query(&detail_sql);
    for detail in &detail_names {
        detail_query = detail_query.bind(detail);
    }
    let detail_rows = detail_query.fetch_all(&mut *conn).await?;
    let mut out = HashMap::new();
    for row in detail_rows {
        let qty = decimal_val(&row, "qty");
        let current_qty = decimal_val(&row, "current_qty");
        if qty != 0.0 && current_qty != 0.0 {
            out.insert(string_val(&row, "name"), current_qty);
        }
    }
    Ok(out)
}

fn reserved_stock_sql(has_warehouse: bool) -> String {
    let mut sql = String::from(
        "SELECT `item_code`, `warehouse`, SUM(`reserved_qty` - `delivered_qty` - `transferred_qty` - `consumed_qty`) AS `reserved_qty` \
         FROM `tabStock Reservation Entry` \
         WHERE `company` = ? AND `docstatus` = 1 AND `delivered_qty` < `reserved_qty` \
           AND `status` NOT IN ('Closed', 'Delivered')",
    );
    if has_warehouse {
        sql.push_str(
            " AND EXISTS (SELECT `tabWarehouse`.`name` FROM `tabWarehouse` \
             WHERE `tabWarehouse`.`lft` >= ? AND `tabWarehouse`.`rgt` <= ? \
             AND `tabWarehouse`.`name` = `tabStock Reservation Entry`.`warehouse`)",
        );
    }
    sql.push_str(" GROUP BY `item_code`, `warehouse`");
    sql
}

async fn load_reserved_stock_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
    range: Option<(i64, i64)>,
) -> Result<HashMap<(String, String), f64>, EngineError> {
    let sql = reserved_stock_sql(range.is_some());
    let mut query = sqlx::query(&sql).bind(company);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    let rows_out = query.fetch_all(conn).await?;
    let mut out = HashMap::new();
    for row in rows_out {
        out.insert(
            (string_val(&row, "item_code"), string_val(&row, "warehouse")),
            decimal_val(&row, "reserved_qty"),
        );
    }
    Ok(out)
}

const SB_SNAPSHOT_MAX_DESCENDANTS: usize = 64;

fn read_multiset_digest(row: &MySqlRow, prefix: &str) -> MultisetDigest {
    MultisetDigest {
        xor_crc32: row_u64(row, &format!("{prefix}_xor32")),
        xor_crc32c: row_u64(row, &format!("{prefix}_xor32c")),
        sum_crc32: row_u64(row, &format!("{prefix}_sum32")),
        sum_crc32c: row_u64(row, &format!("{prefix}_sum32c")),
    }
}

async fn verify_repost_triggers_and_docstatus_index_on_conn(
    conn: &mut MySqlConnection,
) -> Result<Option<bool>, EngineError> {
    let rows = sqlx::query(
        "SELECT `TRIGGER_NAME` \
         FROM `information_schema`.`TRIGGERS` \
         WHERE `TRIGGER_SCHEMA` = DATABASE() \
           AND `EVENT_OBJECT_TABLE` = 'tabRepost Item Valuation' \
           AND `TRIGGER_NAME` IN (?, ?, ?)",
    )
    .bind(REQUIRED_RIV_TRIGGERS[0])
    .bind(REQUIRED_RIV_TRIGGERS[1])
    .bind(REQUIRED_RIV_TRIGGERS[2])
    .fetch_all(&mut *conn)
    .await?;

    let mut found = 0usize;
    for row in rows {
        let name: String = row.try_get("TRIGGER_NAME").unwrap_or_default();
        if REQUIRED_RIV_TRIGGERS.contains(&name.as_str()) {
            found += 1;
        }
    }
    if found != REQUIRED_RIV_TRIGGERS.len() {
        return Ok(None);
    }

    let docstatus_covered: i64 = sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM `information_schema`.`STATISTICS` \
           WHERE `TABLE_SCHEMA` = DATABASE() \
             AND `TABLE_NAME` = 'tabStock Ledger Entry' \
             AND `COLUMN_NAME` IN ('company', 'is_cancelled', 'docstatus', 'warehouse', 'posting_date') \
             AND `SEQ_IN_INDEX` <= 5 \
           GROUP BY `INDEX_NAME` \
           HAVING COUNT(DISTINCT `COLUMN_NAME`) = 5 \
         )",
    )
    .fetch_one(&mut *conn)
    .await?;

    Ok(Some(docstatus_covered != 0))
}

fn covering_prefix_digest_raw_sql(
    company: &str,
    sorted_descendants: &[String],
    snapshot_date: NaiveDate,
    docstatus_covered: bool,
) -> String {
    let (tuple_expr, docstatus_pred) = if docstatus_covered {
        (
            "CONCAT_WS(0x1f, `warehouse`, `posting_date`, `docstatus`, `name`)",
            " AND `docstatus` < 2",
        )
    } else {
        ("CONCAT_WS(0x1f, `warehouse`, `posting_date`, `name`)", "")
    };
    format!(
        "SELECT COUNT(*) AS `sle_count`, \
         MIN(`posting_date`) AS `min_posting_date`, \
         COALESCE(BIT_XOR(CRC32({tuple_expr})), 0) AS `sle_xor32`, \
         COALESCE(BIT_XOR(CRC32C({tuple_expr})), 0) AS `sle_xor32c`, \
         CAST(COALESCE(SUM(CRC32({tuple_expr})), 0) AS UNSIGNED) AS `sle_sum32`, \
         CAST(COALESCE(SUM(CRC32C({tuple_expr})), 0) AS UNSIGNED) AS `sle_sum32c` \
         FROM `tabStock Ledger Entry` \
         WHERE `company` = {} AND `is_cancelled` = 0{docstatus_pred} AND `warehouse` IN ({}) AND `posting_date` <= {}",
        sql_quote(company),
        sql_in_list(sorted_descendants),
        sql_quote_date(snapshot_date),
    )
}

fn covering_tail_count_raw_sql(
    company: &str,
    sorted_descendants: &[String],
    start_from: NaiveDate,
    to_date: NaiveDate,
) -> String {
    format!(
        "SELECT COUNT(*) AS `tail_rows` \
         FROM `tabStock Ledger Entry` \
         WHERE `company` = {} AND `is_cancelled` = 0 AND `warehouse` IN ({}) \
           AND `posting_date` >= {} AND `posting_date` <= {}",
        sql_quote(company),
        sql_in_list(sorted_descendants),
        sql_quote_date(start_from),
        sql_quote_date(to_date),
    )
}

async fn covering_tail_row_count(
    conn: &mut MySqlConnection,
    company: &str,
    sorted_descendants: &[String],
    start_from: NaiveDate,
    to_date: NaiveDate,
) -> Result<i64, EngineError> {
    if sorted_descendants.is_empty() || start_from > to_date {
        return Ok(0);
    }
    let sql = covering_tail_count_raw_sql(company, sorted_descendants, start_from, to_date);
    let rows = raw_fetch_all_conn(conn, &sql).await?;
    Ok(rows.first().map(|row| row_i64(row, "tail_rows")).unwrap_or(0))
}

#[allow(clippy::too_many_arguments)]
async fn compute_live_snapshot_stamp(
    conn: &mut MySqlConnection,
    company: &str,
    sorted_descendants: &[String],
    snapshot_date: NaiveDate,
    rounding_method: RoundingMethod,
    adjustment_vouchers: &HashSet<String>,
    reco_counts: &HashMap<String, f64>,
) -> Result<Option<StockSnapshotStamp>, EngineError> {
    if sorted_descendants.is_empty() || sorted_descendants.len() > SB_SNAPSHOT_MAX_DESCENDANTS {
        return Ok(None);
    }
    let Some(sle_docstatus_covered) =
        verify_repost_triggers_and_docstatus_index_on_conn(conn).await?
    else {
        return Ok(None);
    };

    let riv_row = sqlx::query(&format!(
        "SELECT \
           CAST(COALESCE(SUM(CASE WHEN `status` IN ('Queued', 'In Progress', 'Failed') THEN 1 ELSE 0 END), 0) AS SIGNED) AS `blocking_count`, \
           CAST(COALESCE(SUM(CASE WHEN `status` IN ('Completed', 'Skipped') THEN 1 ELSE 0 END), 0) AS SIGNED) AS `completed_count`, \
           MAX(CASE WHEN `status` IN ('Completed', 'Skipped') THEN `modified` ELSE NULL END) AS `watermark`, \
           COALESCE(BIT_XOR(CASE WHEN `status` IN ('Completed', 'Skipped') THEN CRC32(CONCAT_WS(0x1f, `name`, DATE_FORMAT(`modified`, '%Y-%m-%d %H:%i:%s.%f'), `posting_date`)) ELSE 0 END), 0) AS `riv_xor32`, \
           COALESCE(BIT_XOR(CASE WHEN `status` IN ('Completed', 'Skipped') THEN CRC32C(CONCAT_WS(0x1f, `name`, DATE_FORMAT(`modified`, '%Y-%m-%d %H:%i:%s.%f'), `posting_date`)) ELSE 0 END), 0) AS `riv_xor32c`, \
           CAST(COALESCE(SUM(CASE WHEN `status` IN ('Completed', 'Skipped') THEN CRC32(CONCAT_WS(0x1f, `name`, DATE_FORMAT(`modified`, '%Y-%m-%d %H:%i:%s.%f'), `posting_date`)) ELSE 0 END), 0) AS UNSIGNED) AS `riv_sum32`, \
           CAST(COALESCE(SUM(CASE WHEN `status` IN ('Completed', 'Skipped') THEN CRC32C(CONCAT_WS(0x1f, `name`, DATE_FORMAT(`modified`, '%Y-%m-%d %H:%i:%s.%f'), `posting_date`)) ELSE 0 END), 0) AS UNSIGNED) AS `riv_sum32c` \
         FROM `{}` \
         WHERE `company` = ? AND `docstatus` = 1 AND `posting_date` <= ?",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .bind(company)
    .bind(snapshot_date)
    .fetch_one(&mut *conn)
    .await?;
    if row_i64(&riv_row, "blocking_count") > 0 {
        return Ok(None);
    }
    let completed_repost_count = row_i64(&riv_row, "completed_count") as i32;
    let completed_repost_watermark = riv_row
        .try_get::<Option<NaiveDateTime>, _>("watermark")
        .ok()
        .flatten()
        .map(format_timestamp);
    let completed_repost_digest = read_multiset_digest(&riv_row, "riv");

    let has_dirty_range: i64 = sqlx::query_scalar(&format!(
        "SELECT EXISTS( \
           SELECT 1 FROM `{}` \
           WHERE `company` = ? AND `processed` = 0 \
             AND COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`) <= ? \
         )",
        schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
    ))
    .bind(company)
    .bind(snapshot_date)
    .fetch_one(&mut *conn)
    .await?;
    if has_dirty_range != 0 {
        return Ok(None);
    }

    let sle_sql = covering_prefix_digest_raw_sql(
        company,
        sorted_descendants,
        snapshot_date,
        sle_docstatus_covered,
    );
    let sle_rows = raw_fetch_all_conn(&mut *conn, &sle_sql).await?;
    let Some(sle_row) = sle_rows.first() else {
        return Ok(None);
    };
    let sle_count = row_i64(sle_row, "sle_count");
    let min_posting_date: Option<NaiveDate> = sle_row
        .try_get::<Option<NaiveDate>, _>("min_posting_date")
        .ok()
        .flatten();
    let sle_pk_digest = read_multiset_digest(sle_row, "sle");

    let (day_state_first_date, day_state_count, day_state_dirty_gen_sum, day_state_digest) =
        if sle_count == 0 {
            (None, 0, 0, MultisetDigest::default())
        } else {
            let Some(first_date) = min_posting_date else {
                return Ok(None);
            };
            if first_date > snapshot_date {
                return Ok(None);
            }
            let expected_days = (snapshot_date - first_date).num_days() + 1;
            let ds_row = sqlx::query(&format!(
                "SELECT \
                   COUNT(*) AS `day_count`, \
                   MIN(`posting_date`) AS `min_date`, \
                   MAX(`posting_date`) AS `max_date`, \
                   CAST(COALESCE(SUM(`dirty_generation`), 0) AS SIGNED) AS `dirty_gen_sum`, \
                   COALESCE(BIT_XOR(CRC32(CONCAT_WS(0x1f, `posting_date`, `dirty_generation`, `built_generation`))), 0) AS `ds_xor32`, \
                   COALESCE(BIT_XOR(CRC32C(CONCAT_WS(0x1f, `posting_date`, `dirty_generation`, `built_generation`))), 0) AS `ds_xor32c`, \
                   CAST(COALESCE(SUM(CRC32(CONCAT_WS(0x1f, `posting_date`, `dirty_generation`, `built_generation`))), 0) AS UNSIGNED) AS `ds_sum32`, \
                   CAST(COALESCE(SUM(CRC32C(CONCAT_WS(0x1f, `posting_date`, `dirty_generation`, `built_generation`))), 0) AS UNSIGNED) AS `ds_sum32c`, \
                   CAST(COALESCE(SUM(CASE WHEN `status` = 'clean' AND `built_generation` = `dirty_generation` THEN 0 ELSE 1 END), 0) AS SIGNED) AS `unclean_count` \
                 FROM `{}` \
                 WHERE `company` = ? AND `posting_date` BETWEEN ? AND ?",
                schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
            ))
            .bind(company)
            .bind(first_date)
            .bind(snapshot_date)
            .fetch_one(&mut *conn)
            .await?;
            let day_count = row_i64(&ds_row, "day_count");
            let unclean_count = row_i64(&ds_row, "unclean_count");
            let min_date: Option<NaiveDate> = ds_row.try_get("min_date").ok().flatten();
            let max_date: Option<NaiveDate> = ds_row.try_get("max_date").ok().flatten();
            if unclean_count != 0
                || day_count != expected_days
                || min_date != Some(first_date)
                || max_date != Some(snapshot_date)
            {
                return Ok(None);
            }
            (
                Some(first_date.format("%Y-%m-%d").to_string()),
                day_count,
                row_i64(&ds_row, "dirty_gen_sum"),
                read_multiset_digest(&ds_row, "ds"),
            )
        };

    let item_tuple = "CONCAT_WS(0x1f, `name`, IFNULL(CONCAT('1:', `item_name`), '0:'), IFNULL(CONCAT('1:', `item_group`), '0:'), IFNULL(CONCAT('1:', `stock_uom`), '0:'), COALESCE(`has_serial_no`, 0))";
    let item_sql = format!(
        "SELECT COUNT(*) AS `item_count`, \
         MAX(`modified`) AS `max_modified`, \
         COALESCE(BIT_XOR(CRC32({item_tuple})), 0) AS `item_xor32`, \
         COALESCE(BIT_XOR(CRC32C({item_tuple})), 0) AS `item_xor32c`, \
         CAST(COALESCE(SUM(CRC32({item_tuple})), 0) AS UNSIGNED) AS `item_sum32`, \
         CAST(COALESCE(SUM(CRC32C({item_tuple})), 0) AS UNSIGNED) AS `item_sum32c` \
         FROM `tabItem`"
    );
    let item_rows = raw_fetch_all_conn(&mut *conn, &item_sql).await?;
    let Some(item_row) = item_rows.first() else {
        return Ok(None);
    };
    let item_catalog_count = row_i64(item_row, "item_count");
    let item_catalog_max_modified = item_row
        .try_get::<Option<NaiveDateTime>, _>("max_modified")
        .ok()
        .flatten()
        .map(format_timestamp);
    let item_catalog_digest = read_multiset_digest(item_row, "item");

    Ok(Some(StockSnapshotStamp {
        schema_version: STOCK_SNAPSHOT_SCHEMA_VERSION,
        company: company.to_string(),
        snapshot_date: snapshot_date.format("%Y-%m-%d").to_string(),
        descendants: sorted_descendants.to_vec(),
        rounding_method: rounding_method.as_erpnext_str().to_string(),
        sle_count,
        sle_pk_digest,
        sle_docstatus_covered,
        day_state_first_date,
        day_state_count,
        day_state_dirty_gen_sum,
        day_state_digest,
        completed_repost_count,
        completed_repost_watermark,
        completed_repost_digest,
        item_catalog_count,
        item_catalog_max_modified,
        item_catalog_digest,
        adjustment_vouchers_digest: hash_adjustment_vouchers(adjustment_vouchers),
        reco_counts_digest: hash_reco_counts(reco_counts),
    }))
}

const SB_NATIVE_MAX_BALANCE_KEYS: i64 = 12_000;
const SB_NATIVE_MAX_SCAN_ROWS: i64 = 400_000;

fn resource_budget_exceeded(
    scan_rows: i64,
    scan_keys: i64,
    closing_keys: i64,
    union_keys: Option<i64>,
) -> bool {
    if scan_rows > SB_NATIVE_MAX_SCAN_ROWS || closing_keys > SB_NATIVE_MAX_BALANCE_KEYS {
        return true;
    }
    if scan_keys + closing_keys <= SB_NATIVE_MAX_BALANCE_KEYS {
        return false;
    }
    match union_keys {
        Some(keys) => keys > SB_NATIVE_MAX_BALANCE_KEYS,
        None => true,
    }
}

fn union_key_count_sql(has_warehouse: bool, has_start: bool) -> String {
    let mut sql = String::from(
        "SELECT COUNT(*) AS `union_keys` FROM (\
         SELECT `tabStock Ledger Entry`.`item_code`, `tabStock Ledger Entry`.`warehouse` \
         FROM `tabStock Ledger Entry` \
         WHERE `tabStock Ledger Entry`.`docstatus` < 2 AND `tabStock Ledger Entry`.`is_cancelled` = 0",
    );
    if has_warehouse {
        sql.push_str(
            " AND EXISTS (SELECT `tabWarehouse`.`name` FROM `tabWarehouse` \
             WHERE `tabWarehouse`.`lft` >= ? AND `tabWarehouse`.`rgt` <= ? \
             AND `tabWarehouse`.`name` = `tabStock Ledger Entry`.`warehouse`)",
        );
    }
    if has_start {
        sql.push_str(" AND `tabStock Ledger Entry`.`posting_date` >= ?");
    }
    sql.push_str(" AND `tabStock Ledger Entry`.`posting_date` <= ?");
    sql.push_str(" AND `tabStock Ledger Entry`.`company` = ?");
    sql.push_str(
        " UNION SELECT `tabStock Closing Balance`.`item_code`, `tabStock Closing Balance`.`warehouse` \
         FROM `tabStock Closing Balance` \
         WHERE `tabStock Closing Balance`.`stock_closing_entry` = ?",
    );
    if has_warehouse {
        sql.push_str(
            " AND EXISTS (SELECT `tabWarehouse`.`name` FROM `tabWarehouse` \
             WHERE `tabWarehouse`.`lft` >= ? AND `tabWarehouse`.`rgt` <= ? \
             AND `tabWarehouse`.`name` = `tabStock Closing Balance`.`warehouse`)",
        );
    }
    sql.push_str(") `union_key_source`");
    sql
}

async fn preflight_union_key_count_on_conn(
    conn: &mut MySqlConnection,
    range: Option<(i64, i64)>,
    start_from: Option<NaiveDate>,
    to_date: NaiveDate,
    company: &str,
    closing_name: &str,
) -> Result<i64, EngineError> {
    let sql = union_key_count_sql(range.is_some(), start_from.is_some());
    let mut query = sqlx::query(&sql);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    if let Some(start) = start_from {
        query = query.bind(start);
    }
    query = query.bind(to_date).bind(company).bind(closing_name);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    Ok(row_i64(&query.fetch_one(conn).await?, "union_keys"))
}

fn scan_count_sql(has_warehouse: bool, has_start: bool) -> String {
    let mut sql = String::from(
        "SELECT COUNT(*) AS `scan_rows`, \
         COUNT(DISTINCT `tabStock Ledger Entry`.`item_code`, `tabStock Ledger Entry`.`warehouse`) AS `scan_keys` \
         FROM `tabStock Ledger Entry` \
         WHERE `tabStock Ledger Entry`.`docstatus` < 2 AND `tabStock Ledger Entry`.`is_cancelled` = 0",
    );
    if has_warehouse {
        sql.push_str(
            " AND EXISTS (SELECT `tabWarehouse`.`name` FROM `tabWarehouse` \
             WHERE `tabWarehouse`.`lft` >= ? AND `tabWarehouse`.`rgt` <= ? \
             AND `tabWarehouse`.`name` = `tabStock Ledger Entry`.`warehouse`)",
        );
    }
    if has_start {
        sql.push_str(" AND `tabStock Ledger Entry`.`posting_date` >= ?");
    }
    sql.push_str(" AND `tabStock Ledger Entry`.`posting_date` <= ?");
    sql.push_str(" AND `tabStock Ledger Entry`.`company` = ?");
    sql
}

async fn preflight_scan_counts_on_conn(
    conn: &mut MySqlConnection,
    range: Option<(i64, i64)>,
    start_from: Option<NaiveDate>,
    to_date: NaiveDate,
    company: &str,
) -> Result<(i64, i64), EngineError> {
    let sql = scan_count_sql(range.is_some(), start_from.is_some());
    let mut query = sqlx::query(&sql);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    if let Some(start) = start_from {
        query = query.bind(start);
    }
    query = query.bind(to_date).bind(company);
    let row = query.fetch_one(conn).await?;
    Ok((row_i64(&row, "scan_rows"), row_i64(&row, "scan_keys")))
}

async fn preflight_closing_key_count_on_conn(
    conn: &mut MySqlConnection,
    closing_name: &str,
    range: Option<(i64, i64)>,
) -> Result<i64, EngineError> {
    let mut sql = String::from(
        "SELECT COUNT(*) AS `closing_keys` FROM `tabStock Closing Balance` \
         WHERE `tabStock Closing Balance`.`stock_closing_entry` = ?",
    );
    if range.is_some() {
        sql.push_str(
            " AND EXISTS (SELECT `tabWarehouse`.`name` FROM `tabWarehouse` \
             WHERE `tabWarehouse`.`lft` >= ? AND `tabWarehouse`.`rgt` <= ? \
             AND `tabWarehouse`.`name` = `tabStock Closing Balance`.`warehouse`)",
        );
    }
    let mut query = sqlx::query(&sql).bind(closing_name);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    Ok(row_i64(&query.fetch_one(conn).await?, "closing_keys"))
}

fn decode_sle(row: &MySqlRow) -> Result<SleEntry, EngineError> {
    Ok(SleEntry {
        item_code: string_val(row, "item_code"),
        warehouse: string_val(row, "warehouse"),
        posting_date: row.try_get("posting_date")?,
        posting_datetime: row
            .try_get::<Option<NaiveDateTime>, _>("posting_datetime")
            .ok()
            .flatten(),
        creation: row
            .try_get::<Option<NaiveDateTime>, _>("creation")
            .ok()
            .flatten(),
        actual_qty: decimal_val(row, "actual_qty"),
        valuation_rate: decimal_val(row, "valuation_rate"),
        company: string_val(row, "company"),
        voucher_type: string_val(row, "voucher_type"),
        qty_after_transaction: decimal_val(row, "qty_after_transaction"),
        stock_value_difference: decimal_val(row, "stock_value_difference"),
        voucher_no: string_val(row, "voucher_no"),
        stock_value: decimal_val(row, "stock_value"),
        batch_no: string_val(row, "batch_no"),
        serial_no: string_val(row, "serial_no"),
        serial_and_batch_bundle: string_val(row, "serial_and_batch_bundle"),
        voucher_detail_no: string_val(row, "voucher_detail_no"),
        is_adjustment_entry: row_i64(row, "is_adjustment_entry") != 0,
        item_group: string_opt(row, "item_group"),
        stock_uom: string_opt(row, "stock_uom"),
        item_name: string_opt(row, "item_name"),
    })
}

fn is_adjustment(entry: &SleEntry, vouchers: &HashSet<String>) -> bool {
    entry.is_adjustment_entry
        && entry.voucher_type == "Stock Reconciliation"
        && vouchers.contains(&entry.voucher_no)
}

fn merge_adjustment(merged: &mut SleEntry, entry: &SleEntry) {
    merged.actual_qty = flt(merged.actual_qty, None, RoundingMethod::BankersLegacy)
        + flt(entry.actual_qty, None, RoundingMethod::BankersLegacy);
    merged.stock_value_difference = flt(
        merged.stock_value_difference,
        None,
        RoundingMethod::BankersLegacy,
    ) + flt(
        entry.stock_value_difference,
        None,
        RoundingMethod::BankersLegacy,
    );
    merged.qty_after_transaction = entry.qty_after_transaction;
    merged.stock_value = entry.stock_value;
    merged.valuation_rate = entry.valuation_rate;
}

fn process_entry(
    map: &mut BalanceMap,
    entry: &SleEntry,
    currency: &str,
    opening_vouchers: &HashMap<String, HashSet<String>>,
    reco_counts: &HashMap<String, f64>,
    adjustment_vouchers: &HashSet<String>,
    settings: &NumericSettings,
    from_date: NaiveDate,
    to_date: NaiveDate,
) {
    let idx = map.ensure_entry(entry, currency);
    let prior_bal_qty = map.rows[idx].bal_qty;
    let prior_bal_val = map.rows[idx].bal_val;
    let reconciled_balance = if entry.is_adjustment_entry {
        is_adjustment(entry, adjustment_vouchers)
    } else {
        true
    };
    let reconciliation_shape = entry.voucher_type == "Stock Reconciliation"
        && reconciled_balance
        && (entry.batch_no.is_empty()
            || !entry.serial_no.is_empty()
            || !entry.serial_and_batch_bundle.is_empty());

    let qty_diff;
    let value_diff;
    if reconciliation_shape {
        if !entry.serial_no.is_empty()
            && reco_counts.contains_key(&entry.voucher_detail_no)
        {
            let current_qty = reco_counts
                .get(&entry.voucher_detail_no)
                .copied()
                .unwrap_or(0.0);
            map.rows[idx].opening_qty -= current_qty;
            map.rows[idx].bal_qty = 0.0;
            qty_diff = flt(entry.actual_qty, None, settings.rounding_method);
            value_diff = flt(
                entry.stock_value_difference,
                None,
                settings.rounding_method,
            );
        } else {
            qty_diff = flt(
                entry.qty_after_transaction,
                None,
                settings.rounding_method,
            ) - flt(prior_bal_qty, None, settings.rounding_method);
            value_diff = flt(entry.stock_value, None, settings.rounding_method)
                - flt(prior_bal_val, None, settings.rounding_method);
        }
    } else {
        qty_diff = flt(entry.actual_qty, None, settings.rounding_method);
        value_diff = flt(
            entry.stock_value_difference,
            None,
            settings.rounding_method,
        );
    }

    let opening = opening_vouchers
        .get(&entry.voucher_type)
        .is_some_and(|vouchers| vouchers.contains(&entry.voucher_no));
    if entry.posting_date < from_date || opening {
        map.rows[idx].opening_qty += qty_diff;
        map.rows[idx].opening_val += value_diff;
    } else if entry.posting_date >= from_date
        && entry.posting_date <= to_date
    {
        if flt(qty_diff, Some(settings.float_precision), settings.rounding_method) >= 0.0 {
            map.rows[idx].in_qty += qty_diff;
        } else {
            map.rows[idx].out_qty += qty_diff.abs();
        }
        if flt(value_diff, Some(settings.float_precision), settings.rounding_method) >= 0.0 {
            map.rows[idx].in_val += value_diff;
        } else {
            map.rows[idx].out_val += value_diff.abs();
        }
    }

    map.rows[idx].val_rate = entry.valuation_rate;
    map.rows[idx].bal_qty += qty_diff;
    map.rows[idx].bal_val += value_diff;
}


fn currency_may_parse_as_number(currency: &str) -> bool {
    let lowered = currency.to_ascii_lowercase();
    currency.chars().any(|c| c.is_ascii_digit()) || lowered.contains("inf") || lowered.contains("nan")
}

fn round_and_filter_rows(
    map: &mut BalanceMap,
    settings: &NumericSettings,
) {
    let mut retained = Vec::with_capacity(map.rows.len());
    let mut new_index = HashMap::with_capacity(map.rows.len());
    for row in map.rows.drain(..) {
        let mut row = row;
        let mut no_transactions = true;
        row.currency = 0.0;
        for field in STOCK_NUMERIC_FIELDS {
            let value = match field {
                "opening_qty" => row.opening_qty,
                "opening_val" => row.opening_val,
                "in_qty" => row.in_qty,
                "in_val" => row.in_val,
                "out_qty" => row.out_qty,
                "out_val" => row.out_val,
                "bal_qty" => row.bal_qty,
                "bal_val" => row.bal_val,
                "val_rate" => row.val_rate,
                _ => 0.0,
            };
            let rounded = flt(
                value,
                Some(settings.float_precision),
                settings.rounding_method,
            );
            match field {
                "opening_qty" => row.opening_qty = rounded,
                "opening_val" => row.opening_val = rounded,
                "in_qty" => row.in_qty = rounded,
                "in_val" => row.in_val = rounded,
                "out_qty" => row.out_qty = rounded,
                "out_val" => row.out_val = rounded,
                "bal_qty" => row.bal_qty = rounded,
                "bal_val" => row.bal_val = rounded,
                "val_rate" => row.val_rate = rounded,
                _ => {}
            }
            if field != "val_rate" && rounded != 0.0 {
                no_transactions = false;
            }
        }
        if !no_transactions {
            let key = (row.item_code.clone(), row.warehouse.clone());
            new_index.insert(key, retained.len());
            retained.push(row);
        }
    }
    map.rows = retained;
    map.index = new_index;
}

pub(crate) fn json_float(value: f64) -> Value {
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn balance_json(row: &BalanceRow) -> Value {
    let mut out = Map::new();
    out.insert("item_code".into(), Value::String(row.item_code.clone()));
    out.insert("warehouse".into(), Value::String(row.warehouse.clone()));
    out.insert(
        "item_group".into(),
        row.item_group
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    out.insert("company".into(), Value::String(row.company.clone()));
    out.insert("currency".into(), json_float(row.currency));
    out.insert(
        "stock_uom".into(),
        row.stock_uom
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    out.insert(
        "item_name".into(),
        row.item_name
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    out.insert("opening_qty".into(), json_float(row.opening_qty));
    out.insert("opening_val".into(), json_float(row.opening_val));
    out.insert("in_qty".into(), json_float(row.in_qty));
    out.insert("in_val".into(), json_float(row.in_val));
    out.insert("out_qty".into(), json_float(row.out_qty));
    out.insert("out_val".into(), json_float(row.out_val));
    out.insert("bal_qty".into(), json_float(row.bal_qty));
    out.insert("bal_val".into(), json_float(row.bal_val));
    out.insert("val_rate".into(), json_float(row.val_rate));
    out.insert("reserved_stock".into(), json_float(row.reserved_stock));
    Value::Object(out)
}

fn insert_col(col: &mut Map<String, Value>, label: &str, fieldname: &str) {
    col.insert("label".into(), Value::String(label.into()));
    col.insert("fieldname".into(), Value::String(fieldname.into()));
}

fn simple_col(label: &str, fieldname: &str, width: i64) -> Value {
    let mut col = Map::new();
    insert_col(&mut col, label, fieldname);
    col.insert("width".into(), Value::Number(width.into()));
    Value::Object(col)
}

fn link_col(label: &str, fieldname: &str, options: &str, width: i64) -> Value {
    let mut col = Map::new();
    insert_col(&mut col, label, fieldname);
    col.insert("fieldtype".into(), Value::String("Link".into()));
    col.insert("options".into(), Value::String(options.into()));
    col.insert("width".into(), Value::Number(width.into()));
    Value::Object(col)
}

fn numeric_col(
    label: &str,
    fieldname: &str,
    fieldtype: &str,
    width: i64,
    convertible: Option<&str>,
    options: Option<Value>,
) -> Value {
    let mut col = Map::new();
    insert_col(&mut col, label, fieldname);
    col.insert("fieldtype".into(), Value::String(fieldtype.into()));
    col.insert("width".into(), Value::Number(width.into()));
    if let Some(convertible) = convertible {
        col.insert("convertible".into(), Value::String(convertible.into()));
    }
    if let Some(options) = options {
        col.insert("options".into(), options);
    }
    Value::Object(col)
}

fn stock_columns(filters: &StockFilters) -> Vec<Value> {
    let valuation_type = filters
        .valuation_field_type
        .clone()
        .unwrap_or_else(|| "Currency".to_string());
    let valuation_options = if valuation_type == "Currency" {
        Value::String("Company:company:default_currency".into())
    } else {
        Value::Null
    };
    vec![
        link_col("Item", "item_code", "Item", 100),
        simple_col("Item Name", "item_name", 150),
        link_col("Item Group", "item_group", "Item Group", 100),
        link_col("Warehouse", "warehouse", "Warehouse", 100),
        link_col("Stock UOM", "stock_uom", "UOM", 90),
        numeric_col("Balance Qty", "bal_qty", "Float", 100, Some("qty"), None),
        numeric_col(
            "Balance Value",
            "bal_val",
            "Currency",
            100,
            None,
            Some(Value::String("Company:company:default_currency".into())),
        ),
        numeric_col("Opening Qty", "opening_qty", "Float", 100, Some("qty"), None),
        numeric_col(
            "Opening Value",
            "opening_val",
            "Currency",
            110,
            None,
            Some(Value::String("Company:company:default_currency".into())),
        ),
        numeric_col("In Qty", "in_qty", "Float", 80, Some("qty"), None),
        numeric_col("In Value", "in_val", "Float", 80, None, None),
        numeric_col("Out Qty", "out_qty", "Float", 80, Some("qty"), None),
        numeric_col("Out Value", "out_val", "Float", 80, None, None),
        numeric_col(
            "Valuation Rate",
            "val_rate",
            &valuation_type,
            90,
            Some("rate"),
            Some(valuation_options),
        ),
        numeric_col("Reserved Stock", "reserved_stock", "Float", 80, Some("qty"), None),
        link_col("Company", "company", "Company", 100),
    ]
}

#[derive(Clone, Copy, PartialEq)]
enum TotalKind {
    Numeric,
    CurrencyLink,
    Other,
}

struct TotalAccumulator {
    kinds: Vec<TotalKind>,
    fieldnames: Vec<String>,
    sums: Vec<f64>,
    accumulated: Vec<bool>,
    link_first: Vec<Option<Value>>,
}

impl TotalAccumulator {
    fn new(columns: &[Value]) -> Self {
        let mut kinds = Vec::with_capacity(columns.len());
        let mut fieldnames = Vec::with_capacity(columns.len());
        for col in columns {
            let fieldtype = col.get("fieldtype").and_then(Value::as_str).unwrap_or("");
            let fieldname = col.get("fieldname").and_then(Value::as_str).unwrap_or("");
            let kind = if matches!(fieldtype, "Currency" | "Int" | "Float" | "Percent" | "Duration")
            {
                TotalKind::Numeric
            } else if fieldtype == "Link"
                && col.get("options").and_then(Value::as_str) == Some("Currency")
            {
                TotalKind::CurrencyLink
            } else {
                TotalKind::Other
            };
            kinds.push(kind);
            fieldnames.push(fieldname.to_string());
        }
        let len = columns.len();
        Self {
            kinds,
            fieldnames,
            sums: vec![0.0; len],
            accumulated: vec![false; len],
            link_first: vec![None; len],
        }
    }

    fn fold(&mut self, row: &Value) {
        for idx in 0..self.kinds.len() {
            match self.kinds[idx] {
                TotalKind::Numeric => {
                    let cell = row
                        .get(self.fieldnames[idx].as_str())
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    if cell != 0.0 {
                        self.sums[idx] += cell;
                        self.accumulated[idx] = true;
                    }
                }
                TotalKind::CurrencyLink => {
                    if self.link_first[idx].is_none() {
                        self.link_first[idx] = row.get(self.fieldnames[idx].as_str()).cloned();
                    }
                }
                TotalKind::Other => {}
            }
        }
    }

    fn total_row(&self) -> Vec<Value> {
        let mut total = vec![Value::String(String::new()); self.kinds.len()];
        for idx in 0..self.kinds.len() {
            match self.kinds[idx] {
                TotalKind::Numeric => {
                    if self.accumulated[idx] {
                        total[idx] = json_float(self.sums[idx]);
                    }
                }
                TotalKind::CurrencyLink => {
                    total[idx] = self.link_first[idx].clone().unwrap_or(Value::Null);
                }
                TotalKind::Other => {}
            }
        }
        if !total.is_empty() {
            total[0] = Value::String("Total".into());
        }
        total
    }
}

fn sle_query_sql(has_warehouse: bool, has_start: bool, has_company: bool) -> String {
    let mut sql = String::from(
        "SELECT `tabStock Ledger Entry`.`item_code`, `tabStock Ledger Entry`.`warehouse`, \
         `tabStock Ledger Entry`.`posting_date`, `tabStock Ledger Entry`.`posting_datetime`, \
         `tabStock Ledger Entry`.`creation`, `tabStock Ledger Entry`.`actual_qty`, \
         `tabStock Ledger Entry`.`valuation_rate`, `tabStock Ledger Entry`.`company`, \
         `tabStock Ledger Entry`.`voucher_type`, `tabStock Ledger Entry`.`qty_after_transaction`, \
         `tabStock Ledger Entry`.`stock_value_difference`, `tabStock Ledger Entry`.`voucher_no`, \
         `tabStock Ledger Entry`.`stock_value`, `tabStock Ledger Entry`.`batch_no`, \
         `tabStock Ledger Entry`.`serial_no`, `tabStock Ledger Entry`.`serial_and_batch_bundle`, \
         `tabStock Ledger Entry`.`has_serial_no`, `tabStock Ledger Entry`.`voucher_detail_no`, \
         `tabStock Ledger Entry`.`is_adjustment_entry`, `tabItem`.`item_group`, `tabItem`.`stock_uom`, `tabItem`.`item_name` \
         FROM `tabStock Ledger Entry` JOIN `tabItem` ON `tabStock Ledger Entry`.`item_code` = `tabItem`.`name` \
         WHERE `tabStock Ledger Entry`.`docstatus` < 2 AND `tabStock Ledger Entry`.`is_cancelled` = 0",
    );
    if has_warehouse {
        sql.push_str(
            " AND EXISTS (SELECT `tabWarehouse`.`name` FROM `tabWarehouse` \
             WHERE `tabWarehouse`.`lft` >= ? AND `tabWarehouse`.`rgt` <= ? \
             AND `tabWarehouse`.`name` = `tabStock Ledger Entry`.`warehouse`)",
        );
    }
    if has_start {
        sql.push_str(" AND `tabStock Ledger Entry`.`posting_date` >= ?");
    }
    sql.push_str(" AND `tabStock Ledger Entry`.`posting_date` <= ?");
    if has_company {
        sql.push_str(" AND `tabStock Ledger Entry`.`company` = ?");
    }
    sql.push_str(" ORDER BY `tabStock Ledger Entry`.`posting_datetime`, `tabStock Ledger Entry`.`creation`");
    sql
}

struct CapturedPrefix {
    rows: Vec<StockSnapshotRow>,
    max_posting_datetime: Option<NaiveDateTime>,
    last_adjustment_voucher: Option<String>,
    scanned_rows: i64,
}

enum ReplayOutcome {
    Completed {
        captured: Option<CapturedPrefix>,
    },
    BudgetExceeded,
    BoundaryViolation,
    FirstSeenOrderAmbiguous,
}

#[allow(clippy::too_many_arguments)]
async fn replay_sle_window_on_conn(
    conn: &mut MySqlConnection,
    balances: &mut BalanceMap,
    range: Option<(i64, i64)>,
    start_from: Option<NaiveDate>,
    to_date: NaiveDate,
    company: &str,
    currency: &str,
    opening_vouchers: &HashMap<String, HashSet<String>>,
    reco_counts: &HashMap<String, f64>,
    adjustment_vouchers: &HashSet<String>,
    settings: &NumericSettings,
    from_date: NaiveDate,
    boundary_prev_max_dt: Option<NaiveDateTime>,
    boundary_prev_adj_voucher: Option<&str>,
    max_balance_keys: Option<usize>,
    capture_date: Option<NaiveDate>,
) -> Result<ReplayOutcome, EngineError> {
    let sql = sle_query_sql(range.is_some(), start_from.is_some(), true);
    let mut query = sqlx::query(&sql);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    if let Some(start) = start_from {
        query = query.bind(start);
    }
    query = query.bind(to_date).bind(company);

    let mut stream = query.fetch(conn);
    let mut pending: Option<((String, String, String), SleEntry)> = None;
    let mut flushed_adjustment_keys: HashSet<(String, String, String)> = HashSet::new();
    let mut first_row = true;
    let mut prefix_captured = false;
    let mut prefix_monotone_ok = true;
    let mut prefix_rows_scanned: i64 = 0;
    let mut prefix_max_dt: Option<NaiveDateTime> = boundary_prev_max_dt;
    let mut captured: Option<CapturedPrefix> = None;
    let mut first_seen_ties = FirstSeenTieDetector::with_existing(balances);

    while let Some(row) = stream.try_next().await? {
        let entry = decode_sle(&row)?;
        if first_seen_ties.observe(&entry) {
            return Ok(ReplayOutcome::FirstSeenOrderAmbiguous);
        }

        if let Some(prev_dt) = boundary_prev_max_dt {
            let Some(dt) = entry.posting_datetime else {
                return Ok(ReplayOutcome::BoundaryViolation);
            };
            if dt.date() != entry.posting_date || dt <= prev_dt {
                return Ok(ReplayOutcome::BoundaryViolation);
            }
        }
        if first_row {
            first_row = false;
            if let Some(prev_voucher) = boundary_prev_adj_voucher
                && is_adjustment(&entry, adjustment_vouchers)
                && entry.voucher_no == prev_voucher
            {
                return Ok(ReplayOutcome::BoundaryViolation);
            }
        }

        let adjustment_key = if is_adjustment(&entry, adjustment_vouchers) {
            Some((
                entry.voucher_no.clone(),
                entry.item_code.clone(),
                entry.warehouse.clone(),
            ))
        } else {
            None
        };

        if let Some(cap_date) = capture_date {
            if !prefix_captured && entry.posting_date > cap_date {
                let mut last_adj = None;
                if let Some((pending_key, merged)) = pending.take() {
                    if adjustment_key.as_ref() == Some(&pending_key) {
                        prefix_monotone_ok = false;
                        pending = Some((pending_key, merged));
                    } else {
                        last_adj = Some(pending_key.0);
                        process_entry(
                            balances,
                            &merged,
                            currency,
                            opening_vouchers,
                            reco_counts,
                            adjustment_vouchers,
                            settings,
                            from_date,
                            to_date,
                        );
                    }
                }
                match entry.posting_datetime {
                    Some(dt)
                        if dt.date() == entry.posting_date
                            && prefix_max_dt.is_none_or(|prev| dt > prev) => {}
                    _ => prefix_monotone_ok = false,
                }
                if prefix_monotone_ok && balances.rows.len() <= SB_NATIVE_MAX_BALANCE_KEYS as usize {
                    captured = Some(CapturedPrefix {
                        rows: balances.to_snapshot_rows(),
                        max_posting_datetime: prefix_max_dt,
                        last_adjustment_voucher: last_adj,
                        scanned_rows: prefix_rows_scanned,
                    });
                }
                prefix_captured = true;
            } else if !prefix_captured {
                prefix_rows_scanned += 1;
                match entry.posting_datetime {
                    Some(dt) if dt.date() == entry.posting_date => {
                        prefix_max_dt = Some(prefix_max_dt.map_or(dt, |prev| prev.max(dt)));
                    }
                    _ => prefix_monotone_ok = false,
                }
            } else if entry.posting_date <= cap_date
                || entry.posting_datetime.is_none_or(|dt| {
                    dt.date() != entry.posting_date || prefix_max_dt.is_some_and(|prev| dt <= prev)
                })
            {
                prefix_monotone_ok = false;
            }
        }

        if let Some((pending_key, mut merged)) = pending.take() {
            if adjustment_key.as_ref() == Some(&pending_key) {
                merge_adjustment(&mut merged, &entry);
                pending = Some((pending_key, merged));
                continue;
            }
            if !flushed_adjustment_keys.insert(pending_key.clone()) {
                return Ok(ReplayOutcome::BudgetExceeded);
            }
            process_entry(
                balances,
                &merged,
                currency,
                opening_vouchers,
                reco_counts,
                adjustment_vouchers,
                settings,
                from_date,
                to_date,
            );
            if let Some(cap) = max_balance_keys
                && balances.rows.len() > cap
            {
                return Ok(ReplayOutcome::BudgetExceeded);
            }
        }

        if let Some(key) = adjustment_key {
            if flushed_adjustment_keys.contains(&key) {
                return Ok(ReplayOutcome::BudgetExceeded);
            }
            pending = Some((key, entry));
        } else {
            process_entry(
                balances,
                &entry,
                currency,
                opening_vouchers,
                reco_counts,
                adjustment_vouchers,
                settings,
                from_date,
                to_date,
            );
            if let Some(cap) = max_balance_keys
                && balances.rows.len() > cap
            {
                return Ok(ReplayOutcome::BudgetExceeded);
            }
        }
    }

    let mut eof_last_adj = None;
    if let Some((pending_key, merged)) = pending {
        eof_last_adj = Some(pending_key.0);
        process_entry(
            balances,
            &merged,
            currency,
            opening_vouchers,
            reco_counts,
            adjustment_vouchers,
            settings,
            from_date,
            to_date,
        );
        if let Some(cap) = max_balance_keys
            && balances.rows.len() > cap
        {
            return Ok(ReplayOutcome::BudgetExceeded);
        }
    }

    if capture_date.is_some() && !prefix_captured && prefix_monotone_ok {
        if balances.rows.len() <= SB_NATIVE_MAX_BALANCE_KEYS as usize {
            captured = Some(CapturedPrefix {
                rows: balances.to_snapshot_rows(),
                max_posting_datetime: prefix_max_dt,
                last_adjustment_voucher: eof_last_adj,
                scanned_rows: prefix_rows_scanned,
            });
        }
    }
    if !prefix_monotone_ok {
        captured = None;
    }

    Ok(ReplayOutcome::Completed { captured })
}

fn emit_balances(
    mut balances: BalanceMap,
    reserved: &HashMap<(String, String), f64>,
    filters: &StockFilters,
    settings: &NumericSettings,
    meta: &ReportMeta,
    started: Instant,
    sink: &mut RowSink<'_>,
) -> EngineResult<StockBalanceMeta> {
    round_and_filter_rows(&mut balances, settings);
    let columns = stock_columns(filters);
    let mut totals = TotalAccumulator::new(&columns);
    let mut emitted = 0usize;
    for mut row in balances.rows {
        let raw_reserved = reserved
            .get(&(row.item_code.clone(), row.warehouse.clone()))
            .copied()
            .unwrap_or(0.0);
        row.reserved_stock = flt(raw_reserved, Some(settings.float_precision), settings.rounding_method);
        if !filters.include_zero_stock_items && row.bal_qty == 0.0 && row.bal_val == 0.0 {
            continue;
        }
        let json = balance_json(&row);
        totals.fold(&json);
        sink(json)?;
        emitted += 1;
    }

    if emitted > 0 && meta.add_total_row != 0 {
        sink(Value::Array(totals.total_row()))?;
    }

    Ok(EngineOutcome::handled(StockBalanceMeta {
        columns,
        add_total_row: meta.add_total_row,
        execution_time: started.elapsed().as_secs_f64(),
    }))
}

enum SnapshotAttempt {
    Hit {
        balances: BalanceMap,
        reserved: HashMap<(String, String), f64>,
    },
    BudgetExceeded,
    FirstSeenOrderAmbiguous,
    Miss,
}

#[allow(clippy::too_many_arguments)]
async fn try_snapshot_accelerated_ignore_closing_on_conn(
    conn: &mut MySqlConnection,
    snapshot_dir: &std::path::Path,
    filters: &StockFilters,
    range: Option<(i64, i64)>,
    sorted_descendants: &[String],
    currency: &str,
    settings: &NumericSettings,
    site_today: NaiveDate,
) -> Result<SnapshotAttempt, EngineError> {
    let cutoff = filters.from_date.min(site_today);
    let candidates = list_candidate_dates(snapshot_dir, &filters.company, sorted_descendants, cutoff);
    if candidates.is_empty() {
        return Ok(SnapshotAttempt::Miss);
    }

    let desired_capture = filters
        .from_date
        .checked_sub_days(Days::new(1))
        .filter(|d| *d < site_today);

    let adjustment_vouchers = load_adjustment_vouchers_on_conn(&mut *conn).await?;
    let reco_counts = load_stock_reco_counts_on_conn(&mut *conn, sorted_descendants).await?;

    for snap_date in candidates.into_iter().take(2) {
        let Some(tail_start) = snap_date.checked_add_days(Days::new(1)) else {
            continue;
        };
        let Some(live_stamp) = compute_live_snapshot_stamp(
            &mut *conn,
            &filters.company,
            sorted_descendants,
            snap_date,
            settings.rounding_method,
            &adjustment_vouchers,
            &reco_counts,
        )
        .await?
        else {
            continue;
        };
        let Some(loaded) = try_read_verified_snapshot(snapshot_dir, &live_stamp, snap_date) else {
            continue;
        };
        let tail_rows = covering_tail_row_count(
            &mut *conn,
            &filters.company,
            sorted_descendants,
            tail_start,
            filters.to_date,
        )
        .await?;
        if tail_rows > SB_NATIVE_MAX_SCAN_ROWS {
            return Ok(SnapshotAttempt::BudgetExceeded);
        }

        let opening_vouchers = load_opening_vouchers_on_conn(&mut *conn, filters.to_date).await?;
        let mut balances = BalanceMap::from_snapshot_rows(loaded.rows, currency);
        let capture_newer = desired_capture.filter(|d| *d > snap_date);
        let replay = replay_sle_window_on_conn(
            &mut *conn,
            &mut balances,
            range,
            Some(tail_start),
            filters.to_date,
            &filters.company,
            currency,
            &opening_vouchers,
            &reco_counts,
            &adjustment_vouchers,
            settings,
            filters.from_date,
            loaded.max_posting_datetime,
            loaded.header.last_adjustment_voucher.as_deref(),
            Some(SB_NATIVE_MAX_BALANCE_KEYS as usize),
            capture_newer,
        )
        .await?;

        match replay {
            ReplayOutcome::BudgetExceeded => return Ok(SnapshotAttempt::BudgetExceeded),
            ReplayOutcome::BoundaryViolation => continue,
            ReplayOutcome::FirstSeenOrderAmbiguous => {
                return Ok(SnapshotAttempt::FirstSeenOrderAmbiguous);
            }
            ReplayOutcome::Completed { captured } => {
                if let (Some(new_date), Some(cap)) = (capture_newer, captured)
                    && let Some(new_stamp) = compute_live_snapshot_stamp(
                        &mut *conn,
                        &filters.company,
                        sorted_descendants,
                        new_date,
                        settings.rounding_method,
                        &adjustment_vouchers,
                        &reco_counts,
                    )
                    .await?
                    && new_stamp.sle_count == live_stamp.sle_count + cap.scanned_rows
                {
                    if let Err(err) = write_snapshot_atomic(
                        snapshot_dir,
                        &new_stamp,
                        new_date,
                        cap.max_posting_datetime,
                        cap.last_adjustment_voucher,
                        &cap.rows,
                    ) {
                        tracing::debug!(error = %err, "stock balance snapshot advance write skipped");
                    }
                }
                let reserved = load_reserved_stock_on_conn(&mut *conn, &filters.company, range).await?;
                return Ok(SnapshotAttempt::Hit { balances, reserved });
            }
        }
    }

    Ok(SnapshotAttempt::Miss)
}

pub fn snapshot_target_dates(
    site_today: NaiveDate,
    min_sle_date: NaiveDate,
    max_sle_date: NaiveDate,
) -> Vec<NaiveDate> {
    let mut dates = Vec::new();
    for anchor in [site_today, max_sle_date] {
        for offset in [1_u64, 31_u64] {
            if let Some(d) = anchor.checked_sub_days(Days::new(offset))
                && d >= min_sle_date
                && d < site_today
            {
                dates.push(d);
            }
        }
    }
    dates.sort_unstable();
    dates.dedup();
    dates
}

pub async fn maintain_stock_balance_snapshots(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    site_today: NaiveDate,
    time_budget: StdDuration,
) -> Result<u64, EngineError> {
    let snapshot_dir = resolve_snapshot_dir(config, &config.site_name);
    let companies: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT `name` FROM `{}` ORDER BY `name` ASC",
        schema_catalog::TAB_COMPANY
    ))
    .fetch_all(pool)
    .await?;

    let deadline = Instant::now() + time_budget;
    let mut built_count: u64 = 0;

    for company in companies {
        if Instant::now() >= deadline {
            break;
        }
        let warehouses: Vec<String> = sqlx::query_scalar(
            "SELECT `name` FROM `tabWarehouse` \
             WHERE `company` = ? AND `is_group` = 0 ORDER BY `name` ASC",
        )
        .bind(&company)
        .fetch_all(pool)
        .await?;

        for warehouse in warehouses {
            if Instant::now() >= deadline {
                break;
            }
            if warehouse.is_empty() {
                continue;
            }

            let bounds_sql = format!(
                "SELECT MIN(`posting_date`) AS `min_d`, MAX(`posting_date`) AS `max_d` \
                 FROM `tabStock Ledger Entry` \
                 WHERE `company` = {} AND `is_cancelled` = 0 AND `warehouse` = {}",
                sql_quote(&company),
                sql_quote(&warehouse),
            );
            let bounds_rows = raw_fetch_all_pool(pool, &bounds_sql).await?;
            let Some(bounds) = bounds_rows.first() else {
                continue;
            };
            let min_d: Option<NaiveDate> = bounds.try_get("min_d").ok().flatten();
            let max_d: Option<NaiveDate> = bounds.try_get("max_d").ok().flatten();
            let (Some(min_sle_date), Some(max_sle_date)) = (min_d, max_d) else {
                continue;
            };

            let targets = snapshot_target_dates(site_today, min_sle_date, max_sle_date);
            for target_date in targets {
                if Instant::now() >= deadline {
                    break;
                }
                let Some(virtual_from) = target_date.checked_add_days(Days::new(1)) else {
                    continue;
                };
                let mut tx = begin_repeatable_read_ro(pool).await?;

                let build_res: Result<bool, EngineError> = async {
                    let Some(settings) = load_numeric_settings_on_conn(&mut *tx).await? else {
                        return Ok(false);
                    };
                    let Some(currency) = company_currency_on_conn(&mut *tx, &company).await? else {
                        return Ok(false);
                    };
                    let Some(range) =
                        warehouse_range_on_conn(&mut *tx, Some(warehouse.as_str())).await?
                    else {
                        return Ok(false);
                    };
                    let mut descendants = warehouse_descendants_on_conn(&mut *tx, Some(range)).await?;
                    descendants.sort_unstable();
                    if descendants.is_empty() || descendants.len() > SB_SNAPSHOT_MAX_DESCENDANTS {
                        return Ok(false);
                    }

                    let adjustment_vouchers = load_adjustment_vouchers_on_conn(&mut *tx).await?;
                    let reco_counts =
                        load_stock_reco_counts_on_conn(&mut *tx, &descendants).await?;
                    let Some(target_stamp) = compute_live_snapshot_stamp(
                        &mut *tx,
                        &company,
                        &descendants,
                        target_date,
                        settings.rounding_method,
                        &adjustment_vouchers,
                        &reco_counts,
                    )
                    .await?
                    else {
                        return Ok(false);
                    };
                    if try_read_verified_snapshot(&snapshot_dir, &target_stamp, target_date)
                        .is_some()
                    {
                        return Ok(false);
                    }

                    let mut base_loaded = None;
                    let mut base_sle_count = 0_i64;
                    let mut base_start = None;
                    for prev_date in
                        list_candidate_dates(&snapshot_dir, &company, &descendants, target_date)
                            .into_iter()
                            .take(2)
                    {
                        if let Some(prev_stamp) = compute_live_snapshot_stamp(
                            &mut *tx,
                            &company,
                            &descendants,
                            prev_date,
                            settings.rounding_method,
                            &adjustment_vouchers,
                            &reco_counts,
                        )
                        .await?
                            && let Some(prev) =
                                try_read_verified_snapshot(&snapshot_dir, &prev_stamp, prev_date)
                            && let Some(next_day) = prev_date.checked_add_days(Days::new(1))
                        {
                            base_sle_count = prev_stamp.sle_count;
                            base_start = Some(next_day);
                            base_loaded = Some(prev);
                            break;
                        }
                    }

                    let expected_scan_rows = match base_start {
                        Some(start) => {
                            covering_tail_row_count(
                                &mut *tx,
                                &company,
                                &descendants,
                                start,
                                target_date,
                            )
                            .await?
                        }
                        None => target_stamp.sle_count,
                    };
                    if expected_scan_rows > SB_NATIVE_MAX_SCAN_ROWS {
                        return Ok(false);
                    }

                    let (mut balances, prev_max_dt, prev_adj) = match base_loaded {
                        Some(prev) => (
                            BalanceMap::from_snapshot_rows(prev.rows, &currency),
                            prev.max_posting_datetime,
                            prev.header.last_adjustment_voucher,
                        ),
                        None => (BalanceMap::default(), None, None),
                    };

                    let empty_opening = HashMap::new();
                    let replay = replay_sle_window_on_conn(
                        &mut *tx,
                        &mut balances,
                        Some(range),
                        base_start,
                        target_date,
                        &company,
                        &currency,
                        &empty_opening,
                        &reco_counts,
                        &adjustment_vouchers,
                        &settings,
                        virtual_from,
                        prev_max_dt,
                        prev_adj.as_deref(),
                        Some(SB_NATIVE_MAX_BALANCE_KEYS as usize),
                        Some(target_date),
                    )
                    .await?;

                    let ReplayOutcome::Completed {
                        captured: Some(cap),
                    } = replay
                    else {
                        return Ok(false);
                    };
                    if base_sle_count + cap.scanned_rows != target_stamp.sle_count {
                        return Ok(false);
                    }

                    match write_snapshot_atomic(
                        &snapshot_dir,
                        &target_stamp,
                        target_date,
                        cap.max_posting_datetime,
                        cap.last_adjustment_voucher,
                        &cap.rows,
                    ) {
                        Ok(_) => Ok(true),
                        Err(err) => {
                            tracing::debug!(error = %err, "scheduler stock snapshot write skipped");
                            Ok(false)
                        }
                    }
                }
                .await;

                let _ = tx.rollback().await;

                if build_res? {
                    built_count += 1;
                }
            }
        }
    }

    Ok(built_count)
}

pub struct StockBalanceMeta {
    pub columns: Vec<Value>,
    pub add_total_row: i64,
    pub execution_time: f64,
}

type RowSink<'a> = dyn FnMut(Value) -> Result<(), EngineError> + Send + 'a;

pub async fn run_stock_balance_report(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    auth: &AuthContext,
    req: &QueryReportRequest,
) -> EngineResult<QueryReportResponse> {
    let mut rows: Vec<Value> = Vec::new();
    let mut sink = |row: Value| -> Result<(), EngineError> {
        rows.push(row);
        Ok(())
    };
    let outcome = execute_stock_balance(pool, config, auth, req, &mut sink).await?;
    Ok(match outcome {
        EngineOutcome::Fallback(reason) => EngineOutcome::Fallback(reason),
        EngineOutcome::Handled(meta) => EngineOutcome::handled(QueryReportResponse {
            result: rows,
            columns: meta.columns,
            message: None,
            chart: None,
            report_summary: None,
            skip_total_row: Value::from(0),
            status: None,
            execution_time: meta.execution_time,
            add_total_row: if meta.add_total_row != 0 { 1 } else { 0 },
        }),
    })
}

pub async fn run_stock_balance_report_spooled(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    auth: &AuthContext,
    req: &QueryReportRequest,
) -> EngineResult<QueryReportSpool> {
    let mut writer = match QueryReportJsonSpoolWriter::create("stock-balance") {
        Ok(writer) => writer,
        Err(error) => {
            tracing::warn!(error = %error, "stock balance spool unavailable");
            return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                "query_report_spool_unavailable".to_owned(),
            )));
        }
    };
    let mut sink = |row: Value| -> Result<(), EngineError> { writer.write_result_row(&row) };
    let outcome = execute_stock_balance(pool, config, auth, req, &mut sink).await?;
    match outcome {
        EngineOutcome::Fallback(reason) => Ok(EngineOutcome::Fallback(reason)),
        EngineOutcome::Handled(meta) => {
            let path = writer.finish(
                &meta.columns,
                meta.execution_time,
                if meta.add_total_row != 0 { 1 } else { 0 },
            )?;
            Ok(EngineOutcome::handled(QueryReportSpool {
                file_path: path.to_string_lossy().into_owned(),
            }))
        }
    }
}

async fn execute_stock_balance(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    auth: &AuthContext,
    req: &QueryReportRequest,
    sink: &mut RowSink<'_>,
) -> EngineResult<StockBalanceMeta> {
    let started = Instant::now();
    let Some(filter_map) = req.filters.as_object() else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let Some(filters) = parse_stock_filters(filter_map) else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let Some(meta) = load_report_meta(pool).await? else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    if meta.ref_doctype != "Stock Ledger Entry"
        || meta.report_type != "Script Report"
        || meta.disabled
        || meta.snapshot_report
        || meta
            .custom_json
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || (meta.prepared_report && !req.ignore_prepared_report)
    {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if !inventory_dimensions_empty(pool).await?
        || !language_is_english(pool, auth).await?
        || link_titles_may_apply(pool, STOCK_BALANCE_LINK_DOCTYPES).await?
    {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if let Err(reason) = authorize_stock_balance(pool, auth, filter_map).await? {
        return Ok(EngineOutcome::fallback(reason));
    }
    let snapshot_dir = resolve_snapshot_dir(config, &config.site_name);
    let mut tx = begin_repeatable_read_ro(pool).await?;

    let Some(currency) = company_currency_on_conn(&mut *tx, &filters.company).await? else {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    if currency_may_parse_as_number(&currency) {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    let Some(settings) = load_numeric_settings_on_conn(&mut *tx).await? else {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let range = warehouse_range_on_conn(&mut *tx, filters.warehouse.as_deref()).await?;
    if filters.warehouse.is_some() && range.is_none() {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    let descendants = warehouse_descendants_on_conn(&mut *tx, range).await?;

    let mut sorted_descendants = descendants.clone();
    sorted_descendants.sort_unstable();
    let snapshot_eligible = filters.ignore_closing_balance
        && !sorted_descendants.is_empty()
        && sorted_descendants.len() <= SB_SNAPSHOT_MAX_DESCENDANTS;
    let site_today = if snapshot_eligible {
        Some(site_now_on_conn(&mut *tx).await?.1)
    } else {
        None
    };

    if let Some(today) = site_today {
        match try_snapshot_accelerated_ignore_closing_on_conn(
            &mut *tx,
            &snapshot_dir,
            &filters,
            range,
            &sorted_descendants,
            &currency,
            &settings,
            today,
        )
        .await?
        {
            SnapshotAttempt::Hit { balances, reserved } => {
                tx.rollback().await?;
                return emit_balances(balances, &reserved, &filters, &settings, &meta, started, sink);
            }
            SnapshotAttempt::BudgetExceeded => {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
                    "stock balance shape exceeds native resource budget".into(),
                )));
            }
            SnapshotAttempt::FirstSeenOrderAmbiguous => {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
                    "stock balance first-seen row order is ambiguous".into(),
                )));
            }
            SnapshotAttempt::Miss => {}
        }
    }

    let mut start_from = None;
    let mut closing = None;
    if !filters.ignore_closing_balance {
        closing = closing_entry_on_conn(&mut *tx, &filters.company, filters.from_date).await?;
        if let Some((_, to_date)) = &closing {
            start_from = to_date.checked_add_days(Days::new(1));
        }
    }

    let closing_name = closing.as_ref().map(|(name, _)| name.as_str());
    let closing_keys = match closing_name {
        Some(name) => preflight_closing_key_count_on_conn(&mut *tx, name, range).await?,
        None => 0,
    };
    let mut union_keys = None;
    let (scan_rows, scan_keys) = if closing_keys > SB_NATIVE_MAX_BALANCE_KEYS {
        (0, 0)
    } else {
        let counts = preflight_scan_counts_on_conn(
            &mut *tx,
            range,
            start_from,
            filters.to_date,
            &filters.company,
        )
        .await?;
        if counts.0 <= SB_NATIVE_MAX_SCAN_ROWS
            && counts.1 + closing_keys > SB_NATIVE_MAX_BALANCE_KEYS
            && closing_keys > 0
        {
            if let Some(name) = closing_name {
                union_keys = Some(
                    preflight_union_key_count_on_conn(
                        &mut *tx,
                        range,
                        start_from,
                        filters.to_date,
                        &filters.company,
                        name,
                    )
                    .await?,
                );
            }
        }
        counts
    };
    if resource_budget_exceeded(scan_rows, scan_keys, closing_keys, union_keys) {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "stock balance shape exceeds native resource budget".into(),
        )));
    }

    let capture_date = site_today.and_then(|today| {
        filters
            .from_date
            .checked_sub_days(Days::new(1))
            .filter(|d| *d < today)
    });

    let mut balances = BalanceMap::default();
    if let Some((closing_name, _)) = &closing {
        let mut sql = String::from(
            "SELECT `tabStock Closing Balance`.* FROM `tabStock Closing Balance` \
             JOIN `tabItem` ON `tabStock Closing Balance`.`item_code` = `tabItem`.`name` \
             WHERE `tabStock Closing Balance`.`stock_closing_entry` = ? \
               AND (`tabStock Closing Balance`.`inventory_dimension_key` IS NULL OR `tabStock Closing Balance`.`inventory_dimension_key` = '')",
        );
        if range.is_some() {
            sql.push_str(
                " AND EXISTS (SELECT `tabWarehouse`.`name` FROM `tabWarehouse` \
                 WHERE `tabWarehouse`.`lft` >= ? AND `tabWarehouse`.`rgt` <= ? \
                 AND `tabWarehouse`.`name` = `tabStock Closing Balance`.`warehouse`)",
            );
        }
        let mut query = sqlx::query(&sql).bind(closing_name);
        if let Some((lft, rgt)) = range {
            query = query.bind(lft).bind(rgt);
        }
        let mut stream = query.fetch(&mut *tx);
        while let Some(row) = stream.try_next().await? {
            if !string_val(&row, "batch_no").is_empty() {
                continue;
            }
            let actual_qty = decimal_val(&row, "actual_qty");
            let stock_value_difference = decimal_val(&row, "stock_value_difference");
            balances.upsert_closing(BalanceRow::from_closing(
                string_val(&row, "item_code"),
                string_val(&row, "warehouse"),
                string_opt(&row, "item_group"),
                string_val(&row, "company"),
                string_opt(&row, "stock_uom"),
                string_opt(&row, "item_name"),
                actual_qty,
                stock_value_difference,
                &currency,
            ));
        }
    }

    let opening_vouchers = load_opening_vouchers_on_conn(&mut *tx, filters.to_date).await?;
    let reco_counts = load_stock_reco_counts_on_conn(&mut *tx, &descendants).await?;
    let adjustment_vouchers = load_adjustment_vouchers_on_conn(&mut *tx).await?;

    let replay = replay_sle_window_on_conn(
        &mut *tx,
        &mut balances,
        range,
        start_from,
        filters.to_date,
        &filters.company,
        &currency,
        &opening_vouchers,
        &reco_counts,
        &adjustment_vouchers,
        &settings,
        filters.from_date,
        None,
        None,
        None,
        capture_date,
    )
    .await?;

    if matches!(&replay, ReplayOutcome::FirstSeenOrderAmbiguous) {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "stock balance first-seen row order is ambiguous".into(),
        )));
    }

    if let (Some(cap_date), ReplayOutcome::Completed { captured: Some(cap) }) =
        (capture_date, replay)
        && let Some(live_stamp) = compute_live_snapshot_stamp(
            &mut *tx,
            &filters.company,
            &sorted_descendants,
            cap_date,
            settings.rounding_method,
            &adjustment_vouchers,
            &reco_counts,
        )
        .await?
        && live_stamp.sle_count == cap.scanned_rows
    {
        if let Err(err) = write_snapshot_atomic(
            &snapshot_dir,
            &live_stamp,
            cap_date,
            cap.max_posting_datetime,
            cap.last_adjustment_voucher,
            &cap.rows,
        ) {
            tracing::debug!(error = %err, "stock balance read-through snapshot write skipped");
        }
    }

    let reserved = load_reserved_stock_on_conn(&mut *tx, &filters.company, range).await?;
    tx.rollback().await?;

    emit_balances(balances, &reserved, &filters, &settings, &meta, started, sink)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_like_currency_names_fall_back() {
        assert!(currency_may_parse_as_number("123"));
        assert!(currency_may_parse_as_number("1e3"));
        assert!(currency_may_parse_as_number("Infinity"));
        assert!(currency_may_parse_as_number("NaN"));
        assert!(!currency_may_parse_as_number("MMK"));
        assert!(!currency_may_parse_as_number("USD"));
    }
    use serde_json::json;

    #[test]
    fn unsupported_truthy_filter_is_rejected() {
        let filters = json!({
            "company": "Khit Me Distribution",
            "from_date": "2026-11-26",
            "to_date": "2026-11-26",
            "item_code": "ITEM-1"
        });
        assert!(parse_stock_filters(filters.as_object().unwrap()).is_none());
    }

    #[test]
    fn falsey_unsupported_filter_is_ignored() {
        let filters = json!({
            "company": "Khit Me Distribution",
            "from_date": "2026-11-26",
            "to_date": "2026-11-26",
            "show_stock_ageing_data": 0,
            "ignore_closing_balance": 1
        });
        let parsed = parse_stock_filters(filters.as_object().unwrap()).unwrap();
        assert!(parsed.ignore_closing_balance);
    }

    #[test]
    fn currency_replicates_stock_balance_string_rounding() {
        assert_eq!(string_flt("MMK"), 0.0);
    }

    fn total_row_for(rows: &[Value], columns: &[Value]) -> Vec<Value> {
        let mut acc = TotalAccumulator::new(columns);
        for row in rows {
            acc.fold(row);
        }
        acc.total_row()
    }

    #[test]
    fn total_row_sums_in_column_order() {
        let columns = stock_columns(&StockFilters {
            company: "C".into(),
            warehouse: None,
            from_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            to_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            ignore_closing_balance: false,
            include_zero_stock_items: false,
            valuation_field_type: None,
        });
        let rows = vec![json!({"bal_qty": 1.5, "bal_val": 2.5, "opening_qty": 1.0, "reserved_stock": 0.0})];
        let total = total_row_for(&rows, &columns);
        assert_eq!(total[0], json!("Total"));
        assert_eq!(total[5], json!(1.5));
        assert_eq!(total[6], json!(2.5));
        assert_eq!(total[14], json!(""));
    }

    #[test]
    fn total_row_materializes_zero_sum_when_nonzero_cells_cancel() {
        let columns = stock_columns(&StockFilters {
            company: "C".into(),
            warehouse: None,
            from_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            to_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            ignore_closing_balance: false,
            include_zero_stock_items: false,
            valuation_field_type: None,
        });
        let rows = vec![json!({"reserved_stock": 4.0}), json!({"reserved_stock": -4.0})];
        let total = total_row_for(&rows, &columns);
        assert_eq!(total[14], json!(0.0));
    }

    #[test]
    fn reserved_stock_sql_binds_constant_placeholders() {
        let unfiltered = reserved_stock_sql(false);
        assert_eq!(unfiltered.matches('?').count(), 1);
        assert!(unfiltered.contains("`company` = ?"));
        assert!(!unfiltered.contains("`item_code` IN"));
        assert!(!unfiltered.contains("`warehouse` IN"));
        let filtered = reserved_stock_sql(true);
        assert_eq!(filtered.matches('?').count(), 3);
        assert!(filtered.contains("tabStock Reservation Entry`.`warehouse"));
    }

    #[test]
    fn scan_count_sql_mirrors_scan_predicate_order() {
        let sql = scan_count_sql(true, true);
        assert_eq!(sql.matches('?').count(), 5);
        let no_start = scan_count_sql(true, false);
        assert_eq!(no_start.matches('?').count(), 4);
        let no_warehouse = scan_count_sql(false, false);
        assert_eq!(no_warehouse.matches('?').count(), 2);
        assert!(sql.contains("COUNT(DISTINCT"));
        assert!(sql.contains("posting_date` <="));
    }

    #[test]
    fn resource_budget_exceeded_boundaries() {
        assert!(!resource_budget_exceeded(400_000, 6_000, 6_000, None));
        assert!(resource_budget_exceeded(400_001, 0, 0, None));
        assert!(resource_budget_exceeded(0, 0, 12_001, None));
        assert!(!resource_budget_exceeded(0, 12_000, 0, None));
        assert!(!resource_budget_exceeded(241_000, 11_074, 0, None));
        assert!(resource_budget_exceeded(1_207_912, 64_826, 0, None));
        assert!(!resource_budget_exceeded(17_921, 2_960, 11_073, Some(11_074)));
        assert!(resource_budget_exceeded(17_921, 2_960, 11_073, Some(12_001)));
        assert!(resource_budget_exceeded(17_921, 2_960, 11_073, None));
    }

    #[test]
    fn union_key_count_sql_shape() {
        let sql = union_key_count_sql(true, true);
        assert!(sql.contains("UNION"));
        assert!(sql.contains("tabStock Closing Balance"));
        assert_eq!(sql.matches('?').count(), 8);
        let plain = union_key_count_sql(false, false);
        assert_eq!(plain.matches('?').count(), 3);
    }

    #[test]
    fn covering_snapshot_sql_shapes_escape_literals_for_index_plan() {
        let wh = vec!["Shop 1 - KMD".into(), "Shop's 2".into()];
        let d1 = NaiveDate::from_ymd_opt(2026, 10, 26).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let prefix = covering_prefix_digest_raw_sql("Khit Me Distribution", &wh, d1, false);
        assert!(prefix.contains("BIT_XOR(CRC32"));
        assert!(prefix.contains("'Khit Me Distribution'"));
        assert!(prefix.contains("'Shop\\'s 2'"));
        assert!(prefix.contains("'2026-10-26'"));
        let tail = covering_tail_count_raw_sql("Khit Me Distribution", &wh, d1, d2);
        assert!(tail.contains("posting_date` >= '2026-10-26'"));
        assert!(tail.contains("posting_date` <= '2026-11-26'"));
    }

    #[test]
    fn snapshot_target_dates_cover_live_and_latest_ledger_windows() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let min_d = NaiveDate::from_ymd_opt(2025, 11, 26).unwrap();
        let max_d = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let targets = snapshot_target_dates(today, min_d, max_d);
        assert_eq!(
            targets,
            vec![
                NaiveDate::from_ymd_opt(2026, 10, 26).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
                NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
                NaiveDate::from_ymd_opt(2026, 12, 12).unwrap(),
            ]
        );
    }

    #[test]
    fn prefix_snapshot_plus_tail_matches_full_replay_bit_for_bit() {
        let settings = NumericSettings {
            float_precision: 3,
            rounding_method: RoundingMethod::BankersLegacy,
        };
        let from_date = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let to_date = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let day1 = NaiveDate::from_ymd_opt(2026, 10, 1).unwrap();
        let day2 = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let entries = vec![
            SleEntry {
                item_code: "ITEM-B".into(),
                warehouse: "Shop 1 - KMD".into(),
                posting_date: day1,
                posting_datetime: NaiveDateTime::parse_from_str("2026-10-01 09:00:00", "%Y-%m-%d %H:%M:%S").ok(),
                creation: None,
                actual_qty: 10.0,
                valuation_rate: 12.345,
                company: "C".into(),
                voucher_type: "Stock Entry".into(),
                qty_after_transaction: 10.0,
                stock_value_difference: 123.45,
                voucher_no: "STE-1".into(),
                stock_value: 123.45,
                batch_no: String::new(),
                serial_no: String::new(),
                serial_and_batch_bundle: String::new(),
                voucher_detail_no: String::new(),
                is_adjustment_entry: false,
                item_group: Some("G".into()),
                stock_uom: Some("Nos".into()),
                item_name: Some("B".into()),
            },
            SleEntry {
                item_code: "ITEM-A".into(),
                warehouse: "Shop 1 - KMD".into(),
                posting_date: day2,
                posting_datetime: NaiveDateTime::parse_from_str("2026-11-25 18:00:00", "%Y-%m-%d %H:%M:%S").ok(),
                creation: None,
                actual_qty: 3.3,
                valuation_rate: 7.77,
                company: "C".into(),
                voucher_type: "Stock Entry".into(),
                qty_after_transaction: 3.3,
                stock_value_difference: 25.641,
                voucher_no: "STE-2".into(),
                stock_value: 25.641,
                batch_no: String::new(),
                serial_no: String::new(),
                serial_and_batch_bundle: String::new(),
                voucher_detail_no: String::new(),
                is_adjustment_entry: false,
                item_group: Some("G".into()),
                stock_uom: Some("Nos".into()),
                item_name: Some("A".into()),
            },
            SleEntry {
                item_code: "ITEM-B".into(),
                warehouse: "Shop 1 - KMD".into(),
                posting_date: from_date,
                posting_datetime: NaiveDateTime::parse_from_str("2026-11-26 10:00:00", "%Y-%m-%d %H:%M:%S").ok(),
                creation: None,
                actual_qty: -2.5,
                valuation_rate: 12.345,
                company: "C".into(),
                voucher_type: "Sales Invoice".into(),
                qty_after_transaction: 7.5,
                stock_value_difference: -30.8625,
                voucher_no: "SINV-1".into(),
                stock_value: 92.5875,
                batch_no: String::new(),
                serial_no: String::new(),
                serial_and_batch_bundle: String::new(),
                voucher_detail_no: String::new(),
                is_adjustment_entry: false,
                item_group: Some("G".into()),
                stock_uom: Some("Nos".into()),
                item_name: Some("B".into()),
            },
        ];
        let opening = HashMap::new();
        let reco = HashMap::new();
        let adj = HashSet::new();

        let mut full = BalanceMap::default();
        for entry in &entries {
            process_entry(&mut full, entry, "MMK", &opening, &reco, &adj, &settings, from_date, to_date);
        }

        let mut prefix = BalanceMap::default();
        for entry in &entries[..2] {
            process_entry(&mut prefix, entry, "MMK", &opening, &reco, &adj, &settings, from_date, to_date);
        }
        let mut split = BalanceMap::from_snapshot_rows(prefix.to_snapshot_rows(), "MMK");
        for entry in &entries[2..] {
            process_entry(&mut split, entry, "MMK", &opening, &reco, &adj, &settings, from_date, to_date);
        }

        assert_eq!(full.rows.len(), split.rows.len());
        for (a, b) in full.rows.iter().zip(split.rows.iter()) {
            assert_eq!(a.item_code, b.item_code);
            assert_eq!(a.opening_qty.to_bits(), b.opening_qty.to_bits());
            assert_eq!(a.opening_val.to_bits(), b.opening_val.to_bits());
            assert_eq!(a.in_qty.to_bits(), b.in_qty.to_bits());
            assert_eq!(a.in_val.to_bits(), b.in_val.to_bits());
            assert_eq!(a.out_qty.to_bits(), b.out_qty.to_bits());
            assert_eq!(a.out_val.to_bits(), b.out_val.to_bits());
            assert_eq!(a.bal_qty.to_bits(), b.bal_qty.to_bits());
            assert_eq!(a.bal_val.to_bits(), b.bal_val.to_bits());
            assert_eq!(a.val_rate.to_bits(), b.val_rate.to_bits());
        }
    }

    fn tie_detector_entry(item: &str, posting: &str, creation: &str) -> SleEntry {
        let posting_datetime = NaiveDateTime::parse_from_str(posting, "%Y-%m-%d %H:%M:%S").unwrap();
        SleEntry {
            item_code: item.into(),
            warehouse: "Shop 1 - KMD".into(),
            posting_date: posting_datetime.date(),
            posting_datetime: Some(posting_datetime),
            creation: NaiveDateTime::parse_from_str(creation, "%Y-%m-%d %H:%M:%S").ok(),
            actual_qty: 1.0,
            valuation_rate: 1.0,
            company: "C".into(),
            voucher_type: "Stock Entry".into(),
            qty_after_transaction: 1.0,
            stock_value_difference: 1.0,
            voucher_no: format!("STE-{item}"),
            stock_value: 1.0,
            batch_no: String::new(),
            serial_no: String::new(),
            serial_and_batch_bundle: String::new(),
            voucher_detail_no: String::new(),
            is_adjustment_entry: false,
            item_group: Some("G".into()),
            stock_uom: Some("Nos".into()),
            item_name: Some(item.into()),
        }
    }

    #[test]
    fn first_seen_tie_detector_flags_only_distinct_new_keys_at_one_scan_position() {
        let mut detector = FirstSeenTieDetector::default();
        assert!(!detector.observe(&tie_detector_entry("ITEM-A", "2026-11-26 10:00:00", "2026-11-26 10:00:01")));
        assert!(!detector.observe(&tie_detector_entry("ITEM-A", "2026-11-26 10:00:00", "2026-11-26 10:00:01")));
        assert!(detector.observe(&tie_detector_entry("ITEM-B", "2026-11-26 10:00:00", "2026-11-26 10:00:01")));

        let mut detector = FirstSeenTieDetector::default();
        assert!(!detector.observe(&tie_detector_entry("ITEM-A", "2026-11-26 10:00:00", "2026-11-26 10:00:01")));
        assert!(!detector.observe(&tie_detector_entry("ITEM-B", "2026-11-26 10:00:00", "2026-11-26 10:00:02")));
    }

    #[test]
    fn first_seen_tie_detector_seeds_existing_balance_keys() {
        let existing = tie_detector_entry("ITEM-EXISTING", "2026-11-26 09:00:00", "2026-11-26 09:00:01");
        let mut balances = BalanceMap::default();
        balances.upsert_closing(BalanceRow::zero_from_entry(&existing, "MMK"));
        let mut detector = FirstSeenTieDetector::with_existing(&balances);
        assert!(!detector.observe(&tie_detector_entry("ITEM-EXISTING", "2026-11-26 10:00:00", "2026-11-26 10:00:01")));
        assert!(!detector.observe(&tie_detector_entry("ITEM-A", "2026-11-26 10:00:00", "2026-11-26 10:00:01")));
        assert!(detector.observe(&tie_detector_entry("ITEM-B", "2026-11-26 10:00:00", "2026-11-26 10:00:01")));
    }

    #[test]
    fn covering_prefix_digest_uses_multiset_128bit_and_optional_docstatus() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let wh = vec!["Shop 1 - KMD".to_string()];
        let uncovered = covering_prefix_digest_raw_sql("Khit Me Distribution", &wh, day, false);
        assert!(uncovered.contains("BIT_XOR(CRC32("));
        assert!(uncovered.contains("BIT_XOR(CRC32C("));
        assert!(uncovered.contains("SUM(CRC32("));
        assert!(uncovered.contains("SUM(CRC32C("));
        assert!(!uncovered.contains("`docstatus` < 2"));

        let covered = covering_prefix_digest_raw_sql("Khit Me Distribution", &wh, day, true);
        assert!(covered.contains("`docstatus` < 2"));
        assert!(covered.contains("`docstatus`"));
    }

    #[test]
    fn select_grant_without_if_owner_cannot_clear_owner_only_read_or_report() {
        let grants = merge_doctype_grants(&[
            (true, true, false, true),
            (false, false, true, false),
        ]);
        assert!(grants.read);
        assert!(grants.report);
        assert!(grants.select);
        assert!(grants.owner_only);

        let unconditional = merge_doctype_grants(&[
            (true, true, false, true),
            (true, true, false, false),
        ]);
        assert!(!unconditional.owner_only);
    }
}
