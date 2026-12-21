//! Counter read endpoints:
//! - `search_customers`
//! - `get_counter_context`
//! - `get_sale_status` & `list_open_sales`
//! - `purchase_recovery` (`GET /api/resource/Purchase Receipt[/:name]` & `Purchase Invoice[/:name]`)

use chrono::{NaiveDate, NaiveDateTime};
use khitmee_proto::wire::{
    PurchaseRecoveryQuery, SaleResponseItem, SaleStatusResponse, SearchCustomersRequest,
    SearchCustomersResponse, SubmitSaleResponse,
};
use khitmee_proto::{AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, MySqlPool, QueryBuilder, Row};

use crate::customer_arena::{CustomerStore, CustomerWatermark};
use crate::permissions::{
    DocTypeReadCheck, check_doctype_read, check_doctypes_read, require_logged_in,
};
use crate::sql_escape::push_sql_str;

const CUSTOMER_PAGE_LENGTH: usize = 50;
const MAX_CLIENT_VOUCHER_ID_LEN: usize = 140;

/// Site-level counter settings normally read from `site_config.json` / env.
#[derive(Debug, Clone)]
pub struct CounterReadConfig {
    pub print_endpoint: String,
    pub print_token: String,
    pub background_sales_enabled: bool,
    pub redis_url: Option<String>,
    pub db_name: Option<String>,
}

impl Default for CounterReadConfig {
    fn default() -> Self {
        Self {
            print_endpoint: "http://127.0.0.1:18421/print".to_string(),
            print_token: String::new(),
            background_sales_enabled: false,
            redis_url: None,
            db_name: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct WarehouseOptionDto {
    name: String,
    warehouse_name: Option<String>,
    company: Option<String>,
}

#[derive(Debug, Serialize)]
struct ModeOfPaymentOptionDto {
    name: String,
    #[serde(rename = "type")]
    payment_type: Option<String>,
}

#[derive(Debug)]
struct DefaultValueRow {
    parent: String,
    defkey: String,
    defvalue: Option<String>,
}

#[derive(Debug, FromRow)]
struct SalePostingStatusRow {
    name: String,
    cashier: Option<String>,
    site: Option<String>,
    client_voucher_id: Option<String>,
    status: Option<String>,
    accepted_at: Option<NaiveDateTime>,
    attempts: i32,
    invoice: Option<String>,
    error_code: Option<String>,
    payload: Option<String>,
}

#[derive(Debug, FromRow)]
struct IdempotencyLookupRow {
    reference_doctype: Option<String>,
    reference_name: Option<String>,
}

#[derive(Debug, FromRow)]
struct SalesInvoiceHeaderRow {
    name: String,
    docstatus: i8,
    company: Option<String>,
    customer: Option<String>,
    posting_date: Option<NaiveDate>,
    set_warehouse: Option<String>,
    currency: Option<String>,
    grand_total: Decimal,
    rounded_total: Decimal,
}

#[derive(Debug, FromRow)]
struct SalesInvoiceLineRow {
    item_code: Option<String>,
    item_name: Option<String>,
    qty: Decimal,
    uom: Option<String>,
    rate: Decimal,
    amount: Decimal,
}

#[derive(Debug, FromRow)]
struct PurchaseReceiptHeaderRow {
    name: String,
    docstatus: i8,
    supplier: Option<String>,
    company: Option<String>,
    posting_date: Option<NaiveDate>,
    set_posting_time: i8,
    set_warehouse: Option<String>,
    currency: Option<String>,
    conversion_rate: Decimal,
    remarks: Option<String>,
    grand_total: Decimal,
    total_qty: Decimal,
}

#[derive(Debug, FromRow)]
struct PurchaseReceiptLineRow {
    name: String,
    parent: Option<String>,
    parenttype: Option<String>,
    parentfield: Option<String>,
    idx: i32,
    docstatus: i8,
    item_code: Option<String>,
    item_name: Option<String>,
    qty: Decimal,
    uom: Option<String>,
    stock_uom: Option<String>,
    conversion_factor: Decimal,
    warehouse: Option<String>,
    rate: Decimal,
    amount: Decimal,
}

#[derive(Debug, FromRow)]
struct PurchaseInvoiceHeaderRow {
    name: String,
    docstatus: i8,
    supplier: Option<String>,
    company: Option<String>,
    posting_date: Option<NaiveDate>,
    due_date: Option<NaiveDate>,
    bill_date: Option<NaiveDate>,
    bill_no: Option<String>,
    set_posting_time: i8,
    update_stock: i8,
    currency: Option<String>,
    conversion_rate: Decimal,
    remarks: Option<String>,
    grand_total: Decimal,
    total_qty: Decimal,
}

#[derive(Debug, FromRow)]
struct PurchaseInvoiceLineRow {
    name: String,
    parent: Option<String>,
    parenttype: Option<String>,
    parentfield: Option<String>,
    idx: i32,
    docstatus: i8,
    item_code: Option<String>,
    item_name: Option<String>,
    qty: Decimal,
    uom: Option<String>,
    stock_uom: Option<String>,
    conversion_factor: Decimal,
    warehouse: Option<String>,
    rate: Decimal,
    amount: Decimal,
    purchase_receipt: Option<String>,
    pr_detail: Option<String>,
}

// ---------------------------------------------------------------------------
// search_customers
// ---------------------------------------------------------------------------

pub async fn handle_search_customers(
    pool: &MySqlPool,
    customers: &CustomerStore,
    auth: &AuthContext,
    req: &SearchCustomersRequest,
) -> EngineResult<SearchCustomersResponse> {
    require_logged_in(auth)?;

    let checks = check_doctypes_read(pool, auth, &["Item", "Customer"]).await?;
    for doctype in ["Item", "Customer"] {
        match checks.get(doctype) {
            Some(DocTypeReadCheck::Allowed) => {}
            Some(DocTypeReadCheck::Fallback(r)) => return Ok(EngineOutcome::fallback(r.clone())),
            _ => {
                return Err(EngineError::Permission(format!(
                    "No read permission for {doctype}"
                )));
            }
        }
    }

    if auth.has_user_permissions_for("Customer")
        || auth.has_user_permissions_for("Customer Group")
        || auth.has_user_permissions_for("Territory")
    {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    let arena = customers.get_or_refresh(pool).await?;
    let resp = arena.search_page(req.q.as_deref(), req.start, req.page_length);
    Ok(EngineOutcome::handled(resp))
}

// ---------------------------------------------------------------------------
// get_counter_context (collapsed into 1 single `raw_sql` UNION ALL roundtrip!)
// ---------------------------------------------------------------------------

/// Build the single text-protocol (`COM_QUERY`) `UNION ALL` SQL for `get_counter_context`.
/// Strictly omits `tabCustomer`/`tabMode of Payment`/`tabPrice List` when `mode == "transfer"`.
pub fn build_counter_context_sql(user: &str, include_sales_data: bool) -> String {
    let mut sql = String::with_capacity(if include_sales_data { 1024 } else { 448 });
    sql.push_str(
        "SELECT 'wh' AS k, name AS c1, warehouse_name AS c2, company AS c3 \
         FROM `tabWarehouse` WHERE disabled = 0 AND is_group = 0 \
         UNION ALL \
         SELECT 'def' AS k, parent AS c1, defkey AS c2, defvalue AS c3 \
         FROM `tabDefaultValue` WHERE parent IN (",
    );
    push_sql_str(&mut sql, user);
    sql.push_str(",'__default') AND defkey IN ('Warehouse','Company')");

    if include_sales_data {
        sql.push_str(
            " UNION ALL \
             SELECT 'mop' AS k, name AS c1, `type` AS c2, CAST(NULL AS CHAR(140)) AS c3 \
             FROM `tabMode of Payment` WHERE enabled = 1 \
             UNION ALL \
             SELECT 'pl_s' AS k, value AS c1, CAST(NULL AS CHAR(140)) AS c2, CAST(NULL AS CHAR(140)) AS c3 \
             FROM `tabSingles` WHERE doctype = 'Selling Settings' AND field = 'selling_price_list' \
             UNION ALL \
             SELECT 'pl_f' AS k, name AS c1, CAST(NULL AS CHAR(140)) AS c2, CAST(NULL AS CHAR(140)) AS c3 \
             FROM `tabPrice List` WHERE selling = 1 AND enabled = 1 \
             UNION ALL \
             SELECT 'cwm' AS k, CAST(COUNT(*) AS CHAR(32)) AS c1, CAST(MAX(modified) AS CHAR(32)) AS c2, \
             CAST(NULL AS CHAR(140)) AS c3 FROM `tabCustomer` WHERE disabled = 0 \
             UNION ALL \
             SELECT 'co_ccy' AS k, name AS c1, default_currency AS c2, CAST(NULL AS CHAR(140)) AS c3 \
             FROM `tabCompany` \
             UNION ALL \
             SELECT 'ccy' AS k, name AS c1, CAST(smallest_currency_fraction_value AS CHAR(64)) AS c2, number_format AS c3 \
             FROM `tabCurrency` WHERE enabled = 1 \
             UNION ALL \
             SELECT 'sng' AS k, doctype AS c1, field AS c2, value AS c3 \
             FROM `tabSingles` \
             WHERE (doctype = 'Global Defaults' AND field IN ('default_currency', 'disable_rounded_total')) \
                OR (doctype = 'System Settings' AND field IN ('rounding_method', 'currency_precision', 'use_number_format_from_currency', 'number_format')) \
             UNION ALL \
             SELECT 'ps_prec' AS k, doc_type AS c1, field_name AS c2, value AS c3 \
             FROM `tabProperty Setter` \
             WHERE doc_type IN ('Sales Invoice', 'Sales Invoice Item') \
               AND field_name IN ('rate', 'amount', 'grand_total', 'rounded_total') \
               AND property = 'precision' AND value IS NOT NULL AND value != ''",
        );
    }

    sql
}

pub async fn handle_get_counter_context(
    pool: &MySqlPool,
    customers: &CustomerStore,
    auth: &AuthContext,
    config: &CounterReadConfig,
    mode: &str,
    customer_query: Option<&str>,
    customer_start: usize,
) -> EngineResult<Value> {
    require_logged_in(auth)?;

    let is_transfer = mode == "transfer";
    let required_doctypes: &[&str] = if is_transfer {
        &["Item", "Warehouse"]
    } else {
        &["Item", "Customer", "Warehouse", "Mode of Payment"]
    };
    let checks = check_doctypes_read(pool, auth, required_doctypes).await?;

    match checks.get("Item") {
        Some(DocTypeReadCheck::Allowed) => {}
        Some(DocTypeReadCheck::Fallback(r)) => return Ok(EngineOutcome::fallback(r.clone())),
        _ => {
            return Err(EngineError::Permission(
                "No read permission for Item".to_string(),
            ));
        }
    }

    match checks.get("Warehouse") {
        Some(DocTypeReadCheck::Allowed) => {}
        Some(DocTypeReadCheck::Fallback(r)) => return Ok(EngineOutcome::fallback(r.clone())),
        _ => {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
    }

    if !auth.is_administrator()
        && (auth.is_restricted
            || auth.has_user_permissions_for("Warehouse")
            || auth.has_user_permissions_for("Company"))
    {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    if !is_transfer {
        match checks.get("Customer") {
            Some(DocTypeReadCheck::Allowed) => {}
            Some(DocTypeReadCheck::Fallback(r)) => return Ok(EngineOutcome::fallback(r.clone())),
            _ => {
                return Err(EngineError::Permission(
                    "No read permission for Customer".to_string(),
                ));
            }
        }
        match checks.get("Mode of Payment") {
            Some(DocTypeReadCheck::Allowed) => {}
            Some(DocTypeReadCheck::Fallback(r)) => return Ok(EngineOutcome::fallback(r.clone())),
            _ => {
                return Ok(EngineOutcome::fallback(
                    FallbackReason::RestrictedUserPermissions,
                ));
            }
        }
        if !auth.is_administrator() && !auth.user_permissions.is_empty() {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
    }

    // ONE SINGLE MariaDB text-protocol (`COM_QUERY`) roundtrip fetches ALL context data
    // PLUS the `tabCustomer` watermark (`COUNT(*)`, `MAX(modified)`)!
    let sql = build_counter_context_sql(&auth.user, !is_transfer);
    let raw_rows = sqlx::raw_sql(&sql).fetch_all(pool).await?;

    let mut warehouses: Vec<WarehouseOptionDto> = Vec::with_capacity(16);
    let mut defaults: Vec<DefaultValueRow> = Vec::with_capacity(4);
    let mut modes_of_payment: Vec<ModeOfPaymentOptionDto> = Vec::with_capacity(8);
    let mut settings_price_list: Option<String> = None;
    let mut fallback_price_list: Option<String> = None;
    let mut customer_wm = CustomerWatermark {
        count: 0,
        max_modified: None,
    };
    let mut company_currency_map: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    let mut currency_info: std::collections::BTreeMap<String, (Option<f64>, Option<String>)> =
        std::collections::BTreeMap::new();
    let mut singles_map: std::collections::HashMap<(String, String), String> =
        std::collections::HashMap::new();
    let mut has_custom_precision_setter = false;

    for row in raw_rows {
        let kind: String = row.try_get("k")?;
        let c1: Option<String> = row.try_get("c1")?;
        let c2: Option<String> = row.try_get("c2")?;
        let c3: Option<String> = row.try_get("c3")?;
        match kind.as_str() {
            "wh" => {
                if let Some(name) = c1 {
                    warehouses.push(WarehouseOptionDto {
                        name,
                        warehouse_name: c2,
                        company: c3,
                    });
                }
            }
            "def" => {
                if let (Some(parent), Some(defkey)) = (c1, c2) {
                    defaults.push(DefaultValueRow {
                        parent,
                        defkey,
                        defvalue: c3,
                    });
                }
            }
            "mop" => {
                if let Some(name) = c1 {
                    modes_of_payment.push(ModeOfPaymentOptionDto {
                        name,
                        payment_type: c2,
                    });
                }
            }
            "pl_s" => {
                if let Some(val) = c1.filter(|s| !s.trim().is_empty()) {
                    settings_price_list = Some(val);
                }
            }
            "pl_f" => {
                if fallback_price_list.is_none() {
                    if let Some(val) = c1.filter(|s| !s.trim().is_empty()) {
                        fallback_price_list = Some(val);
                    }
                }
            }
            "cwm" => {
                customer_wm.count = c1.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
                customer_wm.max_modified = c2;
            }
            "co_ccy" => {
                if let (Some(co), Some(ccy)) = (c1, c2)
                    && !ccy.trim().is_empty()
                {
                    company_currency_map.insert(co, ccy);
                }
            }
            "ccy" => {
                if let Some(ccy) = c1
                    && !ccy.trim().is_empty()
                {
                    let frac = c2
                        .as_deref()
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .filter(|&v| v != 0.0);
                    currency_info.insert(ccy, (frac, c3.filter(|s| !s.trim().is_empty())));
                }
            }
            "sng" => {
                if let (Some(dt), Some(field), Some(val)) = (c1, c2, c3) {
                    singles_map.insert((dt, field), val);
                }
            }
            "ps_prec" => {
                has_custom_precision_setter = true;
            }
            _ => {}
        }
    }

    warehouses.sort_by(|a, b| {
        let an = a.warehouse_name.as_deref().unwrap_or("").to_ascii_lowercase();
        let bn = b.warehouse_name.as_deref().unwrap_or("").to_ascii_lowercase();
        an.cmp(&bn).then_with(|| a.name.cmp(&b.name))
    });
    warehouses.truncate(500);

    let default_warehouse = pick_user_default(&defaults, &auth.user, "Warehouse");
    let default_company = pick_user_default(&defaults, &auth.user, "Company");
    let shop_name = if !default_company.is_empty() {
        default_company.clone()
    } else {
        auth.site.clone()
    };

    let mut context = Map::new();
    context.insert("mode".to_string(), json!(mode));
    context.insert("warehouses".to_string(), json!(warehouses));
    context.insert("default_warehouse".to_string(), json!(default_warehouse));
    context.insert("default_company".to_string(), json!(default_company));
    context.insert("print_endpoint".to_string(), json!(config.print_endpoint));
    context.insert("print_token".to_string(), json!(config.print_token));
    context.insert("shop_name".to_string(), json!(shop_name));

    // Security invariant (`search.py` line 832): Stock User cannot read Customer or Mode of Payment.
    if is_transfer {
        return Ok(EngineOutcome::handled(Value::Object(context)));
    }

    modes_of_payment.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    modes_of_payment.truncate(100);

    let default_price_list = settings_price_list.or(fallback_price_list).unwrap_or_default();

    // Serve customer page directly from in-memory `CustomerArena` (~0.01ms, 0 extra SQL on warm hit!).
    let customer_arena = customers
        .get_or_refresh_with_watermark(pool, customer_wm)
        .await?;
    let customer_page =
        customer_arena.search_page(customer_query, customer_start, CUSTOMER_PAGE_LENGTH);

    if has_custom_precision_setter {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }

    let default_currency = singles_map
        .get(&("Global Defaults".to_string(), "default_currency".to_string()))
        .cloned()
        .unwrap_or_default();
    let disable_rounded_total = singles_map
        .get(&(
            "Global Defaults".to_string(),
            "disable_rounded_total".to_string(),
        ))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0)
        != 0;
    let rounding_method = singles_map
        .get(&(
            "System Settings".to_string(),
            "rounding_method".to_string(),
        ))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Banker's Rounding (legacy)".to_string());
    let default_currency_precision = singles_map
        .get(&(
            "System Settings".to_string(),
            "currency_precision".to_string(),
        ))
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&v| v > 0);
    let use_number_format_from_currency = singles_map
        .get(&(
            "System Settings".to_string(),
            "use_number_format_from_currency".to_string(),
        ))
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0)
        != 0;
    let default_number_format = singles_map
        .get(&("System Settings".to_string(), "number_format".to_string()))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let mut company_currencies = Map::new();
    let mut currency_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for wh in &warehouses {
        if let Some(co) = wh.company.as_deref().filter(|s| !s.is_empty())
            && let Some(ccy) = company_currency_map.get(co)
        {
            company_currencies.insert(co.to_string(), json!(ccy));
            currency_names.insert(ccy.clone());
        }
    }
    for cust in &customer_page.customers {
        if let Some(ccy) = cust.default_currency.as_deref().filter(|s| !s.is_empty()) {
            currency_names.insert(ccy.to_string());
        }
    }
    if !default_currency.is_empty() {
        currency_names.insert(default_currency.clone());
    }
    for ccy in currency_info.keys() {
        currency_names.insert(ccy.clone());
    }

    let mut currencies_json = Map::new();
    for ccy in currency_names {
        let (frac, ccy_fmt) = currency_info
            .get(&ccy)
            .cloned()
            .unwrap_or((None, None));
        let prec = default_currency_precision.unwrap_or_else(|| {
            let fmt = if use_number_format_from_currency {
                ccy_fmt.as_deref().or(default_number_format)
            } else {
                default_number_format
            };
            format_precision(fmt)
        });
        currencies_json.insert(
            ccy,
            json!({
                "rate_precision": prec,
                "amount_precision": prec,
                "total_precision": prec,
                "rounded_total_precision": prec,
                "smallest_currency_fraction_value": frac,
            }),
        );
    }

    context.insert("cashier_user".to_string(), json!(auth.user));
    context.insert(
        "background_sales_enabled".to_string(),
        json!(config.background_sales_enabled),
    );
    context.insert("default_price_list".to_string(), json!(default_price_list));
    context.insert("customers".to_string(), json!(customer_page.customers));
    context.insert(
        "customers_next_start".to_string(),
        json!(customer_page.next_start),
    );
    context.insert(
        "customers_have_more".to_string(),
        json!(customer_page.has_more),
    );
    context.insert("modes_of_payment".to_string(), json!(modes_of_payment));
    context.insert(
        "sale_terms".to_string(),
        json!({
            "rounding_method": rounding_method,
            "rounded_total_enabled": !disable_rounded_total,
            "default_currency": default_currency,
            "company_currencies": company_currencies,
            "currencies": currencies_json,
        }),
    );

    Ok(EngineOutcome::handled(Value::Object(context)))
}

fn format_precision(fmt: Option<&str>) -> i32 {
    let Some(f) = fmt.map(str::trim).filter(|s| !s.is_empty()) else {
        return 2;
    };
    match f {
        "#,###" | "#.###" | "# ###" | "#,##,###" => 0,
        "#,###.##" | "#.###,##" | "# ###.##" | "# ###,##" | "#'###.##" | "#, ###.##"
        | "#,##,###.##" => 2,
        "#,###.###" | "#.###,###" | "# ###.###" | "# ###,###" => 3,
        "#.########" => 8,
        _ => {
            if let Some((_, frac)) = f.rsplit_once('.') {
                let hashes = frac.chars().filter(|&c| c == '#').count();
                if hashes > 0 {
                    return hashes as i32;
                }
            }
            2
        }
    }
}

fn pick_user_default(rows: &[DefaultValueRow], user: &str, key: &str) -> String {
    if let Some(val) = rows
        .iter()
        .find(|r| r.parent == user && r.defkey.eq_ignore_ascii_case(key))
        .and_then(|r| r.defvalue.as_deref())
        .filter(|s| !s.is_empty())
    {
        return val.to_string();
    }
    rows.iter()
        .find(|r| r.parent == "__default" && r.defkey.eq_ignore_ascii_case(key))
        .and_then(|r| r.defvalue.as_deref())
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------------
// get_sale_status & list_open_sales
// ---------------------------------------------------------------------------

pub fn normalize_client_voucher_id(raw: &str) -> Result<String, EngineError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EngineError::Validation(
            "client_voucher_id is required".to_string(),
        ));
    }
    if trimmed.len() > MAX_CLIENT_VOUCHER_ID_LEN {
        return Err(EngineError::Validation(
            "client_voucher_id is too long".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn sale_status_url(client_voucher_id: &str) -> String {
    format!(
        "/api/method/khitmee_ops.api.vouchers.get_sale_status?client_voucher_id={}",
        url_encode_component(client_voucher_id)
    )
}

fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{other:02X}");
            }
        }
    }
    out
}

fn failure_message(code: &str) -> (&'static str, &'static str) {
    match code {
        "stock_unavailable" => (
            "stock_unavailable",
            "Stock is no longer available. Check stock and submit a new sale.",
        ),
        "terms_changed" => (
            "terms_changed",
            "Prices or totals changed. Review the new terms with the customer before submitting again.",
        ),
        "access_denied" => (
            "access_denied",
            "The cashier no longer has access to post this sale. Ask a supervisor to review access.",
        ),
        "period_closed" => (
            "period_closed",
            "The sale's posting date is unavailable. Ask a supervisor to review the accounting period.",
        ),
        "validation_failed" => (
            "validation_failed",
            "ERPNext could not post this sale. Ask a supervisor to check the voucher before retrying.",
        ),
        _ => (
            "needs_review",
            "Ask a supervisor to reconcile this request before accepting payment or releasing goods.",
        ),
    }
}

pub async fn handle_get_sale_status(
    pool: &MySqlPool,
    auth: &AuthContext,
    raw_client_voucher_id: &str,
) -> EngineResult<SaleStatusResponse> {
    require_logged_in(auth)?;
    let client_id = normalize_client_voucher_id(raw_client_voucher_id)?;
    let key = format!("{}:sale:{client_id}", auth.user);

    let now: NaiveDateTime = sqlx::query_scalar("SELECT CAST(NOW(6) AS DATETIME(6))")
        .fetch_one(pool)
        .await?;

    let queued: Option<SalePostingStatusRow> = sqlx::query_as(
        r#"
        SELECT name, cashier, site, client_voucher_id, status, accepted_at,
               attempts, invoice, error_code, payload
        FROM `tabKhitmee Sale Posting Request`
        WHERE idempotency_key = ?
        LIMIT 1
        "#,
    )
    .bind(&key)
    .fetch_optional(pool)
    .await?;

    if let Some(row) = queued {
        if row.cashier.as_deref() != Some(auth.user.as_str())
            || row.site.as_deref() != Some(auth.site.as_str())
        {
            return Err(EngineError::NotFound(
                "No sale was found for this request.".to_string(),
            ));
        }
        return build_posting_status_response(pool, auth, &row, now).await;
    }

    let existing: Option<IdempotencyLookupRow> = sqlx::query_as(
        r#"
        SELECT reference_doctype, reference_name
        FROM `tabKhitmee Idempotency Log`
        WHERE idempotency_key = ?
        LIMIT 1
        "#,
    )
    .bind(&key)
    .fetch_optional(pool)
    .await?;

    if let Some(idem) = existing {
        if idem.reference_doctype.as_deref() == Some("Sales Invoice") {
            if let Some(inv_name) = idem.reference_name.as_deref().filter(|s| !s.is_empty()) {
                match check_doctype_read(pool, auth, "Sales Invoice").await? {
                    DocTypeReadCheck::Allowed => {}
                    DocTypeReadCheck::Fallback(r) => return Ok(EngineOutcome::fallback(r)),
                    DocTypeReadCheck::Denied => {
                        return Err(EngineError::Permission(
                            "No read permission for Sales Invoice".to_string(),
                        ));
                    }
                }
                if !auth.is_administrator()
                    && (auth.is_restricted || !auth.user_permissions.is_empty())
                {
                    return Ok(EngineOutcome::fallback(
                        FallbackReason::RestrictedUserPermissions,
                    ));
                }
                if let Some(receipt) =
                    load_submitted_sale_receipt(pool, inv_name, "voucher").await?
                {
                    return Ok(EngineOutcome::handled(SaleStatusResponse {
                        client_voucher_id: client_id.clone(),
                        request_id: None,
                        status: "posted".to_string(),
                        accepted_at: None,
                        pending_age_seconds: None,
                        attempts: 0,
                        status_url: sale_status_url(&client_id),
                        voucher_no: Some(inv_name.to_string()),
                        receipt: Some(receipt),
                        error: None,
                    }));
                }
                let inv_exists: Option<i8> = sqlx::query_scalar(
                    "SELECT docstatus FROM `tabSales Invoice` WHERE name = ? LIMIT 1",
                )
                .bind(inv_name)
                .fetch_optional(pool)
                .await?;
                if inv_exists.is_some() {
                    return Ok(EngineOutcome::handled(SaleStatusResponse {
                        client_voucher_id: client_id.clone(),
                        request_id: None,
                        status: "needs_review".to_string(),
                        accepted_at: None,
                        pending_age_seconds: None,
                        attempts: 0,
                        status_url: sale_status_url(&client_id),
                        voucher_no: Some(inv_name.to_string()),
                        receipt: None,
                        error: Some(json!({
                            "code": "cancelled",
                            "message": "The posted invoice is no longer submitted. Ask a supervisor to review the sale.",
                        })),
                    }));
                }
            }
        }
    }

    Err(EngineError::NotFound(
        "No sale was found for this request.".to_string(),
    ))
}

pub async fn handle_list_open_sales(
    pool: &MySqlPool,
    auth: &AuthContext,
) -> EngineResult<Vec<SaleStatusResponse>> {
    require_logged_in(auth)?;
    let now: NaiveDateTime = sqlx::query_scalar("SELECT CAST(NOW(6) AS DATETIME(6))")
        .fetch_one(pool)
        .await?;

    let rows: Vec<SalePostingStatusRow> = sqlx::query_as(
        r#"
        SELECT name, cashier, site, client_voucher_id, status, accepted_at,
               attempts, invoice, error_code, payload
        FROM `tabKhitmee Sale Posting Request`
        WHERE cashier = ? AND site = ?
          AND status IN ('pending', 'posting', 'failed', 'needs_review')
        ORDER BY acceptance_sequence DESC
        LIMIT 20
        "#,
    )
    .bind(&auth.user)
    .bind(&auth.site)
    .fetch_all(pool)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        match build_posting_status_response(pool, auth, row, now).await? {
            EngineOutcome::Handled(item) => out.push(item),
            EngineOutcome::Fallback(reason) => return Ok(EngineOutcome::fallback(reason)),
        }
    }
    Ok(EngineOutcome::handled(out))
}

async fn build_posting_status_response(
    pool: &MySqlPool,
    auth: &AuthContext,
    row: &SalePostingStatusRow,
    now: NaiveDateTime,
) -> EngineResult<SaleStatusResponse> {
    let client_id = row.client_voucher_id.clone().unwrap_or_default();
    let status = row.status.clone().unwrap_or_default();
    let accepted_at_iso = row
        .accepted_at
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.6f").to_string());
    let pending_age_seconds = row
        .accepted_at
        .map(|dt| (now - dt).num_seconds().max(0));

    let mut resp = SaleStatusResponse {
        client_voucher_id: client_id.clone(),
        request_id: Some(row.name.clone()),
        status: status.clone(),
        accepted_at: accepted_at_iso,
        pending_age_seconds,
        attempts: row.attempts,
        status_url: sale_status_url(&client_id),
        voucher_no: None,
        receipt: None,
        error: None,
    };

    if status == "posted" {
        match check_doctype_read(pool, auth, "Sales Invoice").await? {
            DocTypeReadCheck::Allowed => {}
            DocTypeReadCheck::Fallback(r) => return Ok(EngineOutcome::fallback(r)),
            DocTypeReadCheck::Denied => {
                return Err(EngineError::Permission(
                    "No read permission for Sales Invoice".to_string(),
                ));
            }
        }
        if !auth.is_administrator() && (auth.is_restricted || !auth.user_permissions.is_empty()) {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
        let inv_name = row.invoice.as_deref().unwrap_or("");
        let printer_type = row
            .payload
            .as_deref()
            .and_then(|p| serde_json::from_str::<Value>(p).ok())
            .and_then(|v| v.get("printer_type").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "voucher".to_string());

        let Some(receipt) = load_submitted_sale_receipt(pool, inv_name, &printer_type).await?
        else {
            resp.status = "needs_review".to_string();
            resp.voucher_no = if inv_name.is_empty() {
                None
            } else {
                Some(inv_name.to_string())
            };
            resp.error = Some(json!({
                "code": "cancelled",
                "message": "The posted invoice is no longer submitted. Ask a supervisor to review the sale.",
            }));
            return Ok(EngineOutcome::handled(resp));
        };
        resp.voucher_no = Some(inv_name.to_string());
        resp.receipt = Some(receipt);
    } else if status == "failed" || status == "needs_review" {
        let (code, message) = failure_message(row.error_code.as_deref().unwrap_or("needs_review"));
        resp.error = Some(json!({ "code": code, "message": message }));
    }

    Ok(EngineOutcome::handled(resp))
}

async fn load_submitted_sale_receipt(
    pool: &MySqlPool,
    invoice_name: &str,
    printer_type: &str,
) -> Result<Option<SubmitSaleResponse>, EngineError> {
    let header: Option<SalesInvoiceHeaderRow> = sqlx::query_as(
        r#"
        SELECT name, docstatus, company, customer, posting_date, set_warehouse,
               currency, grand_total, rounded_total
        FROM `tabSales Invoice`
        WHERE name = ?
        LIMIT 1
        "#,
    )
    .bind(invoice_name)
    .fetch_optional(pool)
    .await?;

    let Some(header) = header else {
        return Ok(None);
    };
    if header.docstatus != 1 {
        return Ok(None);
    }

    let lines: Vec<SalesInvoiceLineRow> = sqlx::query_as(
        r#"
        SELECT item_code, item_name, qty, uom, rate, amount
        FROM `tabSales Invoice Item`
        WHERE parent = ? AND parentfield = 'items'
        ORDER BY idx ASC
        "#,
    )
    .bind(invoice_name)
    .fetch_all(pool)
    .await?;

    let grand_total_dec = if !header.rounded_total.is_zero() {
        header.rounded_total
    } else {
        header.grand_total
    };
    let grand_total = grand_total_dec.to_f64().unwrap_or(0.0);
    let posting_date = header
        .posting_date
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default();
    let customer = header.customer.unwrap_or_default();
    let company = header.company.unwrap_or_default();
    let warehouse = header.set_warehouse.unwrap_or_default();

    let precision = resolve_currency_precision(pool, header.currency.as_deref()).await?;

    let mut response_items = Vec::with_capacity(lines.len());
    let mut receipt_lines = Vec::with_capacity(lines.len());
    for line in lines {
        let item_code = line.item_code.unwrap_or_default();
        let item_name = line.item_name.unwrap_or_else(|| item_code.clone());
        let qty = line.qty.to_f64().unwrap_or(0.0);
        let rate = line.rate.to_f64().unwrap_or(0.0);
        let amount = line.amount.to_f64().unwrap_or(0.0);
        let uom = line.uom.unwrap_or_default();

        receipt_lines.push(json!({
            "name": if item_name.is_empty() { item_code.clone() } else { item_name.clone() },
            "qty": qty,
            "rate": round_receipt_money(line.rate, precision),
            "amount": round_receipt_money(line.amount, precision),
        }));
        response_items.push(SaleResponseItem {
            item_code,
            item_name,
            qty,
            uom,
            rate,
            amount,
        });
    }

    let receipt_payload = json!({
        "printer_type": printer_type,
        "voucher_no": header.name,
        "title": "Sales Invoice",
        "shop_name": company,
        "date": posting_date,
        "party": customer,
        "lines": receipt_lines,
        "total": round_receipt_money(grand_total_dec, precision),
        "footer": "Thank you",
    });

    Ok(Some(SubmitSaleResponse {
        voucher_no: header.name,
        doctype: "Sales Invoice".to_string(),
        posting_date,
        warehouse,
        party: customer,
        items: response_items,
        grand_total,
        receipt_payload,
    }))
}

/// Round monetary fields identically to Python `round(float(value), precision)`
/// (IEEE 754 / Banker's round-half-to-even in `khitmee_ops.api.payloads._money`).
#[inline]
pub fn round_receipt_money(value: Decimal, precision: u32) -> f64 {
    value
        .round_dp_with_strategy(precision, RoundingStrategy::MidpointNearestEven)
        .to_f64()
        .unwrap_or(0.0)
}

/// Infer decimal precision from `tabCurrency.smallest_currency_fraction_value` (e.g. `0.01` -> `2`, `0.001` -> `3`).
pub fn precision_from_fraction(fraction: Decimal) -> Option<u32> {
    if fraction <= Decimal::ZERO {
        return None;
    }
    let normalized = fraction.normalize();
    Some(normalized.scale())
}

/// Resolve Sales Invoice currency precision matching ERPNext `_sales_invoice_rate_precision`:
/// 1. `System Settings.currency_precision` (if explicitly configured in `tabSingles`).
/// 2. `tabCurrency.smallest_currency_fraction_value` for `header.currency`.
/// 3. Fallback `2` (Frappe default).
async fn resolve_currency_precision(
    pool: &MySqlPool,
    currency: Option<&str>,
) -> Result<u32, EngineError> {
    let sys_prec: Option<u32> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT value FROM `tabSingles` WHERE doctype = 'System Settings' AND field = 'currency_precision' LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    .flatten()
    .and_then(|s| s.trim().parse::<u32>().ok());

    if let Some(p) = sys_prec {
        return Ok(p);
    }

    if let Some(curr) = currency.map(str::trim).filter(|s| !s.is_empty()) {
        let fraction: Option<Decimal> = sqlx::query_scalar(
            "SELECT smallest_currency_fraction_value FROM `tabCurrency` WHERE name = ? LIMIT 1",
        )
        .bind(curr)
        .fetch_optional(pool)
        .await?
        .flatten();
        if let Some(p) = fraction.and_then(precision_from_fraction) {
            return Ok(p);
        }
    }

    Ok(2)
}

// ---------------------------------------------------------------------------
// Purchase Receipt / Purchase Invoice Recovery GETs
// ---------------------------------------------------------------------------

const ALLOWED_PR_LIST_COLUMNS: [&str; 9] = [
    "name",
    "docstatus",
    "supplier",
    "company",
    "posting_date",
    "set_warehouse",
    "remarks",
    "grand_total",
    "total_qty",
];

const ALLOWED_PI_LIST_COLUMNS: [&str; 10] = [
    "name",
    "docstatus",
    "supplier",
    "company",
    "posting_date",
    "bill_no",
    "bill_date",
    "remarks",
    "grand_total",
    "total_qty",
];

pub async fn handle_purchase_recovery(
    pool: &MySqlPool,
    auth: &AuthContext,
    query: &PurchaseRecoveryQuery,
) -> EngineResult<Value> {
    require_logged_in(auth)?;

    let doctype = query.doctype.trim();
    if doctype != "Purchase Receipt" && doctype != "Purchase Invoice" {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }

    match check_doctype_read(pool, auth, doctype).await? {
        DocTypeReadCheck::Allowed => {}
        DocTypeReadCheck::Fallback(r) => return Ok(EngineOutcome::fallback(r)),
        DocTypeReadCheck::Denied => {
            return Err(EngineError::Permission(format!(
                "No read permission for {doctype}"
            )));
        }
    }
    if !auth.is_administrator() && (auth.is_restricted || !auth.user_permissions.is_empty()) {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    if !auth.is_administrator() {
        let child_doctype = if doctype == "Purchase Receipt" {
            "Purchase Receipt Item"
        } else {
            "Purchase Invoice Item"
        };
        let high_permlevel: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM `tabDocField` WHERE `parent` IN (?, ?) AND `permlevel` > 0) \
             + (SELECT COUNT(*) FROM `tabCustom Field` WHERE `dt` IN (?, ?) AND `permlevel` > 0) \
             + (SELECT COUNT(*) FROM `tabProperty Setter` WHERE `doc_type` IN (?, ?) \
                AND `doctype_or_field` = 'DocField' AND `property` = 'permlevel' AND `value` != '0')",
        )
        .bind(doctype)
        .bind(child_doctype)
        .bind(doctype)
        .bind(child_doctype)
        .bind(doctype)
        .bind(child_doctype)
        .fetch_one(pool)
        .await?;
        if high_permlevel > 0 {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
    }

    if let Some(doc_name) = query.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return fetch_purchase_document(pool, doctype, doc_name).await;
    }

    fetch_purchase_list(pool, doctype, query).await
}

async fn fetch_purchase_list(
    pool: &MySqlPool,
    doctype: &str,
    query: &PurchaseRecoveryQuery,
) -> EngineResult<Value> {
    let allowed: &[&str] = if doctype == "Purchase Receipt" {
        &ALLOWED_PR_LIST_COLUMNS
    } else {
        &ALLOWED_PI_LIST_COLUMNS
    };
    let table = if doctype == "Purchase Receipt" {
        "`tabPurchase Receipt`"
    } else {
        "`tabPurchase Invoice`"
    };

    let requested_fields: Vec<&str> = match query.fields.as_deref() {
        Some(list) if !list.is_empty() => {
            let mut cols = Vec::with_capacity(list.len());
            for f in list {
                let f_trim = f.trim();
                if !allowed.contains(&f_trim) {
                    return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
                }
                cols.push(f_trim);
            }
            cols
        }
        _ => vec!["name"],
    };

    let parsed_filters = match parse_simple_equality_filters(query.filters.as_ref(), doctype, allowed) {
        Some(f) => f,
        None => return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint)),
    };

    if query.limit_page_length == Some(0) {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    let limit = query.limit_page_length.unwrap_or(20).clamp(1, 100) as i64;

    // Fast path for the primary k6 recovery list query (`fields=["name"]`).
    if requested_fields == ["name"] {
        let mut qb = QueryBuilder::new(format!("SELECT name FROM {table} WHERE 1=1"));
        for (col, val) in &parsed_filters {
            qb.push(format!(" AND `{col}` = "));
            qb.push_bind(val.as_str());
        }
        qb.push(" ORDER BY modified DESC LIMIT ");
        qb.push_bind(limit);

        let names: Vec<String> = qb.build_query_scalar().fetch_all(pool).await?;
        let data: Vec<Value> = names.into_iter().map(|n| json!({ "name": n })).collect();
        // Return unwrapped array — `khitmee-edge/src/router.rs` wraps into `{"data": data}`.
        return Ok(EngineOutcome::handled(Value::Array(data)));
    }

    // Any multi-field list query falls back cleanly to ERPNext Oracle.
    Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint))
}

/// Parse Frappe REST filters of shape `[[doctype, field, "=", value], ...]` or `{field: value}`.
/// Returns `None` for any unsupported operator or non-allowlisted field (triggering fail-closed fallback).
fn parse_simple_equality_filters(
    filters: Option<&Value>,
    expected_doctype: &str,
    allowed_cols: &[&str],
) -> Option<Vec<(String, String)>> {
    let Some(raw) = filters else {
        return Some(Vec::new());
    };
    let parsed_owned;
    let effective = match raw {
        Value::String(s) => {
            parsed_owned = serde_json::from_str::<Value>(s).ok()?;
            &parsed_owned
        }
        other => other,
    };

    let mut out = Vec::new();
    match effective {
        Value::Array(items) => {
            for item in items {
                let arr = item.as_array()?;
                let (field, op, val) = match arr.len() {
                    3 => (arr[0].as_str()?, arr[1].as_str()?, &arr[2]),
                    4 => {
                        if arr[0].as_str()? != expected_doctype {
                            return None;
                        }
                        (arr[1].as_str()?, arr[2].as_str()?, &arr[3])
                    }
                    _ => return None,
                };
                if op != "=" || !allowed_cols.contains(&field) {
                    return None;
                }
                let val_str = json_scalar_to_string(val)?;
                out.push((field.to_string(), val_str));
            }
            Some(out)
        }
        Value::Object(map) => {
            for (field, val) in map {
                if !allowed_cols.contains(&field.as_str()) {
                    return None;
                }
                let val_str = json_scalar_to_string(val)?;
                out.push((field.clone(), val_str));
            }
            Some(out)
        }
        Value::Null => Some(Vec::new()),
        _ => None,
    }
}

fn json_scalar_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "1" } else { "0" }.to_string()),
        _ => None,
    }
}

async fn fetch_purchase_document(
    pool: &MySqlPool,
    doctype: &str,
    name: &str,
) -> EngineResult<Value> {
    if doctype == "Purchase Receipt" {
        let header: Option<PurchaseReceiptHeaderRow> = sqlx::query_as(
            r#"
            SELECT name, docstatus, supplier, company, posting_date, set_posting_time,
                   set_warehouse, currency, conversion_rate, remarks, grand_total, total_qty
            FROM `tabPurchase Receipt`
            WHERE name = ?
            LIMIT 1
            "#,
        )
        .bind(name)
        .fetch_optional(pool)
        .await?;

        let Some(h) = header else {
            return Err(EngineError::NotFound(format!(
                "Purchase Receipt {name} not found"
            )));
        };

        let items: Vec<PurchaseReceiptLineRow> = sqlx::query_as(
            r#"
            SELECT name, parent, parenttype, parentfield, idx, docstatus,
                   item_code, item_name, qty, uom, stock_uom, conversion_factor,
                   warehouse, rate, amount
            FROM `tabPurchase Receipt Item`
            WHERE parent = ? AND parentfield = 'items'
            ORDER BY idx ASC
            "#,
        )
        .bind(name)
        .fetch_all(pool)
        .await?;

        let item_values: Vec<Value> = items
            .into_iter()
            .map(|r| {
                json!({
                    "doctype": "Purchase Receipt Item",
                    "name": r.name,
                    "parent": r.parent,
                    "parenttype": r.parenttype.unwrap_or_else(|| "Purchase Receipt".to_string()),
                    "parentfield": r.parentfield.unwrap_or_else(|| "items".to_string()),
                    "idx": r.idx,
                    "docstatus": r.docstatus,
                    "item_code": r.item_code,
                    "item_name": r.item_name,
                    "qty": r.qty.to_f64().unwrap_or(0.0),
                    "uom": r.uom,
                    "stock_uom": r.stock_uom,
                    "conversion_factor": r.conversion_factor.to_f64().unwrap_or(1.0),
                    "warehouse": r.warehouse,
                    "rate": r.rate.to_f64().unwrap_or(0.0),
                    "amount": r.amount.to_f64().unwrap_or(0.0),
                })
            })
            .collect();

        // Return unwrapped document object — `khitmee-edge/src/router.rs` wraps into `{"data": data}`.
        return Ok(EngineOutcome::handled(build_purchase_receipt_payload(
            &h,
            item_values,
        )));
    }

    let header: Option<PurchaseInvoiceHeaderRow> = sqlx::query_as(
        r#"
        SELECT name, docstatus, supplier, company, posting_date, due_date, bill_date,
               bill_no, set_posting_time, update_stock, currency, conversion_rate,
               remarks, grand_total, total_qty
        FROM `tabPurchase Invoice`
        WHERE name = ?
        LIMIT 1
        "#,
    )
    .bind(name)
    .fetch_optional(pool)
    .await?;

    let Some(h) = header else {
        return Err(EngineError::NotFound(format!(
            "Purchase Invoice {name} not found"
        )));
    };

    let items: Vec<PurchaseInvoiceLineRow> = sqlx::query_as(
        r#"
        SELECT name, parent, parenttype, parentfield, idx, docstatus,
               item_code, item_name, qty, uom, stock_uom, conversion_factor,
               warehouse, rate, amount, purchase_receipt, pr_detail
        FROM `tabPurchase Invoice Item`
        WHERE parent = ? AND parentfield = 'items'
        ORDER BY idx ASC
        "#,
    )
    .bind(name)
    .fetch_all(pool)
    .await?;

    let item_values: Vec<Value> = items
        .into_iter()
        .map(|r| {
            json!({
                "doctype": "Purchase Invoice Item",
                "name": r.name,
                "parent": r.parent,
                "parenttype": r.parenttype.unwrap_or_else(|| "Purchase Invoice".to_string()),
                "parentfield": r.parentfield.unwrap_or_else(|| "items".to_string()),
                "idx": r.idx,
                "docstatus": r.docstatus,
                "item_code": r.item_code,
                "item_name": r.item_name,
                "qty": r.qty.to_f64().unwrap_or(0.0),
                "uom": r.uom,
                "stock_uom": r.stock_uom,
                "conversion_factor": r.conversion_factor.to_f64().unwrap_or(1.0),
                "warehouse": r.warehouse,
                "rate": r.rate.to_f64().unwrap_or(0.0),
                "amount": r.amount.to_f64().unwrap_or(0.0),
                "purchase_receipt": r.purchase_receipt,
                "pr_detail": r.pr_detail,
            })
        })
        .collect();

    // Return unwrapped document object — `khitmee-edge/src/router.rs` wraps into `{"data": data}`.
    Ok(EngineOutcome::handled(build_purchase_invoice_payload(
        &h,
        item_values,
    )))
}

fn build_purchase_receipt_payload(h: &PurchaseReceiptHeaderRow, item_values: Vec<Value>) -> Value {
    json!({
        "doctype": "Purchase Receipt",
        "name": h.name,
        "docstatus": h.docstatus,
        "supplier": h.supplier,
        "company": h.company,
        "posting_date": h.posting_date.map(|d| d.format("%Y-%m-%d").to_string()),
        "set_posting_time": h.set_posting_time,
        "set_warehouse": h.set_warehouse,
        "currency": h.currency,
        "conversion_rate": h.conversion_rate.to_f64().unwrap_or(1.0),
        "remarks": h.remarks,
        "grand_total": h.grand_total.to_f64().unwrap_or(0.0),
        "total_qty": h.total_qty.to_f64().unwrap_or(0.0),
        "items": item_values,
    })
}

fn build_purchase_invoice_payload(h: &PurchaseInvoiceHeaderRow, item_values: Vec<Value>) -> Value {
    json!({
        "doctype": "Purchase Invoice",
        "name": h.name,
        "docstatus": h.docstatus,
        "supplier": h.supplier,
        "company": h.company,
        "posting_date": h.posting_date.map(|d| d.format("%Y-%m-%d").to_string()),
        "due_date": h.due_date.map(|d| d.format("%Y-%m-%d").to_string()),
        "bill_date": h.bill_date.map(|d| d.format("%Y-%m-%d").to_string()),
        "bill_no": h.bill_no,
        "set_posting_time": h.set_posting_time,
        "update_stock": h.update_stock,
        "currency": h.currency,
        "conversion_rate": h.conversion_rate.to_f64().unwrap_or(1.0),
        "remarks": h.remarks,
        "grand_total": h.grand_total.to_f64().unwrap_or(0.0),
        "total_qty": h.total_qty.to_f64().unwrap_or(0.0),
        "items": item_values,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_url_encodes_special_characters() {
        assert_eq!(
            sale_status_url("POS-01/2026 A+B"),
            "/api/method/khitmee_ops.api.vouchers.get_sale_status?client_voucher_id=POS-01%2F2026+A%2BB"
        );
    }

    #[test]
    fn purchase_filter_parser_accepts_k6_specs_and_rejects_unsafe_ops() {
        let pr_filter = json!([["Purchase Receipt", "remarks", "=", "Khitmee seasonal client_voucher_id=abc"]]);
        let parsed = parse_simple_equality_filters(
            Some(&pr_filter),
            "Purchase Receipt",
            &ALLOWED_PR_LIST_COLUMNS,
        )
        .unwrap();
        assert_eq!(
            parsed,
            vec![(
                "remarks".to_string(),
                "Khitmee seasonal client_voucher_id=abc".to_string()
            )]
        );

        let pi_filter = json!([["Purchase Invoice", "bill_no", "=", "K6S-123"]]);
        let parsed_pi = parse_simple_equality_filters(
            Some(&pi_filter),
            "Purchase Invoice",
            &ALLOWED_PI_LIST_COLUMNS,
        )
        .unwrap();
        assert_eq!(parsed_pi, vec![("bill_no".to_string(), "K6S-123".to_string())]);

        // Unsafe operator or disallowed column returns None -> fail-closed fallback
        let bad_op = json!([["Purchase Receipt", "remarks", "like", "%abc%"]]);
        assert!(parse_simple_equality_filters(
            Some(&bad_op),
            "Purchase Receipt",
            &ALLOWED_PR_LIST_COLUMNS
        )
        .is_none());

        let bad_col = json!([["Purchase Receipt", "custom_secret", "=", "x"]]);
        assert!(parse_simple_equality_filters(
            Some(&bad_col),
            "Purchase Receipt",
            &ALLOWED_PR_LIST_COLUMNS
        )
        .is_none());
    }

    #[test]
    fn purchase_recovery_payloads_are_unwrapped_for_router_data_envelope() {
        let pr = PurchaseReceiptHeaderRow {
            name: "MAT-PRE-2026-00001".into(),
            docstatus: 1,
            supplier: Some("Supplier A".into()),
            company: Some("Khit Me Distribution".into()),
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5),
            set_posting_time: 1,
            set_warehouse: Some("Shop 1 - KMD".into()),
            currency: Some("USD".into()),
            conversion_rate: Decimal::ONE,
            remarks: Some("Khitmee seasonal client_voucher_id=test".into()),
            grand_total: "125.50".parse().unwrap(),
            total_qty: "5".parse().unwrap(),
        };
        let doc = build_purchase_receipt_payload(&pr, vec![]);
        // Must NOT contain an inner "data" key; `khitmee-edge/src/router.rs:966` wraps as `{"data": doc}`.
        assert!(doc.get("data").is_none());
        assert_eq!(doc["doctype"], "Purchase Receipt");
        assert_eq!(doc["name"], "MAT-PRE-2026-00001");

        let wrapped = json!({ "data": doc });
        assert_eq!(wrapped["data"]["name"], "MAT-PRE-2026-00001");
        assert!(wrapped["data"].get("data").is_none());
    }

    #[test]
    fn receipt_money_rounding_matches_python_half_to_even_and_fraction_precision() {
        // Python `round(2.225, 2)` / `round(2.235, 2)` half-to-even (Banker's rounding)
        assert_eq!(round_receipt_money("2.225".parse().unwrap(), 2), 2.22);
        assert_eq!(round_receipt_money("2.235".parse().unwrap(), 2), 2.24);
        assert_eq!(round_receipt_money("0.5".parse().unwrap(), 0), 0.0);
        assert_eq!(round_receipt_money("1.5".parse().unwrap(), 0), 2.0);
        assert_eq!(round_receipt_money("2.5".parse().unwrap(), 0), 2.0);

        assert_eq!(precision_from_fraction("0.01".parse().unwrap()), Some(2));
        assert_eq!(precision_from_fraction("0.001".parse().unwrap()), Some(3));
        assert_eq!(precision_from_fraction("1.00".parse().unwrap()), Some(0));
        assert_eq!(precision_from_fraction(Decimal::ZERO), None);
    }

    #[test]
    fn counter_context_sql_isolates_transfer_mode_and_batches_sales_mode() {
        let transfer_sql = build_counter_context_sql("stock@example.com", false);
        assert!(transfer_sql.contains("`tabWarehouse`"));
        assert!(transfer_sql.contains("`tabDefaultValue`"));
        assert!(!transfer_sql.contains("`tabCustomer`"));
        assert!(!transfer_sql.contains("`tabMode of Payment`"));

        let sales_sql = build_counter_context_sql("cashier'1@example.com", true);
        assert!(sales_sql.contains("'cashier\\'1@example.com'"));
        assert!(sales_sql.contains("`tabMode of Payment`"));
        assert!(sales_sql.contains("`tabCustomer` WHERE disabled = 0"));
        assert!(sales_sql.contains("`tabSingles`"));

        // Frappe stores lowercase `company` / `warehouse` in `tabDefaultValue.defkey`.
        let defaults = vec![
            DefaultValueRow {
                parent: "__default".into(),
                defkey: "company".into(),
                defvalue: Some("Khit Me Distribution".into()),
            },
            DefaultValueRow {
                parent: "cashier@example.com".into(),
                defkey: "warehouse".into(),
                defvalue: Some("Shop 1 - KMD".into()),
            },
        ];
        assert_eq!(
            pick_user_default(&defaults, "cashier@example.com", "Company"),
            "Khit Me Distribution"
        );
        assert_eq!(
            pick_user_default(&defaults, "cashier@example.com", "Warehouse"),
            "Shop 1 - KMD"
        );
    }
}
