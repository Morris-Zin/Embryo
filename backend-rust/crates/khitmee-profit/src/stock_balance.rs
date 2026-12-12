use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::{Days, NaiveDate};
use futures_util::TryStreamExt;
use khitmee_proto::wire::{QueryReportRequest, QueryReportResponse, QueryReportSpool};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, RoundingMethod,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Map, Value};
use sqlx::mysql::MySqlRow;
use sqlx::{MySql, Pool, Row};

use crate::report_spool::QueryReportJsonSpoolWriter;
use crate::rounding::flt;
use crate::sql_batch::row_i64;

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
}

#[derive(Debug, Clone)]
struct NumericSettings {
    float_precision: i32,
    rounding_method: RoundingMethod,
}

#[derive(Debug, Clone, Default)]
struct DocTypeGrants {
    read: bool,
    report: bool,
    select: bool,
    owner_only: bool,
}

#[derive(Debug, Clone)]
struct SleEntry {
    item_code: String,
    warehouse: String,
    posting_date: NaiveDate,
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
}

#[derive(Default)]
struct BalanceMap {
    rows: Vec<BalanceRow>,
    index: HashMap<(String, String), usize>,
}

impl BalanceMap {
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

fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(v)) => *v,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn filter_string(filter_map: &Map<String, Value>, key: &str) -> Option<String> {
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

fn decimal_opt(row: &MySqlRow, col: &str) -> Option<f64> {
    if let Ok(value) = row.try_get::<Option<Decimal>, _>(col) {
        return value.and_then(|v| v.to_f64());
    }
    row.try_get::<Option<f64>, _>(col).ok().flatten()
}

fn decimal_val(row: &MySqlRow, col: &str) -> f64 {
    decimal_opt(row, col).unwrap_or(0.0)
}

fn string_opt(row: &MySqlRow, col: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(col).ok().flatten()
}

fn string_val(row: &MySqlRow, col: &str) -> String {
    row.try_get::<Option<String>, _>(col)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn string_flt(value: &str) -> f64 {
    let normalized = value.replace(',', "");
    normalized.parse::<f64>().unwrap_or(0.0)
}

fn parse_cint(value: Option<&str>) -> i32 {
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
        "SELECT `ref_doctype`, `report_type`, `prepared_report`, `add_total_row`, `disabled`, `snapshot_report` \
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
    }))
}

async fn load_numeric_settings(pool: &Pool<MySql>) -> Result<Option<NumericSettings>, EngineError> {
    let row = sqlx::query(
        "SELECT \
           (SELECT `defvalue` FROM `tabDefaultValue` WHERE `parent` = '__default' AND `defkey` = 'float_precision' ORDER BY `creation` LIMIT 1) AS `float_precision`, \
           (SELECT `value` FROM `tabSingles` WHERE `doctype` = 'System Settings' AND `field` = 'rounding_method' LIMIT 1) AS `rounding_method`",
    )
    .fetch_one(pool)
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

async fn language_is_english(pool: &Pool<MySql>, auth: &AuthContext) -> Result<bool, EngineError> {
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

async fn doctype_grants(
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
    let mut grants = DocTypeGrants::default();
    let mut unconditional = false;
    let mut owner_only = false;
    for row in rows {
        let role = string_val(&row, "role");
        if !auth.roles.contains(&role) {
            continue;
        }
        let if_owner = row_i64(&row, "if_owner") != 0;
        if row_i64(&row, "read") != 0 {
            grants.read = true;
        }
        if row_i64(&row, "report") != 0 {
            grants.report = true;
        }
        if row_i64(&row, "select") != 0 {
            grants.select = true;
        }
        if if_owner {
            owner_only = true;
        } else {
            unconditional = true;
        }
    }
    grants.owner_only = owner_only && !unconditional;
    Ok(grants)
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

async fn warehouse_range(
    pool: &Pool<MySql>,
    warehouse: Option<&str>,
) -> Result<Option<(i64, i64)>, EngineError> {
    let Some(warehouse) = warehouse else {
        return Ok(None);
    };
    let row = sqlx::query("SELECT `lft`, `rgt` FROM `tabWarehouse` WHERE `name` = ? LIMIT 1")
        .bind(warehouse)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|row| (row_i64(&row, "lft"), row_i64(&row, "rgt"))))
}

async fn warehouse_descendants(
    pool: &Pool<MySql>,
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
    .fetch_all(pool)
    .await?)
}

async fn inventory_dimensions_empty(pool: &Pool<MySql>) -> Result<bool, EngineError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM `tabInventory Dimension`")
        .fetch_one(pool)
        .await?;
    Ok(count == 0)
}

async fn company_currency(pool: &Pool<MySql>, company: &str) -> Result<Option<String>, EngineError> {
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "SELECT `default_currency` FROM `tabCompany` WHERE `name` = ? LIMIT 1",
    )
    .bind(company)
    .fetch_optional(pool)
    .await?
    .flatten())
}

async fn closing_entry(
    pool: &Pool<MySql>,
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
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|row| {
        let name = string_val(&row, "name");
        row.try_get::<NaiveDate, _>("to_date")
            .ok()
            .map(|to_date| (name, to_date))
    }))
}

async fn load_opening_vouchers(
    pool: &Pool<MySql>,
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
    .fetch_all(pool)
    .await?;
    let mut out = HashMap::new();
    for row in rows {
        out.entry(string_val(&row, "voucher_type"))
            .or_insert_with(HashSet::new)
            .insert(string_val(&row, "name"));
    }
    Ok(out)
}

async fn load_adjustment_vouchers(pool: &Pool<MySql>) -> Result<HashSet<String>, EngineError> {
    Ok(sqlx::query_scalar(
        "SELECT `name` FROM `tabStock Reconciliation` WHERE `purpose` = 'Adjustment Entry' AND `docstatus` != 0",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect())
}

async fn load_stock_reco_counts(
    pool: &Pool<MySql>,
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
    let rows = query.fetch_all(pool).await?;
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
    let detail_rows = detail_query.fetch_all(pool).await?;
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
         WHERE `docstatus` = 1 AND `delivered_qty` < `reserved_qty` \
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

async fn load_reserved_stock(
    pool: &Pool<MySql>,
    range: Option<(i64, i64)>,
) -> Result<HashMap<(String, String), f64>, EngineError> {
    let sql = reserved_stock_sql(range.is_some());
    let mut query = sqlx::query(&sql);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    let rows_out = query.fetch_all(pool).await?;
    let mut out = HashMap::new();
    for row in rows_out {
        out.insert(
            (string_val(&row, "item_code"), string_val(&row, "warehouse")),
            decimal_val(&row, "reserved_qty"),
        );
    }
    Ok(out)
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

async fn preflight_union_key_count(
    pool: &Pool<MySql>,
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
    Ok(row_i64(&query.fetch_one(pool).await?, "union_keys"))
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

async fn preflight_scan_counts(
    pool: &Pool<MySql>,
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
    let row = query.fetch_one(pool).await?;
    Ok((row_i64(&row, "scan_rows"), row_i64(&row, "scan_keys")))
}

async fn preflight_closing_key_count(
    pool: &Pool<MySql>,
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
    Ok(row_i64(&query.fetch_one(pool).await?, "closing_keys"))
}

fn decode_sle(row: &MySqlRow) -> Result<SleEntry, EngineError> {
    Ok(SleEntry {
        item_code: string_val(row, "item_code"),
        warehouse: string_val(row, "warehouse"),
        posting_date: row.try_get("posting_date")?,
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

fn json_float(value: f64) -> Value {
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
    let valuation_options = if filters.valuation_field_type.as_deref() == Some("Currency") {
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
         `tabStock Ledger Entry`.`posting_date`, `tabStock Ledger Entry`.`actual_qty`, \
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

pub struct StockBalanceMeta {
    pub columns: Vec<Value>,
    pub add_total_row: i64,
    pub execution_time: f64,
}

type RowSink<'a> = dyn FnMut(Value) -> Result<(), EngineError> + Send + 'a;

pub async fn run_stock_balance_report(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    req: &QueryReportRequest,
) -> EngineResult<QueryReportResponse> {
    let mut rows: Vec<Value> = Vec::new();
    let mut sink = |row: Value| -> Result<(), EngineError> {
        rows.push(row);
        Ok(())
    };
    let outcome = execute_stock_balance(pool, auth, req, &mut sink).await?;
    Ok(match outcome {
        EngineOutcome::Fallback(reason) => EngineOutcome::Fallback(reason),
        EngineOutcome::Handled(meta) => EngineOutcome::handled(QueryReportResponse {
            result: rows,
            columns: meta.columns,
            message: None,
            chart: None,
            report_summary: None,
            skip_total_row: 0,
            status: None,
            execution_time: meta.execution_time,
            add_total_row: if meta.add_total_row != 0 { 1 } else { 0 },
        }),
    })
}

pub async fn run_stock_balance_report_spooled(
    pool: &Pool<MySql>,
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
    let outcome = execute_stock_balance(pool, auth, req, &mut sink).await?;
    match outcome {
        EngineOutcome::Fallback(reason) => Ok(EngineOutcome::Fallback(reason)),
        EngineOutcome::Handled(meta) => {
            let path = writer.finish(&meta.columns, meta.execution_time, if meta.add_total_row != 0 { 1 } else { 0 })?;
            Ok(EngineOutcome::handled(QueryReportSpool {
                file_path: path.to_string_lossy().into_owned(),
            }))
        }
    }
}

async fn execute_stock_balance(
    pool: &Pool<MySql>,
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
        || (meta.prepared_report && !req.ignore_prepared_report)
    {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if !inventory_dimensions_empty(pool).await? || !language_is_english(pool, auth).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if let Err(reason) = authorize_stock_balance(pool, auth, filter_map).await? {
        return Ok(EngineOutcome::fallback(reason));
    }
    let Some(currency) = company_currency(pool, &filters.company).await? else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let Some(settings) = load_numeric_settings(pool).await? else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let range = warehouse_range(pool, filters.warehouse.as_deref()).await?;
    if filters.warehouse.is_some() && range.is_none() {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    let descendants = warehouse_descendants(pool, range).await?;

    let mut start_from = None;
    let mut closing = None;
    if !filters.ignore_closing_balance {
        closing = closing_entry(pool, &filters.company, filters.from_date).await?;
        if let Some((_, to_date)) = &closing {
            start_from = to_date.checked_add_days(Days::new(1));
        }
    }

    let closing_name = closing.as_ref().map(|(name, _)| name.as_str());
    let closing_keys = match closing_name {
        Some(name) => preflight_closing_key_count(pool, name, range).await?,
        None => 0,
    };
    let mut union_keys = None;
    let (scan_rows, scan_keys) = if closing_keys > SB_NATIVE_MAX_BALANCE_KEYS {
        (0, 0)
    } else {
        let counts =
            preflight_scan_counts(pool, range, start_from, filters.to_date, &filters.company)
                .await?;
        if counts.0 <= SB_NATIVE_MAX_SCAN_ROWS
            && counts.1 + closing_keys > SB_NATIVE_MAX_BALANCE_KEYS
            && closing_keys > 0
        {
            if let Some(name) = closing_name {
                union_keys = Some(
                    preflight_union_key_count(
                        pool,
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
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "stock balance shape exceeds native resource budget".into(),
        )));
    }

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
        let mut stream = query.fetch(pool);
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

    let opening_vouchers = load_opening_vouchers(pool, filters.to_date).await?;
    let reco_counts = load_stock_reco_counts(pool, &descendants).await?;
    let adjustment_vouchers = load_adjustment_vouchers(pool).await?;

    let sql = sle_query_sql(range.is_some(), start_from.is_some(), true);
    let mut query = sqlx::query(&sql);
    if let Some((lft, rgt)) = range {
        query = query.bind(lft).bind(rgt);
    }
    if let Some(start) = start_from {
        query = query.bind(start);
    }
    query = query.bind(filters.to_date).bind(&filters.company);
    let mut stream = query.fetch(pool);
    let mut pending: Option<((String, String, String), SleEntry)> = None;
    while let Some(row) = stream.try_next().await? {
        let entry = decode_sle(&row)?;
        let adjustment_key = if is_adjustment(&entry, &adjustment_vouchers) {
            Some((
                entry.voucher_no.clone(),
                entry.item_code.clone(),
                entry.warehouse.clone(),
            ))
        } else {
            None
        };

        if let Some((pending_key, mut merged)) = pending.take() {
            if adjustment_key.as_ref() == Some(&pending_key) {
                merge_adjustment(&mut merged, &entry);
                pending = Some((pending_key, merged));
                continue;
            }
            process_entry(
                &mut balances,
                &merged,
                &currency,
                &opening_vouchers,
                &reco_counts,
                &adjustment_vouchers,
                &settings,
                filters.from_date,
                filters.to_date,
            );
        }

        if let Some(key) = adjustment_key {
            pending = Some((key, entry));
        } else {
            process_entry(
                &mut balances,
                &entry,
                &currency,
                &opening_vouchers,
                &reco_counts,
                &adjustment_vouchers,
                &settings,
                filters.from_date,
                filters.to_date,
            );
        }
    }
    if let Some((_, merged)) = pending {
        process_entry(
            &mut balances,
            &merged,
            &currency,
            &opening_vouchers,
            &reco_counts,
            &adjustment_vouchers,
            &settings,
            filters.from_date,
            filters.to_date,
        );
    }

    round_and_filter_rows(&mut balances, &settings);
    let reserved = load_reserved_stock(pool, range).await?;
    let columns = stock_columns(&filters);
    let mut totals = TotalAccumulator::new(&columns);
    let mut emitted = 0usize;
    for mut row in balances.rows {
        row.reserved_stock = reserved
            .get(&(row.item_code.clone(), row.warehouse.clone()))
            .copied()
            .unwrap_or(0.0);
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

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(unfiltered.matches('?').count(), 0);
        assert!(!unfiltered.contains("`item_code` IN"));
        assert!(!unfiltered.contains("`warehouse` IN"));
        let filtered = reserved_stock_sql(true);
        assert_eq!(filtered.matches('?').count(), 2);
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
}
