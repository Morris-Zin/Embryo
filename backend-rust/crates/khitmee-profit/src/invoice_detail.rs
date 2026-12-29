//! Paginated `Fast Gross Profit` `Invoice` detail fast path & shared batch renderer
//! used by `query_report.run` paginated detail, spooled unpaginated JSON detail, and the streaming `<10 MiB` CSV exporter.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::Instant;

use chrono::{Duration, NaiveDate, NaiveDateTime, NaiveTime};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, RoundingMethod,
    schema_catalog,
    wire::{QueryReportRequest, QueryReportResponse, QueryReportSpool},
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlConnection, Pool, Row};

use crate::authz::{
    ProfitAuthOutcome, authorize_profit_request_for_report, collect_link_filters,
};
use crate::rounding::{
    SiteProfitFlags, flt, is_rounding_ambiguous, normalize_currency_zero,
    parse_site_profit_flags_from_pairs,
};
use crate::sql_batch::{
    raw_execute_conn, raw_fetch_all_conn, row_i64, row_naive_time, row_rs_tag, sql_in_list,
    sql_quote, sql_quote_date, sql_quote_datetime, sql_quote_time,
};
use crate::summary::{
    LinkedReturnEntry, REQUIRED_RIV_TRIGGERS, ReplaySleKey, ZeroPredecessorContext,
    ZeroPredecessorContextSpec, apply_linked_return_fold, average_rate_from_boundary,
    fetch_zero_predecessor_contexts, get_filter_str, has_padded_string_filter, is_empty_filter_value, parse_iso_date,
    value_is_truthy,
};

pub const INVOICE_PAGE_SIZE: usize = 50;
pub const INVOICE_KEY_BATCH_SIZE: usize = 128;
pub const INVOICE_FULL_BATCH_SIZE: usize = 400;
pub const INVOICE_DETAIL_SYNC_ROW_BUDGET: usize = 35_000;
pub const MAX_SINGLE_FAMILY_ROWS: usize = 5_000;

const QUERY_REPORT_SPOOL_PREFIX: &[u8] = br#"{"_link_titles":{},"message":{"result":["#;

#[derive(Default)]
struct InvoiceFullTotals {
    total_base: f64,
    total_buying: f64,
    has_child: bool,
}

#[async_trait::async_trait]
trait InvoiceRowEmitter: Send {
    async fn emit_row(&mut self, row: Value) -> Result<(), EngineError>;
}

#[async_trait::async_trait]
impl InvoiceRowEmitter for Vec<Value> {
    async fn emit_row(&mut self, row: Value) -> Result<(), EngineError> {
        self.push(row);
        Ok(())
    }
}

struct QueryReportJsonSpoolWriter {
    writer: BufWriter<File>,
    path: PathBuf,
    first_row: bool,
    rows_written: usize,
    finished: bool,
}

impl Drop for QueryReportJsonSpoolWriter {
    fn drop(&mut self) {
        if !self.finished {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl QueryReportJsonSpoolWriter {
    fn create() -> Result<Self, EngineError> {
        let nonce = rand::random::<u64>();
        let path = std::env::temp_dir().join(format!(
            "khitmee-invoice-gp-{}-{nonce:016x}.json",
            std::process::id()
        ));
        Self::create_at_path(path)
    }

    fn create_at_path(path: PathBuf) -> Result<Self, EngineError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(&path)
            .map_err(|e| EngineError::Internal(format!("open query-report spool failed: {e}")))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writer
            .write_all(QUERY_REPORT_SPOOL_PREFIX)
            .map_err(|e| EngineError::Internal(format!("query-report spool write failed: {e}")))?;
        Ok(Self {
            writer,
            path,
            first_row: true,
            rows_written: 0,
            finished: false,
        })
    }

    fn write_result_row(&mut self, row: &Value) -> Result<(), EngineError> {
        if !self.first_row {
            self.writer.write_all(b",").map_err(|e| {
                EngineError::Internal(format!("query-report spool write failed: {e}"))
            })?;
        }
        serde_json::to_writer(&mut self.writer, row).map_err(|e| {
            EngineError::Internal(format!("query-report row serialization failed: {e}"))
        })?;
        self.first_row = false;
        self.rows_written += 1;
        Ok(())
    }

    fn finish(mut self, columns: &[Value], execution_time: f64) -> Result<PathBuf, EngineError> {
        let path = self.path.clone();
        let result: Result<(), EngineError> = (|| {
            self.writer.write_all(b"],\"columns\":").map_err(|e| {
                EngineError::Internal(format!("query-report spool write failed: {e}"))
            })?;
            serde_json::to_writer(&mut self.writer, columns).map_err(|e| {
                EngineError::Internal(format!("query-report column serialization failed: {e}"))
            })?;
            self.writer.write_all(
                b",\"message\":null,\"chart\":null,\"report_summary\":null,\"skip_total_row\":0,\"status\":null,\"execution_time\":",
            ).map_err(|e| {
                EngineError::Internal(format!("query-report spool write failed: {e}"))
            })?;
            serde_json::to_writer(&mut self.writer, &execution_time).map_err(|e| {
                EngineError::Internal(format!("query-report timing serialization failed: {e}"))
            })?;
            self.writer
                .write_all(b",\"add_total_row\":0}}")
                .map_err(|e| {
                    EngineError::Internal(format!("query-report spool write failed: {e}"))
                })?;
            self.writer.flush().map_err(|e| {
                EngineError::Internal(format!("query-report spool flush failed: {e}"))
            })?;
            Ok(())
        })();
        result?;
        self.finished = true;
        Ok(path)
    }

    fn discard(self) {
        drop(self);
    }
}

#[async_trait::async_trait]
impl InvoiceRowEmitter for QueryReportJsonSpoolWriter {
    async fn emit_row(&mut self, row: Value) -> Result<(), EngineError> {
        self.write_result_row(&row)
    }
}


/// Filter keys supported on the Rust Invoice detail / streaming CSV fast path.
/// Any other non-empty filter (e.g. `item_group`, `sales_person`, `cost_center`, `project`,
/// `territory`) fails closed to ERPNext Oracle.
pub const SUPPORTED_INVOICE_FILTER_KEYS: [&str; 12] = [
    "company",
    "from_date",
    "to_date",
    "group_by",
    "warehouse",
    "include_returned_invoices",
    "customer",
    "item_code",
    "brand",
    "sales_invoice",
    "currency",
    "invoice_page",
];

#[derive(Debug, Clone)]
pub struct InvoiceFilters {
    pub company: String,
    pub from_date: NaiveDate,
    pub to_date: NaiveDate,
    pub warehouse: Option<String>,
    pub include_returned_invoices: bool,
    pub customer: Option<String>,
    pub item_code: Option<String>,
    pub brand: Option<String>,
    pub sales_invoice: Option<String>,
    pub currency: Option<String>,
    pub invoice_page: Option<usize>,
}

/// One rendered row of `Fast Gross Profit` (`group_by = "Invoice"`):
/// `indent = 0.0` (invoice header), `indent = 1.0` (invoice line), or `is_total = true` (`Total`).
#[derive(Debug, Clone)]
pub struct InvoiceRenderedRow {
    pub is_total: bool,
    pub indent: Option<f64>,
    pub parent_invoice: Option<String>,
    pub sales_invoice: String,
    pub customer: Option<String>,
    pub customer_group: Option<String>,
    pub customer_name: Option<String>,
    pub posting_date: Option<String>,
    pub item_code: Option<String>,
    pub item_name: Option<String>,
    pub item_group: Option<String>,
    pub brand: Option<String>,
    pub description: Option<String>,
    pub warehouse: Option<String>,
    pub qty: Option<f64>,
    pub avg_selling_rate: Option<f64>,
    pub valuation_rate: Option<f64>,
    pub selling_amount: f64,
    pub buying_amount: f64,
    pub gross_profit: f64,
    pub gross_profit_percent: f64,
    pub project: Option<String>,
    pub currency: Option<String>,
    /// True when `is_total && no_rows_contributed` (ERPNext emits integer `0` for amounts).
    pub empty_total: bool,
}

impl InvoiceRenderedRow {
    /// Convert to exact ERPNext `Fast Gross Profit` JSON row dictionary matching `oracle_vectors.json`.
    pub fn to_json_value(&self) -> Value {
        let mut m = Map::new();
        if self.is_total {
            m.insert("sales_invoice".into(), Value::String("Total".into()));
            m.insert("qty".into(), Value::Null);
            m.insert("avg._selling_rate".into(), Value::Null);
            m.insert("valuation_rate".into(), Value::Null);
            if self.empty_total {
                m.insert("selling_amount".into(), json!(0));
                m.insert("buying_amount".into(), json!(0));
                m.insert("gross_profit".into(), json!(0.0));
                m.insert("gross_profit_%".into(), json!(0));
            } else {
                m.insert("selling_amount".into(), json!(self.selling_amount));
                m.insert("buying_amount".into(), json!(self.buying_amount));
                m.insert("gross_profit".into(), json!(self.gross_profit));
                m.insert("gross_profit_%".into(), json!(self.gross_profit_percent));
            }
            m.insert(
                "currency".into(),
                self.currency
                    .as_ref()
                    .map_or(Value::Null, |c| Value::String(c.clone())),
            );
            return Value::Object(m);
        }

        m.insert(
            "indent".into(),
            self.indent.map_or(Value::Null, |v| json!(v)),
        );
        m.insert(
            "parent_invoice".into(),
            self.parent_invoice
                .as_ref()
                .map_or(Value::Null, |s| Value::String(s.clone())),
        );
        m.insert("currency".into(), opt_str_val(&self.currency));
        m.insert("sales_invoice".into(), Value::String(self.sales_invoice.clone()));
        m.insert("customer".into(), opt_str_val(&self.customer));
        m.insert("customer_group".into(), opt_str_val(&self.customer_group));
        m.insert("customer_name".into(), opt_str_val(&self.customer_name));
        m.insert("posting_date".into(), opt_str_val(&self.posting_date));
        m.insert("item_code".into(), opt_str_val(&self.item_code));
        m.insert("item_name".into(), opt_str_val(&self.item_name));
        m.insert("item_group".into(), opt_str_val(&self.item_group));
        m.insert("brand".into(), opt_str_val(&self.brand));
        m.insert("description".into(), opt_str_val(&self.description));
        m.insert("warehouse".into(), opt_str_val(&self.warehouse));
        m.insert("qty".into(), self.qty.map_or(Value::Null, |v| json!(v)));
        m.insert(
            "avg._selling_rate".into(),
            self.avg_selling_rate.map_or(Value::Null, |v| json!(v)),
        );
        m.insert(
            "valuation_rate".into(),
            self.valuation_rate.map_or(Value::Null, |v| json!(v)),
        );
        m.insert("selling_amount".into(), json!(self.selling_amount));
        m.insert("buying_amount".into(), json!(self.buying_amount));
        m.insert("gross_profit".into(), json!(self.gross_profit));
        m.insert("gross_profit_%".into(), json!(self.gross_profit_percent));
        m.insert("project".into(), opt_str_val(&self.project));
        Value::Object(m)
    }
}

fn opt_str_val(opt: &Option<String>) -> Value {
    opt.as_ref()
        .map_or(Value::Null, |s| Value::String(s.clone()))
}

/// Parse `invoice_page` matching `invoice_batches.py::read_invoice_page_number`.
pub fn parse_invoice_page(val: Option<&Value>) -> Result<Option<usize>, EngineError> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    if let Some(s) = v.as_str()
        && s.trim().is_empty()
    {
        return Ok(None);
    }
    let parsed: i64 = match v {
        Value::Number(n) => n.as_i64().ok_or_else(|| {
            EngineError::Validation("Invoice page must be a positive whole number".into())
        })?,
        Value::String(s) => s.trim().parse::<i64>().map_err(|_| {
            EngineError::Validation("Invoice page must be a positive whole number".into())
        })?,
        _ => {
            return Err(EngineError::Validation(
                "Invoice page must be a positive whole number".into(),
            ));
        }
    };
    if !(1..=1_000_000_000).contains(&parsed) {
        return Err(EngineError::Validation(
            "Invoice page must be a positive whole number".into(),
        ));
    }
    Ok(Some(parsed as usize))
}

/// Parse filters for Invoice detail or streaming CSV export.
/// Returns `Ok(Err(FallbackReason))` if unsupported filters are present.
pub fn parse_invoice_filters(
    map: &Map<String, Value>,
    require_page: bool,
) -> Result<Result<InvoiceFilters, FallbackReason>, EngineError> {
    if has_padded_string_filter(map) {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }
    let group_by = get_filter_str(map, "group_by").unwrap_or_else(|| "Invoice".to_string());
    if group_by != "Invoice" {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    for (key, value) in map {
        if !SUPPORTED_INVOICE_FILTER_KEYS.contains(&key.as_str()) && !is_empty_filter_value(value) {
            return Ok(Err(FallbackReason::UnsupportedEndpoint));
        }
    }

    let company = get_filter_str(map, "company").ok_or_else(|| {
        EngineError::Validation("Missing required profit filter: company".to_string())
    })?;
    let from_str = get_filter_str(map, "from_date").ok_or_else(|| {
        EngineError::Validation("Missing required profit filter: from_date".to_string())
    })?;
    let to_str = get_filter_str(map, "to_date").ok_or_else(|| {
        EngineError::Validation("Missing required profit filter: to_date".to_string())
    })?;

    let from_date = parse_iso_date(&from_str)?;
    let to_date = parse_iso_date(&to_str)?;
    if from_date > to_date {
        return Err(EngineError::Validation(
            "From Date cannot be greater than To Date".to_string(),
        ));
    }

    let invoice_page = parse_invoice_page(map.get("invoice_page"))?;
    if require_page && invoice_page.is_none() {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    Ok(Ok(InvoiceFilters {
        company,
        from_date,
        to_date,
        warehouse: get_filter_str(map, "warehouse"),
        include_returned_invoices: value_is_truthy(map.get("include_returned_invoices")),
        customer: get_filter_str(map, "customer"),
        item_code: get_filter_str(map, "item_code"),
        brand: get_filter_str(map, "brand"),
        sales_invoice: get_filter_str(map, "sales_invoice"),
        currency: get_filter_str(map, "currency"),
        invoice_page,
    }))
}

/// Check `Buying Settings.supp_master_name` and `Selling Settings.cust_master_name`
/// to match `fast_gross_profit.py::format_invoice_rows_inplace` column layout exactly.
pub async fn load_hide_customer_name_setting(
    conn: &mut MySqlConnection,
) -> Result<bool, EngineError> {
    let rows = sqlx::query(&format!(
        "SELECT `doctype`, `field`, `value` FROM `{}` \
         WHERE (`doctype` = 'Buying Settings' AND `field` = 'supp_master_name') \
            OR (`doctype` = 'Selling Settings' AND `field` = 'cust_master_name')",
        schema_catalog::TAB_SINGLES
    ))
    .fetch_all(&mut *conn)
    .await?;

    let mut supp_master_name = String::new();
    let mut cust_master_name = String::new();
    for row in rows {
        let dt: String = row.try_get("doctype").unwrap_or_default();
        let val: String = row
            .try_get::<Option<String>, _>("value")
            .ok()
            .flatten()
            .unwrap_or_default();
        if dt == "Buying Settings" {
            supp_master_name = val;
        } else if dt == "Selling Settings" {
            cust_master_name = val;
        }
    }
    Ok(supp_master_name == "Supplier Name" && cust_master_name == "Customer Name")
}

/// Exact ERPNext v16 `frappe.desk.query_report.run` `Invoice` columns.
///
/// NOTE: `standard_gross_profit.get_columns` omits `"fieldname"` on `Brand` inside Python
/// `execute()`, and Frappe's `query_report.run` HTTP wrapper auto-populates `"fieldname": "brand"`
/// via `frappe.scrub(label)` before serializing the HTTP JSON response.
pub fn invoice_columns(hide_customer_name: bool) -> Vec<Value> {
    let mut cols = vec![
        json!({
            "label": "Sales Invoice",
            "fieldtype": "Link",
            "options": "Item",
            "width": 300,
            "fieldname": "sales_invoice"
        }),
        json!({
            "label": "Item Name",
            "fieldname": "item_name",
            "fieldtype": "Data",
            "width": 100
        }),
        json!({
            "label": "Customer",
            "fieldname": "customer",
            "fieldtype": "Link",
            "options": "Customer",
            "width": 100
        }),
        json!({
            "label": "Customer Group",
            "fieldname": "customer_group",
            "fieldtype": "Link",
            "options": "Customer Group",
            "width": 100
        }),
    ];

    if !hide_customer_name {
        cols.push(json!({
            "label": "Customer Name",
            "fieldname": "customer_name",
            "fieldtype": "Data",
            "width": 150
        }));
    }

    cols.extend([
        json!({
            "label": "Posting Date",
            "fieldname": "posting_date",
            "fieldtype": "Date",
            "width": 120
        }),
        json!({
            "label": "Item Group",
            "fieldname": "item_group",
            "fieldtype": "Link",
            "options": "Item Group",
            "width": 100
        }),
        json!({
            "label": "Brand",
            "fieldtype": "Link",
            "options": "Brand",
            "width": 100,
            "fieldname": "brand"
        }),
        json!({
            "label": "Description",
            "fieldname": "description",
            "fieldtype": "Data",
            "width": 100
        }),
        json!({
            "label": "Warehouse",
            "fieldname": "warehouse",
            "fieldtype": "Link",
            "options": "Warehouse",
            "width": 100
        }),
        json!({
            "label": "Qty",
            "fieldname": "qty",
            "fieldtype": "Float",
            "width": 80
        }),
        json!({
            "label": "Avg. Selling Rate",
            "fieldname": "avg._selling_rate",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Valuation Rate",
            "fieldname": "valuation_rate",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Selling Amount",
            "fieldname": "selling_amount",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Buying Amount",
            "fieldname": "buying_amount",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Gross Profit",
            "fieldname": "gross_profit",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Gross Profit Percent",
            "fieldname": "gross_profit_%",
            "fieldtype": "Percent",
            "width": 100
        }),
        json!({
            "label": "Project",
            "fieldname": "project",
            "fieldtype": "Link",
            "options": "Project",
            "width": 140
        }),
        json!({
            "fieldname": "currency",
            "label": "Currency",
            "fieldtype": "Link",
            "options": "Currency",
            "hidden": 1
        }),
    ]);

    cols
}

/// Build the exact `Total` row matching `fast_gross_profit.py::invoice_total_row`.
pub fn build_invoice_total_row(
    total_base_amount: f64,
    total_buying_amount: f64,
    has_any_child: bool,
    currency: Option<&str>,
    currency_precision: i32,
    rounding_method: RoundingMethod,
) -> InvoiceRenderedRow {
    let total_base_amount =
        normalize_currency_zero(total_base_amount, currency_precision, rounding_method);
    let total_buying_amount =
        normalize_currency_zero(total_buying_amount, currency_precision, rounding_method);
    let total_gross = flt(
        if total_buying_amount < 0.0 {
            total_base_amount + total_buying_amount.abs()
        } else {
            total_base_amount - total_buying_amount
        },
        None,
        rounding_method,
    );
    let total_pct = if total_base_amount != 0.0 {
        flt(
            (total_gross / total_base_amount.abs()) * 100.0,
            Some(currency_precision),
            rounding_method,
        )
    } else {
        0.0
    };

    InvoiceRenderedRow {
        is_total: true,
        indent: None,
        parent_invoice: None,
        sales_invoice: "Total".to_string(),
        customer: None,
        customer_group: None,
        customer_name: None,
        posting_date: None,
        item_code: None,
        item_name: None,
        item_group: None,
        brand: None,
        description: None,
        warehouse: None,
        qty: None,
        avg_selling_rate: None,
        valuation_rate: None,
        selling_amount: total_base_amount,
        buying_amount: total_buying_amount,
        gross_profit: total_gross,
        gross_profit_percent: total_pct,
        project: None,
        currency: currency.map(ToString::to_string),
        empty_total: !has_any_child,
    }
}

/// Build the SQL for one day's Phase-1 invoice key counts (`raw_sql`, zero `COM_STMT_PREPARE`).
fn build_day_invoice_key_counts_sql(
    rs_tag: Option<i64>,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    warehouse_filter_inline: Option<&str>,
    day: NaiveDate,
    cursor: Option<&(NaiveTime, String)>,
    limit: usize,
) -> String {
    let co_q = sql_quote(&filters.company);
    let day_q = sql_quote_date(day);

    let mut where_clauses = vec![
        format!("`si`.`company` = {co_q}"),
        "`si`.`docstatus` = 1".to_string(),
        "COALESCE(`si`.`is_opening`, 'No') != 'Yes'".to_string(),
        format!("`si`.`posting_date` = {day_q}"),
    ];

    if filters.include_returned_invoices {
        where_clauses.push(
            "(`si`.`is_return` = 0 OR (`si`.`is_return` = 1 AND COALESCE(`si`.`return_against`, '') = ''))"
                .to_string(),
        );
    } else {
        where_clauses.push("`si`.`is_return` = 0".to_string());
    }

    if let Some(ref c) = filters.customer {
        where_clauses.push(format!("`si`.`customer` = {}", sql_quote(c)));
    }
    if let Some(ref si) = filters.sales_invoice {
        where_clauses.push(format!("`si`.`name` = {}", sql_quote(si)));
    }
    if let Some(scope) = warehouse_scope {
        let wh_in = sql_in_list(scope);
        where_clauses.push(format!("`sii`.`warehouse` IN ({wh_in})"));
    } else if let Some(wh) = warehouse_filter_inline {
        let wh_q = sql_quote(wh);
        where_clauses.push(format!(
            "(`sii`.`warehouse` IN ( \
                SELECT `c`.`name` FROM `{tab_wh}` AS `p` \
                INNER JOIN `{tab_wh}` AS `c` \
                  ON `c`.`lft` >= `p`.`lft` AND `c`.`rgt` <= `p`.`rgt` \
                WHERE `p`.`name` = {wh_q} \
             ) OR `sii`.`warehouse` = {wh_q})",
            tab_wh = schema_catalog::TAB_WAREHOUSE
        ));
    }
    if let Some(ref item) = filters.item_code {
        where_clauses.push(format!("`sii`.`item_code` = {}", sql_quote(item)));
    }
    if let Some(ref brand) = filters.brand {
        where_clauses.push(format!("`sii`.`brand` = {}", sql_quote(brand)));
    }
    if let Some((ctime, cname)) = cursor {
        let t_q = sql_quote_time(*ctime);
        let n_q = sql_quote(cname);
        where_clauses.push(format!(
            "(COALESCE(`si`.`posting_time`, '00:00:00') < {t_q} \
              OR (COALESCE(`si`.`posting_time`, '00:00:00') = {t_q} AND CAST(`si`.`name` AS BINARY) > CAST({n_q} AS BINARY)))"
        ));
    }

    let rs_prefix = match rs_tag {
        Some(tag) => format!("{tag} AS `_rs`, "),
        None => String::new(),
    };

    format!(
        "SELECT {rs_prefix}\
            `si`.`name`, \
            COALESCE(`si`.`posting_time`, '00:00:00') AS `time_key`, \
            CAST(1 + COUNT(`sii`.`name`) + COALESCE(SUM(( \
                SELECT COUNT(`pi`.`name`) FROM `tabPacked Item` AS `pi` \
                WHERE `pi`.`parent` = `si`.`name` \
                  AND `pi`.`parenttype` = 'Sales Invoice' \
                  AND ((COALESCE(`pi`.`parent_detail_docname`, '') != '' AND `pi`.`parent_detail_docname` = `sii`.`name`) \
                       OR (COALESCE(`pi`.`parent_detail_docname`, '') = '' AND `pi`.`parent_item` = `sii`.`item_code`)) \
                  AND `pi`.`docstatus` = 1 \
            )), 0) AS SIGNED) AS `rendered_rows` \
         FROM `{}` AS `si` \
         INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name` \
         WHERE {} \
         GROUP BY `si`.`name`, `time_key` \
         ORDER BY `time_key` DESC, CAST(`si`.`name` AS BINARY) ASC \
         LIMIT {limit}",
        schema_catalog::TAB_SALES_INVOICE,
        schema_catalog::TAB_SALES_INVOICE_ITEM,
        where_clauses.join(" AND ")
    )
}

fn build_detail_input_count_sql(rs_tag: i64, filters: &InvoiceFilters) -> String {
    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);
    let mut where_clauses = vec![
        format!("`si`.`company` = {co_q}"),
        "`si`.`docstatus` = 1".to_string(),
        "`si`.`is_return` IN (0, 1)".to_string(),
        "`si`.`is_opening` != 'Yes'".to_string(),
        format!("`si`.`posting_date` BETWEEN {from_q} AND {to_q}"),
    ];

    if let Some(ref si) = filters.sales_invoice {
        let si_q = sql_quote(si);
        where_clauses.push(format!(
            "(`si`.`name` = {si_q} OR `si`.`return_against` = {si_q})"
        ));
    }
    if let Some(ref wh) = filters.warehouse {
        let wh_q = sql_quote(wh);
        where_clauses.push(format!(
            "(`sii`.`warehouse` IN ( \
                SELECT `c`.`name` FROM `{tab_wh}` AS `p` \
                INNER JOIN `{tab_wh}` AS `c` \
                  ON `c`.`lft` >= `p`.`lft` AND `c`.`rgt` <= `p`.`rgt` \
                WHERE `p`.`name` = {wh_q} \
             ) OR `sii`.`warehouse` = {wh_q})",
            tab_wh = schema_catalog::TAB_WAREHOUSE
        ));
    }
    if let Some(ref customer) = filters.customer {
        where_clauses.push(format!("`si`.`customer` = {}", sql_quote(customer)));
    }
    if let Some(ref item) = filters.item_code {
        where_clauses.push(format!("`sii`.`item_code` = {}", sql_quote(item)));
    }
    if let Some(ref brand) = filters.brand {
        where_clauses.push(format!("`sii`.`brand` = {}", sql_quote(brand)));
    }

    let si_hint = if filters.sales_invoice.is_some() || filters.customer.is_some() {
        ""
    } else {
        " FORCE INDEX (`khitmee_si_co_ds_ret_date`)"
    };
    let sii_hint = if filters.warehouse.is_some() && filters.item_code.is_none() {
        " FORCE INDEX (`khitmee_sii_parent_warehouse`)"
    } else {
        ""
    };
    let where_sql = where_clauses.join(" AND ");
    let cap = INVOICE_DETAIL_SYNC_ROW_BUDGET + 1;

    format!(
        "SELECT {rs_tag} AS `_rs`, COUNT(*) AS `input_rows` \
         FROM ( \
           SELECT `input_row` FROM ( \
             SELECT `sii`.`name` AS `input_row` \
             FROM `{tab_si}` AS `si`{si_hint} \
             STRAIGHT_JOIN `{tab_sii}` AS `sii`{sii_hint} ON `sii`.`parent` = `si`.`name` \
             WHERE {where_sql} \
             UNION ALL \
             SELECT `pi`.`name` AS `input_row` \
             FROM `{tab_si}` AS `si`{si_hint} \
             STRAIGHT_JOIN `{tab_sii}` AS `sii`{sii_hint} ON `sii`.`parent` = `si`.`name` \
             STRAIGHT_JOIN `tabPacked Item` AS `pi` ON `pi`.`parent` = `si`.`name` \
               AND `pi`.`parenttype` = 'Sales Invoice' \
               AND ((COALESCE(`pi`.`parent_detail_docname`, '') != '' AND `pi`.`parent_detail_docname` = `sii`.`name`) \
                    OR (COALESCE(`pi`.`parent_detail_docname`, '') = '' AND `pi`.`parent_item` = `sii`.`item_code`)) \
               AND `pi`.`docstatus` = 1 \
             WHERE {where_sql} \
           ) AS `khitmee_detail_input` \
           LIMIT {cap} \
         ) AS `khitmee_bounded_detail_input`",
        tab_si = schema_catalog::TAB_SALES_INVOICE,
        tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM,
    )
}

/// Paginated `Fast Gross Profit` (`group_by = "Invoice"`, `invoice_page >= 1`) fast path.
///
/// Collapsed from ~15 sequential MariaDB roundtrips down to 3 batched `raw_sql` roundtrips:
/// 1. Preflight (triggers, precision/rounding, master-name settings, currency) + `REPEATABLE READ`
///    snapshot open + active repost check + warehouse nested-set + first day key counts.
/// 2. Batched `tabPacked Item` + linked-return check + `SI+SII+Item` + `SLE` for selected invoices.
/// 3. Batched tuple-`IN` cross-voucher SLE tie check (+ any needed predecessor lookups) + `ROLLBACK`.
pub async fn run_invoice_detail_page(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    req: &QueryReportRequest,
    filter_map: &Map<String, Value>,
) -> EngineResult<QueryReportResponse> {
    let started = Instant::now();

    let filters = match parse_invoice_filters(filter_map, true)? {
        Ok(f) => f,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };
    if !crate::stock_balance::language_is_english(pool, auth).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "non_english_language".to_owned(),
        )));
    }
    if crate::stock_balance::link_titles_may_apply(pool, crate::stock_balance::GP_INVOICE_LINK_DOCTYPES).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "report_link_titles".to_owned(),
        )));
    }
    let page = filters.invoice_page.unwrap_or(1);

    let from_str = filters.from_date.format("%Y-%m-%d").to_string();
    let to_str = filters.to_date.format("%Y-%m-%d").to_string();
    let link_filters = collect_link_filters(filter_map);
    match authorize_profit_request_for_report(
        pool,
        auth,
        &req.report_name,
        &filters.company,
        &from_str,
        &to_str,
        &link_filters,
        false,
    )
    .await?
    {
        ProfitAuthOutcome::Unrestricted | ProfitAuthOutcome::CompanyOnlySafe => {}
        ProfitAuthOutcome::Fallback(reason) => return Ok(EngineOutcome::fallback(reason)),
    }

    let mut conn = pool.acquire().await?;
    let outcome = execute_invoice_page_batched(&mut conn, &filters, page, started).await;
    let _ = raw_execute_conn(&mut conn, "ROLLBACK").await;
    outcome
}

pub async fn run_invoice_detail_full(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    req: &QueryReportRequest,
    filter_map: &Map<String, Value>,
) -> EngineResult<QueryReportResponse> {
    let started = Instant::now();

    let filters = match parse_invoice_filters(filter_map, false)? {
        Ok(f) => f,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };
    if filters.invoice_page.is_some() {
        return run_invoice_detail_page(pool, auth, req, filter_map).await;
    }
    if !crate::stock_balance::language_is_english(pool, auth).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "non_english_language".to_owned(),
        )));
    }
    if crate::stock_balance::link_titles_may_apply(pool, crate::stock_balance::GP_INVOICE_LINK_DOCTYPES).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "report_link_titles".to_owned(),
        )));
    }

    let from_str = filters.from_date.format("%Y-%m-%d").to_string();
    let to_str = filters.to_date.format("%Y-%m-%d").to_string();
    let link_filters = collect_link_filters(filter_map);
    match authorize_profit_request_for_report(
        pool,
        auth,
        &req.report_name,
        &filters.company,
        &from_str,
        &to_str,
        &link_filters,
        false,
    )
    .await?
    {
        ProfitAuthOutcome::Unrestricted | ProfitAuthOutcome::CompanyOnlySafe => {}
        ProfitAuthOutcome::Fallback(reason) => return Ok(EngineOutcome::fallback(reason)),
    }

    let mut conn = pool.acquire().await?;
    let outcome = execute_invoice_full_batched(&mut conn, &filters, started).await;
    let _ = raw_execute_conn(&mut conn, "ROLLBACK").await;
    outcome
}

pub async fn run_invoice_detail_full_spooled(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    report_name: &str,
    filter_map: &Map<String, Value>,
) -> EngineResult<QueryReportSpool> {
    let started = Instant::now();

    let filters = match parse_invoice_filters(filter_map, false)? {
        Ok(f) => f,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };
    if filters.invoice_page.is_some() {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if !crate::stock_balance::language_is_english(pool, auth).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "non_english_language".to_owned(),
        )));
    }
    if crate::stock_balance::link_titles_may_apply(pool, crate::stock_balance::GP_INVOICE_LINK_DOCTYPES).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "report_link_titles".to_owned(),
        )));
    }

    let from_str = filters.from_date.format("%Y-%m-%d").to_string();
    let to_str = filters.to_date.format("%Y-%m-%d").to_string();
    let link_filters = collect_link_filters(filter_map);
    match authorize_profit_request_for_report(
        pool,
        auth,
        report_name,
        &filters.company,
        &from_str,
        &to_str,
        &link_filters,
        false,
    )
    .await?
    {
        ProfitAuthOutcome::Unrestricted | ProfitAuthOutcome::CompanyOnlySafe => {}
        ProfitAuthOutcome::Fallback(reason) => return Ok(EngineOutcome::fallback(reason)),
    }

    let mut conn = pool.acquire().await?;
    let outcome = execute_invoice_full_spooled(&mut conn, &filters, started).await;
    let _ = raw_execute_conn(&mut conn, "ROLLBACK").await;
    outcome
}

struct InvoiceFullPrepared {
    flags: SiteProfitFlags,
    currency: Option<String>,
    hide_customer_name: bool,
    warehouse_scope: Option<Vec<String>>,
}

async fn prepare_invoice_full(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
) -> Result<Result<InvoiceFullPrepared, FallbackReason>, EngineError> {
    let co_q = sql_quote(&filters.company);
    let wh_stmt = match filters.warehouse.as_deref() {
        Some(wh) => {
            let wh_q = sql_quote(wh);
            format!(
                "SELECT 6 AS `_rs`, `child`.`name` \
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
    let detail_count_sql = build_detail_input_count_sql(7, filters);

    let rtt1_sql = format!(
        "SELECT 1 AS `_rs`, CAST(COUNT(DISTINCT `TRIGGER_NAME`) AS SIGNED) AS `cnt` \
           FROM `information_schema`.`TRIGGERS` \
           WHERE `TRIGGER_SCHEMA` = DATABASE() \
             AND `EVENT_OBJECT_TABLE` = 'tabRepost Item Valuation' \
             AND `TRIGGER_NAME` IN ('{t0}', '{t1}', '{t2}'); \
         SELECT 2 AS `_rs`, `defkey`, `defvalue` \
           FROM `tabDefaultValue` \
           WHERE `parent` = '__default' \
             AND `defkey` IN ('currency_precision', 'float_precision', 'rounding_method'); \
         SELECT 3 AS `_rs`, `doctype`, `field`, `value` \
           FROM `{tab_singles}` \
           WHERE (`doctype` = 'System Settings' AND `field` IN ('currency_precision', 'float_precision', 'rounding_method')) \
              OR (`doctype` = 'Buying Settings' AND `field` = 'supp_master_name') \
              OR (`doctype` = 'Selling Settings' AND `field` = 'cust_master_name'); \
         SELECT 4 AS `_rs`, `default_currency` FROM `{tab_co}` WHERE `name` = {co_q} LIMIT 1; \
         SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; \
         START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY; \
         SELECT 5 AS `_rs`, 1 AS `active` FROM `{tab_riv}` \
           WHERE `status` NOT IN ('Completed', 'Skipped') LIMIT 1; \
         {wh_stmt}\
         {detail_count_sql}",
        t0 = REQUIRED_RIV_TRIGGERS[0],
        t1 = REQUIRED_RIV_TRIGGERS[1],
        t2 = REQUIRED_RIV_TRIGGERS[2],
        tab_singles = schema_catalog::TAB_SINGLES,
        tab_co = schema_catalog::TAB_COMPANY,
        tab_riv = schema_catalog::TAB_REPOST_ITEM_VALUATION,
    );

    let rtt1_rows = raw_fetch_all_conn(conn, &rtt1_sql).await?;
    let mut triggers_found: i64 = 0;
    let mut default_pairs: Vec<(String, Option<String>)> = Vec::new();
    let mut single_pairs: Vec<(String, Option<String>)> = Vec::new();
    let mut supp_master_name = String::new();
    let mut cust_master_name = String::new();
    let mut company_currency: Option<String> = None;
    let mut has_active_repost = false;
    let mut wh_scope_rows: Vec<String> = Vec::new();
    let mut detail_input_rows: i64 = 0;

    for row in rtt1_rows {
        match row_rs_tag(&row) {
            1 => triggers_found = row_i64(&row, "cnt"),
            2 => {
                let k: String = row.try_get("defkey").unwrap_or_default();
                let v: Option<String> = row.try_get("defvalue").ok().flatten();
                default_pairs.push((k, v));
            }
            3 => {
                let dt: String = row.try_get("doctype").unwrap_or_default();
                let field: String = row.try_get("field").unwrap_or_default();
                let val: Option<String> = row.try_get("value").ok().flatten();
                if dt == "System Settings" {
                    single_pairs.push((field, val));
                } else if dt == "Buying Settings" {
                    supp_master_name = val.unwrap_or_default();
                } else if dt == "Selling Settings" {
                    cust_master_name = val.unwrap_or_default();
                }
            }
            4 => {
                company_currency = row
                    .try_get::<Option<String>, _>("default_currency")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty());
            }
            5 => has_active_repost = true,
            6 => {
                if let Ok(name) = row.try_get::<String, _>("name")
                    && !name.is_empty()
                {
                    wh_scope_rows.push(name);
                }
            }
            7 => detail_input_rows = row_i64(&row, "input_rows"),
            _ => {}
        }
    }

    if triggers_found as usize != REQUIRED_RIV_TRIGGERS.len() || has_active_repost {
        return Ok(Err(FallbackReason::BlockingRepostActive));
    }
    if detail_input_rows > INVOICE_DETAIL_SYNC_ROW_BUDGET as i64 {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    let flags = parse_site_profit_flags_from_pairs(&default_pairs, &single_pairs);
    let currency = company_currency;
    let hide_customer_name =
        supp_master_name == "Supplier Name" && cust_master_name == "Customer Name";
    if filters.warehouse.is_some() && wh_scope_rows.is_empty() {
        return Ok(Err(FallbackReason::UnknownEdgeCase("warehouse_not_found".to_owned())));
    }
    let warehouse_scope = filters.warehouse.as_ref().map(|_| wh_scope_rows);

    Ok(Ok(InvoiceFullPrepared {
        flags,
        currency,
        hide_customer_name,
        warehouse_scope,
    }))
}

async fn emit_invoice_full_rendered_rows(
    rendered: Vec<InvoiceRenderedRow>,
    totals: &mut InvoiceFullTotals,
    emitter: &mut dyn InvoiceRowEmitter,
) -> Result<(), EngineError> {
    for row in rendered {
        if row.indent == Some(1.0) {
            totals.has_child = true;
            totals.total_base += row.selling_amount;
            totals.total_buying += row.buying_amount;
        }
        emitter.emit_row(row.to_json_value()).await?;
    }
    Ok(())
}

async fn render_invoice_full_rows(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    prepared: &InvoiceFullPrepared,
    totals: &mut InvoiceFullTotals,
    emitter: &mut dyn InvoiceRowEmitter,
) -> Result<Option<FallbackReason>, EngineError> {
    let mut day = filters.to_date;
    while day >= filters.from_date {
        let names =
            fetch_all_day_invoice_names(conn, filters, prepared.warehouse_scope.as_deref(), day)
                .await?;
        for chunk in names.chunks(INVOICE_FULL_BATCH_SIZE) {
            let rendered = match render_invoice_batch_with_options(
                conn,
                filters,
                prepared.warehouse_scope.as_deref(),
                chunk,
                &prepared.flags,
                prepared.currency.as_deref(),
                LinkedReturnMode::Fold,
                InvoiceLineOrder::Export,
            )
            .await?
            {
                Ok(rows) => rows,
                Err(reason) => return Ok(Some(reason)),
            };
            emit_invoice_full_rendered_rows(rendered, totals, emitter).await?;
        }
        day -= Duration::days(1);
    }

    let phase0_names =
        fetch_unabsorbed_phase0_linked_returns(conn, filters, prepared.warehouse_scope.as_deref())
            .await?;
    for chunk in phase0_names.chunks(INVOICE_FULL_BATCH_SIZE) {
        let rendered = match render_invoice_batch_with_options(
            conn,
            filters,
            prepared.warehouse_scope.as_deref(),
            chunk,
            &prepared.flags,
            prepared.currency.as_deref(),
            LinkedReturnMode::SkipCertifiedClean,
            InvoiceLineOrder::Export,
        )
        .await?
        {
            Ok(rows) => rows,
            Err(reason) => return Ok(Some(reason)),
        };
        emit_invoice_full_rendered_rows(rendered, totals, emitter).await?;
    }
    Ok(None)
}

fn build_invoice_full_total(
    totals: &InvoiceFullTotals,
    prepared: &InvoiceFullPrepared,
) -> InvoiceRenderedRow {
    build_invoice_total_row(
        totals.total_base,
        totals.total_buying,
        totals.has_child,
        prepared.currency.as_deref(),
        prepared.flags.currency_precision,
        prepared.flags.rounding_method,
    )
}

async fn execute_invoice_full_batched(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    started: Instant,
) -> EngineResult<QueryReportResponse> {
    let prepared = match prepare_invoice_full(conn, filters).await? {
        Ok(prepared) => prepared,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };

    let mut result_rows: Vec<Value> = Vec::new();
    let mut totals = InvoiceFullTotals::default();
    if let Some(reason) =
        render_invoice_full_rows(conn, filters, &prepared, &mut totals, &mut result_rows).await?
    {
        return Ok(EngineOutcome::fallback(reason));
    }

    let total = build_invoice_full_total(&totals, &prepared);
    result_rows.push(total.to_json_value());

    Ok(EngineOutcome::handled(QueryReportResponse {
        result: result_rows,
        columns: invoice_columns(prepared.hide_customer_name),
        message: None,
        chart: None,
        report_summary: None,
        skip_total_row: Value::from(0),
        status: None,
        execution_time: started.elapsed().as_secs_f64(),
        add_total_row: 0,
    }))
}

fn spool_writer_or_fallback(
    created: Result<QueryReportJsonSpoolWriter, EngineError>,
) -> Result<QueryReportJsonSpoolWriter, FallbackReason> {
    created.map_err(|error| {
        tracing::warn!(error = %error, "query-report spool unavailable");
        FallbackReason::UnknownEdgeCase("query_report_spool_unavailable".to_owned())
    })
}

async fn execute_invoice_full_spooled(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    started: Instant,
) -> EngineResult<QueryReportSpool> {
    let mut writer = match spool_writer_or_fallback(QueryReportJsonSpoolWriter::create()) {
        Ok(writer) => writer,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };
    let prepared = match prepare_invoice_full(conn, filters).await {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(reason)) => {
            writer.discard();
            return Ok(EngineOutcome::fallback(reason));
        }
        Err(error) => {
            writer.discard();
            return Err(error);
        }
    };
    let columns = invoice_columns(prepared.hide_customer_name);
    let mut totals = InvoiceFullTotals::default();

    let render_result =
        render_invoice_full_rows(conn, filters, &prepared, &mut totals, &mut writer).await;
    let fallback = match render_result {
        Ok(fallback) => fallback,
        Err(error) => {
            writer.discard();
            return Err(error);
        }
    };
    if let Some(reason) = fallback {
        writer.discard();
        return Ok(EngineOutcome::fallback(reason));
    }

    let total = build_invoice_full_total(&totals, &prepared);
    if let Err(error) = writer.emit_row(total.to_json_value()).await {
        writer.discard();
        return Err(error);
    }
    let path = writer.finish(&columns, started.elapsed().as_secs_f64())?;
    Ok(EngineOutcome::handled(QueryReportSpool {
        file_path: path.to_string_lossy().into_owned(),
    }))
}

async fn execute_invoice_page_batched(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    page: usize,
    started: Instant,
) -> EngineResult<QueryReportResponse> {
    let co_q = sql_quote(&filters.company);
    // For page 1 (`skip == 0`), each invoice renders >= 2 rows (1 header + >= 1 line), so 32 invoices
    // guarantees >= 64 rows (> 50 page size) while scanning 4x fewer correlated `tabPacked Item` subqueries!
    let first_limit = if page == 1 {
        32
    } else {
        INVOICE_KEY_BATCH_SIZE
    };

    let wh_stmt = match filters.warehouse.as_deref() {
        Some(wh) => {
            let wh_q = sql_quote(wh);
            format!(
                "SELECT 6 AS `_rs`, `child`.`name` \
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

    let first_day_keys_sql = build_day_invoice_key_counts_sql(
        Some(7),
        filters,
        None,
        filters.warehouse.as_deref(),
        filters.to_date,
        None,
        first_limit,
    );

    // RTT 1: ALL preflight + snapshot open + active repost + warehouse scope + first day key counts!
    let rtt1_sql = format!(
        "SELECT 1 AS `_rs`, CAST(COUNT(DISTINCT `TRIGGER_NAME`) AS SIGNED) AS `cnt` \
           FROM `information_schema`.`TRIGGERS` \
           WHERE `TRIGGER_SCHEMA` = DATABASE() \
             AND `EVENT_OBJECT_TABLE` = 'tabRepost Item Valuation' \
             AND `TRIGGER_NAME` IN ('{t0}', '{t1}', '{t2}'); \
         SELECT 2 AS `_rs`, `defkey`, `defvalue` \
           FROM `tabDefaultValue` \
           WHERE `parent` = '__default' \
             AND `defkey` IN ('currency_precision', 'float_precision', 'rounding_method'); \
         SELECT 3 AS `_rs`, `doctype`, `field`, `value` \
           FROM `{tab_singles}` \
           WHERE (`doctype` = 'System Settings' AND `field` IN ('currency_precision', 'float_precision', 'rounding_method')) \
              OR (`doctype` = 'Buying Settings' AND `field` = 'supp_master_name') \
              OR (`doctype` = 'Selling Settings' AND `field` = 'cust_master_name'); \
         SELECT 4 AS `_rs`, `default_currency` FROM `{tab_co}` WHERE `name` = {co_q} LIMIT 1; \
         SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; \
         START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY; \
         SELECT 5 AS `_rs`, 1 AS `active` FROM `{tab_riv}` \
           WHERE `status` NOT IN ('Completed', 'Skipped') LIMIT 1; \
         {wh_stmt}\
         {first_day_keys_sql}",
        t0 = REQUIRED_RIV_TRIGGERS[0],
        t1 = REQUIRED_RIV_TRIGGERS[1],
        t2 = REQUIRED_RIV_TRIGGERS[2],
        tab_singles = schema_catalog::TAB_SINGLES,
        tab_co = schema_catalog::TAB_COMPANY,
        tab_riv = schema_catalog::TAB_REPOST_ITEM_VALUATION,
    );

    let rtt1_rows = raw_fetch_all_conn(conn, &rtt1_sql).await?;

    let mut triggers_found: i64 = 0;
    let mut default_pairs: Vec<(String, Option<String>)> = Vec::new();
    let mut single_pairs: Vec<(String, Option<String>)> = Vec::new();
    let mut supp_master_name = String::new();
    let mut cust_master_name = String::new();
    let mut company_currency: Option<String> = None;
    let mut has_active_repost = false;
    let mut wh_scope_rows: Vec<String> = Vec::new();
    let mut first_day_batch: Vec<DayInvoiceKeyCount> = Vec::new();

    for row in rtt1_rows {
        match row_rs_tag(&row) {
            1 => triggers_found = row_i64(&row, "cnt"),
            2 => {
                let k: String = row.try_get("defkey").unwrap_or_default();
                let v: Option<String> = row.try_get("defvalue").ok().flatten();
                default_pairs.push((k, v));
            }
            3 => {
                let dt: String = row.try_get("doctype").unwrap_or_default();
                let field: String = row.try_get("field").unwrap_or_default();
                let val: Option<String> = row.try_get("value").ok().flatten();
                if dt == "System Settings" {
                    single_pairs.push((field, val));
                } else if dt == "Buying Settings" {
                    supp_master_name = val.unwrap_or_default();
                } else if dt == "Selling Settings" {
                    cust_master_name = val.unwrap_or_default();
                }
            }
            4 => {
                company_currency = row
                    .try_get::<Option<String>, _>("default_currency")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty());
            }
            5 => has_active_repost = true,
            6 => {
                if let Ok(name) = row.try_get::<String, _>("name")
                    && !name.is_empty()
                {
                    wh_scope_rows.push(name);
                }
            }
            7 => {
                first_day_batch.push(DayInvoiceKeyCount {
                    name: row.try_get("name")?,
                    posting_time: row_naive_time(&row, "time_key"),
                    rendered_rows: row_i64(&row, "rendered_rows").max(0) as usize,
                });
            }
            _ => {}
        }
    }

    if triggers_found as usize != REQUIRED_RIV_TRIGGERS.len() || has_active_repost {
        return Ok(EngineOutcome::fallback(FallbackReason::BlockingRepostActive));
    }

    let flags = parse_site_profit_flags_from_pairs(&default_pairs, &single_pairs);
    let currency = company_currency.as_deref();
    let hide_customer_name =
        supp_master_name == "Supplier Name" && cust_master_name == "Customer Name";
    if filters.warehouse.is_some() && wh_scope_rows.is_empty() {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "warehouse_not_found".to_owned(),
        )));
    }
    let warehouse_scope = filters.warehouse.as_ref().map(|_| wh_scope_rows);

    // Scan phase-1 invoices day-by-day descending starting with our pre-fetched `first_day_batch`!
    let mut skip = (page - 1).saturating_mul(INVOICE_PAGE_SIZE);
    let mut remaining = INVOICE_PAGE_SIZE;
    let mut front_trim = 0usize;
    let mut selected_names: Vec<String> = Vec::new();
    let mut reached_end_of_phase1 = true;

    let mut day = filters.to_date;
    let mut initial_batch = Some(first_day_batch);
    let mut initial_limit = first_limit;

    'day_loop: while day >= filters.from_date {
        let mut cursor: Option<(NaiveTime, String)> = None;
        loop {
            let (batch, expected_limit) = if let Some(pre) = initial_batch.take() {
                (pre, initial_limit)
            } else {
                initial_limit = INVOICE_KEY_BATCH_SIZE;
                (
                    fetch_day_invoice_key_counts(
                        conn,
                        filters,
                        warehouse_scope.as_deref(),
                        day,
                        cursor.as_ref(),
                        INVOICE_KEY_BATCH_SIZE,
                    )
                    .await?,
                    INVOICE_KEY_BATCH_SIZE,
                )
            };

            if batch.is_empty() {
                break;
            }

            let batch_len = batch.len();
            let last_cursor = batch.last().map(|r| (r.posting_time, r.name.clone()));

            for key_row in batch {
                let row_count = key_row.rendered_rows;
                if skip >= row_count {
                    skip -= row_count;
                    continue;
                }
                if selected_names.is_empty() {
                    front_trim = skip;
                }
                selected_names.push(key_row.name);
                let available = row_count.saturating_sub(skip);
                skip = 0;
                if available >= remaining {
                    remaining = 0;
                    reached_end_of_phase1 = false;
                    break 'day_loop;
                }
                remaining -= available;
            }

            if batch_len < expected_limit {
                break;
            }
            cursor = last_cursor;
        }
        day -= Duration::days(1);
    }

    if reached_end_of_phase1 {
        let phase0_sql = format!(
            "SELECT 1 FROM `{}` \
             WHERE `company` = {} AND `docstatus` = 1 AND `is_opening` != 'Yes' \
               AND `is_return` = 1 AND `return_against` IS NOT NULL \
               AND `posting_date` BETWEEN {} AND {} \
             LIMIT 1",
            schema_catalog::TAB_SALES_INVOICE,
            sql_quote(&filters.company),
            sql_quote_date(filters.from_date),
            sql_quote_date(filters.to_date),
        );
        let has_phase0: bool = !raw_fetch_all_conn(conn, &phase0_sql).await?.is_empty();

        if has_phase0 {
            return Ok(EngineOutcome::fallback(FallbackReason::ReturnOrDebitNote));
        }

        if page > 1 && skip == 0 {
            return Ok(EngineOutcome::fallback(
                FallbackReason::UnknownEdgeCase("final_page_grand_total_requires_full_scan".into()),
            ));
        }
    }

    let rendered = match render_clean_invoice_batch(
        conn,
        filters,
        warehouse_scope.as_deref(),
        &selected_names,
        &flags,
        currency,
    )
    .await?
    {
        Ok(rows) => rows,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };

    if rendered.len() > MAX_SINGLE_FAMILY_ROWS {
        return Err(EngineError::Validation(
            "Invoice page exceeds the row budget. Narrow the date range.".into(),
        ));
    }

    let mut page_rows: Vec<Value> = rendered
        .iter()
        .skip(front_trim)
        .take(INVOICE_PAGE_SIZE)
        .map(InvoiceRenderedRow::to_json_value)
        .collect();

    if reached_end_of_phase1 && page == 1 && remaining > 0 && skip == 0 {
        let mut total_base = 0.0_f64;
        let mut total_buying = 0.0_f64;
        let mut has_child = false;
        for row in &rendered {
            if row.indent == Some(1.0) {
                has_child = true;
                total_base += row.selling_amount;
                total_buying += row.buying_amount;
            }
        }
        let total = build_invoice_total_row(
            total_base,
            total_buying,
            has_child,
            currency,
            flags.currency_precision,
            flags.rounding_method,
        );
        page_rows.push(total.to_json_value());
    }

    Ok(EngineOutcome::handled(QueryReportResponse {
        result: page_rows,
        columns: invoice_columns(hide_customer_name),
        message: None,
        chart: None,
        report_summary: None,
        skip_total_row: Value::from(0),
        status: None,
        execution_time: started.elapsed().as_secs_f64(),
        add_total_row: 0,
    }))
}

#[derive(Debug)]
struct DayInvoiceKeyCount {
    name: String,
    posting_time: NaiveTime,
    rendered_rows: usize,
}

async fn fetch_day_invoice_key_counts(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    day: NaiveDate,
    cursor: Option<&(NaiveTime, String)>,
    limit: usize,
) -> Result<Vec<DayInvoiceKeyCount>, EngineError> {
    if let Some(scope) = warehouse_scope
        && scope.is_empty()
    {
        return Ok(Vec::new());
    }
    let sql = build_day_invoice_key_counts_sql(
        None,
        filters,
        warehouse_scope,
        None,
        day,
        cursor,
        limit,
    );
    let rows = raw_fetch_all_conn(conn, &sql).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(DayInvoiceKeyCount {
            name: row.try_get("name")?,
            posting_time: row_naive_time(&row, "time_key"),
            rendered_rows: row_i64(&row, "rendered_rows").max(0) as usize,
        });
    }
    Ok(out)
}

/// Fetch an ordered batch of Phase-1 invoice names for a single day (`raw_sql`, zero `COM_STMT_PREPARE`).
pub async fn fetch_day_invoice_names_keyset(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    day: NaiveDate,
    cursor: Option<&(NaiveTime, String)>,
    limit: usize,
) -> Result<Vec<(String, NaiveTime)>, EngineError> {
    if let Some(scope) = warehouse_scope
        && scope.is_empty()
    {
        return Ok(Vec::new());
    }

    let need_sii_join = warehouse_scope.is_some()
        || filters.item_code.is_some()
        || filters.brand.is_some();

    let mut where_clauses = vec![
        format!("`si`.`company` = {}", sql_quote(&filters.company)),
        "`si`.`docstatus` = 1".to_string(),
        "COALESCE(`si`.`is_opening`, 'No') != 'Yes'".to_string(),
        format!("`si`.`posting_date` = {}", sql_quote_date(day)),
    ];

    if filters.include_returned_invoices {
        where_clauses.push(
            "(`si`.`is_return` = 0 OR (`si`.`is_return` = 1 AND COALESCE(`si`.`return_against`, '') = ''))"
                .to_string(),
        );
    } else {
        where_clauses.push("`si`.`is_return` = 0".to_string());
    }

    if let Some(ref c) = filters.customer {
        where_clauses.push(format!("`si`.`customer` = {}", sql_quote(c)));
    }
    if let Some(ref si) = filters.sales_invoice {
        where_clauses.push(format!("`si`.`name` = {}", sql_quote(si)));
    }
    if let Some(scope) = warehouse_scope {
        let wh_in = sql_in_list(scope);
        where_clauses.push(format!("`sii`.`warehouse` IN ({wh_in})"));
    }
    if let Some(ref item) = filters.item_code {
        where_clauses.push(format!("`sii`.`item_code` = {}", sql_quote(item)));
    }
    if let Some(ref brand) = filters.brand {
        where_clauses.push(format!("`sii`.`brand` = {}", sql_quote(brand)));
    }
    if let Some((ctime, cname)) = cursor {
        let t_q = sql_quote_time(*ctime);
        let n_q = sql_quote(cname);
        where_clauses.push(format!(
            "(COALESCE(`si`.`posting_time`, '00:00:00') < {t_q} \
              OR (COALESCE(`si`.`posting_time`, '00:00:00') = {t_q} AND CAST(`si`.`name` AS BINARY) > CAST({n_q} AS BINARY)))"
        ));
    }

    let join_sql = if need_sii_join {
        format!(
            "INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name`",
            schema_catalog::TAB_SALES_INVOICE_ITEM
        )
    } else {
        String::new()
    };
    let distinct_sql = if need_sii_join { "DISTINCT " } else { "" };

    let sql = format!(
        "SELECT {distinct_sql}`si`.`name`, COALESCE(`si`.`posting_time`, '00:00:00') AS `time_key` \
         FROM `{}` AS `si` \
         {join_sql} \
         WHERE {} \
         ORDER BY `time_key` DESC, CAST(`si`.`name` AS BINARY) ASC \
         LIMIT {limit}",
        schema_catalog::TAB_SALES_INVOICE,
        where_clauses.join(" AND ")
    );

    let rows = raw_fetch_all_conn(conn, &sql).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get("name")?;
        let t = row_naive_time(&row, "time_key");
        out.push((name, t));
    }
    Ok(out)
}

/// Fetch ALL ordered Phase-1 invoice names for a single day in ONE single query (~25 KiB for 1,000
/// invoices), eliminating multi-batch cursor roundtrips and preventing any cursor-boundary drops!
pub async fn fetch_all_day_invoice_keys(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    day: NaiveDate,
) -> Result<Vec<(String, NaiveTime)>, EngineError> {
    if let Some(scope) = warehouse_scope
        && scope.is_empty()
    {
        return Ok(Vec::new());
    }

    let need_sii_join = warehouse_scope.is_some()
        || filters.item_code.is_some()
        || filters.brand.is_some();

    let mut where_clauses = vec![
        format!("`si`.`company` = {}", sql_quote(&filters.company)),
        "`si`.`docstatus` = 1".to_string(),
        "COALESCE(`si`.`is_opening`, 'No') != 'Yes'".to_string(),
        format!("`si`.`posting_date` = {}", sql_quote_date(day)),
    ];

    if filters.include_returned_invoices {
        where_clauses.push(
            "(`si`.`is_return` = 0 OR (`si`.`is_return` = 1 AND COALESCE(`si`.`return_against`, '') = ''))"
                .to_string(),
        );
    } else {
        where_clauses.push("`si`.`is_return` = 0".to_string());
    }

    if let Some(ref c) = filters.customer {
        where_clauses.push(format!("`si`.`customer` = {}", sql_quote(c)));
    }
    if let Some(ref si) = filters.sales_invoice {
        where_clauses.push(format!("`si`.`name` = {}", sql_quote(si)));
    }
    if let Some(scope) = warehouse_scope {
        let wh_in = sql_in_list(scope);
        where_clauses.push(format!("`sii`.`warehouse` IN ({wh_in})"));
    }
    if let Some(ref item) = filters.item_code {
        where_clauses.push(format!("`sii`.`item_code` = {}", sql_quote(item)));
    }
    if let Some(ref brand) = filters.brand {
        where_clauses.push(format!("`sii`.`brand` = {}", sql_quote(brand)));
    }

    let join_sql = if need_sii_join {
        format!(
            "INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name`",
            schema_catalog::TAB_SALES_INVOICE_ITEM
        )
    } else {
        String::new()
    };
    let distinct_sql = if need_sii_join { "DISTINCT " } else { "" };

    let sql = format!(
        "SELECT {distinct_sql}`si`.`name`, COALESCE(`si`.`posting_time`, '00:00:00') AS `time_key` \
         FROM `{}` AS `si` \
         {join_sql} \
         WHERE {} \
         ORDER BY `time_key` DESC, CAST(`si`.`name` AS BINARY) ASC",
        schema_catalog::TAB_SALES_INVOICE,
        where_clauses.join(" AND ")
    );

    let rows = raw_fetch_all_conn(conn, &sql).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push((
            row.try_get::<String, _>("name")?,
            row_naive_time(&row, "time_key"),
        ));
    }
    Ok(out)
}

pub async fn fetch_all_day_invoice_names(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    day: NaiveDate,
) -> Result<Vec<String>, EngineError> {
    Ok(
        fetch_all_day_invoice_keys(conn, filters, warehouse_scope, day)
            .await?
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnabsorbedPhase0LinkedReturnKey {
    pub(crate) name: String,
    pub(crate) return_against: String,
    pub(crate) posting_date: NaiveDate,
}

/// Fetch ordered Phase-0 standalone linked-return keys in `[from_date..=to_date]`
/// whose `return_against` original invoice is NOT present in Phase 1 (matching
/// `invoice_batches.py:178-183`), in exact descending `(posting_date, posting_time)` + ASC binary `name` order.
pub(crate) async fn fetch_unabsorbed_phase0_linked_return_keys(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
) -> Result<Vec<UnabsorbedPhase0LinkedReturnKey>, EngineError> {
    if let Some(scope) = warehouse_scope
        && scope.is_empty()
    {
        return Ok(Vec::new());
    }

    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);
    let need_sii_join = warehouse_scope.is_some()
        || filters.item_code.is_some()
        || filters.brand.is_some();

    let mut where_clauses = vec![
        format!("`si`.`company` = {co_q}"),
        "`si`.`docstatus` = 1".to_string(),
        "`si`.`is_opening` != 'Yes'".to_string(),
        "`si`.`is_return` = 1".to_string(),
        "`si`.`return_against` IS NOT NULL AND `si`.`return_against` != ''".to_string(),
        format!("`si`.`posting_date` BETWEEN {from_q} AND {to_q}"),
    ];
    if let Some(ref c) = filters.customer {
        where_clauses.push(format!("`si`.`customer` = {}", sql_quote(c)));
    }
    if let Some(ref si) = filters.sales_invoice {
        where_clauses.push(format!("`si`.`name` = {}", sql_quote(si)));
    }
    if let Some(scope) = warehouse_scope {
        let wh_in = sql_in_list(scope);
        where_clauses.push(format!("`sii`.`warehouse` IN ({wh_in})"));
    }
    if let Some(ref item) = filters.item_code {
        where_clauses.push(format!("`sii`.`item_code` = {}", sql_quote(item)));
    }
    if let Some(ref brand) = filters.brand {
        where_clauses.push(format!("`sii`.`brand` = {}", sql_quote(brand)));
    }

    let join_sql = if need_sii_join {
        format!(
            "INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name`",
            schema_catalog::TAB_SALES_INVOICE_ITEM
        )
    } else {
        String::new()
    };
    let distinct_sql = if need_sii_join { "DISTINCT " } else { "" };

    let sql = format!(
        "SELECT {distinct_sql}`si`.`name`, `si`.`return_against`, \
                `si`.`posting_date`, COALESCE(`si`.`posting_time`, '00:00:00') AS `time_key` \
         FROM `{tab_si}` AS `si` \
         {join_sql} \
         WHERE {cond} \
         ORDER BY `si`.`posting_date` DESC, `time_key` DESC, CAST(`si`.`name` AS BINARY) ASC",
        tab_si = schema_catalog::TAB_SALES_INVOICE,
        cond = where_clauses.join(" AND ")
    );

    let rows = raw_fetch_all_conn(conn, &sql).await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let mut candidates: Vec<UnabsorbedPhase0LinkedReturnKey> = Vec::with_capacity(rows.len());
    let mut originals_set: HashSet<String> = HashSet::new();
    for row in rows {
        let name: String = row.try_get("name")?;
        let ra: String = row
            .try_get::<Option<String>, _>("return_against")
            .ok()
            .flatten()
            .unwrap_or_default();
        if !ra.is_empty() {
            originals_set.insert(ra.clone());
        }
        candidates.push(UnabsorbedPhase0LinkedReturnKey {
            name,
            return_against: ra,
            posting_date: row.try_get("posting_date")?,
        });
    }

    // Check which `return_against` invoices exist in Phase 1 under the exact same filters.
    let originals: Vec<String> = originals_set.into_iter().collect();
    let mut absorbed: HashSet<String> = HashSet::new();
    if !originals.is_empty() {
        let mut p1_where = vec![
            format!("`si`.`company` = {co_q}"),
            "`si`.`docstatus` = 1".to_string(),
            "`si`.`is_opening` != 'Yes'".to_string(),
            format!("`si`.`posting_date` BETWEEN {from_q} AND {to_q}"),
            format!("`si`.`name` IN ({})", sql_in_list(&originals)),
        ];
        if filters.include_returned_invoices {
            p1_where.push(
                "(`si`.`is_return` = 0 OR (`si`.`is_return` = 1 AND COALESCE(`si`.`return_against`, '') = ''))"
                    .to_string(),
            );
        } else {
            p1_where.push("`si`.`is_return` = 0".to_string());
        }
        if let Some(ref c) = filters.customer {
            p1_where.push(format!("`si`.`customer` = {}", sql_quote(c)));
        }
        if let Some(ref si) = filters.sales_invoice {
            p1_where.push(format!("`si`.`name` = {}", sql_quote(si)));
        }
        if let Some(scope) = warehouse_scope {
            let wh_in = sql_in_list(scope);
            p1_where.push(format!("`sii`.`warehouse` IN ({wh_in})"));
        }
        if let Some(ref item) = filters.item_code {
            p1_where.push(format!("`sii`.`item_code` = {}", sql_quote(item)));
        }
        if let Some(ref brand) = filters.brand {
            p1_where.push(format!("`sii`.`brand` = {}", sql_quote(brand)));
        }
        let abs_sql = format!(
            "SELECT {distinct_sql}`si`.`name` \
             FROM `{tab_si}` AS `si` \
             {join_sql} \
             WHERE {}",
            p1_where.join(" AND "),
            tab_si = schema_catalog::TAB_SALES_INVOICE
        );
        for row in raw_fetch_all_conn(conn, &abs_sql).await? {
            if let Ok(n) = row.try_get::<String, _>("name") {
                absorbed.insert(n);
            }
        }
    }

    Ok(candidates
        .into_iter()
        .filter(|key| !absorbed.contains(&key.return_against))
        .collect())
}

/// Fetch ordered Phase-0 standalone linked-return invoice names under the same
/// absorption semantics as [`fetch_unabsorbed_phase0_linked_return_keys`].
pub async fn fetch_unabsorbed_phase0_linked_returns(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
) -> Result<Vec<String>, EngineError> {
    Ok(
        fetch_unabsorbed_phase0_linked_return_keys(conn, filters, warehouse_scope)
            .await?
            .into_iter()
            .map(|key| key.name)
            .collect(),
    )
}

#[derive(Debug)]
struct RawInvoiceLine {
    parent: String,
    item_row: String,
    customer: Option<String>,
    customer_group: Option<String>,
    customer_name: Option<String>,
    posting_date: NaiveDate,
    posting_time: NaiveTime,
    project: Option<String>,
    item_code: String,
    item_name: Option<String>,
    item_group: Option<String>,
    brand: Option<String>,
    description: Option<String>,
    warehouse: String,
    stock_qty: f64,
    base_net_amount: f64,
    item_valuation_rate: f64,
    item_standard_rate: f64,
    valuation_method: String,
}

#[derive(Debug, Clone)]
struct SleEntry {
    stock_value: f64,
    stock_value_difference: f64,
    actual_qty: f64,
    posting_datetime: NaiveDateTime,
    creation: NaiveDateTime,
}

#[derive(Debug)]
struct SleRecord {
    item_code: String,
    warehouse: String,
    voucher_no: String,
    voucher_detail_no: String,
    entry: SleEntry,
}

fn detect_same_batch_ordering_ties(records: &[SleRecord]) -> HashSet<(String, String)> {
    let mut seen_orderings: HashMap<(&str, &str), HashSet<(NaiveDateTime, NaiveDateTime)>> =
        HashMap::new();
    let mut tie_pairs = HashSet::new();
    for record in records {
        let pair = (record.item_code.as_str(), record.warehouse.as_str());
        if !seen_orderings
            .entry(pair)
            .or_default()
            .insert((record.entry.posting_datetime, record.entry.creation))
        {
            tie_pairs.insert((record.item_code.clone(), record.warehouse.clone()));
        }
    }
    tie_pairs
}

fn build_latest_sle_index<'a>(
    records: &'a [SleRecord],
) -> HashMap<(&'a str, &'a str, &'a str, &'a str), usize> {
    let mut latest_sle: HashMap<(&'a str, &'a str, &'a str, &'a str), usize> =
        HashMap::with_capacity(records.len());
    for (idx, record) in records.iter().enumerate() {
        let key = (
            record.item_code.as_str(),
            record.warehouse.as_str(),
            record.voucher_no.as_str(),
            record.voucher_detail_no.as_str(),
        );
        match latest_sle.get(&key) {
            Some(prev_idx)
                if (
                    records[*prev_idx].entry.posting_datetime,
                    records[*prev_idx].entry.creation,
                ) >= (record.entry.posting_datetime, record.entry.creation) => {}
            _ => {
                latest_sle.insert(key, idx);
            }
        }
    }
    latest_sle
}

#[allow(clippy::too_many_arguments)]
fn invoice_zero_predecessor_spec_if_needed(
    tie_pairs: &HashSet<(String, String)>,
    latest_sle: &HashMap<(&str, &str, &str, &str), usize>,
    sle_records: &[SleRecord],
    item_code: &str,
    warehouse: &str,
    voucher_no: &str,
    voucher_detail_no: &str,
    currency_precision: i32,
    line_posting_datetime: NaiveDateTime,
    qty: f64,
    valuation_method: &str,
) -> Option<(ReplaySleKey, ZeroPredecessorContextSpec)> {
    if tie_pairs.contains(&(item_code.to_string(), warehouse.to_string())) {
        return None;
    }
    let key = (item_code, warehouse, voucher_no, voucher_detail_no);
    let sle = &sle_records[*latest_sle.get(&key)?].entry;
    if sle.actual_qty == 0.0 {
        return None;
    }
    let derived_prev = sle.stock_value - sle.stock_value_difference;
    if derived_prev.abs() < 1e-4
        || is_rounding_ambiguous(sle.stock_value_difference, Some(currency_precision))
    {
        Some((
            (
                item_code.to_string(),
                warehouse.to_string(),
                voucher_no.to_string(),
                voucher_detail_no.to_string(),
            ),
            ZeroPredecessorContextSpec {
                posting_datetime: sle.posting_datetime,
                creation: sle.creation,
                line_posting_datetime,
                qty,
                valuation_method: valuation_method.to_string(),
            },
        ))
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct PackedItemComponent {
    parent: String,
    parent_item: String,
    parent_detail_docname: String,
    item_code: String,
    warehouse: Option<String>,
    qty: f64,
    serial_and_batch_bundle: Option<String>,
    item_valuation_rate: f64,
    item_standard_rate: f64,
    valuation_method: String,
}

/// Child-line ordering within each invoice family for `render_invoice_batch_with_options`.
///
/// ERPNext's report page orders `Sales Invoice Item` rows by their display `idx`, while the
/// Python CSV exporter orders them by the child-row primary key `name` (the observed
/// acceptance fixture's order); persisted export bytes must match the Python exporter exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvoiceLineOrder {
    /// Report page order: `Sales Invoice Item` display index.
    ReportPage,
    /// Python CSV exporter order: child-row primary key.
    Export,
}

impl InvoiceLineOrder {
    fn sql(self) -> &'static str {
        match self {
            Self::ReportPage => "`sii`.`idx` ASC",
            Self::Export => "`sii`.`name` ASC",
        }
    }

    fn packed_sql(self) -> &'static str {
        match self {
            Self::ReportPage => "`packed`.`idx` ASC",
            Self::Export => "`packed`.`name` ASC",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InvoiceOutput {
    ExportCsv,
    ReportTree(InvoiceLineOrder),
}

/// Linked-return handling mode for `render_invoice_batch_with_options`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkedReturnMode {
    /// Query `return_against IN (...)` and fail closed (`ReturnOrDebitNote`) if any linked return exists.
    Reject,
    /// Query linked returns in `[from_date..=to_date]` and fold non-legacy returns via `apply_linked_return_fold`.
    Fold,
    /// Caller already proved zero linked returns touch these invoices inside the same `REPEATABLE READ`
    /// snapshot (`!linked_return_days.contains(&day)`), so skip `SELECT 2` completely!
    SkipCertifiedClean,
}

/// Render a batch of ordered `invoice_names` into exact ERPNext invoice-tree rows
/// (`indent = 0.0` header followed by `indent = 1.0` child lines and `indent = 2.0` packed
/// Product Bundle component lines), failing closed on any linked return or Set B edge case.
pub async fn render_clean_invoice_batch(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    invoice_names: &[String],
    flags: &SiteProfitFlags,
    currency: Option<&str>,
) -> Result<Result<Vec<InvoiceRenderedRow>, FallbackReason>, EngineError> {
    render_invoice_batch_with_options(
        conn,
        filters,
        warehouse_scope,
        invoice_names,
        flags,
        currency,
        LinkedReturnMode::Reject,
        InvoiceLineOrder::ReportPage,
    )
    .await
}

/// Render a batch of ordered `invoice_names` with configurable linked-return handling.
///
/// Executes in **2 total MariaDB roundtrips** (zero `COM_STMT_PREPARE`):
/// 1. Multi-statement batch: `tabPacked Item` + optional linked returns + `SI+SII+Item` + `SLE`.
/// 2. Multi-statement batch: tuple-`IN` cross-voucher SLE tie detection (+ any needed predecessor lookups).
pub async fn render_invoice_batch_with_options(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    invoice_names: &[String],
    flags: &SiteProfitFlags,
    currency: Option<&str>,
    linked_return_mode: LinkedReturnMode,
    invoice_line_order: InvoiceLineOrder,
) -> Result<Result<Vec<InvoiceRenderedRow>, FallbackReason>, EngineError> {
    render_invoice_batch(
        conn, filters, warehouse_scope, invoice_names, flags, currency,
        linked_return_mode, InvoiceOutput::ReportTree(invoice_line_order),
    )
    .await
}

pub(crate) async fn render_invoice_batch(
    conn: &mut MySqlConnection,
    filters: &InvoiceFilters,
    warehouse_scope: Option<&[String]>,
    invoice_names: &[String],
    flags: &SiteProfitFlags,
    currency: Option<&str>,
    linked_return_mode: LinkedReturnMode,
    output: InvoiceOutput,
) -> Result<Result<Vec<InvoiceRenderedRow>, FallbackReason>, EngineError> {
    let invoice_line_order = match output {
        InvoiceOutput::ExportCsv => InvoiceLineOrder::Export,
        InvoiceOutput::ReportTree(order) => order,
    };
    if invoice_names.is_empty() {
        return Ok(Ok(Vec::new()));
    }

    let allow_linked_returns = linked_return_mode == LinkedReturnMode::Fold;
    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);
    let names_in = sql_in_list(invoice_names);

    let mut line_where = vec![format!("`si`.`name` IN ({names_in})")];
    if let Some(scope) = warehouse_scope {
        let wh_in = sql_in_list(scope);
        line_where.push(format!("`sii`.`warehouse` IN ({wh_in})"));
    }
    if let Some(ref ic) = filters.item_code {
        line_where.push(format!("`sii`.`item_code` = {}", sql_quote(ic)));
    }
    if let Some(ref br) = filters.brand {
        line_where.push(format!("`sii`.`brand` = {}", sql_quote(br)));
    }

    let ret_stmt = match linked_return_mode {
        LinkedReturnMode::Fold => format!(
            "SELECT 2 AS `_rs`, `si`.`return_against`, `sii`.`sales_invoice_item`, \
                    `sii`.`stock_qty` AS `qty`, `sii`.`base_net_amount` AS `base_amount` \
             FROM `{tab_si}` AS `si` \
             INNER JOIN `{tab_sii}` AS `sii` ON `sii`.`parent` = `si`.`name` \
             WHERE `si`.`company` = {co_q} AND `si`.`docstatus` = 1 AND `si`.`is_return` = 1 \
               AND COALESCE(`si`.`is_opening`, 'No') != 'Yes' \
               AND `si`.`posting_date` BETWEEN {from_q} AND {to_q} \
               AND `si`.`return_against` IN ({names_in}) \
             ORDER BY `si`.`posting_date` DESC, COALESCE(`si`.`posting_time`, '00:00:00') DESC, \
                      `si`.`name` ASC, `sii`.`idx` ASC; ",
            tab_si = schema_catalog::TAB_SALES_INVOICE,
            tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM,
        ),
        LinkedReturnMode::Reject => format!(
            "SELECT 2 AS `_rs`, 1 AS `found` FROM `{tab_si}` \
             WHERE `company` = {co_q} AND `docstatus` = 1 AND `is_return` = 1 \
               AND `posting_date` BETWEEN {from_q} AND {to_q} \
               AND `return_against` IN ({names_in}) \
             LIMIT 1; ",
            tab_si = schema_catalog::TAB_SALES_INVOICE,
        ),
        LinkedReturnMode::SkipCertifiedClean => String::new(),
    };

    // RTT 1: Collapse ALL 4 invoice-batch queries into ONE single multi-statement `raw_sql` call!
    let batch_sql = format!(
        "SELECT 1 AS `_rs`, `packed`.`parent`, COALESCE(`packed`.`parent_item`, '') AS `parent_item`, \
                COALESCE(`packed`.`parent_detail_docname`, '') AS `parent_detail_docname`, \
                COALESCE(`packed`.`item_code`, '') AS `item_code`, `packed`.`warehouse`, `packed`.`qty`, \
                `packed`.`serial_and_batch_bundle`, \
                COALESCE(`packed_item`.`name`, '') AS `item_master_name`, \
                COALESCE(`packed_item`.`valuation_rate`, 0) AS `item_valuation_rate`, \
                COALESCE(`packed_item`.`standard_rate`, 0) AS `item_standard_rate`, \
                COALESCE(\
                    NULLIF(`packed_item`.`valuation_method`, ''), \
                    NULLIF(`company_valuation`.`valuation_method`, ''), \
                    NULLIF(`stock_valuation`.`value`, ''), \
                    'FIFO'\
                ) AS `valuation_method` \
         FROM `tabPacked Item` AS `packed` \
         LEFT JOIN `{tab_item}` AS `packed_item` ON `packed_item`.`name` = `packed`.`item_code` \
         LEFT JOIN `tabCompany` AS `company_valuation` ON `company_valuation`.`name` = {co_q} \
         LEFT JOIN `tabSingles` AS `stock_valuation` \
           ON `stock_valuation`.`doctype` = 'Stock Settings' \
          AND `stock_valuation`.`field` = 'valuation_method' \
         WHERE `packed`.`docstatus` = 1 AND `packed`.`parenttype` = 'Sales Invoice' \
           AND `packed`.`parent` IN ({names_in}) \
         ORDER BY `packed`.`parent` ASC, {packed_order}; \
         {ret_stmt}\
         SELECT 3 AS `_rs`, \
            `si`.`name` AS `parent`, \
            `sii`.`name` AS `item_row`, \
            `si`.`customer`, \
            `si`.`customer_group`, \
            `si`.`customer_name`, \
            `si`.`posting_date`, \
            COALESCE(`si`.`posting_time`, '00:00:00') AS `posting_time`, \
            `si`.`project`, \
            `si`.`update_stock`, \
            COALESCE(`si`.`is_debit_note`, 0) AS `is_debit_note`, \
            COALESCE(`sii`.`delivered_by_supplier`, 0) AS `delivered_by_supplier`, \
            COALESCE(`sii`.`dn_detail`, '') AS `dn_detail`, \
            COALESCE(`sii`.`item_code`, '') AS `item_code`, \
            `sii`.`item_name`, \
            COALESCE(`item`.`item_group`, `sii`.`item_group`) AS `item_group`, \
            `sii`.`brand`, \
            `sii`.`description`, \
            COALESCE(`sii`.`warehouse`, '') AS `warehouse`, \
            `sii`.`stock_qty`, \
            `sii`.`base_net_amount`, \
            COALESCE(`item`.`is_stock_item`, 1) AS `is_stock_item`, \
            COALESCE(`item`.`name`, '') AS `item_master_name`, \
            COALESCE(`sii`.`serial_and_batch_bundle`, '') AS `serial_and_batch_bundle`, \
            COALESCE(`sii`.`serial_no`, '') AS `serial_no`, \
            COALESCE(`sii`.`batch_no`, '') AS `batch_no`, \
            COALESCE(`item`.`has_serial_no`, 0) AS `has_serial_no`, \
            COALESCE(`item`.`has_batch_no`, 0) AS `has_batch_no`, \
            COALESCE(`item`.`valuation_rate`, 0) AS `item_valuation_rate`, \
            COALESCE(`item`.`standard_rate`, 0) AS `item_standard_rate`, \
            COALESCE(\
                NULLIF(`item`.`valuation_method`, ''), \
                NULLIF(`company_valuation`.`valuation_method`, ''), \
                NULLIF(`stock_valuation`.`value`, ''), \
                'FIFO'\
            ) AS `valuation_method` \
         FROM `{tab_si}` AS `si` \
         INNER JOIN `{tab_sii}` AS `sii` ON `sii`.`parent` = `si`.`name` \
         LEFT JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code` \
         LEFT JOIN `tabCompany` AS `company_valuation` ON `company_valuation`.`name` = {co_q} \
         LEFT JOIN `tabSingles` AS `stock_valuation` \
           ON `stock_valuation`.`doctype` = 'Stock Settings' \
          AND `stock_valuation`.`field` = 'valuation_method' \
         WHERE {line_where_sql} \
         ORDER BY `si`.`name` ASC, {line_order}; \
         SELECT 4 AS `_rs`, `item_code`, `warehouse`, `voucher_no`, `voucher_detail_no`, \
                `stock_value`, `stock_value_difference`, `actual_qty`, \
                `posting_datetime`, `creation` \
         FROM `{tab_sle}` \
         WHERE `voucher_no` IN ({names_in}) \
           AND `voucher_type` = 'Sales Invoice' \
           AND `company` = {co_q} \
           AND `is_cancelled` = 0",
        tab_si = schema_catalog::TAB_SALES_INVOICE,
        tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM,
        tab_item = schema_catalog::TAB_ITEM,
        tab_sle = schema_catalog::TAB_STOCK_LEDGER_ENTRY,
        line_where_sql = line_where.join(" AND "),
        line_order = invoice_line_order.sql(),
        packed_order = invoice_line_order.packed_sql(),
    );

    let batch_rows = raw_fetch_all_conn(conn, &batch_sql).await?;

    let mut packed_rows = Vec::new();
    let mut return_rows = Vec::new();
    let mut raw_line_rows = Vec::new();
    let mut sle_rows = Vec::new();
    for row in batch_rows {
        match row_rs_tag(&row) {
            1 => packed_rows.push(row),
            2 => return_rows.push(row),
            3 => raw_line_rows.push(row),
            4 => sle_rows.push(row),
            _ => {}
        }
    }

    if linked_return_mode == LinkedReturnMode::Reject && !return_rows.is_empty() {
        return Ok(Err(FallbackReason::ReturnOrDebitNote));
    }

    let mut returned_by_parent_item: HashMap<String, HashMap<String, Vec<LinkedReturnEntry>>> =
        HashMap::new();
    if allow_linked_returns {
        for rrow in return_rows {
            let return_against: String = rrow
                .try_get::<Option<String>, _>("return_against")
                .ok()
                .flatten()
                .unwrap_or_default();
            let si_item: Option<String> = rrow
                .try_get::<Option<String>, _>("sales_invoice_item")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty());
            let Some(si_item) = si_item else {
                return Ok(Err(FallbackReason::ReturnOrDebitNote));
            };
            returned_by_parent_item
                .entry(return_against)
                .or_default()
                .entry(si_item)
                .or_default()
                .push(LinkedReturnEntry {
                    qty: rrow
                        .try_get::<Decimal, _>("qty")
                        .unwrap_or(Decimal::ZERO)
                        .to_f64()
                        .unwrap_or(0.0),
                    base_amount: rrow
                        .try_get::<Decimal, _>("base_amount")
                        .unwrap_or(Decimal::ZERO)
                        .to_f64()
                        .unwrap_or(0.0),
                });
        }
    }

    let mut packed_by_parent_item: HashMap<String, HashMap<String, Vec<PackedItemComponent>>> =
        HashMap::new();
    for prow in packed_rows {
        let comp = PackedItemComponent {
            parent: prow.try_get("parent")?,
            parent_item: prow
                .try_get::<Option<String>, _>("parent_item")
                .ok()
                .flatten()
                .unwrap_or_default(),
            parent_detail_docname: prow
                .try_get::<String, _>("parent_detail_docname")
                .unwrap_or_default(),
            item_code: prow.try_get::<String, _>("item_code").unwrap_or_default(),
            warehouse: prow
                .try_get::<Option<String>, _>("warehouse")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty()),
            qty: prow
                .try_get::<Decimal, _>("qty")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            serial_and_batch_bundle: prow
                .try_get::<Option<String>, _>("serial_and_batch_bundle")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty()),
            item_valuation_rate: prow
                .try_get::<Decimal, _>("item_valuation_rate")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            item_standard_rate: prow
                .try_get::<Decimal, _>("item_standard_rate")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            valuation_method: prow.try_get("valuation_method").unwrap_or_default(),
        };
        let item_master_name: String = prow.try_get("item_master_name").unwrap_or_default();
        if comp.serial_and_batch_bundle.is_some()
            || comp.item_code.is_empty()
            || item_master_name.is_empty()
            || !comp.item_valuation_rate.is_finite()
            || !comp.item_standard_rate.is_finite()
            || comp.valuation_method.is_empty()
        {
            return Ok(Err(FallbackReason::ProductBundle));
        }
        packed_by_parent_item
            .entry(comp.parent.clone())
            .or_default()
            .entry(comp.parent_item.clone())
            .or_default()
            .push(comp);
    }

    let mut raw_lines: Vec<RawInvoiceLine> = Vec::with_capacity(raw_line_rows.len());
    for row in raw_line_rows {
        let parent: String = row.try_get("parent")?;
        let update_stock = row_i64(&row, "update_stock");
        let is_debit_note = row_i64(&row, "is_debit_note");
        let delivered_by_supplier = row_i64(&row, "delivered_by_supplier");
        let dn_detail: String = row.try_get("dn_detail").unwrap_or_default();
        let is_stock_item = row_i64(&row, "is_stock_item");
        let item_master_name: String = row.try_get("item_master_name").unwrap_or_default();
        let serial_and_batch_bundle: String = row
            .try_get("serial_and_batch_bundle")
            .unwrap_or_default();
        let serial_no: String = row.try_get("serial_no").unwrap_or_default();
        let batch_no: String = row.try_get("batch_no").unwrap_or_default();
        let has_serial_no = row_i64(&row, "has_serial_no");
        let has_batch_no = row_i64(&row, "has_batch_no");
        let item_valuation_rate = row
            .try_get::<Decimal, _>("item_valuation_rate")
            .unwrap_or(Decimal::ZERO)
            .to_f64()
            .unwrap_or(0.0);
        let item_standard_rate = row
            .try_get::<Decimal, _>("item_standard_rate")
            .unwrap_or(Decimal::ZERO)
            .to_f64()
            .unwrap_or(0.0);
        let valuation_method: String = row.try_get("valuation_method").unwrap_or_default();
        let item_code: String = row.try_get("item_code").unwrap_or_default();
        let warehouse: String = row.try_get("warehouse").unwrap_or_default();
        let is_bundle = packed_by_parent_item
            .get(parent.as_str())
            .is_some_and(|by_item| by_item.contains_key(item_code.as_str()));

        if update_stock != 1
            || is_debit_note != 0
            || delivered_by_supplier != 0
            || !dn_detail.is_empty()
            || (!is_bundle && is_stock_item != 1)
            || item_code.is_empty()
            || warehouse.is_empty()
            || item_master_name.is_empty()
            || !item_valuation_rate.is_finite()
            || !item_standard_rate.is_finite()
            || valuation_method.is_empty()
            || !serial_and_batch_bundle.is_empty()
            || !serial_no.is_empty()
            || !batch_no.is_empty()
            || has_serial_no != 0
            || has_batch_no != 0
        {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        }

        let stock_qty: Decimal = row.try_get("stock_qty").unwrap_or(Decimal::ZERO);
        let base_net_amount: Decimal = row.try_get("base_net_amount").unwrap_or(Decimal::ZERO);

        let line = RawInvoiceLine {
            parent,
            item_row: row.try_get("item_row")?,
            customer: row.try_get::<Option<String>, _>("customer").ok().flatten(),
            customer_group: row
                .try_get::<Option<String>, _>("customer_group")
                .ok()
                .flatten(),
            customer_name: row
                .try_get::<Option<String>, _>("customer_name")
                .ok()
                .flatten(),
            posting_date: row.try_get("posting_date")?,
            posting_time: row_naive_time(&row, "posting_time"),
            project: row.try_get::<Option<String>, _>("project").ok().flatten(),
            item_code,
            item_name: row.try_get::<Option<String>, _>("item_name").ok().flatten(),
            item_group: row.try_get::<Option<String>, _>("item_group").ok().flatten(),
            brand: row.try_get::<Option<String>, _>("brand").ok().flatten(),
            description: row
                .try_get::<Option<String>, _>("description")
                .ok()
                .flatten(),
            warehouse,
            stock_qty: stock_qty.to_f64().unwrap_or(0.0),
            base_net_amount: base_net_amount.to_f64().unwrap_or(0.0),
            item_valuation_rate,
            item_standard_rate,
            valuation_method,
        };
        raw_lines.push(line);
    }
    let mut lines_by_invoice: HashMap<&str, Vec<&RawInvoiceLine>> =
        HashMap::with_capacity(invoice_names.len());
    for line in &raw_lines {
        lines_by_invoice
            .entry(line.parent.as_str())
            .or_default()
            .push(line);
    }

    let mut sle_records: Vec<SleRecord> = Vec::with_capacity(sle_rows.len());

    for row in sle_rows {
        let item_code: String = row
            .try_get::<Option<String>, _>("item_code")
            .ok()
            .flatten()
            .unwrap_or_default();
        let warehouse: String = row
            .try_get::<Option<String>, _>("warehouse")
            .ok()
            .flatten()
            .unwrap_or_default();
        let voucher_no: String = row
            .try_get::<Option<String>, _>("voucher_no")
            .ok()
            .flatten()
            .unwrap_or_default();
        let voucher_detail_no: String = row
            .try_get::<Option<String>, _>("voucher_detail_no")
            .ok()
            .flatten()
            .unwrap_or_default();
        let stock_value: Decimal = row.try_get("stock_value").unwrap_or(Decimal::ZERO);
        let stock_value_diff: Decimal = row
            .try_get("stock_value_difference")
            .unwrap_or(Decimal::ZERO);
        let actual_qty: Decimal = row.try_get("actual_qty").unwrap_or(Decimal::ZERO);
        let Some(posting_datetime) = row
            .try_get::<Option<NaiveDateTime>, _>("posting_datetime")
            .ok()
            .flatten()
        else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };
        let Some(creation) = row
            .try_get::<Option<NaiveDateTime>, _>("creation")
            .ok()
            .flatten()
        else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };

        sle_records.push(SleRecord {
            item_code,
            warehouse,
            voucher_no,
            voucher_detail_no,
            entry: SleEntry {
                stock_value: stock_value.to_f64().unwrap_or(0.0),
                stock_value_difference: stock_value_diff.to_f64().unwrap_or(0.0),
                actual_qty: actual_qty.to_f64().unwrap_or(0.0),
                posting_datetime,
                creation,
            },
        });
    }

    let mut tie_pairs = detect_same_batch_ordering_ties(&sle_records);
    let latest_sle = build_latest_sle_index(&sle_records);

    let matched_tuples: Vec<PredKeyRef<'_>> = latest_sle
        .iter()
        .map(|((ic, wh, _, _), idx)| {
            let entry = &sle_records[*idx].entry;
            (*ic, *wh, entry.posting_datetime, entry.creation)
        })
        .collect();
    let (cross_voucher_ties, _) =
        detect_ties_and_predecessors_batched(conn, &filters.company, &matched_tuples, &[]).await?;
    tie_pairs.extend(cross_voucher_ties);

    let mut zero_predecessor_specs: HashMap<ReplaySleKey, ZeroPredecessorContextSpec> =
        HashMap::new();
    for line in &raw_lines {
        let line_posting_datetime = line.posting_date.and_time(line.posting_time);
        if let Some(components) = packed_by_parent_item
            .get(line.parent.as_str())
            .and_then(|by_item| by_item.get(line.item_code.as_str()))
        {
            for comp in components {
                if comp.parent_detail_docname != line.item_row {
                    continue;
                }
                let comp_wh = comp.warehouse.as_deref().unwrap_or(&line.warehouse);
                if let Some((key, spec)) = invoice_zero_predecessor_spec_if_needed(
                    &tie_pairs,
                    &latest_sle,
                    &sle_records,
                    &comp.item_code,
                    comp_wh,
                    &line.parent,
                    &line.item_row,
                    flags.currency_precision,
                    line_posting_datetime,
                    comp.qty,
                    &comp.valuation_method,
                ) {
                    zero_predecessor_specs.entry(key).or_insert(spec);
                }
            }
        } else if let Some((key, spec)) = invoice_zero_predecessor_spec_if_needed(
            &tie_pairs,
            &latest_sle,
            &sle_records,
            &line.item_code,
            &line.warehouse,
            &line.parent,
            &line.item_row,
            flags.currency_precision,
            line_posting_datetime,
            line.stock_qty,
            &line.valuation_method,
        ) {
            zero_predecessor_specs.entry(key).or_insert(spec);
        }
    }
    let zero_predecessor_contexts =
        fetch_zero_predecessor_contexts(conn, &filters.company, zero_predecessor_specs).await?;

    // Render each invoice in exact `invoice_names` order!
    let include_tree_keys = matches!(output, InvoiceOutput::ReportTree(_));
    let mut rendered: Vec<InvoiceRenderedRow> = Vec::with_capacity(invoice_names.len() * 3);
    for inv_name in invoice_names {
        let Some(lines) = lines_by_invoice.get(inv_name.as_str()) else {
            continue;
        };
        if lines.is_empty() {
            continue;
        }

        let mut child_rows: Vec<InvoiceRenderedRow> = Vec::with_capacity(lines.len() * 2);
        for line in lines {
            let mut qty = line.stock_qty;
            let mut base_amount = flt(
                line.base_net_amount,
                Some(flags.currency_precision),
                flags.rounding_method,
            );

            let (mut buying_amount, packed_rendered) = if let Some(components) =
                packed_by_parent_item
                    .get(line.parent.as_str())
                    .and_then(|by_item| by_item.get(line.item_code.as_str()))
            {
                if returned_by_parent_item
                    .get(line.parent.as_str())
                    .is_some_and(|by_item| by_item.contains_key(line.item_row.as_str()))
                {
                    return Ok(Err(FallbackReason::ProductBundle));
                }
                if components
                    .iter()
                    .any(|c| c.parent_detail_docname != line.item_row)
                {
                    return Ok(Err(FallbackReason::ProductBundle));
                }

                let mut bundle_buying_sum = 0.0_f64;
                let mut comp_rows = Vec::with_capacity(components.len());
                for comp in components {
                    let comp_wh = comp.warehouse.as_deref().unwrap_or(&line.warehouse);
                    let Some(comp_buying_raw) = resolve_sle_buying_raw_cached(
                        &comp.item_code,
                        comp_wh,
                        &line.parent,
                        &line.item_row,
                        comp.qty,
                        &latest_sle,
                        &sle_records,
                        &tie_pairs,
                        &zero_predecessor_contexts,
                        flags.currency_precision,
                        if comp.item_valuation_rate != 0.0 {
                            Some(comp.item_valuation_rate)
                        } else if comp.item_standard_rate != 0.0 {
                            Some(comp.item_standard_rate)
                        } else {
                            None
                        },
                        Some(comp.valuation_method.as_str()),
                    ) else {
                        return Ok(Err(FallbackReason::SetBReplayRequired));
                    };
                    bundle_buying_sum += comp_buying_raw;

                    let comp_buying_amount = flt(
                        comp_buying_raw,
                        Some(flags.currency_precision),
                        flags.rounding_method,
                    );
                    let comp_val_rate = if comp.qty != 0.0 {
                        flt(
                            comp_buying_amount / comp.qty,
                            Some(flags.float_precision),
                            flags.rounding_method,
                        )
                    } else {
                        0.0
                    };
                    let comp_gp = flt(
                        if comp_buying_amount < 0.0 {
                            comp_buying_amount.abs()
                        } else {
                            -comp_buying_amount
                        },
                        Some(flags.currency_precision),
                        flags.rounding_method,
                    );

                    comp_rows.push(InvoiceRenderedRow {
                        is_total: false,
                        indent: Some(2.0),
                        parent_invoice: include_tree_keys.then(|| line.item_code.clone()),
                        sales_invoice: comp.item_code.clone(),
                        customer: line.customer.clone(),
                        customer_group: line.customer_group.clone(),
                        customer_name: line.customer_name.clone(),
                        posting_date: Some(line.posting_date.format("%Y-%m-%d").to_string()),
                        item_code: include_tree_keys.then(|| comp.item_code.clone()),
                        item_name: None,
                        item_group: Some(String::new()),
                        brand: Some(String::new()),
                        description: None,
                        warehouse: Some(comp_wh.to_string()),
                        qty: Some(comp.qty),
                        avg_selling_rate: Some(0.0),
                        valuation_rate: Some(comp_val_rate),
                        selling_amount: 0.0,
                        buying_amount: comp_buying_amount,
                        gross_profit: comp_gp,
                        gross_profit_percent: 0.0,
                        project: line.project.clone(),
                        currency: currency.map(ToString::to_string),
                        empty_total: false,
                    });
                }

                let bundle_buying = flt(
                    bundle_buying_sum,
                    Some(flags.currency_precision),
                    flags.rounding_method,
                );
                (bundle_buying, comp_rows)
            } else {
                let Some(buying_raw) = resolve_sle_buying_raw_cached(
                    &line.item_code,
                    &line.warehouse,
                    &line.parent,
                    &line.item_row,
                    qty,
                    &latest_sle,
                    &sle_records,
                    &tie_pairs,
                    &zero_predecessor_contexts,
                    flags.currency_precision,
                    if line.item_valuation_rate != 0.0 {
                        Some(line.item_valuation_rate)
                    } else if line.item_standard_rate != 0.0 {
                        Some(line.item_standard_rate)
                    } else {
                        None
                    },
                    Some(line.valuation_method.as_str()),
                ) else {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                };
                let buying_amount = flt(
                    buying_raw,
                    Some(flags.currency_precision),
                    flags.rounding_method,
                );
                (buying_amount, Vec::new())
            };

            // Compute `buying_rate` and `base_rate` BEFORE linked-return folding, matching
            // `fast_gross_profit.py:1801-1813` (so full linked returns preserve original unit rates!).
            let (buying_rate, base_rate) = if qty != 0.0 {
                (
                    flt(
                        buying_amount / qty,
                        Some(flags.float_precision),
                        flags.rounding_method,
                    ),
                    flt(
                        base_amount / qty,
                        Some(flags.float_precision),
                        flags.rounding_method,
                    ),
                )
            } else {
                (0.0, 0.0)
            };

            if allow_linked_returns
                && let Some(ret_rows) = returned_by_parent_item
                    .get_mut(line.parent.as_str())
                    .and_then(|by_item| by_item.get_mut(line.item_row.as_str()))
            {
                apply_linked_return_fold(
                    &mut qty,
                    &mut base_amount,
                    &mut buying_amount,
                    buying_rate,
                    ret_rows,
                    flags.currency_precision,
                    flags.rounding_method,
                );
            }

            let gross_profit = flt(
                if buying_amount < 0.0 {
                    base_amount + buying_amount.abs()
                } else {
                    base_amount - buying_amount
                },
                Some(flags.currency_precision),
                flags.rounding_method,
            );
            let gross_profit_percent = if base_amount != 0.0 {
                flt(
                    (gross_profit / base_amount.abs()) * 100.0,
                    Some(flags.currency_precision),
                    flags.rounding_method,
                )
            } else {
                0.0
            };

            child_rows.push(InvoiceRenderedRow {
                is_total: false,
                indent: Some(1.0),
                parent_invoice: include_tree_keys.then(|| line.parent.clone()),
                sales_invoice: line.item_code.clone(),
                customer: line.customer.clone(),
                customer_group: line.customer_group.clone(),
                customer_name: line.customer_name.clone(),
                posting_date: Some(line.posting_date.format("%Y-%m-%d").to_string()),
                item_code: include_tree_keys.then(|| line.item_code.clone()),
                item_name: line.item_name.clone(),
                item_group: line.item_group.clone(),
                brand: line.brand.clone(),
                description: line.description.clone(),
                warehouse: Some(line.warehouse.clone()),
                qty: Some(qty),
                avg_selling_rate: Some(base_rate),
                valuation_rate: Some(buying_rate),
                selling_amount: base_amount,
                buying_amount,
                gross_profit,
                gross_profit_percent,
                project: line.project.clone(),
                currency: currency.map(ToString::to_string),
                empty_total: false,
            });
            child_rows.extend(packed_rendered);
        }

        // Accumulate header totals from ONLY `indent == 1.0` rows in reverse order
        // (exact match to `fast_gross_profit.py:1736,1810-1813` — `indent == 2.0` rows excluded!).
        let mut header_base = 0.0_f64;
        let mut header_buying = 0.0_f64;
        for child in child_rows.iter().rev() {
            if child.indent == Some(1.0) {
                header_base += child.selling_amount;
                header_buying += child.buying_amount;
            }
        }
        let header_gp = flt(
            if header_buying < 0.0 {
                header_base + header_buying.abs()
            } else {
                header_base - header_buying
            },
            Some(flags.currency_precision),
            flags.rounding_method,
        );
        let header_gp_pct = if header_base != 0.0 {
            flt(
                (header_gp / header_base.abs()) * 100.0,
                Some(flags.currency_precision),
                flags.rounding_method,
            )
        } else {
            0.0
        };

        let first = &lines[0];
        rendered.push(InvoiceRenderedRow {
            is_total: false,
            indent: Some(0.0),
            parent_invoice: Some(String::new()),
            sales_invoice: first.parent.clone(),
            customer: first.customer.clone(),
            customer_group: first.customer_group.clone(),
            customer_name: first.customer_name.clone(),
            posting_date: Some(first.posting_date.format("%Y-%m-%d").to_string()),
            item_code: None,
            item_name: None,
            item_group: None,
            brand: None,
            description: None,
            warehouse: None,
            qty: None,
            avg_selling_rate: None,
            valuation_rate: None,
            selling_amount: header_base,
            buying_amount: header_buying,
            gross_profit: header_gp,
            gross_profit_percent: header_gp_pct,
            project: None,
            currency: currency.map(ToString::to_string),
            empty_total: false,
        });
        rendered.extend(child_rows);
    }

    Ok(Ok(rendered))
}

type PredKeyRef<'a> = (&'a str, &'a str, NaiveDateTime, NaiveDateTime);

#[allow(clippy::too_many_arguments)]
fn resolve_sle_buying_raw_cached(
    item_code: &str,
    warehouse: &str,
    voucher_no: &str,
    voucher_detail_no: &str,
    qty: f64,
    latest_sle: &HashMap<(&str, &str, &str, &str), usize>,
    sle_records: &[SleRecord],
    tie_pairs: &HashSet<(String, String)>,
    zero_predecessor_contexts: &HashMap<ReplaySleKey, ZeroPredecessorContext>,
    currency_precision: i32,
    item_fallback_rate: Option<f64>,
    valuation_method: Option<&str>,
) -> Option<f64> {
    if !tie_pairs.is_empty()
        && tie_pairs.contains(&(item_code.to_string(), warehouse.to_string()))
    {
        return None;
    }
    let key = (item_code, warehouse, voucher_no, voucher_detail_no);
    let sle = &sle_records[*latest_sle.get(&key)?].entry;
    if sle.actual_qty == 0.0 {
        return None;
    }
    let derived_prev = sle.stock_value - sle.stock_value_difference;
    let prev_stock_value = if derived_prev.abs() < 1e-4
        || is_rounding_ambiguous(sle.stock_value_difference, Some(currency_precision))
    {
        let context_key: ReplaySleKey = (
            item_code.to_string(),
            warehouse.to_string(),
            voucher_no.to_string(),
            voucher_detail_no.to_string(),
        );
        let context = zero_predecessor_contexts.get(&context_key)?;
        match context.predecessor_stock_value {
            Some(v) if v != 0.0 => v,
            _ => {
                let boundary_rate = context.boundary_sle.as_ref().and_then(|boundary| {
                    valuation_method
                        .and_then(|method| average_rate_from_boundary(boundary, qty, method))
                });
                let average_rate = boundary_rate
                    .or(context.last_valuation_rate.filter(|rate| *rate != 0.0))
                    .or(item_fallback_rate);
                return average_rate.map(|rate| qty * rate);
            }
        }
    } else {
        (derived_prev * 1e9).round_ties_even() / 1e9
    };

    Some((prev_stock_value - sle.stock_value).abs() * qty / sle.actual_qty.abs())
}

/// Pipelined cross-voucher SLE tie detection (tuple `IN` in 400-row chunks) + batched exact
/// predecessor `stock_value` lookups in ONE single multi-statement `raw_sql` roundtrip!
async fn detect_ties_and_predecessors_batched<'a>(
    conn: &mut MySqlConnection,
    company: &str,
    tuples: &[PredKeyRef<'a>],
    pred_needed: &[PredKeyRef<'a>],
) -> Result<(HashSet<(String, String)>, HashMap<PredKeyRef<'a>, Option<f64>>), EngineError> {
    if tuples.is_empty() && pred_needed.is_empty() {
        return Ok((HashSet::new(), HashMap::new()));
    }

    let co_q = sql_quote(company);
    let unique_ties: Vec<PredKeyRef<'a>> = {
        let mut seen = HashSet::with_capacity(tuples.len());
        tuples.iter().copied().filter(|t| seen.insert(*t)).collect()
    };
    let unique_preds: Vec<PredKeyRef<'a>> = {
        let mut seen = HashSet::with_capacity(pred_needed.len());
        pred_needed
            .iter()
            .copied()
            .filter(|t| seen.insert(*t))
            .collect()
    };

    let tie_key_lookup: HashSet<PredKeyRef<'a>> = unique_ties.iter().copied().collect();
    let mut sql = String::with_capacity(unique_ties.len() * 96 + unique_preds.len() * 256);
    for chunk in unique_ties.chunks(300) {
        if !sql.is_empty() {
            sql.push_str("; ");
        }
        let mut seen_pairs = HashSet::new();
        let mut seen_postings = HashSet::new();
        let mut pair_clauses = Vec::new();
        let mut posting_values = Vec::new();
        for (ic, wh, pdt, _) in chunk {
            if seen_pairs.insert((*ic, *wh)) {
                pair_clauses.push(format!(
                    "(`item_code` = {} AND `warehouse` = {})",
                    sql_quote(ic),
                    sql_quote(wh)
                ));
            }
            if seen_postings.insert(*pdt) {
                posting_values.push(sql_quote_datetime(*pdt));
            }
        }
        sql.push_str(&format!(
            "SELECT 1 AS `_rs`, `item_code`, `warehouse`, `posting_datetime`, `creation` \
             FROM `{}` \
             WHERE `company` = {co_q} AND `is_cancelled` = 0 \
               AND `posting_datetime` IN ({}) \
               AND ({}) \
             GROUP BY `item_code`, `warehouse`, `posting_datetime`, `creation` HAVING COUNT(*) > 1",
            schema_catalog::TAB_STOCK_LEDGER_ENTRY,
            posting_values.join(", "),
            pair_clauses.join(" OR ")
        ));
    }

    for (idx, (ic, wh, pdt, cr)) in unique_preds.iter().enumerate() {
        if !sql.is_empty() {
            sql.push_str("; ");
        }
        let pdt_q = sql_quote_datetime(*pdt);
        let cr_q = sql_quote_datetime(*cr);
        sql.push_str(&format!(
            "SELECT 2 AS `_rs`, {idx} AS `pred_idx`, `stock_value` \
             FROM `{}` \
             WHERE `company` = {co_q} \
               AND `item_code` = {} \
               AND `warehouse` = {} \
               AND `is_cancelled` = 0 \
               AND (`posting_datetime` < {pdt_q} OR (`posting_datetime` = {pdt_q} AND `creation` < {cr_q})) \
             ORDER BY `posting_datetime` DESC, `creation` DESC \
             LIMIT 1",
            schema_catalog::TAB_STOCK_LEDGER_ENTRY,
            sql_quote(ic),
            sql_quote(wh),
        ));
    }

    let rows = raw_fetch_all_conn(conn, &sql).await?;
    let mut ties = HashSet::new();
    let mut preds: HashMap<PredKeyRef<'a>, Option<f64>> =
        HashMap::with_capacity(unique_preds.len());
    for row in rows {
        match row_rs_tag(&row) {
            1 => {
                let ic: String = row
                    .try_get::<Option<String>, _>("item_code")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let wh: String = row
                    .try_get::<Option<String>, _>("warehouse")
                    .ok()
                    .flatten()
                    .unwrap_or_default();
                let posting_datetime = row
                    .try_get::<Option<NaiveDateTime>, _>("posting_datetime")
                    .ok()
                    .flatten();
                let creation = row
                    .try_get::<Option<NaiveDateTime>, _>("creation")
                    .ok()
                    .flatten();
                if let (Some(posting_datetime), Some(creation)) = (posting_datetime, creation)
                    && tie_key_lookup.contains(&(ic.as_str(), wh.as_str(), posting_datetime, creation))
                {
                    ties.insert((ic, wh));
                }
            }
            2 => {
                let idx = row_i64(&row, "pred_idx") as usize;
                if let Some(key) = unique_preds.get(idx) {
                    let sv = row
                        .try_get::<Decimal, _>("stock_value")
                        .ok()
                        .and_then(|d| d.to_f64());
                    preds.insert(*key, sv);
                }
            }
            _ => {}
        }
    }

    Ok((ties, preds))
}

/// Cross-voucher timestamp-tie detection across ALL non-cancelled rows in
/// `tabStock Ledger Entry`, matching `fast_gross_profit.py:526-550::build_tie_detection_query`.
pub async fn detect_cross_voucher_sle_ties(
    conn: &mut MySqlConnection,
    company: &str,
    tuples: &[(String, String, NaiveDateTime, NaiveDateTime)],
) -> Result<HashSet<(String, String)>, EngineError> {
    let tuple_refs: Vec<PredKeyRef<'_>> = tuples
        .iter()
        .map(|(ic, wh, posting_datetime, creation)| {
            (ic.as_str(), wh.as_str(), *posting_datetime, *creation)
        })
        .collect();
    let (ties, _) = detect_ties_and_predecessors_batched(conn, company, &tuple_refs, &[]).await?;
    Ok(ties)
}

pub async fn fetch_exact_predecessor_stock_value(
    conn: &mut MySqlConnection,
    company: &str,
    item_code: &str,
    warehouse: &str,
    posting_datetime: NaiveDateTime,
    creation: NaiveDateTime,
) -> Result<Option<f64>, EngineError> {
    let pdt_q = sql_quote_datetime(posting_datetime);
    let cr_q = sql_quote_datetime(creation);
    let sql = format!(
        "SELECT `stock_value` \
         FROM `{}` \
         WHERE `company` = {} \
           AND `item_code` = {} \
           AND `warehouse` = {} \
           AND `is_cancelled` = 0 \
           AND (`posting_datetime` < {pdt_q} OR (`posting_datetime` = {pdt_q} AND `creation` < {cr_q})) \
         ORDER BY `posting_datetime` DESC, `creation` DESC \
         LIMIT 1",
        schema_catalog::TAB_STOCK_LEDGER_ENTRY,
        sql_quote(company),
        sql_quote(item_code),
        sql_quote(warehouse),
    );
    let rows = raw_fetch_all_conn(conn, &sql).await?;
    Ok(rows.first().and_then(|r| {
        r.try_get::<Decimal, _>("stock_value")
            .ok()
            .and_then(|d| d.to_f64())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static ALLOCATION_COUNTING_ACTIVE: AtomicBool = AtomicBool::new(false);
    static ALLOCATION_COUNT: AtomicUsize = AtomicUsize::new(0);

    struct CountingAllocator;

    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if ALLOCATION_COUNTING_ACTIVE.load(Ordering::Relaxed) {
                ALLOCATION_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static COUNTING_ALLOCATOR: CountingAllocator = CountingAllocator;

    fn streaming_test_row(idx: usize) -> InvoiceRenderedRow {
        InvoiceRenderedRow {
            is_total: false,
            indent: Some(1.0),
            parent_invoice: Some(format!("ACC-SINV-2026-{:05}", idx / 4)),
            sales_invoice: format!("ACC-SINV-2026-{idx:05}"),
            customer: Some("Walk-in Customer".to_string()),
            customer_group: Some("Retail".to_string()),
            customer_name: Some("Walk-in Customer".to_string()),
            posting_date: Some("2026-11-26".to_string()),
            item_code: Some(format!("KM-ITEM-{:05}", idx % 100)),
            item_name: Some(format!("Item {idx}")),
            item_group: Some("Products".to_string()),
            brand: Some("Khitmee".to_string()),
            description: Some(format!("Regression row {idx}")),
            warehouse: Some("Shop 1 - KMD".to_string()),
            qty: Some(1.0 + (idx % 7) as f64),
            avg_selling_rate: Some(12.5),
            valuation_rate: Some(7.25),
            selling_amount: 12.5,
            buying_amount: 7.25,
            gross_profit: 5.25,
            gross_profit_percent: 42.0,
            project: None,
            currency: Some("USD".to_string()),
            empty_total: false,
        }
    }

    #[test]
    fn padded_filter_values_fall_back_instead_of_trimming() {
        let filters = serde_json::json!({
            "company": "K",
            "from_date": "2026-12-01",
            "to_date": "2026-12-14",
            "customer": " CUST",
        });
        match parse_invoice_filters(filters.as_object().unwrap(), false).unwrap() {
            Err(FallbackReason::UnsupportedEndpoint) => {}
            other => panic!("padded customer must fall back, got {other:?}"),
        }
        let clean = serde_json::json!({
            "company": "K",
            "from_date": "2026-12-01",
            "to_date": "2026-12-14",
            "customer": "CUST",
        });
        assert!(parse_invoice_filters(clean.as_object().unwrap(), false).unwrap().is_ok());
    }

    #[test]
    fn dropped_unfinished_spool_removes_its_file() {
        let path = test_spool_path("dropped");
        let mut writer = QueryReportJsonSpoolWriter::create_at_path(path.clone()).unwrap();
        writer.write_result_row(&serde_json::json!({"a": 1})).unwrap();
        assert!(path.exists());
        drop(writer);
        assert!(!path.exists());
    }

    #[test]
    fn unwritable_spool_directory_falls_back_before_querying() {
        let missing_dir = std::env::temp_dir().join(format!(
            "khitmee-invoice-gp-missing-{:016x}",
            rand::random::<u64>()
        ));
        let created = QueryReportJsonSpoolWriter::create_at_path(missing_dir.join("spool.json"));
        assert!(created.is_err());
        match spool_writer_or_fallback(created) {
            Err(FallbackReason::UnknownEdgeCase(code)) => {
                assert_eq!(code, "query_report_spool_unavailable")
            }
            Err(other) => panic!("unexpected fallback {other:?}"),
            Ok(_) => panic!("spool must not open in a missing directory"),
        }
    }

    fn test_spool_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "khitmee-invoice-gp-test-{}-{:016x}-{tag}.json",
            std::process::id(),
            rand::random::<u64>()
        ))
    }

    #[cfg(target_os = "linux")]
    fn test_rss_bytes() -> Option<usize> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
        let kib = line.split_whitespace().nth(1)?.parse::<usize>().ok()?;
        Some(kib * 1024)
    }

    #[cfg(not(target_os = "linux"))]
    fn test_rss_bytes() -> Option<usize> {
        None
    }

    #[test]
    fn spooled_query_report_json_matches_materialized_envelope() {
        let path = test_spool_path("exact");
        let columns = invoice_columns(false);
        let rows = vec![streaming_test_row(0), streaming_test_row(1)];
        let row_values: Vec<Value> = rows.iter().map(InvoiceRenderedRow::to_json_value).collect();
        let execution_time = 0.25_f64;

        let mut writer = QueryReportJsonSpoolWriter::create_at_path(path.clone()).unwrap();
        for row in &row_values {
            writer.write_result_row(row).unwrap();
        }
        let finished = writer.finish(&columns, execution_time).unwrap();
        let spooled = std::fs::read(&finished).unwrap();
        let _ = std::fs::remove_file(&finished);

        let first_row_json = serde_json::to_string(&row_values[0]).unwrap();
        assert!(first_row_json.starts_with(
            r#"{"indent":1.0,"parent_invoice":"ACC-SINV-2026-00000","currency":"USD","sales_invoice":"#
        ));
        let hidden_name_columns = invoice_columns(true);
        assert_eq!(
            serde_json::to_string(&hidden_name_columns[0]).unwrap(),
            r#"{"label":"Sales Invoice","fieldtype":"Link","options":"Item","width":300,"fieldname":"sales_invoice"}"#
        );
        assert_eq!(
            serde_json::to_string(&hidden_name_columns[6]).unwrap(),
            r#"{"label":"Brand","fieldtype":"Link","options":"Brand","width":100,"fieldname":"brand"}"#
        );
        assert_eq!(
            serde_json::to_string(hidden_name_columns.last().unwrap()).unwrap(),
            r#"{"fieldname":"currency","label":"Currency","fieldtype":"Link","options":"Currency","hidden":1}"#
        );

        let response = QueryReportResponse {
            result: row_values,
            columns,
            message: None,
            chart: None,
            report_summary: None,
            skip_total_row: Value::from(0),
            status: None,
            execution_time,
            add_total_row: 0,
        };
        let mut envelope = Map::new();
        envelope.insert("_link_titles".to_string(), Value::Object(Map::new()));
        envelope.insert(
            "message".to_string(),
            serde_json::to_value(&response).unwrap(),
        );
        let expected = serde_json::to_vec(&Value::Object(envelope)).unwrap();
        assert_eq!(spooled, expected);
    }

    #[test]
    fn spooled_query_report_serializes_25k_rows_with_bounded_rss() {
        let path = test_spool_path("25k");
        let columns = invoice_columns(false);
        let rss_before = test_rss_bytes();
        let mut writer = QueryReportJsonSpoolWriter::create_at_path(path.clone()).unwrap();
        for idx in 0..25_000usize {
            writer
                .write_result_row(&streaming_test_row(idx).to_json_value())
                .unwrap();
            assert_eq!(writer.rows_written, idx + 1);
        }
        let rss_after_rows = test_rss_bytes();
        if let (Some(before), Some(after)) = (rss_before, rss_after_rows) {
            assert!(
                after.saturating_sub(before) < 32 * 1024 * 1024,
                "25k-row spool serialization RSS delta exceeded 32 MiB: before={before} after={after}"
            );
        }
        let finished = writer.finish(&columns, 1.0).unwrap();
        let spooled = std::fs::read(&finished).unwrap();
        let _ = std::fs::remove_file(&finished);
        assert!(spooled.len() > 8 * 1024 * 1024);
        let indent_marker = br#""indent":1.0"#;
        assert_eq!(
            spooled
                .windows(indent_marker.len())
                .filter(|w| *w == indent_marker)
                .count(),
            25_000
        );
    }


    fn sle_record(
        voucher_detail_no: &str,
        posting_second: u32,
        creation_second: u32,
        stock_value: f64,
        stock_value_difference: f64,
        actual_qty: f64,
    ) -> SleRecord {
        let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        SleRecord {
            item_code: "KM-ITEM-1".to_string(),
            warehouse: "Shop 1 - KMD".to_string(),
            voucher_no: "ACC-SINV-2026-00001".to_string(),
            voucher_detail_no: voucher_detail_no.to_string(),
            entry: SleEntry {
                stock_value,
                stock_value_difference,
                actual_qty,
                posting_datetime: day.and_hms_opt(10, 0, 0).unwrap()
                    + Duration::seconds(posting_second as i64),
                creation: day.and_hms_opt(10, 1, 0).unwrap()
                    + Duration::seconds(creation_second as i64),
            },
        }
    }

    #[test]
    fn borrowed_sle_index_selects_latest_and_resolves_without_key_copies() {
        let older = sle_record("SII-1", 0, 0, 210.0, 10.0, 8.0);
        let newer = sle_record("SII-1", 1, 1, 110.0, 10.0, 4.0);
        let records = vec![older, newer];
        let latest = build_latest_sle_index(&records);
        assert_eq!(latest.len(), 1);
        assert_eq!(*latest.values().next().unwrap(), 1);

        let resolved = resolve_sle_buying_raw_cached(
            "KM-ITEM-1",
            "Shop 1 - KMD",
            "ACC-SINV-2026-00001",
            "SII-1",
            2.0,
            &latest,
            &records,
            &HashSet::new(),
            &HashMap::new(),
            3,
            None,
            None,
        );
        assert_eq!(resolved, Some(5.0));
    }

    #[test]
    fn same_batch_ordering_tie_detection_is_content_based() {
        let first = sle_record("SII-1", 0, 0, 110.0, 10.0, 4.0);
        let mut second = sle_record("SII-2", 0, 0, 110.0, 10.0, 4.0);
        let tied = detect_same_batch_ordering_ties(&[
            first,
            sle_record("SII-2", 0, 0, 110.0, 10.0, 4.0),
        ]);
        assert!(
            tied.contains(&("KM-ITEM-1".to_string(), "Shop 1 - KMD".to_string()))
        );

        second.entry.creation += Duration::seconds(1);
        let untied = detect_same_batch_ordering_ties(&[
            sle_record("SII-1", 0, 0, 110.0, 10.0, 4.0),
            second,
        ]);
        assert!(untied.is_empty());
    }

    type OwnedPredKey = (String, String, NaiveDateTime, NaiveDateTime);

    #[allow(clippy::too_many_arguments)]
    fn resolve_sle_buying_raw_owned_keys(
        item_code: &str,
        warehouse: &str,
        voucher_no: &str,
        voucher_detail_no: &str,
        qty: f64,
        latest_sle: &HashMap<(String, String, String, String), SleEntry>,
        tie_pairs: &HashSet<(String, String)>,
        pred_values: &HashMap<OwnedPredKey, Option<f64>>,
        currency_precision: i32,
    ) -> Option<f64> {
        if tie_pairs.contains(&(item_code.to_string(), warehouse.to_string())) {
            return None;
        }
        let key = (
            item_code.to_string(),
            warehouse.to_string(),
            voucher_no.to_string(),
            voucher_detail_no.to_string(),
        );
        let sle = latest_sle.get(&key)?;
        if sle.actual_qty == 0.0 {
            return None;
        }
        let derived_prev = sle.stock_value - sle.stock_value_difference;
        let prev_stock_value = if derived_prev.abs() < 1e-4
            || is_rounding_ambiguous(sle.stock_value_difference, Some(currency_precision))
        {
            let pkey = (
                item_code.to_string(),
                warehouse.to_string(),
                sle.posting_datetime,
                sle.creation,
            );
            match pred_values.get(&pkey).copied().flatten() {
                Some(v) if v != 0.0 => v,
                _ => return None,
            }
        } else {
            (derived_prev * 1e9).round_ties_even() / 1e9
        };

        Some((prev_stock_value - sle.stock_value).abs() * qty / sle.actual_qty.abs())
    }

    #[test]
    #[ignore = "performance evidence only"]
    fn sle_lookup_borrowed_key_benchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        let row_count = 4_000usize;
        let iterations = 25usize;
        let records: Vec<SleRecord> = (0..row_count)
            .map(|idx| {
                let mut record = sle_record(
                    &format!("SII-{idx:07}"),
                    idx as u32,
                    idx as u32,
                    110.0 + idx as f64,
                    10.0,
                    4.0,
                );
                record.voucher_no = format!("ACC-SINV-2026-{:05}", idx / 3);
                record
            })
            .collect();
        let latest_owned: HashMap<(String, String, String, String), SleEntry> = records
            .iter()
            .map(|record| {
                (
                    (
                        record.item_code.clone(),
                        record.warehouse.clone(),
                        record.voucher_no.clone(),
                        record.voucher_detail_no.clone(),
                    ),
                    record.entry.clone(),
                )
            })
            .collect();
        let latest_borrowed = build_latest_sle_index(&records);
        let tie_pairs = HashSet::new();
        let owned_preds = HashMap::new();
        let zero_contexts = HashMap::new();
        let run_old = || {
            let mut sum = 0.0;
            for record in &records {
                if let Some(value) = resolve_sle_buying_raw_owned_keys(
                    &record.item_code,
                    &record.warehouse,
                    &record.voucher_no,
                    &record.voucher_detail_no,
                    2.0,
                    &latest_owned,
                    &tie_pairs,
                    &owned_preds,
                    3,
                ) {
                    sum += value;
                }
            }
            sum
        };
        let run_new = || {
            let mut sum = 0.0;
            for record in &records {
                if let Some(value) = resolve_sle_buying_raw_cached(
                    &record.item_code,
                    &record.warehouse,
                    &record.voucher_no,
                    &record.voucher_detail_no,
                    2.0,
                    &latest_borrowed,
                    &records,
                    &tie_pairs,
                    &zero_contexts,
                    3,
                    None,
                    None,
                ) {
                    sum += value;
                }
            }
            sum
        };
        let mut old_times = Vec::with_capacity(iterations);
        let mut new_times = Vec::with_capacity(iterations);

        for _ in 0..iterations {
            let start = Instant::now();
            let old_sum = black_box(run_old());
            old_times.push(start.elapsed().as_nanos());

            let start = Instant::now();
            let new_sum = black_box(run_new());
            new_times.push(start.elapsed().as_nanos());
            assert_eq!(old_sum, new_sum);
        }

        ALLOCATION_COUNTING_ACTIVE.store(true, Ordering::SeqCst);
        ALLOCATION_COUNT.store(0, Ordering::SeqCst);
        black_box(run_old());
        ALLOCATION_COUNTING_ACTIVE.store(false, Ordering::SeqCst);
        let old_allocations = ALLOCATION_COUNT.load(Ordering::SeqCst);

        ALLOCATION_COUNTING_ACTIVE.store(true, Ordering::SeqCst);
        ALLOCATION_COUNT.store(0, Ordering::SeqCst);
        black_box(run_new());
        ALLOCATION_COUNTING_ACTIVE.store(false, Ordering::SeqCst);
        let new_allocations = ALLOCATION_COUNT.load(Ordering::SeqCst);

        assert_eq!(old_allocations, row_count * 6);
        assert_eq!(new_allocations, 0);
        old_times.sort_unstable();
        new_times.sort_unstable();
        println!(
            "{{\"row_count\":{row_count},\"sle_lookup_old_median_ns\":{},\"sle_lookup_new_median_ns\":{},\"sle_lookup_old_allocations_per_pass\":{old_allocations},\"sle_lookup_new_allocations_per_pass\":{new_allocations}}}",
            old_times[old_times.len() / 2],
            new_times[new_times.len() / 2]
        );
    }

    #[test]
    fn zero_predecessor_uses_item_master_fallback_rate() {
        let record = sle_record("SII-1", 0, 0, 15.43, 15.43, 1.0);
        let records = vec![record];
        let latest = build_latest_sle_index(&records);
        let mut zero_contexts = HashMap::new();
        zero_contexts.insert(
            (
                records[0].item_code.clone(),
                records[0].warehouse.clone(),
                records[0].voucher_no.clone(),
                records[0].voucher_detail_no.clone(),
            ),
            ZeroPredecessorContext {
                predecessor_stock_value: None,
                boundary_sle: None,
                last_valuation_rate: None,
            },
        );
        let resolved = resolve_sle_buying_raw_cached(
            "KM-ITEM-1",
            "Shop 1 - KMD",
            "ACC-SINV-2026-00001",
            "SII-1",
            -1.0,
            &latest,
            &records,
            &HashSet::new(),
            &zero_contexts,
            3,
            Some(15.43),
            Some("FIFO"),
        );
        assert_eq!(resolved, Some(-15.43));
    }

    #[test]
    fn zero_last_valuation_uses_item_rate_in_return_detail() {
        let records = vec![sle_record("SII-1", 0, 0, 0.0, 0.0, 2.0)];
        let latest = build_latest_sle_index(&records);
        let line = &records[0];
        let key = (
            line.item_code.clone(),
            line.warehouse.clone(),
            line.voucher_no.clone(),
            line.voucher_detail_no.clone(),
        );
        let context = ZeroPredecessorContext {
            predecessor_stock_value: Some(0.0),
            boundary_sle: None,
            last_valuation_rate: Some(0.0),
        };
        let contexts = HashMap::from([(key, context)]);
        let cost = resolve_sle_buying_raw_cached(
            &line.item_code,
            &line.warehouse,
            &line.voucher_no,
            &line.voucher_detail_no,
            -2.0,
            &latest,
            &records,
            &HashSet::new(),
            &contexts,
            2,
            Some(7.50),
            Some("FIFO"),
        );
        assert_eq!(cost, Some(-15.0));
    }

    #[test]
    fn predecessor_values_resolve_through_borrowed_keys() {
        let record = sle_record("SII-1", 0, 0, 100.0, 100.0, 4.0);
        let records = vec![record];
        let latest = build_latest_sle_index(&records);
        let mut zero_contexts = HashMap::new();
        zero_contexts.insert(
            (
                records[0].item_code.clone(),
                records[0].warehouse.clone(),
                records[0].voucher_no.clone(),
                records[0].voucher_detail_no.clone(),
            ),
            ZeroPredecessorContext {
                predecessor_stock_value: Some(120.0),
                boundary_sle: None,
                last_valuation_rate: None,
            },
        );
        let resolved = resolve_sle_buying_raw_cached(
            "KM-ITEM-1",
            "Shop 1 - KMD",
            "ACC-SINV-2026-00001",
            "SII-1",
            2.0,
            &latest,
            &records,
            &HashSet::new(),
            &zero_contexts,
            3,
            None,
            None,
        );
        assert_eq!(resolved, Some(10.0));
    }
    #[test]
    fn detail_input_count_sql_counts_base_and_packed_rows_with_bounded_cap() {
        let filters = InvoiceFilters {
            company: "Khit Me Distribution".to_string(),
            from_date: NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
            to_date: NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
            warehouse: Some("Shop 1 - KMD".to_string()),
            include_returned_invoices: true,
            customer: None,
            item_code: None,
            brand: None,
            sales_invoice: Some("ACC-SINV-2026-00001".to_string()),
            currency: None,
            invoice_page: None,
        };
        let sql = build_detail_input_count_sql(7, &filters);

        assert!(sql.contains("SELECT 7 AS `_rs`, COUNT(*) AS `input_rows`"));
        assert!(sql.contains("UNION ALL"));
        assert!(sql.contains("STRAIGHT_JOIN `tabPacked Item` AS `pi`"));
        assert!(sql.contains(
            "(`si`.`name` = 'ACC-SINV-2026-00001' OR `si`.`return_against` = 'ACC-SINV-2026-00001')"
        ));
        assert!(sql.contains("`si`.`is_return` IN (0, 1)"));
        assert!(sql.contains("LIMIT 35001"));
        assert!(!sql.contains("FORCE INDEX (`khitmee_si_co_ds_ret_date`)"));
        assert!(sql.contains("FORCE INDEX (`khitmee_sii_parent_warehouse`)"));
    }

}
