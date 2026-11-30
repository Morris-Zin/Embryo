//! Experimental single-currency cash-sale transaction kernel.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;

const MAX_LINES: usize = 200;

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
    pub layers: Vec<StockLayer>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StockLayer {
    pub qty: i64,
    pub cost_cents: i64,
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

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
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

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct StockMovement {
    pub item_code: String,
    pub qty_delta: i64,
    pub qty_after: i64,
    pub value_delta_cents: i64,
    pub value_after_cents: i64,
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
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA cache_size=-8192;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS warehouse (name TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS grants (
                 warehouse TEXT NOT NULL REFERENCES warehouse,
                 actor TEXT NOT NULL,
                 PRIMARY KEY (warehouse, actor)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS fifo_bin (
                 warehouse TEXT NOT NULL REFERENCES warehouse,
                 item_code TEXT NOT NULL,
                 qty INTEGER NOT NULL CHECK(qty >= 0),
                 rate_cents INTEGER NOT NULL CHECK(rate_cents > 0),
                 value_cents INTEGER NOT NULL CHECK(value_cents >= 0),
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
            );",
        )?;
        let old_schema: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'bin')",
            [],
            |row| row.get(0),
        )?;
        if old_schema {
            return Err(PostingError::InventoryState);
        }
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
                tx.prepare_cached("INSERT INTO fifo_bin VALUES (?, ?, ?, ?, ?, ?)")?;
            for item in &opening.items {
                if item.item_code.is_empty() || item.rate_cents <= 0 || item.layers.is_empty() {
                    return Err(PostingError::InvalidInput);
                }
                let (qty, value) =
                    item.layers
                        .iter()
                        .try_fold((0_i64, 0_i64), |totals, layer| {
                            if layer.qty <= 0 || layer.cost_cents <= 0 {
                                return Err(PostingError::InvalidInput);
                            }
                            Ok((
                                totals
                                    .0
                                    .checked_add(layer.qty)
                                    .ok_or(PostingError::Overflow)?,
                                totals
                                    .1
                                    .checked_add(multiply(layer.qty, layer.cost_cents)?)
                                    .ok_or(PostingError::Overflow)?,
                            ))
                        })?;
                insert_bin.execute(params![
                    opening.warehouse,
                    item.item_code,
                    qty,
                    item.rate_cents,
                    value,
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
        let mut total_cost = 0_i64;
        {
            let mut read_bin = tx.prepare_cached(
                "SELECT qty, rate_cents, value_cents, layers
                 FROM fifo_bin WHERE warehouse = ? AND item_code = ?",
            )?;
            let mut update_bin = tx.prepare_cached(
                "UPDATE fifo_bin SET qty = ?, value_cents = ?, layers = ?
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
                let line_cost = consume_fifo(&mut layers_after, line.qty)?;
                let value_after_cents = prior_value
                    .checked_sub(line_cost)
                    .filter(|value| *value >= 0)
                    .ok_or(PostingError::InventoryState)?;
                total_cents = total_cents
                    .checked_add(amount_cents)
                    .ok_or(PostingError::Overflow)?;
                total_cost = total_cost
                    .checked_add(line_cost)
                    .ok_or(PostingError::Overflow)?;
                update_bin.execute(params![
                    qty_after,
                    value_after_cents,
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
                    value_delta_cents: -line_cost,
                    value_after_cents,
                    layers_after,
                });
            }
        }

        let sequence = tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM committed_sale",
            [],
            |row| row.get(0),
        )?;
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
                (Account::CostOfGoodsSold, total_cost, 0),
                (Account::Stock, 0, total_cost),
            ]
            .into_iter()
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

fn consume_fifo(layers: &mut Vec<StockLayer>, qty: i64) -> Result<i64, PostingError> {
    let mut remaining = qty;
    let mut cost = 0_i64;
    let mut exhausted = 0;
    for layer in layers.iter_mut() {
        let taken = remaining.min(layer.qty);
        cost = cost
            .checked_add(multiply(taken, layer.cost_cents)?)
            .ok_or(PostingError::Overflow)?;
        layer.qty -= taken;
        remaining -= taken;
        exhausted += usize::from(layer.qty == 0);
        if remaining == 0 {
            layers.drain(..exhausted);
            return Ok(cost);
        }
    }
    Err(PostingError::InventoryState)
}
