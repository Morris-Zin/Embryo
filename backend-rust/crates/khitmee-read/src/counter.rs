//! Counter read endpoints:
//! - `search_customers`
//! - `get_counter_context`
//! - `get_sale_status` & `list_open_sales`
//! - `purchase_recovery` (`GET /api/resource/Purchase Receipt[/:name]` & `Purchase Invoice[/:name]`)

use chrono::{NaiveDate, NaiveDateTime};
use khitmee_proto::wire::{
    CustomerRowDto, PurchaseRecoveryQuery, SaleResponseItem, SaleStatusResponse,
    SearchCustomersRequest, SearchCustomersResponse, SubmitSaleResponse,
};
use khitmee_proto::{AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::{FromRow, MySqlPool, QueryBuilder};

use crate::folding::escape_like;
use crate::permissions::{
    DocTypeReadCheck, check_doctype_read, check_doctypes_read, require_logged_in,
};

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

#[derive(Debug, FromRow)]
struct DbCustomerRow {
    name: String,
    customer_name: Option<String>,
    customer_group: Option<String>,
    territory: Option<String>,
}

#[derive(Debug, FromRow, Serialize)]
struct WarehouseOptionDto {
    name: String,
    warehouse_name: Option<String>,
    company: Option<String>,
}

#[derive(Debug, FromRow, Serialize)]
struct ModeOfPaymentOptionDto {
    name: String,
    #[sqlx(rename = "type")]
    #[serde(rename = "type")]
    payment_type: Option<String>,
}

#[derive(Debug, FromRow)]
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

    let resp = fetch_customer_page(pool, req.q.as_deref(), req.start, req.page_length).await?;
    Ok(EngineOutcome::handled(resp))
}

async fn fetch_customer_page(
    pool: &MySqlPool,
    query: Option<&str>,
    start: usize,
    raw_page_length: usize,
) -> Result<SearchCustomersResponse, EngineError> {
    let page_length = if raw_page_length == 0 {
        CUSTOMER_PAGE_LENGTH
    } else {
        raw_page_length.clamp(1, 100)
    };
    let fetch_limit = (page_length + 1) as i64;
    let offset = start as i64;

    let mut qb = QueryBuilder::new(
        "SELECT name, customer_name, customer_group, territory FROM `tabCustomer` WHERE disabled = 0",
    );
    if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        let pattern = format!("%{}%", escape_like(q));
        qb.push(" AND customer_name LIKE ");
        qb.push_bind(pattern);
        qb.push(" ESCAPE '!'");
    }
    qb.push(" ORDER BY customer_name ASC LIMIT ");
    qb.push_bind(fetch_limit);
    qb.push(" OFFSET ");
    qb.push_bind(offset);

    let mut rows: Vec<DbCustomerRow> = qb.build_query_as().fetch_all(pool).await?;
    let has_more = rows.len() > page_length;
    rows.truncate(page_length);
    let next_start = start + rows.len();

    let customers = rows
        .into_iter()
        .map(|r| CustomerRowDto {
            customer_name: r.customer_name.unwrap_or_else(|| r.name.clone()),
            name: r.name,
            customer_group: r.customer_group,
            territory: r.territory,
        })
        .collect();

    Ok(SearchCustomersResponse {
        customers,
        next_start,
        has_more,
    })
}

// ---------------------------------------------------------------------------
// get_counter_context
// ---------------------------------------------------------------------------

pub async fn handle_get_counter_context(
    pool: &MySqlPool,
    auth: &AuthContext,
    config: &CounterReadConfig,
    mode: &str,
    customer_query: Option<&str>,
    customer_start: usize,
) -> EngineResult<Value> {
    require_logged_in(auth)?;

    match check_doctype_read(pool, auth, "Item").await? {
        DocTypeReadCheck::Allowed => {}
        DocTypeReadCheck::Fallback(r) => return Ok(EngineOutcome::fallback(r)),
        DocTypeReadCheck::Denied => {
            return Err(EngineError::Permission(
                "No read permission for Item".to_string(),
            ));
        }
    }

    if auth.has_user_permissions_for("Warehouse") || auth.has_user_permissions_for("Company") {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    let warehouses: Vec<WarehouseOptionDto> = sqlx::query_as(
        r#"
        SELECT name, warehouse_name, company
        FROM `tabWarehouse`
        WHERE disabled = 0 AND is_group = 0
        ORDER BY warehouse_name ASC
        LIMIT 500
        "#,
    )
    .fetch_all(pool)
    .await?;

    let defaults: Vec<DefaultValueRow> = sqlx::query_as(
        r#"
        SELECT parent, defkey, defvalue
        FROM `tabDefaultValue`
        WHERE parent IN (?, '__default') AND defkey IN ('Warehouse', 'Company')
        "#,
    )
    .bind(&auth.user)
    .fetch_all(pool)
    .await?;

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
    context.insert(
        "print_endpoint".to_string(),
        json!(config.print_endpoint),
    );
    context.insert("print_token".to_string(), json!(config.print_token));
    context.insert("shop_name".to_string(), json!(shop_name));

    // Security invariant (`search.py` line 832): Stock User cannot read Customer or Mode of Payment.
    if mode == "transfer" {
        return Ok(EngineOutcome::handled(Value::Object(context)));
    }

    match check_doctype_read(pool, auth, "Customer").await? {
        DocTypeReadCheck::Allowed => {}
        DocTypeReadCheck::Fallback(r) => return Ok(EngineOutcome::fallback(r)),
        DocTypeReadCheck::Denied => {
            return Err(EngineError::Permission(
                "No read permission for Customer".to_string(),
            ));
        }
    }
    if auth.has_user_permissions_for("Customer")
        || auth.has_user_permissions_for("Customer Group")
        || auth.has_user_permissions_for("Territory")
        || auth.has_user_permissions_for("Mode of Payment")
    {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    let customer_page =
        fetch_customer_page(pool, customer_query, customer_start, CUSTOMER_PAGE_LENGTH).await?;

    let modes_of_payment: Vec<ModeOfPaymentOptionDto> = sqlx::query_as(
        r#"
        SELECT name, `type`
        FROM `tabMode of Payment`
        WHERE enabled = 1
        ORDER BY name ASC
        LIMIT 100
        "#,
    )
    .fetch_all(pool)
    .await?;

    let mut default_price_list: Option<String> = sqlx::query_scalar(
        "SELECT value FROM `tabSingles` WHERE doctype = 'Selling Settings' AND field = 'selling_price_list' LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    .flatten()
    .filter(|s: &String| !s.trim().is_empty());

    if default_price_list.is_none() {
        default_price_list = sqlx::query_scalar(
            "SELECT name FROM `tabPrice List` WHERE selling = 1 AND enabled = 1 LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;
    }

    context.insert("cashier_user".to_string(), json!(auth.user));
    context.insert(
        "background_sales_enabled".to_string(),
        json!(config.background_sales_enabled),
    );
    context.insert(
        "default_price_list".to_string(),
        json!(default_price_list.unwrap_or_default()),
    );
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

    Ok(EngineOutcome::handled(Value::Object(context)))
}

fn pick_user_default(rows: &[DefaultValueRow], user: &str, key: &str) -> String {
    if let Some(val) = rows
        .iter()
        .find(|r| r.parent == user && r.defkey == key)
        .and_then(|r| r.defvalue.as_deref())
        .filter(|s| !s.is_empty())
    {
        return val.to_string();
    }
    rows.iter()
        .find(|r| r.parent == "__default" && r.defkey == key)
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
                if auth.has_user_permissions_for("Sales Invoice") {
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
        if auth.has_user_permissions_for("Sales Invoice") {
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
            return Err(EngineError::Validation(
                "The posted invoice is no longer submitted. Ask a supervisor to review the sale."
                    .to_string(),
            ));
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
    if auth.has_user_permissions_for(doctype)
        || auth.has_user_permissions_for("Supplier")
        || auth.has_user_permissions_for("Company")
        || auth.has_user_permissions_for("Warehouse")
    {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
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
}
