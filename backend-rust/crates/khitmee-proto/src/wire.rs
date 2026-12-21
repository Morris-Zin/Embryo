//! Exact HTTP wire DTOs matching `apps/khitmee_ops/khitmee_ops/api/*`,
//! `desktop-frontend/contracts/api-contracts.json`, and `perf-suite/k6/`.

use crate::types::{PrinterType, TransferMode};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Counter Writes: submit_sale & submit_transfer & status
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoucherItemInput {
    pub item_code: String,
    pub qty: Decimal,
    #[serde(default)]
    pub uom: Option<String>,
    #[serde(default)]
    pub rate: Option<Decimal>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitSaleRequest {
    pub client_voucher_id: String,
    pub warehouse: String,
    pub customer: String,
    pub price_list: String,
    pub items: Vec<VoucherItemInput>,
    #[serde(default)]
    pub payment_mode: Option<String>,
    #[serde(default)]
    pub printer_type: PrinterType,
    #[serde(default)]
    pub override_rate: bool,
    #[serde(default)]
    pub displayed_terms: Option<Value>,
    #[serde(default)]
    pub corrects_client_voucher_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptLine {
    pub name: String,
    pub qty: f64,
    pub rate: f64,
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReceiptPayload {
    pub printer_type: String,
    pub voucher_no: String,
    pub title: String,
    pub shop_name: String,
    pub date: String,
    pub party: String,
    pub lines: Vec<ReceiptLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    pub footer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaleResponseItem {
    pub item_code: String,
    pub item_name: String,
    pub qty: f64,
    pub uom: String,
    pub rate: f64,
    pub amount: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitSaleResponse {
    pub voucher_no: String,
    pub doctype: String,
    pub posting_date: String,
    pub warehouse: String,
    pub party: String,
    pub items: Vec<SaleResponseItem>,
    pub grand_total: f64,
    pub receipt_payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitTransferRequest {
    pub client_voucher_id: String,
    pub source_warehouse: String,
    pub target_warehouse: String,
    pub transfer_mode: TransferMode,
    #[serde(default)]
    pub outgoing_stock_entry: Option<String>,
    pub items: Vec<VoucherItemInput>,
    #[serde(default)]
    pub printer_type: PrinterType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferResponseItem {
    pub item_code: String,
    pub item_name: String,
    pub qty: f64,
    pub uom: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitTransferResponse {
    pub voucher_no: String,
    pub doctype: String,
    pub posting_date: String,
    pub source_warehouse: String,
    pub target_warehouse: String,
    pub items: Vec<TransferResponseItem>,
    pub total_qty: f64,
    pub receipt_payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaleStatusResponse {
    pub client_voucher_id: String,
    pub request_id: Option<String>,
    pub status: String,
    pub accepted_at: Option<String>,
    pub pending_age_seconds: Option<i64>,
    pub attempts: i32,
    pub status_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voucher_no: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<SubmitSaleResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

// ---------------------------------------------------------------------------
// Counter Reads: search_items, sync_catalog, search_customers, recovery
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchItemsRequest {
    #[serde(default)]
    pub q: String,
    pub warehouse: String,
    #[serde(default)]
    pub price_list: Option<String>,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
    #[serde(default)]
    pub customer: Option<String>,
    #[serde(default)]
    pub uom: Option<String>,
    #[serde(default = "default_true")]
    pub include_rates: bool,
}

fn default_search_limit() -> usize {
    15
}

fn default_true() -> bool {
    true
}

/// Strictly public selling item fields — never exposes valuation, cost, or supplier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicItemRow {
    pub item_code: String,
    pub item_name: String,
    pub stock_uom: String,
    pub barcode: String,
    pub rate: f64,
    pub actual_qty: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchItemsResponse {
    pub items: Vec<PublicItemRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncCatalogRequest {
    pub warehouse: String,
    pub price_list: String,
    #[serde(default)]
    pub state: Option<Value>,
    #[serde(default)]
    pub customer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CatalogSyncItem {
    Active {
        item_code: String,
        item_name: String,
        stock_uom: String,
        barcode: String,
        rate: f64,
        actual_qty: f64,
        item_group: String,
        brand: String,
        barcode_text: String,
        #[serde(default)]
        barcodes: Vec<String>,
        modified: String,
    },
    Tombstone {
        item_code: String,
        deleted: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncCatalogResponse {
    pub schema_version: u32,
    pub reset: bool,
    pub sync_token: String,
    pub server_time: String,
    pub stale_after_seconds: u32,
    pub complete: bool,
    pub items: Vec<CatalogSyncItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchCustomersRequest {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub start: usize,
    #[serde(default = "default_customer_page_len")]
    pub page_length: usize,
}

fn default_customer_page_len() -> usize {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomerRowDto {
    pub name: String,
    pub customer_name: String,
    pub customer_group: Option<String>,
    pub territory: Option<String>,
    pub default_currency: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchCustomersResponse {
    pub customers: Vec<CustomerRowDto>,
    pub next_start: usize,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PurchaseRecoveryQuery {
    pub doctype: String,
    pub name: Option<String>,
    pub filters: Option<Value>,
    pub fields: Option<Vec<String>>,
    pub limit_page_length: Option<usize>,
}

// ---------------------------------------------------------------------------
// Manager Reports & Full-Year CSV Export
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryReportRequest {
    pub report_name: String,
    #[serde(default)]
    pub filters: Value,
    #[serde(default)]
    pub ignore_prepared_report: bool,
    #[serde(default)]
    pub are_default_filters: bool,
    #[serde(default)]
    pub js_filters: Option<Value>,
}

fn default_skip_total_row() -> Value {
    Value::from(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryReportResponse {
    pub result: Vec<Value>,
    pub columns: Vec<Value>,
    pub message: Option<Value>,
    pub chart: Option<Value>,
    pub report_summary: Option<Value>,
    #[serde(default = "default_skip_total_row")]
    pub skip_total_row: Value,
    pub status: Option<Value>,
    #[serde(default)]
    pub execution_time: f64,
    #[serde(default, serialize_with = "serialize_add_total_row")]
    pub add_total_row: i32,
}

#[derive(Debug, Clone)]
pub struct QueryReportSpool {
    pub file_path: String,
}

fn serialize_add_total_row<S: serde::Serializer>(
    value: &i32,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if *value == 0 {
        serializer.serialize_i32(0)
    } else {
        serializer.serialize_bool(true)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueExportRequest {
    pub filters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueExportResponse {
    pub export_log_name: String,
    pub status: String,
    pub deduplicated: bool,
    pub expires_at: String,
    pub artifact_published: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportDownloadMeta {
    pub file_path: String,
    pub filename: String,
    pub content_type: String,
}

/// Captured pre-rollback transaction state returned by `/internal/parity/{submit_sale,submit_transfer}`
/// for zero-persisted-write column-level differential comparison against the ERPNext Oracle (#25).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParityVoucherSnapshot {
    pub response: Value,
    pub status_code: u16,
    pub handled_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub tables: Value,
}
