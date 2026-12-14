//! Shared protocol, exact MariaDB schema structs, wire DTOs, auth context,
//! fail-closed fallback contract, and engine trait interfaces for Khitmee-Edge.

pub mod auth;
pub mod fallback;
pub mod schema;
pub mod schema_catalog;
pub mod traits;
pub mod types;
pub mod wire;

pub use auth::{AuthContext, DocShareGrant, UserPermissionRule};
pub use fallback::{EngineError, EngineOutcome, EngineResult, FallbackReason};
pub use traits::{LedgerEngine, ProfitEngine, ReadEngine};
pub use types::{
    FrappeEnvelope, FrappeErrorEnvelope, Money, PrinterType, Qty, RoundingMethod,
    StockLockProtocol, TransferMode, ValuationMethod,
};
