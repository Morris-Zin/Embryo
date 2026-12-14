//! Exact MariaDB row structs verified via `SHOW CREATE TABLE` against live `khitmee-perf`
//! (MariaDB 11.8.9, ERPNext 16.60.0, Frappe 16.60.2).
//!
//! All numeric financial/quantity fields use `rust_decimal::Decimal` (`DECIMAL(21,9)`,
//! `DECIMAL(18,6)`, `DECIMAL(20,6)`).

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

// ---------------------------------------------------------------------------
// Auth, Sessions & Permissions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SessionRow {
    pub user: Option<String>,
    pub sid: Option<String>,
    pub sessiondata: Option<String>,
    pub ipaddress: Option<String>,
    pub lastupdate: Option<NaiveDateTime>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct UserRow {
    pub name: String,
    pub enabled: i8,
    pub user_type: Option<String>,
    pub full_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct HasRoleRow {
    pub name: String,
    pub parent: Option<String>,
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct UserPermissionRow {
    pub name: String,
    pub user: Option<String>,
    pub allow: Option<String>,
    pub for_value: Option<String>,
    pub is_default: i8,
    pub apply_to_all_doctypes: i8,
    pub applicable_for: Option<String>,
    pub hide_descendants: i8,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct DocShareRow {
    pub name: String,
    pub user: Option<String>,
    pub share_doctype: Option<String>,
    pub share_name: Option<String>,
    pub read: i8,
    pub write: i8,
    pub share: i8,
    pub submit: i8,
    pub everyone: i8,
}

// ---------------------------------------------------------------------------
// Master Data & Pricing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ItemRow {
    pub name: String,
    pub item_code: Option<String>,
    pub item_name: Option<String>,
    pub description: Option<String>,
    pub item_group: Option<String>,
    pub brand: Option<String>,
    pub stock_uom: Option<String>,
    pub disabled: i8,
    pub has_variants: i8,
    pub is_stock_item: i8,
    pub has_serial_no: i8,
    pub has_batch_no: i8,
    pub allow_negative_stock: i8,
    pub valuation_method: Option<String>,
    pub valuation_rate: Decimal,
    pub standard_rate: Decimal,
    pub grant_commission: i8,
    pub image: Option<String>,
    pub is_sales_item: i8,
    pub enable_deferred_revenue: i8,
    pub modified: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ItemDefaultRow {
    pub parent: Option<String>,
    pub company: Option<String>,
    pub default_warehouse: Option<String>,
    pub income_account: Option<String>,
    pub expense_account: Option<String>,
    pub selling_cost_center: Option<String>,
    pub buying_cost_center: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ItemBarcodeRow {
    pub name: String,
    pub parent: Option<String>,
    pub barcode: Option<String>,
    pub barcode_type: Option<String>,
    pub uom: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ItemPriceRow {
    pub name: String,
    pub item_code: Option<String>,
    pub uom: Option<String>,
    pub packing_unit: i32,
    pub price_list: Option<String>,
    pub customer: Option<String>,
    pub supplier: Option<String>,
    pub batch_no: Option<String>,
    pub buying: i8,
    pub selling: i8,
    pub currency: Option<String>,
    pub price_list_rate: Decimal,
    pub valid_from: Option<NaiveDate>,
    pub valid_upto: Option<NaiveDate>,
    pub modified: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct UomConversionDetailRow {
    pub name: String,
    pub parent: Option<String>,
    pub uom: Option<String>,
    pub conversion_factor: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CustomerRow {
    pub name: String,
    pub customer_name: Option<String>,
    pub customer_group: Option<String>,
    pub territory: Option<String>,
    pub default_currency: Option<String>,
    pub default_price_list: Option<String>,
    pub disabled: i8,
    pub is_internal_customer: i8,
    pub tax_category: Option<String>,
    pub payment_terms: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct WarehouseRow {
    pub name: String,
    pub company: Option<String>,
    pub is_group: i8,
    pub disabled: i8,
    pub account: Option<String>,
    pub warehouse_type: Option<String>,
    pub lft: i32,
    pub rgt: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CompanyRow {
    pub name: String,
    pub abbr: Option<String>,
    pub default_currency: Option<String>,
    pub default_receivable_account: Option<String>,
    pub default_income_account: Option<String>,
    pub default_expense_account: Option<String>,
    pub default_inventory_account: Option<String>,
    pub stock_adjustment_account: Option<String>,
    pub round_off_account: Option<String>,
    pub round_off_cost_center: Option<String>,
    pub cost_center: Option<String>,
    pub enable_perpetual_inventory: i8,
    pub valuation_method: Option<String>,
    pub default_letter_head: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ModeOfPaymentRow {
    pub name: String,
    pub enabled: i8,
    #[sqlx(rename = "type")]
    pub payment_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ModeOfPaymentAccountRow {
    pub parent: Option<String>,
    pub company: Option<String>,
    pub default_account: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct FiscalYearRow {
    pub name: String,
    pub year_start_date: Option<NaiveDate>,
    pub year_end_date: Option<NaiveDate>,
    pub disabled: i8,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SeriesRow {
    pub name: String,
    pub current: i32,
}

// ---------------------------------------------------------------------------
// Transactional Ledger Tables (Sales Invoice, Stock Entry, SLE, Bin, GL, PLE)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SalesInvoiceRow {
    pub name: String,
    pub creation: Option<NaiveDateTime>,
    pub modified: Option<NaiveDateTime>,
    pub modified_by: Option<String>,
    pub owner: Option<String>,
    pub docstatus: i8,
    pub company: Option<String>,
    pub naming_series: Option<String>,
    pub customer: Option<String>,
    pub customer_name: Option<String>,
    pub customer_group: Option<String>,
    pub territory: Option<String>,
    pub posting_date: Option<NaiveDate>,
    pub posting_time: Option<NaiveTime>,
    pub set_posting_time: i8,
    pub due_date: Option<NaiveDate>,
    pub is_pos: i8,
    pub is_return: i8,
    pub update_stock: i8,
    pub set_warehouse: Option<String>,
    pub cost_center: Option<String>,
    pub currency: Option<String>,
    pub conversion_rate: Decimal,
    pub selling_price_list: Option<String>,
    pub price_list_currency: Option<String>,
    pub plc_conversion_rate: Decimal,
    pub ignore_pricing_rule: i8,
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
    pub change_amount: Decimal,
    pub base_change_amount: Decimal,
    pub outstanding_amount: Decimal,
    pub debit_to: Option<String>,
    pub party_account_currency: Option<String>,
    pub against_income_account: Option<String>,
    pub is_opening: Option<String>,
    pub status: Option<String>,
    pub in_words: Option<String>,
    pub base_in_words: Option<String>,
    pub letter_head: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SalesInvoiceItemRow {
    pub name: String,
    pub parent: Option<String>,
    pub parentfield: Option<String>,
    pub parenttype: Option<String>,
    pub idx: i32,
    pub docstatus: i8,
    pub barcode: Option<String>,
    pub item_code: Option<String>,
    pub item_name: Option<String>,
    pub description: Option<String>,
    pub item_group: Option<String>,
    pub brand: Option<String>,
    pub qty: Decimal,
    pub stock_uom: Option<String>,
    pub uom: Option<String>,
    pub conversion_factor: Decimal,
    pub stock_qty: Decimal,
    pub price_list_rate: Decimal,
    pub base_price_list_rate: Decimal,
    pub rate_with_margin: Decimal,
    pub base_rate_with_margin: Decimal,
    pub rate: Decimal,
    pub amount: Decimal,
    pub base_rate: Decimal,
    pub base_amount: Decimal,
    pub stock_uom_rate: Decimal,
    pub net_rate: Decimal,
    pub net_amount: Decimal,
    pub base_net_rate: Decimal,
    pub base_net_amount: Decimal,
    pub income_account: Option<String>,
    pub expense_account: Option<String>,
    pub warehouse: Option<String>,
    pub incoming_rate: Decimal,
    pub actual_qty: Decimal,
    pub cost_center: Option<String>,
    pub grant_commission: i8,
    pub apply_tds: i8,
    pub item_tax_rate: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SalesInvoicePaymentRow {
    pub name: String,
    pub parent: Option<String>,
    pub parentfield: Option<String>,
    pub parenttype: Option<String>,
    pub idx: i32,
    pub docstatus: i8,
    #[sqlx(rename = "default")]
    pub is_default: i8,
    pub mode_of_payment: Option<String>,
    pub amount: Decimal,
    pub base_amount: Decimal,
    pub account: Option<String>,
    #[sqlx(rename = "type")]
    pub payment_type: Option<String>,
    pub reference_no: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct StockEntryRow {
    pub name: String,
    pub creation: Option<NaiveDateTime>,
    pub modified: Option<NaiveDateTime>,
    pub modified_by: Option<String>,
    pub owner: Option<String>,
    pub docstatus: i8,
    pub company: Option<String>,
    pub naming_series: Option<String>,
    pub stock_entry_type: Option<String>,
    pub purpose: Option<String>,
    pub posting_date: Option<NaiveDate>,
    pub posting_time: Option<NaiveTime>,
    pub set_posting_time: i8,
    pub from_warehouse: Option<String>,
    pub to_warehouse: Option<String>,
    pub add_to_transit: i8,
    pub total_outgoing_value: Decimal,
    pub total_incoming_value: Decimal,
    pub total_amount: Decimal,
    pub is_opening: Option<String>,
    pub letter_head: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct StockEntryDetailRow {
    pub name: String,
    pub parent: Option<String>,
    pub parentfield: Option<String>,
    pub parenttype: Option<String>,
    pub idx: i32,
    pub docstatus: i8,
    pub barcode: Option<String>,
    pub s_warehouse: Option<String>,
    pub t_warehouse: Option<String>,
    pub item_code: Option<String>,
    pub item_name: Option<String>,
    pub description: Option<String>,
    pub item_group: Option<String>,
    pub qty: Decimal,
    pub transfer_qty: Decimal,
    pub uom: Option<String>,
    pub stock_uom: Option<String>,
    pub conversion_factor: Decimal,
    pub basic_rate: Decimal,
    pub valuation_rate: Decimal,
    pub basic_amount: Decimal,
    pub amount: Decimal,
    pub expense_account: Option<String>,
    pub cost_center: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct StockLedgerEntryRow {
    pub name: String,
    pub creation: Option<NaiveDateTime>,
    pub modified: Option<NaiveDateTime>,
    pub modified_by: Option<String>,
    pub owner: Option<String>,
    pub docstatus: i8,
    pub item_code: Option<String>,
    pub warehouse: Option<String>,
    pub posting_date: Option<NaiveDate>,
    pub posting_time: Option<NaiveTime>,
    pub posting_datetime: Option<NaiveDateTime>,
    pub is_adjustment_entry: i8,
    pub voucher_type: Option<String>,
    pub voucher_no: Option<String>,
    pub voucher_detail_no: Option<String>,
    pub actual_qty: Decimal,
    pub qty_after_transaction: Decimal,
    pub incoming_rate: Decimal,
    pub outgoing_rate: Decimal,
    pub valuation_rate: Decimal,
    pub stock_value: Decimal,
    pub stock_value_difference: Decimal,
    pub stock_queue: Option<String>,
    pub company: Option<String>,
    pub stock_uom: Option<String>,
    pub fiscal_year: Option<String>,
    pub has_batch_no: i8,
    pub has_serial_no: i8,
    pub is_cancelled: i8,
    pub to_rename: i8,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct BinRow {
    pub name: String,
    pub item_code: Option<String>,
    pub warehouse: Option<String>,
    pub actual_qty: Decimal,
    pub planned_qty: Decimal,
    pub indented_qty: Decimal,
    pub ordered_qty: Decimal,
    pub reserved_qty: Decimal,
    pub reserved_qty_for_production: Decimal,
    pub reserved_qty_for_sub_contract: Decimal,
    pub reserved_qty_for_production_plan: Decimal,
    pub projected_qty: Decimal,
    pub reserved_stock: Decimal,
    pub stock_uom: Option<String>,
    pub company: Option<String>,
    pub valuation_rate: Decimal,
    pub stock_value: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct GlEntryRow {
    pub name: String,
    pub creation: Option<NaiveDateTime>,
    pub modified: Option<NaiveDateTime>,
    pub modified_by: Option<String>,
    pub owner: Option<String>,
    pub docstatus: i8,
    pub posting_date: Option<NaiveDate>,
    pub transaction_date: Option<NaiveDate>,
    pub fiscal_year: Option<String>,
    pub due_date: Option<NaiveDate>,
    pub account: Option<String>,
    pub account_currency: Option<String>,
    pub against: Option<String>,
    pub party_type: Option<String>,
    pub party: Option<String>,
    pub voucher_type: Option<String>,
    pub voucher_no: Option<String>,
    pub voucher_subtype: Option<String>,
    pub transaction_currency: Option<String>,
    pub against_voucher_type: Option<String>,
    pub against_voucher: Option<String>,
    pub voucher_detail_no: Option<String>,
    pub transaction_exchange_rate: Decimal,
    pub reporting_currency_exchange_rate: Decimal,
    pub debit_in_account_currency: Decimal,
    pub debit: Decimal,
    pub debit_in_transaction_currency: Decimal,
    pub debit_in_reporting_currency: Decimal,
    pub credit_in_account_currency: Decimal,
    pub credit: Decimal,
    pub credit_in_transaction_currency: Decimal,
    pub credit_in_reporting_currency: Decimal,
    pub cost_center: Option<String>,
    pub company: Option<String>,
    pub is_opening: Option<String>,
    pub is_advance: Option<String>,
    pub to_rename: i8,
    pub is_cancelled: i8,
    pub remarks: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct PaymentLedgerEntryRow {
    pub name: String,
    pub creation: Option<NaiveDateTime>,
    pub modified: Option<NaiveDateTime>,
    pub modified_by: Option<String>,
    pub owner: Option<String>,
    pub docstatus: i8,
    pub posting_date: Option<NaiveDate>,
    pub company: Option<String>,
    pub account_type: Option<String>,
    pub account: Option<String>,
    pub party_type: Option<String>,
    pub party: Option<String>,
    pub due_date: Option<NaiveDate>,
    pub voucher_detail_no: Option<String>,
    pub cost_center: Option<String>,
    pub voucher_type: Option<String>,
    pub voucher_no: Option<String>,
    pub against_voucher_type: Option<String>,
    pub against_voucher_no: Option<String>,
    pub amount: Decimal,
    pub account_currency: Option<String>,
    pub amount_in_account_currency: Decimal,
    pub delinked: i8,
    pub remarks: Option<String>,
}

// ---------------------------------------------------------------------------
// khitmee_ops Custom Tables
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct IdempotencyLogRow {
    pub name: String,
    pub idempotency_key: Option<String>,
    pub request_fingerprint: Option<String>,
    pub reference_doctype: Option<String>,
    pub reference_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CatalogTombstoneRow {
    pub item_code: String,
    pub modified: NaiveDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct DailyProfitByShopRow {
    pub name: String,
    pub company: Option<String>,
    pub posting_date: Option<NaiveDate>,
    pub warehouse: Option<String>,
    pub normal_has_rows: i8,
    pub normal_qty: Decimal,
    pub normal_base_amount: Decimal,
    pub normal_buying_amount: Decimal,
    pub normal_abs_qty_sum: Decimal,
    pub normal_abs_base_sum: Decimal,
    pub normal_abs_buying_sum: Decimal,
    pub normal_first_seen_key: Option<String>,
    pub unlinked_return_has_rows: i8,
    pub unlinked_return_qty: Decimal,
    pub unlinked_return_base_amount: Decimal,
    pub unlinked_return_buying_amount: Decimal,
    pub unlinked_return_abs_qty_sum: Decimal,
    pub unlinked_return_abs_base_sum: Decimal,
    pub unlinked_return_abs_buying_sum: Decimal,
    pub unlinked_return_first_seen_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ProfitDayStateRow {
    pub name: String,
    pub company: Option<String>,
    pub posting_date: Option<NaiveDate>,
    pub dirty_generation: Option<i64>,
    pub built_generation: Option<i64>,
    pub status: String,
    pub claim_token: Option<String>,
    pub claim_expires_at: Option<NaiveDateTime>,
    pub repost_watermark: Option<NaiveDateTime>,
    pub repost_completed_count: i32,
    pub repost_set_digest: u64,
    pub calc_version: i32,
    pub currency_precision: i32,
    pub float_precision: i32,
    pub rounding_method: Option<String>,
    pub is_additive_safe: i8,
    pub last_error: Option<String>,
    pub rebuilt_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ProfitDirtyRangeRow {
    pub name: String,
    pub company: Option<String>,
    pub from_date: Option<NaiveDate>,
    pub cursor_date: Option<NaiveDate>,
    pub processed: i8,
    pub source_doctype: Option<String>,
    pub source_docname: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ProfitReplayCandidateRow {
    pub name: String,
    pub company: Option<String>,
    pub posting_date: Option<NaiveDate>,
    pub sales_invoice: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ProfitExportLogRow {
    pub name: String,
    pub requested_by: Option<String>,
    pub filters_json: Option<String>,
    pub filters_hash: Option<String>,
    pub source: Option<String>,
    pub status: Option<String>,
    pub active_dedupe_key: Option<String>,
    pub export_uuid: Option<String>,
    pub permission_fingerprint: Option<String>,
    pub artifact_published: i8,
    pub exported_invoice_sha256: Option<String>,
    pub row_count: i32,
    pub expires_at: Option<NaiveDateTime>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct SalePostingRequestRow {
    pub name: String,
    pub idempotency_key: Option<String>,
    pub request_fingerprint: Option<String>,
    pub payload_fingerprint: Option<String>,
    pub client_voucher_id: Option<String>,
    pub cashier: Option<String>,
    pub site: Option<String>,
    pub status: Option<String>,
    pub acceptance_sequence: Option<String>,
    pub accepted_at: Option<NaiveDateTime>,
    pub business_date: Option<NaiveDate>,
    pub payload: Option<String>,
    pub attempts: i32,
    pub claim_token: Option<String>,
    pub claim_until: Option<NaiveDateTime>,
    pub next_attempt_at: Option<NaiveDateTime>,
    pub invoice: Option<String>,
    pub error_code: Option<String>,
    pub corrects_request: Option<String>,
    pub audit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct InvoiceSeriesReservationRow {
    pub invoice_name: String,
    pub prefix: String,
    pub serial_number: i64,
    pub reserved_at: NaiveDateTime,
    pub reserved_by: String,
    pub request_key: String,
}
