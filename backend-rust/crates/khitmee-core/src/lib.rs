#![recursion_limit = "256"]

//! `khitmee-core`: Direct-MariaDB transactional counter write & ledger posting engine.
//!
//! Modules:
//! - [`rounding`]: Exact ERPNext `flt()` / `rounded()` (all 3 methods incl. `Banker's Rounding (legacy)`)
//!   and Python `json.dumps` float formatting using `rust_decimal::Decimal`.
//! - [`fingerprint`]: Byte-for-byte SHA-256 `sale_fingerprint` & `transfer_fingerprint` matching
//!   `khitmee_ops/api/payloads.py`.
//! - [`valuation`]: Exact ERPNext FIFO (`stock_queue` JSON) and Moving Average SLE valuation engine.
//! - [`gl_ple`]: Balanced (`SUM(debit) == SUM(credit)`) GL & PLE builders for sales and transfers.
//! - [`gate`]: Strict fail-closed Set A precondition validator.
//! - [`sql_batch`]: Atomic batched MariaDB SQL builders (canonical locking, batch `tabSeries`,
//!   multi-row INSERTs, single batched `UPDATE tabBin`, Profit Day State / Dirty Range invalidation).
//! - [`engine`]: `DirectLedgerEngine` implementing `khitmee_proto::LedgerEngine`.

pub mod engine;
pub mod fingerprint;
pub mod gate;
pub mod gl_ple;
pub mod money_words;
pub mod rounding;
pub mod sql_batch;
pub mod sql_literal;
pub mod valuation;

pub use engine::DirectLedgerEngine;
