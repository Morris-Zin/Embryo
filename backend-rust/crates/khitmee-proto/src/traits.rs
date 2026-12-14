//! Async trait boundaries separating the 3 parallel domain crates (`khitmee-core`,
//! `khitmee-read`, `khitmee-profit`) from the HTTP edge gateway (`khitmee-edge`).

use async_trait::async_trait;
use serde_json::Value;

use crate::auth::AuthContext;
use crate::fallback::{EngineOutcome, EngineResult, FallbackReason};
use crate::wire::{
    EnqueueExportRequest, EnqueueExportResponse, ExportDownloadMeta, ParityVoucherSnapshot,
    PurchaseRecoveryQuery, QueryReportRequest, QueryReportResponse, QueryReportSpool,
    SaleStatusResponse,
    SearchCustomersRequest, SearchCustomersResponse, SearchItemsRequest, SearchItemsResponse,
    SubmitSaleRequest, SubmitSaleResponse, SubmitTransferRequest, SubmitTransferResponse,
    SyncCatalogRequest, SyncCatalogResponse,
};

/// `khitmee-core`: Direct-MariaDB transactional counter write & ledger posting engine.
///
/// Every method MUST:
/// - execute inside ONE atomic MariaDB `REPEATABLE READ` transaction;
/// - verify strict Clean Set A preconditions before any write;
/// - roll back completely (0 writes) and return `EngineOutcome::Fallback(reason)` on ANY
///   edge case outside the certified Set A envelope;
/// - produce byte/penny-identical rows to the unmodified ERPNext Oracle.
#[async_trait]
pub trait LedgerEngine: Send + Sync {
    async fn submit_sale(
        &self,
        auth: &AuthContext,
        req: &SubmitSaleRequest,
    ) -> EngineResult<SubmitSaleResponse>;

    async fn submit_transfer(
        &self,
        auth: &AuthContext,
        req: &SubmitTransferRequest,
    ) -> EngineResult<SubmitTransferResponse>;

    async fn get_sale_status(
        &self,
        auth: &AuthContext,
        client_voucher_id: &str,
    ) -> EngineResult<SaleStatusResponse>;

    async fn list_open_sales(
        &self,
        auth: &AuthContext,
    ) -> EngineResult<Vec<SaleStatusResponse>>;

    /// Execute `submit_sale` inside an atomic transaction, capture all affected table rows
    /// for column-level Oracle diffing (#25), and `ROLLBACK` before returning (zero persisted writes).
    async fn submit_sale_parity_rollback(
        &self,
        _auth: &AuthContext,
        _req: &SubmitSaleRequest,
    ) -> EngineResult<ParityVoucherSnapshot> {
        Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint))
    }

    /// Execute `submit_transfer` inside an atomic transaction, capture all affected table rows
    /// for column-level Oracle diffing (#25), and `ROLLBACK` before returning (zero persisted writes).
    async fn submit_transfer_parity_rollback(
        &self,
        _auth: &AuthContext,
        _req: &SubmitTransferRequest,
    ) -> EngineResult<ParityVoucherSnapshot> {
        Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint))
    }
}

/// `khitmee-read`: Low-latency catalog search, incremental sync, and recovery read engine.
///
/// Never returns stale stock quantities or prices (always live MariaDB `tabBin`/`tabItem Price`);
/// strictly honors `AuthContext` permission checks and public selling field allowlist.
#[async_trait]
pub trait ReadEngine: Send + Sync {
    async fn search_items(
        &self,
        auth: &AuthContext,
        req: &SearchItemsRequest,
    ) -> EngineResult<SearchItemsResponse>;

    async fn sync_catalog(
        &self,
        auth: &AuthContext,
        req: &SyncCatalogRequest,
    ) -> EngineResult<SyncCatalogResponse>;

    async fn search_customers(
        &self,
        auth: &AuthContext,
        req: &SearchCustomersRequest,
    ) -> EngineResult<SearchCustomersResponse>;

    async fn get_counter_context(&self, auth: &AuthContext) -> EngineResult<Value>;

    async fn purchase_recovery(
        &self,
        auth: &AuthContext,
        query: &PurchaseRecoveryQuery,
    ) -> EngineResult<Value>;

    /// Force local in-memory catalog cache refresh after an Item mutation or version bump.
    async fn invalidate_catalog(&self);
}

/// `khitmee-profit`: Fast Gross Profit summary, paginated detail, streaming CSV export,
/// and lightweight dirty-day scheduler engine.
///
/// Strictly preserves ADR-0001: Clean Set A past days from `tabDaily Profit by Shop` +
/// Set B whole-invoice Oracle replay (or fallback to `backend` Oracle).
#[async_trait]
pub trait ProfitEngine: Send + Sync {
    async fn run_query_report(
        &self,
        auth: &AuthContext,
        req: &QueryReportRequest,
    ) -> EngineResult<QueryReportResponse>;

    async fn run_query_report_spooled(
        &self,
        _auth: &AuthContext,
        _req: &QueryReportRequest,
    ) -> EngineResult<Option<QueryReportSpool>> {
        Ok(EngineOutcome::handled(None))
    }

    async fn enqueue_export(
        &self,
        auth: &AuthContext,
        req: &EnqueueExportRequest,
    ) -> EngineResult<EnqueueExportResponse>;

    async fn prepare_export_download(
        &self,
        auth: &AuthContext,
        export_log_name: &str,
    ) -> EngineResult<ExportDownloadMeta>;

    /// Periodic background tick (replaces Python scheduler for dirty-range maintenance).
    async fn tick_dirty_rebuilder(&self) -> Result<u64, crate::fallback::EngineError>;
}
