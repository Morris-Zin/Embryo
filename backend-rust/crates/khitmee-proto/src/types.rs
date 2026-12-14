use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Exact decimal money type mapped 1:1 from MariaDB `DECIMAL(21,9)` / `DECIMAL(18,6)`.
/// Never use `f64` for financial accumulation or ledger persistence.
pub type Money = Decimal;

/// Exact decimal quantity type mapped 1:1 from MariaDB `DECIMAL(21,9)` / `DECIMAL(18,6)`.
pub type Qty = Decimal;

/// ERPNext System Settings `rounding_method`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RoundingMethod {
    #[default]
    BankersLegacy,
    Bankers,
    Commercial,
}

impl RoundingMethod {
    pub fn from_erpnext_str(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("Commercial Rounding") => Self::Commercial,
            Some("Banker's Rounding") => Self::Bankers,
            _ => Self::BankersLegacy,
        }
    }

    pub fn as_erpnext_str(self) -> &'static str {
        match self {
            Self::BankersLegacy => "Banker's Rounding (legacy)",
            Self::Bankers => "Banker's Rounding",
            Self::Commercial => "Commercial Rounding",
        }
    }
}

/// ERPNext Item / Company `valuation_method`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ValuationMethod {
    #[default]
    Fifo,
    MovingAverage,
}

impl ValuationMethod {
    pub fn from_erpnext_str(value: Option<&str>) -> Option<Self> {
        match value.map(str::trim) {
            Some("FIFO") => Some(Self::Fifo),
            Some("Moving Average") => Some(Self::MovingAverage),
            _ => None,
        }
    }
}

/// Khitmee stock lock acquisition protocol (ADR-0003 vs Legacy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StockLockProtocol {
    #[default]
    Legacy,
    Adr0003,
}

impl StockLockProtocol {
    pub fn from_config_str(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("adr0003") => Self::Adr0003,
            _ => Self::Legacy,
        }
    }
}

/// Receipt printer mode accepted by counter submit endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PrinterType {
    #[default]
    Voucher,
    A4,
}

impl PrinterType {
    pub fn from_wire_str(value: &str) -> Result<Self, String> {
        match value.trim() {
            "voucher" => Ok(Self::Voucher),
            "a4" => Ok(Self::A4),
            _ => Err("printer_type must be 'voucher' or 'a4'".to_string()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Voucher => "voucher",
            Self::A4 => "a4",
        }
    }
}

/// Counter stock transfer mode accepted by `submit_transfer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferMode {
    Direct,
    Dispatch,
    Receive,
}

impl TransferMode {
    pub fn from_wire_str(value: &str) -> Result<Self, String> {
        match value.trim() {
            "direct" => Ok(Self::Direct),
            "dispatch" => Ok(Self::Dispatch),
            "receive" => Ok(Self::Receive),
            _ => Err("transfer_mode must be direct, dispatch, or receive".to_string()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Dispatch => "dispatch",
            Self::Receive => "receive",
        }
    }
}

/// Standard Frappe `/api/method/...` response envelope: `{"message": ...}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrappeEnvelope<T> {
    pub message: T,
}

impl<T> FrappeEnvelope<T> {
    pub fn new(message: T) -> Self {
        Self { message }
    }
}

/// Standard Frappe error envelope emitted on validation/permission/conflict failures.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrappeErrorEnvelope {
    pub exc_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exception: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub _server_messages: Option<String>,
}
