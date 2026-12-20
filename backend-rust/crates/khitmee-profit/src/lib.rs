//! `khitmee-profit`: Fast Gross Profit clean-day summary reader, paginated `Invoice` detail
//! fast path, streaming full-year CSV export engine, and Tokio background scheduler.
//!
//! Strictly obeys ADR-0001:
//! - Clean Set A past days read directly from `tabDaily Profit by Shop` via exact `rust_decimal`
//!   arithmetic with full repost/dirty-range/replay/precision-envelope certification.
//! - Any dirty/missing day, Set B replay candidate, blocking repost, precision breach, or
//!   restricted user permission fails closed via `EngineOutcome::Fallback(...)` to ERPNext Oracle.

pub mod authz;
pub mod export;
pub mod fallback_budget;
pub mod financial_statements;
pub mod invoice_detail;
mod python_json;
pub mod report_spool;
pub mod rounding;
pub mod scheduler;
pub mod segment_store;
pub mod sql_batch;
pub mod stock_balance;
pub mod stock_snapshot;
pub mod summary;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, ProfitEngine,
    wire::{
        EnqueueExportRequest, EnqueueExportResponse, ExportDownloadMeta, QueryReportRequest,
        QueryReportResponse, QueryReportSpool,
    },
};
use sqlx::{MySqlPool, Row};
use tokio::sync::Mutex;

use crate::scheduler::SchedulerState;
use crate::summary::{get_filter_str, normalize_filter_map};

/// Runtime configuration for `DirectProfitEngine` (paths & Oracle URL for scheduler hooks).
#[derive(Debug, Clone)]
pub struct ProfitConfig {
    pub sites_dir: String,
    pub site_name: String,
    pub oracle_url: String,
    /// Optional `Authorization` header (e.g. `token <key>:<secret>`) for authenticated Oracle hooks.
    pub oracle_auth_header: Option<String>,
    /// Optional explicit whitelisted/internal hook URL for draining queued `Repost Item Valuation`.
    pub repost_hook_url: Option<String>,
    /// Optional explicit whitelisted/internal hook URL for draining pending background sales.
    pub sale_posting_hook_url: Option<String>,
    pub export_dir_override: Option<PathBuf>,
    pub segment_dir_override: Option<PathBuf>,
    pub stock_snapshot_dir_override: Option<PathBuf>,
}

impl Default for ProfitConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

impl ProfitConfig {
    pub fn from_env() -> Self {
        let sites_dir = std::env::var("KHITMEE_SITES_DIR")
            .unwrap_or_else(|_| "/home/frappe/frappe-bench/sites".to_string());
        let site_name = std::env::var("KHITMEE_SITE_NAME")
            .or_else(|_| std::env::var("FRAPPE_SITE_NAME_HEADER"))
            .unwrap_or_else(|_| "bench-loadtest.localhost".to_string());
        let oracle_url = std::env::var("KHITMEE_ORACLE_URL")
            .unwrap_or_else(|_| "http://backend:8000".to_string());
        let oracle_auth_header = std::env::var("KHITMEE_ORACLE_AUTH")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let repost_hook_url = std::env::var("KHITMEE_REPOST_HOOK_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let sale_posting_hook_url = std::env::var("KHITMEE_SALE_POSTING_HOOK_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let export_dir_override = std::env::var("KHITMEE_PROFIT_EXPORT_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let segment_dir_override = std::env::var("KHITMEE_PROFIT_SEGMENT_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let stock_snapshot_dir_override = std::env::var("KHITMEE_STOCK_SNAPSHOT_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        Self {
            sites_dir,
            site_name,
            oracle_url,
            oracle_auth_header,
            repost_hook_url,
            sale_posting_hook_url,
            export_dir_override,
            segment_dir_override,
            stock_snapshot_dir_override,
        }
    }
}

pub fn is_native_profit_report(report_name: &str) -> bool {
    matches!(
        report_name,
        authz::PROFIT_REPORT_NAME | authz::STOCK_GROSS_PROFIT_REPORT_NAME
    )
}

pub fn desk_gross_profit_filter_map(
    filter_map: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut normalized = filter_map.clone();
    for key in ["invoice_page", "customer", "brand"] {
        normalized.remove(key);
    }
    normalized
}

pub fn desk_gross_profit_shape_supported(
    _filter_map: &serde_json::Map<String, serde_json::Value>,
    group_by: &str,
) -> bool {
    matches!(group_by, "Warehouse" | "Invoice")
}

pub(crate) fn profit_report_meta_row_allows_native(
    disabled: i64,
    prepared_report: i64,
    snapshot_report: i64,
    custom_json: Option<&str>,
    ignore_prepared_report: bool,
) -> bool {
    disabled == 0
        && snapshot_report == 0
        && !(prepared_report != 0 && !ignore_prepared_report)
        && !custom_json.is_some_and(|s| !s.trim().is_empty())
}

async fn profit_report_meta_allows_native(
    pool: &MySqlPool,
    report_name: &str,
    ignore_prepared_report: bool,
) -> Result<bool, EngineError> {
    let row = sqlx::query(
        "SELECT `disabled`, `prepared_report`, `snapshot_report`, `json` \
         FROM `tabReport` WHERE `name` = ? LIMIT 1",
    )
    .bind(report_name)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let disabled = sql_batch::row_i64(&row, "disabled");
    let prepared_report = sql_batch::row_i64(&row, "prepared_report");
    let snapshot_report = sql_batch::row_i64(&row, "snapshot_report");
    let custom_json = row
        .try_get::<Option<String>, _>("json")
        .ok()
        .flatten();
    Ok(profit_report_meta_row_allows_native(
        disabled,
        prepared_report,
        snapshot_report,
        custom_json.as_deref(),
        ignore_prepared_report,
    ))
}

/// Production `ProfitEngine` backed directly by MariaDB + Tokio streaming export & scheduler.
#[derive(Clone)]
pub struct DirectProfitEngine {
    pub pool: MySqlPool,
    pub config: ProfitConfig,
    http_client: reqwest::Client,
    scheduler_state: Arc<Mutex<SchedulerState>>,
}

impl DirectProfitEngine {
    pub fn new(pool: MySqlPool) -> Self {
        Self::with_config(pool, ProfitConfig::from_env())
    }

    pub fn with_config(pool: MySqlPool, config: ProfitConfig) -> Self {
        Self {
            pool,
            config,
            http_client: reqwest::Client::new(),
            scheduler_state: Arc::new(Mutex::new(SchedulerState::default())),
        }
    }

    /// Spawn the standalone 60-second Tokio scheduler loop replacing the Python `scheduler` container.
    pub fn spawn_scheduler(&self) -> tokio::task::JoinHandle<()> {
        scheduler::spawn_scheduler_loop(
            self.pool.clone(),
            self.config.clone(),
            self.http_client.clone(),
            Arc::clone(&self.scheduler_state),
        )
    }
}

#[async_trait]
impl ProfitEngine for DirectProfitEngine {
    async fn run_query_report(
        &self,
        auth: &AuthContext,
        req: &QueryReportRequest,
    ) -> EngineResult<QueryReportResponse> {
        if req.report_name == stock_balance::STOCK_BALANCE_REPORT_NAME {
            return stock_balance::run_stock_balance_report(&self.pool, &self.config, auth, req).await;
        }
        if financial_statements::is_financial_statement_report(&req.report_name) {
            return financial_statements::run_financial_statement_report(&self.pool, auth, req).await;
        }
        if !is_native_profit_report(&req.report_name) {
            return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
        }
        if !profit_report_meta_allows_native(&self.pool, &req.report_name, req.ignore_prepared_report).await? {
            return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
        }

        let filter_map = normalize_filter_map(&req.filters)?;
        let filter_map = if req.report_name == authz::STOCK_GROSS_PROFIT_REPORT_NAME {
            desk_gross_profit_filter_map(&filter_map)
        } else {
            filter_map
        };
        let group_by = get_filter_str(&filter_map, "group_by").unwrap_or_default();
        if req.report_name == authz::STOCK_GROSS_PROFIT_REPORT_NAME
            && !desk_gross_profit_shape_supported(&filter_map, &group_by)
        {
            return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
        }

        match group_by.as_str() {
            "Warehouse" | "Monthly" => {
                summary::run_summary_report(&self.pool, auth, req, &filter_map).await
            }
            "Invoice" => {
                if invoice_detail::parse_invoice_page(filter_map.get("invoice_page"))?.is_none() {
                    invoice_detail::run_invoice_detail_full(&self.pool, auth, req, &filter_map)
                        .await
                } else {
                    invoice_detail::run_invoice_detail_page(&self.pool, auth, req, &filter_map)
                        .await
                }
            }
            _ => Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint)),
        }
    }

    async fn run_query_report_spooled(
        &self,
        auth: &AuthContext,
        req: &QueryReportRequest,
    ) -> EngineResult<Option<QueryReportSpool>> {
        if req.report_name == stock_balance::STOCK_BALANCE_REPORT_NAME {
            return stock_balance::run_stock_balance_report_spooled(&self.pool, &self.config, auth, req)
                .await
                .map(|outcome| match outcome {
                    EngineOutcome::Handled(spool) => EngineOutcome::handled(Some(spool)),
                    EngineOutcome::Fallback(reason) => EngineOutcome::fallback(reason),
                });
        }
        if !is_native_profit_report(&req.report_name) {
            return Ok(EngineOutcome::handled(None));
        }
        if !profit_report_meta_allows_native(&self.pool, &req.report_name, req.ignore_prepared_report).await? {
            return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
        }
        let filter_map = normalize_filter_map(&req.filters)?;
        let filter_map = if req.report_name == authz::STOCK_GROSS_PROFIT_REPORT_NAME {
            desk_gross_profit_filter_map(&filter_map)
        } else {
            filter_map
        };
        let group_by = get_filter_str(&filter_map, "group_by").unwrap_or_default();
        if group_by != "Invoice" {
            return Ok(EngineOutcome::handled(None));
        }
        if req.report_name == authz::STOCK_GROSS_PROFIT_REPORT_NAME
            && !desk_gross_profit_shape_supported(&filter_map, &group_by)
        {
            return Ok(EngineOutcome::handled(None));
        }
        if invoice_detail::parse_invoice_page(filter_map.get("invoice_page"))?.is_some() {
            return Ok(EngineOutcome::handled(None));
        }
        invoice_detail::run_invoice_detail_full_spooled(
            &self.pool,
            auth,
            &req.report_name,
            &filter_map,
        )
            .await
            .map(|outcome| match outcome {
                EngineOutcome::Handled(spool) => EngineOutcome::handled(Some(spool)),
                EngineOutcome::Fallback(reason) => EngineOutcome::fallback(reason),
            })
    }

    async fn enqueue_export(
        &self,
        auth: &AuthContext,
        req: &EnqueueExportRequest,
    ) -> EngineResult<EnqueueExportResponse> {
        export::enqueue_export(&self.pool, &self.config, auth, req).await
    }

    async fn prepare_export_download(
        &self,
        auth: &AuthContext,
        export_log_name: &str,
    ) -> EngineResult<ExportDownloadMeta> {
        export::prepare_export_download(&self.pool, &self.config, auth, export_log_name).await
    }

    async fn tick_dirty_rebuilder(&self) -> Result<u64, EngineError> {
        let report = scheduler::run_scheduler_tick(
            &self.pool,
            &self.config,
            &self.http_client,
            &self.scheduler_state,
        )
        .await?;
        Ok(report.total_work_units())
    }
}

#[cfg(test)]
mod tests {
    use super::profit_report_meta_row_allows_native;

    #[test]
    fn profit_report_meta_gate_respects_disabled_prepared_snapshot_and_custom_json() {
        assert!(profit_report_meta_row_allows_native(0, 0, 0, None, false));
        assert!(profit_report_meta_row_allows_native(0, 0, 0, Some("  "), false));
        assert!(!profit_report_meta_row_allows_native(1, 0, 0, None, true));
        assert!(!profit_report_meta_row_allows_native(0, 1, 0, None, false));
        assert!(profit_report_meta_row_allows_native(0, 1, 0, None, true));
        assert!(!profit_report_meta_row_allows_native(0, 0, 1, None, true));
        assert!(!profit_report_meta_row_allows_native(0, 0, 0, Some("{\"columns\":[]}"), true));
    }
}
