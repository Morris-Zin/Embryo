//! Experimental single-currency cash-sale transaction kernel.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;

const MAX_LINES: usize = 200;
pub const STOCK_NANOS_PER_CENT: i64 = 10_000_000;
const STOCK_NANOS_PER_UNIT: f64 = 1_000_000_000.0;

#[derive(Debug, Error)]
pub enum PostingError {
    #[error("invalid sale or opening fixture")]
    InvalidInput,
    #[error("actor cannot post in this warehouse")]
    AccessDenied,
    #[error("idempotency key already used with a different request")]
    IdempotencyConflict,
    #[error("item {0} is outside the admitted catalog")]
    OutOfScope(String),
    #[error("insufficient stock for {0}")]
    InsufficientStock(String),
    #[error("amount is outside the supported range")]
    Overflow,
    #[error("stored inventory does not match its FIFO layers")]
    InventoryState,
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error(transparent)]
    Encoding(#[from] serde_json::Error),
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Opening {
    pub warehouse: String,
    pub actors: Vec<String>,
    pub items: Vec<OpeningItem>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OpeningItem {
    pub item_code: String,
    pub rate_cents: i64,
    pub stock_value_nanos: i64,
    pub layers: Vec<StockLayer>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StockLayer {
    pub qty: i64,
    pub cost: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Sale {
    pub actor: String,
    pub client_id: String,
    pub warehouse: String,
    pub customer: String,
    pub lines: Vec<SaleLine>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SaleLine {
    pub item_code: String,
    pub qty: i64,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct Receipt {
    pub sequence: i64,
    pub total_cents: i64,
    pub paid_cents: i64,
    pub lines: Vec<PostedLine>,
    pub stock: Vec<StockMovement>,
    pub journal: Vec<JournalEntry>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PostedLine {
    pub item_code: String,
    pub qty: i64,
    pub rate_cents: i64,
    pub amount_cents: i64,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct StockMovement {
    pub item_code: String,
    pub qty_delta: i64,
    pub qty_after: i64,
    pub value_delta_nanos: i64,
    pub value_after_nanos: i64,
    pub layers_after: Vec<StockLayer>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Account {
    Cash,
    Receivables,
    Sales,
    CostOfGoodsSold,
    Stock,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct JournalEntry {
    pub account: Account,
    pub debit_cents: i64,
    pub credit_cents: i64,
}

pub struct Store(Connection);

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, PostingError> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA cache_size=-8192;
             PRAGMA foreign_keys=ON;",
        )?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let old_schema: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                           WHERE type = 'table' AND (name IN ('bin', 'fifo_bin')
                               OR (? = 0 AND name = 'valued_bin')))",
            [version],
            |row| row.get(0),
        )?;
        if old_schema || version > 1 {
            return Err(PostingError::InventoryState);
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS warehouse (name TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS grants (
                 warehouse TEXT NOT NULL REFERENCES warehouse,
                 actor TEXT NOT NULL,
                 PRIMARY KEY (warehouse, actor)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS valued_bin (
                 warehouse TEXT NOT NULL REFERENCES warehouse,
                 item_code TEXT NOT NULL,
                 qty INTEGER NOT NULL CHECK(qty >= 0),
                 rate_cents INTEGER NOT NULL CHECK(rate_cents > 0),
                 value_nanos INTEGER NOT NULL CHECK(value_nanos >= 0),
                 layers TEXT NOT NULL,
                 PRIMARY KEY (warehouse, item_code)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS committed_sale (
                 sequence INTEGER PRIMARY KEY,
                 actor TEXT NOT NULL,
                 client_id TEXT NOT NULL,
                 input TEXT NOT NULL,
                 receipt TEXT NOT NULL,
                 UNIQUE(actor, client_id)
             );
             PRAGMA user_version=1;",
        )?;
        tx.commit()?;
        Ok(Self(conn))
    }

    pub fn seed(&mut self, opening: &Opening) -> Result<(), PostingError> {
        if opening.warehouse.is_empty() || opening.actors.is_empty() || opening.items.is_empty() {
            return Err(PostingError::InvalidInput);
        }
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO warehouse VALUES (?)", [&opening.warehouse])?;
        {
            let mut insert_grant = tx.prepare_cached("INSERT INTO grants VALUES (?, ?)")?;
            for actor in &opening.actors {
                if actor.is_empty() {
                    return Err(PostingError::InvalidInput);
                }
                insert_grant.execute(params![opening.warehouse, actor])?;
            }
            let mut insert_bin =
                tx.prepare_cached("INSERT INTO valued_bin VALUES (?, ?, ?, ?, ?, ?)")?;
            for item in &opening.items {
                if item.item_code.is_empty()
                    || item.rate_cents <= 0
                    || item.layers.is_empty()
                    || item.stock_value_nanos < 0
                {
                    return Err(PostingError::InvalidInput);
                }
                let qty = item.layers.iter().try_fold(0_i64, |qty, layer| {
                    if layer.qty <= 0 || !layer.cost.is_finite() || layer.cost <= 0.0 {
                        return Err(PostingError::InvalidInput);
                    }
                    qty.checked_add(layer.qty).ok_or(PostingError::Overflow)
                })?;
                let queue_value = fifo_value(&item.layers);
                if !queue_value.is_finite() || queue_value * STOCK_NANOS_PER_UNIT >= i64::MAX as f64
                {
                    return Err(PostingError::Overflow);
                }
                insert_bin.execute(params![
                    opening.warehouse,
                    item.item_code,
                    qty,
                    item.rate_cents,
                    item.stock_value_nanos,
                    serde_json::to_string(&item.layers)?
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn submit(&mut self, sale: &Sale) -> Result<Receipt, PostingError> {
        if sale.actor.is_empty()
            || sale.client_id.is_empty()
            || sale.customer.is_empty()
            || sale.warehouse.is_empty()
            || sale.lines.is_empty()
            || sale.lines.len() > MAX_LINES
        {
            return Err(PostingError::InvalidInput);
        }
        let input = serde_json::to_string(sale)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let granted = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM grants WHERE warehouse = ? AND actor = ?)",
            params![sale.warehouse, sale.actor],
            |row| row.get::<_, bool>(0),
        )?;
        if !granted {
            return Err(PostingError::AccessDenied);
        }
        let prior = tx
            .query_row(
                "SELECT input, receipt FROM committed_sale WHERE actor = ? AND client_id = ?",
                params![sale.actor, sale.client_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((prior_input, receipt)) = prior {
            if prior_input != input {
                return Err(PostingError::IdempotencyConflict);
            }
            return Ok(serde_json::from_str(&receipt)?);
        }

        let mut seen = HashSet::with_capacity(sale.lines.len());
        let mut lines = Vec::with_capacity(sale.lines.len());
        let mut stock = Vec::with_capacity(sale.lines.len());
        let mut total_cents = 0_i64;
        let mut total_cost_cents = 0_i64;
        {
            let mut read_bin = tx.prepare_cached(
                "SELECT qty, rate_cents, value_nanos, layers
                 FROM valued_bin WHERE warehouse = ? AND item_code = ?",
            )?;
            let mut update_bin = tx.prepare_cached(
                "UPDATE valued_bin SET qty = ?, value_nanos = ?, layers = ?
                 WHERE warehouse = ? AND item_code = ?",
            )?;
            for line in &sale.lines {
                if line.item_code.is_empty() || line.qty <= 0 || !seen.insert(&line.item_code) {
                    return Err(PostingError::InvalidInput);
                }
                let (prior_qty, rate_cents, prior_value, encoded_layers) = read_bin
                    .query_row(params![sale.warehouse, line.item_code], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })
                    .optional()?
                    .ok_or_else(|| PostingError::OutOfScope(line.item_code.clone()))?;
                if line.qty > prior_qty {
                    return Err(PostingError::InsufficientStock(line.item_code.clone()));
                }
                let qty_after = prior_qty - line.qty;
                let amount_cents = multiply(line.qty, rate_cents)?;
                let mut layers_after: Vec<StockLayer> = serde_json::from_str(&encoded_layers)?;
                let opening_queue_value = fifo_value(&layers_after);
                consume_fifo(&mut layers_after, line.qty)?;
                let value_after_nanos = if qty_after == 0 {
                    0
                } else {
                    let queue_delta = fifo_value(&layers_after) - opening_queue_value;
                    let closing_value = prior_value as f64 / STOCK_NANOS_PER_UNIT + queue_delta;
                    round_stock_value(closing_value)?
                };
                if value_after_nanos < 0 {
                    return Err(PostingError::InventoryState);
                }
                let value_delta_nanos = value_after_nanos - prior_value;
                total_cents = total_cents
                    .checked_add(amount_cents)
                    .ok_or(PostingError::Overflow)?;
                // ERPNext rounds the signed Stock Ledger amount before merging GL entries.
                total_cost_cents = total_cost_cents
                    .checked_sub(round_to_cents(value_delta_nanos))
                    .ok_or(PostingError::Overflow)?;
                update_bin.execute(params![
                    qty_after,
                    value_after_nanos,
                    serde_json::to_string(&layers_after)?,
                    sale.warehouse,
                    line.item_code
                ])?;
                lines.push(PostedLine {
                    item_code: line.item_code.clone(),
                    qty: line.qty,
                    rate_cents,
                    amount_cents,
                });
                stock.push(StockMovement {
                    item_code: line.item_code.clone(),
                    qty_delta: -line.qty,
                    qty_after,
                    value_delta_nanos,
                    value_after_nanos,
                    layers_after,
                });
            }
        }

        let sequence = tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM committed_sale",
            [],
            |row| row.get(0),
        )?;
        let expense = total_cost_cents.max(0);
        let reversal = (-total_cost_cents).max(0);
        let receipt = Receipt {
            sequence,
            total_cents,
            paid_cents: total_cents,
            lines,
            stock,
            journal: [
                (Account::Cash, total_cents, 0),
                (Account::Receivables, total_cents, 0),
                (Account::Receivables, 0, total_cents),
                (Account::Sales, 0, total_cents),
                (Account::CostOfGoodsSold, expense, reversal),
                (Account::Stock, reversal, expense),
            ]
            .into_iter()
            .filter(|&(_, debit, credit)| debit != 0 || credit != 0)
            .map(|(account, debit_cents, credit_cents)| JournalEntry {
                account,
                debit_cents,
                credit_cents,
            })
            .collect(),
        };
        tx.execute(
            "INSERT INTO committed_sale VALUES (?, ?, ?, ?, ?)",
            params![
                sequence,
                sale.actor,
                sale.client_id,
                input,
                serde_json::to_string(&receipt)?
            ],
        )?;
        tx.commit()?;
        Ok(receipt)
    }
}

fn multiply(qty: i64, cents: i64) -> Result<i64, PostingError> {
    qty.checked_mul(cents).ok_or(PostingError::Overflow)
}

fn round_to_cents(value_nanos: i64) -> i64 {
    // Legacy rounding at positive precision breaks ties toward positive infinity.
    let cents = value_nanos.div_euclid(STOCK_NANOS_PER_CENT);
    let remainder = value_nanos.rem_euclid(STOCK_NANOS_PER_CENT);
    cents + i64::from(remainder >= STOCK_NANOS_PER_CENT / 2)
}

fn fifo_value(layers: &[StockLayer]) -> f64 {
    let total: f64 = layers
        .iter()
        .map(|layer| layer.qty as f64 * layer.cost)
        .sum();
    if total.abs() < 1e-7 {
        0.0
    } else {
        total
    }
}

fn round_stock_value(value: f64) -> Result<i64, PostingError> {
    // ERPNext's legacy rounding first rounds the scaled float to 8 decimal places.
    let scaled = (value * 100.0 * 100_000_000.0).round_ties_even() / 100_000_000.0;
    let cents = (scaled + 0.5).floor();
    if !cents.is_finite() || cents >= i64::MAX as f64 || cents <= i64::MIN as f64 {
        return Err(PostingError::Overflow);
    }
    multiply(cents as i64, STOCK_NANOS_PER_CENT)
}

fn consume_fifo(layers: &mut Vec<StockLayer>, qty: i64) -> Result<(), PostingError> {
    let mut remaining = qty;
    let mut exhausted = 0;
    for layer in layers.iter_mut() {
        let taken = remaining.min(layer.qty);
        layer.qty -= taken;
        remaining -= taken;
        exhausted += usize::from(layer.qty == 0);
        if remaining == 0 {
            layers.drain(..exhausted);
            return Ok(());
        }
    }
    Err(PostingError::InventoryState)
}
