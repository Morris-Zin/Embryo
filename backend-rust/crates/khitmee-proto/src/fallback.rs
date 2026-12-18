use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Exhaustive fail-closed reasons why `khitmee-edge` declines a fast-path attempt
/// (after rolling back any open transaction with ZERO committed writes) and
/// transparently proxies the original HTTP request to the unmodified ERPNext Oracle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackReason {
    UnsupportedEndpoint,
    UnauthenticatedOrSessionMiss,
    RestrictedUserPermissions,
    CustomDocTypeHooks,
    TrackedStockItem,
    NonStockItem,
    ProductBundle,
    PricingRulesActive,
    TaxesOrDiscountsPresent,
    MultiCurrency,
    ReturnOrDebitNote,
    NegativeStockOrZeroBalance,
    FutureSlePresent,
    ActiveStockReconciliationAdjustment,
    StockReservationActive,
    MissingBinOrMasterData,
    PeriodOrStockFrozen,
    UnsupportedValuationMethod,
    UnsupportedTransferMode,
    TransferAdjustmentAccountOrder,
    BackgroundQueueEnabled,
    IdempotencyConflictOrInFlight,
    SetBReplayRequired,
    MissingOrDirtyProfitDays,
    BlockingRepostActive,
    PrecisionEnvelopeExceeded,
    ExportBudgetOrRestrictedScope,
    StockCoordinationBusy,
    UnknownEdgeCase(String),
}

impl FallbackReason {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedEndpoint => "unsupported_endpoint",
            Self::UnauthenticatedOrSessionMiss => "unauthenticated_or_session_miss",
            Self::RestrictedUserPermissions => "restricted_user_permissions",
            Self::CustomDocTypeHooks => "custom_doctype_hooks",
            Self::TrackedStockItem => "tracked_stock_item",
            Self::NonStockItem => "non_stock_item",
            Self::ProductBundle => "product_bundle",
            Self::PricingRulesActive => "pricing_rules_active",
            Self::TaxesOrDiscountsPresent => "taxes_or_discounts_present",
            Self::MultiCurrency => "multi_currency",
            Self::ReturnOrDebitNote => "return_or_debit_note",
            Self::NegativeStockOrZeroBalance => "negative_stock_or_zero_balance",
            Self::FutureSlePresent => "future_sle_present",
            Self::ActiveStockReconciliationAdjustment => "active_stock_reconciliation_adjustment",
            Self::StockReservationActive => "stock_reservation_active",
            Self::MissingBinOrMasterData => "missing_bin_or_master_data",
            Self::PeriodOrStockFrozen => "period_or_stock_frozen",
            Self::UnsupportedValuationMethod => "unsupported_valuation_method",
            Self::UnsupportedTransferMode => "unsupported_transfer_mode",
            Self::TransferAdjustmentAccountOrder => "transfer_adjustment_account_order",
            Self::BackgroundQueueEnabled => "background_queue_enabled",
            Self::IdempotencyConflictOrInFlight => "idempotency_conflict_or_in_flight",
            Self::SetBReplayRequired => "set_b_replay_required",
            Self::MissingOrDirtyProfitDays => "missing_or_dirty_profit_days",
            Self::BlockingRepostActive => "blocking_repost_active",
            Self::PrecisionEnvelopeExceeded => "precision_envelope_exceeded",
            Self::ExportBudgetOrRestrictedScope => "export_budget_or_restricted_scope",
            Self::StockCoordinationBusy => "stock_coordination_busy",
            Self::UnknownEdgeCase(_) => "unknown_edge_case",
        }
    }
}

/// Outcome of a fast-path engine call: either handled completely with exact
/// ERPNext parity, or safely delegated to the unmodified ERPNext Oracle.
#[derive(Debug, Clone)]
pub enum EngineOutcome<T> {
    Handled(T),
    Fallback(FallbackReason),
}

impl<T> EngineOutcome<T> {
    pub fn handled(value: T) -> Self {
        Self::Handled(value)
    }

    pub fn fallback(reason: FallbackReason) -> Self {
        Self::Fallback(reason)
    }
}

/// Authoritative application/protocol errors mapped to exact Frappe HTTP responses.
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("Permission error: {0}")]
    Permission(String),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("Conflict: {code}: {message}")]
    Conflict { code: String, message: String },

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Gone: {0}")]
    Gone(String),

    #[error("Rate limited ({retry_after_seconds}s): {message}")]
    RateLimited {
        code: String,
        message: String,
        retry_after_seconds: u64,
    },

    #[error("Database deadlock/restart required: {0}")]
    Deadlock(String),

    #[error("Database error: {0}")]
    Db(#[from] sqlx::Error),

    #[error("Internal error: {0}")]
    Internal(String),
}

pub type EngineResult<T> = Result<EngineOutcome<T>, EngineError>;
