//! Experimental FIFO posting calculations and transactional seasonal replay.

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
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
    #[error("linked purchase receipt is missing or does not match this invoice")]
    InvalidReceipt,
    #[error("linked purchase receipt was already billed")]
    AlreadyBilled,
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

#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct SaleProjection {
    pub total_cents: i64,
    pub paid_cents: i64,
    pub lines: Vec<PostedLine>,
    pub stock: Vec<StockMovement>,
    pub journal: Vec<JournalEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedSaleLine {
    pub quantity: i64,
    pub opening_quantity: i64,
    pub opening: OpeningItem,
}

/// Calculate a cash sale from already resolved prices and FIFO stock state.
///
/// The caller owns permission checks, stock locking, persistence, and retries.
/// Invalid quantities, inconsistent FIFO state, oversells, and overflow are errors.
pub fn project_sale(lines: Vec<ResolvedSaleLine>) -> Result<SaleProjection, PostingError> {
    let lines = lines.into_iter().map(|line| {
        (
            SaleLine {
                item_code: line.opening.item_code.clone(),
                qty: line.quantity,
            },
            line,
        )
    });
    project_cash_sale(lines, |_, line| {
        let qty = opening_quantity(&line.opening)?;
        if line.opening_quantity != qty {
            return Err(PostingError::InventoryState);
        }
        Ok((
            line.opening.rate_cents,
            Inventory {
                qty,
                value_nanos: line.opening.stock_value_nanos,
                layers: line.opening.layers,
            },
        ))
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StockOpening {
    pub quantity: i64,
    pub stock_value_nanos: i64,
    pub layers: Vec<StockLayer>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedTransferLine {
    pub item_code: String,
    pub quantity: i64,
    pub source: StockOpening,
    pub target: StockOpening,
}

#[derive(Debug, Serialize)]
pub struct TransferMovement {
    pub withdrawn: StockMovement,
    pub received: StockMovement,
    pub incoming_rate: f64,
}

/// Calculate both legs of each FIFO transfer from locked opening balances.
pub fn project_transfer(
    lines: Vec<ResolvedTransferLine>,
) -> Result<Vec<TransferMovement>, PostingError> {
    if lines.is_empty() || lines.len() > MAX_LINES {
        return Err(PostingError::InvalidInput);
    }
    let mut seen = HashSet::with_capacity(lines.len());
    for line in &lines {
        validate_line(&mut seen, &line.item_code, line.quantity)?;
    }
    lines
        .into_iter()
        .map(|line| {
            project_transfer_line(
                &line.item_code,
                line.quantity,
                Inventory::from_opening(line.source)?,
                Inventory::from_opening(line.target)?,
            )
        })
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedReceiptLine {
    pub item_code: String,
    pub quantity: i64,
    pub incoming_rate: f64,
    pub opening: StockOpening,
}

/// Calculate the stock movements from the purchase controller's resolved rates.
pub fn project_receipt(
    lines: Vec<ResolvedReceiptLine>,
) -> Result<Vec<StockMovement>, PostingError> {
    if lines.is_empty() || lines.len() > MAX_LINES {
        return Err(PostingError::InvalidInput);
    }
    let mut seen = HashSet::with_capacity(lines.len());
    for line in &lines {
        validate_line(&mut seen, &line.item_code, line.quantity)?;
    }
    lines
        .into_iter()
        .map(|line| {
            Inventory::from_opening(line.opening)?.deposit(
                &line.item_code,
                line.quantity,
                line.incoming_rate,
            )
        })
        .collect()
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InventoryRequest {
    pub actor: String,
    pub client_id: String,
    pub warehouse: String,
    pub operation: InventoryOperation,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InventoryOperation {
    Receive {
        supplier: String,
        lines: Vec<ReceiptLine>,
    },
    Transfer {
        source: String,
        lines: Vec<SaleLine>,
    },
    Bill {
        supplier: String,
        receipt_actor: String,
        receipt_client_id: String,
        lines: Vec<ReceiptLine>,
    },
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReceiptLine {
    pub item_code: String,
    pub qty: i64,
    pub incoming_rate_cents: i64,
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
pub struct InventoryReceipt {
    pub withdrawn: Vec<StockMovement>,
    pub received: Vec<StockMovement>,
    pub journal: Vec<InventoryJournalEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purchase_link: Option<PurchaseLink>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct PurchaseLink {
    pub receipt_actor: String,
    pub receipt_client_id: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InventoryAccount {
    Stock { warehouse: String },
    StockAdjustment,
    ReceivedNotBilled,
    Payable { supplier: String },
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct InventoryJournalEntry {
    pub account: InventoryAccount,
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
        if old_schema || !matches!(version, 0 | 2) {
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
             CREATE TABLE IF NOT EXISTS committed_inventory_event (
                 kind TEXT NOT NULL,
                 actor TEXT NOT NULL,
                 client_id TEXT NOT NULL,
                 input TEXT NOT NULL,
                 output TEXT NOT NULL,
                 PRIMARY KEY (kind, actor, client_id)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS billed_inventory_receipt (
                 receipt_actor TEXT NOT NULL,
                 receipt_client_id TEXT NOT NULL,
                 invoice_actor TEXT NOT NULL,
                 invoice_client_id TEXT NOT NULL,
                 PRIMARY KEY (receipt_actor, receipt_client_id)
             ) WITHOUT ROWID;
             PRAGMA user_version=2;",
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
                let qty = opening_quantity(item)?;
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
        require_grant(&tx, &sale.warehouse, &sale.actor)?;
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

        let posting = project_cash_sale(
            sale.lines.iter().cloned().map(|line| (line, ())),
            |item, ()| Inventory::load(&tx, &sale.warehouse, item),
        )?;
        for movement in &posting.stock {
            persist_movement(&tx, &sale.warehouse, movement)?;
        }
        let sequence = tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM committed_sale",
            [],
            |row| row.get(0),
        )?;
        let receipt = Receipt {
            sequence,
            total_cents: posting.total_cents,
            paid_cents: posting.paid_cents,
            lines: posting.lines,
            stock: posting.stock,
            journal: posting.journal,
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

    pub fn post_inventory(
        &mut self,
        request: &InventoryRequest,
    ) -> Result<InventoryReceipt, PostingError> {
        let (kind, count) = match &request.operation {
            InventoryOperation::Receive { supplier, lines } => {
                if supplier.is_empty() {
                    return Err(PostingError::InvalidInput);
                }
                ("receive", lines.len())
            }
            InventoryOperation::Transfer { source, lines } => {
                if source.is_empty() || *source == request.warehouse {
                    return Err(PostingError::InvalidInput);
                }
                ("transfer", lines.len())
            }
            InventoryOperation::Bill {
                supplier,
                receipt_actor,
                receipt_client_id,
                lines,
            } => {
                if supplier.is_empty() || receipt_actor.is_empty() || receipt_client_id.is_empty() {
                    return Err(PostingError::InvalidInput);
                }
                ("bill", lines.len())
            }
        };
        if request.actor.is_empty()
            || request.client_id.is_empty()
            || request.warehouse.is_empty()
            || count == 0
            || count > MAX_LINES
        {
            return Err(PostingError::InvalidInput);
        }
        let input = serde_json::to_string(request)?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_grant(&tx, &request.warehouse, &request.actor)?;
        if let InventoryOperation::Transfer { source, .. } = &request.operation {
            require_grant(&tx, source, &request.actor)?;
        }
        let previous = tx
            .query_row(
                "SELECT input, output FROM committed_inventory_event
                 WHERE kind = ? AND actor = ? AND client_id = ?",
                params![kind, request.actor, request.client_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some((prior, output)) = previous {
            if prior != input {
                return Err(PostingError::IdempotencyConflict);
            }
            return Ok(serde_json::from_str(&output)?);
        }

        let mut seen = HashSet::with_capacity(count);
        let mut receipt = InventoryReceipt {
            withdrawn: Vec::new(),
            received: Vec::new(),
            journal: Vec::with_capacity(3),
            purchase_link: None,
        };
        match &request.operation {
            InventoryOperation::Receive { lines, .. } => {
                receipt.received.reserve(count);
                for line in lines {
                    validate_line(&mut seen, &line.item_code, line.qty)?;
                    if line.incoming_rate_cents <= 0 {
                        return Err(PostingError::InvalidInput);
                    }
                    let (_, bin) = Inventory::load(&tx, &request.warehouse, &line.item_code)?;
                    let movement = bin.deposit(
                        &line.item_code,
                        line.qty,
                        line.incoming_rate_cents as f64 / 100.0,
                    )?;
                    persist_movement(&tx, &request.warehouse, &movement)?;
                    receipt.received.push(movement);
                }
                let value = sum_stock_values(&receipt.received)?;
                add_entry(
                    &mut receipt.journal,
                    InventoryAccount::Stock {
                        warehouse: request.warehouse.clone(),
                    },
                    value,
                );
                add_entry(
                    &mut receipt.journal,
                    InventoryAccount::ReceivedNotBilled,
                    -value,
                );
            }
            InventoryOperation::Transfer { source, lines } => {
                receipt.withdrawn.reserve(count);
                receipt.received.reserve(count);
                for line in lines {
                    validate_line(&mut seen, &line.item_code, line.qty)?;
                    let (_, source_bin) = Inventory::load(&tx, source, &line.item_code)?;
                    let (_, target_bin) =
                        Inventory::load(&tx, &request.warehouse, &line.item_code)?;
                    let TransferMovement {
                        withdrawn,
                        received,
                        ..
                    } = project_transfer_line(&line.item_code, line.qty, source_bin, target_bin)?;
                    persist_movement(&tx, source, &withdrawn)?;
                    persist_movement(&tx, &request.warehouse, &received)?;
                    receipt.withdrawn.push(withdrawn);
                    receipt.received.push(received);
                }
                let outward = sum_stock_values(&receipt.withdrawn)?;
                let inward = sum_stock_values(&receipt.received)?;
                let gain = outward.checked_add(inward).ok_or(PostingError::Overflow)?;
                add_entry(
                    &mut receipt.journal,
                    InventoryAccount::Stock {
                        warehouse: source.clone(),
                    },
                    outward,
                );
                add_entry(
                    &mut receipt.journal,
                    InventoryAccount::Stock {
                        warehouse: request.warehouse.clone(),
                    },
                    inward,
                );
                add_entry(
                    &mut receipt.journal,
                    InventoryAccount::StockAdjustment,
                    -gain,
                );
            }
            InventoryOperation::Bill {
                supplier,
                receipt_actor,
                receipt_client_id,
                lines,
            } => {
                let opening = tx
                    .query_row(
                        "SELECT input FROM committed_inventory_event
                     WHERE kind = 'receive' AND actor = ? AND client_id = ?",
                        params![receipt_actor, receipt_client_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .ok_or(PostingError::InvalidReceipt)?;
                let purchase: InventoryRequest = serde_json::from_str(&opening)?;
                let InventoryOperation::Receive {
                    supplier: previous_supplier,
                    lines: previous_lines,
                } = purchase.operation
                else {
                    return Err(PostingError::InvalidReceipt);
                };
                if purchase.warehouse != request.warehouse
                    || previous_supplier != *supplier
                    || previous_lines != *lines
                {
                    return Err(PostingError::InvalidReceipt);
                }
                let amount = lines.iter().try_fold(0_i64, |sum, line| {
                    sum.checked_add(multiply(line.qty, line.incoming_rate_cents)?)
                        .ok_or(PostingError::Overflow)
                })?;
                let linked = tx.execute(
                    "INSERT INTO billed_inventory_receipt VALUES (?, ?, ?, ?)
                     ON CONFLICT(receipt_actor, receipt_client_id) DO NOTHING",
                    params![
                        receipt_actor,
                        receipt_client_id,
                        request.actor,
                        request.client_id
                    ],
                )?;
                if linked != 1 {
                    return Err(PostingError::AlreadyBilled);
                }
                receipt.purchase_link = Some(PurchaseLink {
                    receipt_actor: receipt_actor.clone(),
                    receipt_client_id: receipt_client_id.clone(),
                });
                add_entry(
                    &mut receipt.journal,
                    InventoryAccount::ReceivedNotBilled,
                    amount,
                );
                add_entry(
                    &mut receipt.journal,
                    InventoryAccount::Payable {
                        supplier: supplier.clone(),
                    },
                    -amount,
                );
            }
        }
        tx.execute(
            "INSERT INTO committed_inventory_event VALUES (?, ?, ?, ?, ?)",
            params![
                kind,
                request.actor,
                request.client_id,
                input,
                serde_json::to_string(&receipt)?
            ],
        )?;
        tx.commit()?;
        Ok(receipt)
    }
}

fn sum_stock_values(movements: &[StockMovement]) -> Result<i64, PostingError> {
    movements.iter().try_fold(0_i64, |sum, movement| {
        sum.checked_add(round_to_cents(movement.value_delta_nanos))
            .ok_or(PostingError::Overflow)
    })
}

fn add_entry(
    journal: &mut Vec<InventoryJournalEntry>,
    account: InventoryAccount,
    signed_debit: i64,
) {
    if signed_debit != 0 {
        journal.push(InventoryJournalEntry {
            account,
            debit_cents: signed_debit.max(0),
            credit_cents: (-signed_debit).max(0),
        });
    }
}

fn opening_quantity(item: &OpeningItem) -> Result<i64, PostingError> {
    if item.item_code.is_empty() || item.rate_cents <= 0 {
        return Err(PostingError::InvalidInput);
    }
    fifo_quantity(item.stock_value_nanos, &item.layers)
}

fn fifo_quantity(value_nanos: i64, layers: &[StockLayer]) -> Result<i64, PostingError> {
    if value_nanos < 0 || (layers.is_empty() && value_nanos != 0) {
        return Err(PostingError::InvalidInput);
    }
    let qty = layers.iter().try_fold(0_i64, |qty, layer| {
        if layer.qty <= 0 || !layer.cost.is_finite() || layer.cost <= 0.0 {
            return Err(PostingError::InvalidInput);
        }
        qty.checked_add(layer.qty).ok_or(PostingError::Overflow)
    })?;
    let queue_value = fifo_value(layers);
    if !queue_value.is_finite() || queue_value * STOCK_NANOS_PER_UNIT >= i64::MAX as f64 {
        return Err(PostingError::Overflow);
    }
    Ok(qty)
}

fn project_cash_sale<T>(
    requests: impl ExactSizeIterator<Item = (SaleLine, T)>,
    mut load: impl FnMut(&str, T) -> Result<(i64, Inventory), PostingError>,
) -> Result<SaleProjection, PostingError> {
    let line_count = requests.len();
    if line_count == 0 || line_count > MAX_LINES {
        return Err(PostingError::InvalidInput);
    }
    let mut seen = HashSet::with_capacity(line_count);
    let mut lines: Vec<PostedLine> = Vec::with_capacity(line_count);
    let mut stock = Vec::with_capacity(line_count);
    let mut total_cents = 0_i64;
    let mut total_cost_cents = 0_i64;
    for (line, input) in requests {
        if line.item_code.is_empty() || line.qty <= 0 || !seen.insert(line.item_code.clone()) {
            return Err(PostingError::InvalidInput);
        }
        let (rate_cents, bin) = load(&line.item_code, input)?;
        let movement = bin.withdraw(&line.item_code, line.qty)?;
        let amount_cents = multiply(line.qty, rate_cents)?;
        total_cents = total_cents
            .checked_add(amount_cents)
            .ok_or(PostingError::Overflow)?;
        // ERPNext rounds the signed Stock Ledger amount before merging GL entries.
        total_cost_cents = total_cost_cents
            .checked_sub(round_to_cents(movement.value_delta_nanos))
            .ok_or(PostingError::Overflow)?;
        lines.push(PostedLine {
            item_code: line.item_code,
            qty: line.qty,
            rate_cents,
            amount_cents,
        });
        stock.push(movement);
    }
    let expense = total_cost_cents.max(0);
    let reversal = (-total_cost_cents).max(0);
    Ok(SaleProjection {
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
    })
}

fn require_grant(tx: &Transaction<'_>, warehouse: &str, actor: &str) -> Result<(), PostingError> {
    let granted = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM grants WHERE warehouse = ? AND actor = ?)",
        params![warehouse, actor],
        |row| row.get::<_, bool>(0),
    )?;
    if !granted {
        return Err(PostingError::AccessDenied);
    }
    Ok(())
}

fn validate_line<'a>(
    seen: &mut HashSet<&'a str>,
    item: &'a str,
    qty: i64,
) -> Result<(), PostingError> {
    if item.is_empty() || qty <= 0 || !seen.insert(item) {
        return Err(PostingError::InvalidInput);
    }
    Ok(())
}

struct Inventory {
    qty: i64,
    value_nanos: i64,
    layers: Vec<StockLayer>,
}

impl Inventory {
    fn from_opening(opening: StockOpening) -> Result<Self, PostingError> {
        let qty = fifo_quantity(opening.stock_value_nanos, &opening.layers)?;
        if qty != opening.quantity {
            return Err(PostingError::InventoryState);
        }
        Ok(Self {
            qty,
            value_nanos: opening.stock_value_nanos,
            layers: opening.layers,
        })
    }

    fn load(
        tx: &Transaction<'_>,
        warehouse: &str,
        item: &str,
    ) -> Result<(i64, Self), PostingError> {
        let mut statement = tx.prepare_cached(
            "SELECT qty, rate_cents, value_nanos, layers
             FROM valued_bin WHERE warehouse = ? AND item_code = ?",
        )?;
        let (qty, rate_cents, value_nanos, layers) = statement
            .query_row(params![warehouse, item], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .optional()?
            .ok_or_else(|| PostingError::OutOfScope(item.into()))?;
        Ok((
            rate_cents,
            Self {
                qty,
                value_nanos,
                layers: serde_json::from_str(&layers)?,
            },
        ))
    }

    fn withdraw(mut self, item: &str, qty: i64) -> Result<StockMovement, PostingError> {
        if qty > self.qty {
            return Err(PostingError::InsufficientStock(item.into()));
        }
        let opening_queue_value = fifo_value(&self.layers);
        consume_fifo(&mut self.layers, qty)?;
        self.movement(item, -qty, opening_queue_value)
    }

    fn deposit(mut self, item: &str, qty: i64, rate: f64) -> Result<StockMovement, PostingError> {
        if !rate.is_finite() || rate <= 0.0 {
            return Err(PostingError::InvalidInput);
        }
        let opening_queue_value = fifo_value(&self.layers);
        match self.layers.last_mut() {
            Some(last) if last.cost == rate => {
                last.qty = last.qty.checked_add(qty).ok_or(PostingError::Overflow)?;
            }
            _ => self.layers.push(StockLayer { qty, cost: rate }),
        }
        self.movement(item, qty, opening_queue_value)
    }

    fn movement(
        self,
        item: &str,
        qty_delta: i64,
        opening_queue_value: f64,
    ) -> Result<StockMovement, PostingError> {
        let qty_after = self
            .qty
            .checked_add(qty_delta)
            .ok_or(PostingError::Overflow)?;
        let value_after_nanos = if qty_after == 0 {
            0
        } else {
            let queue_delta = fifo_value(&self.layers) - opening_queue_value;
            round_stock_value(self.value_nanos as f64 / STOCK_NANOS_PER_UNIT + queue_delta)?
        };
        if value_after_nanos < 0 {
            return Err(PostingError::InventoryState);
        }
        Ok(StockMovement {
            item_code: item.into(),
            qty_delta,
            qty_after,
            value_delta_nanos: value_after_nanos - self.value_nanos,
            value_after_nanos,
            layers_after: self.layers,
        })
    }
}

fn project_transfer_line(
    item: &str,
    qty: i64,
    source: Inventory,
    target: Inventory,
) -> Result<TransferMovement, PostingError> {
    let withdrawn = source.withdraw(item, qty)?;
    let incoming_rate =
        (withdrawn.value_delta_nanos as f64 / STOCK_NANOS_PER_UNIT).abs() / qty as f64;
    let received = target.deposit(item, qty, incoming_rate)?;
    Ok(TransferMovement {
        withdrawn,
        received,
        incoming_rate,
    })
}

fn persist_movement(
    tx: &Transaction<'_>,
    warehouse: &str,
    stock: &StockMovement,
) -> Result<(), PostingError> {
    tx.prepare_cached(
        "UPDATE valued_bin SET qty = ?, value_nanos = ?, layers = ?
         WHERE warehouse = ? AND item_code = ?",
    )?
    .execute(params![
        stock.qty_after,
        stock.value_after_nanos,
        serde_json::to_string(&stock.layers_after)?,
        warehouse,
        stock.item_code
    ])?;
    Ok(())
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
