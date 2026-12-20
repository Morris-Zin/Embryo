//! Exact ERPNext double-entry GL (`tabGL Entry`) & PLE (`tabPayment Ledger Entry`) builders.
//!
//! Enforces the hard accounting invariant `SUM(debit) == SUM(credit)` on every voucher
//! before a single byte is written to MariaDB.

use crate::rounding::{clean_zero, flt};
use chrono::NaiveDate;
use khitmee_proto::{EngineError, EngineOutcome, FallbackReason, RoundingMethod};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// Logical GL entry before series ID assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingGlEntry {
    pub posting_date: NaiveDate,
    pub transaction_date: Option<NaiveDate>,
    pub fiscal_year: String,
    pub due_date: Option<NaiveDate>,
    pub account: String,
    pub account_currency: String,
    pub against: String,
    pub party_type: Option<String>,
    pub party: Option<String>,
    pub voucher_type: String,
    pub voucher_no: String,
    pub voucher_subtype: String,
    pub transaction_currency: String,
    pub against_voucher_type: Option<String>,
    pub against_voucher: Option<String>,
    pub voucher_detail_no: Option<String>,
    pub debit: Decimal,
    pub credit: Decimal,
    pub cost_center: Option<String>,
    pub company: String,
    pub remarks: Option<String>,
}

/// Logical Payment Ledger Entry before 10-char hash ID assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPleEntry {
    pub posting_date: NaiveDate,
    pub company: String,
    pub account_type: String,
    pub account: String,
    pub party_type: String,
    pub party: String,
    pub due_date: Option<NaiveDate>,
    pub cost_center: Option<String>,
    pub voucher_type: String,
    pub voucher_no: String,
    pub against_voucher_type: String,
    pub against_voucher_no: String,
    pub amount: Decimal,
    pub account_currency: String,
    pub amount_in_account_currency: Decimal,
    pub remarks: Option<String>,
}

/// Per-line accounting contribution for a `Sales Invoice`.
#[derive(Debug, Clone)]
pub struct SaleGlLine {
    pub income_account: String,
    pub expense_account: String,
    pub warehouse_account: String,
    pub cost_center: String,
    pub base_net_amount: Decimal,
    /// Signed SLE `stock_value_difference` (negative for outgoing sale).
    /// MUST stay signed until `flt(stock_value_difference, prec, rm)` is applied, because
    /// ERPNext's `Banker's Rounding (legacy)` is asymmetric around 0 at `.xx5` ties!
    pub stock_value_difference: Decimal,
}

/// All inputs required to generate balanced GL + PLE rows for a Set A `Sales Invoice`.
#[derive(Debug, Clone)]
pub struct SaleGlSpec {
    pub company: String,
    pub currency: String,
    pub fiscal_year: String,
    pub posting_date: NaiveDate,
    pub due_date: NaiveDate,
    pub invoice_name: String,
    pub customer: String,
    pub debit_to: String,
    pub cost_center: String,
    pub round_off_account: Option<String>,
    pub round_off_cost_center: Option<String>,
    pub payable_total: Decimal,
    pub base_rounding_adjustment: Decimal,
    pub is_pos: bool,
    pub mop_account: Option<String>,
    pub paid_amount: Decimal,
    pub enable_perpetual_inventory: bool,
    pub currency_precision: i32,
    pub rounding_method: RoundingMethod,
    pub lines: Vec<SaleGlLine>,
}

/// Verify `SUM(debit) == SUM(credit)` exact equality.
pub fn assert_gl_balanced(entries: &[PendingGlEntry]) -> Result<(), EngineError> {
    let total_debit: Decimal = entries.iter().map(|e| e.debit).sum();
    let total_credit: Decimal = entries.iter().map(|e| e.credit).sum();
    if total_debit != total_credit {
        return Err(EngineError::Internal(format!(
            "Unbalanced GL entries: debit={total_debit} != credit={total_credit}"
        )));
    }
    Ok(())
}

/// Build exact ERPNext GL and PLE entries for a submitted Set A `Sales Invoice`.
///
/// Order and fields match live ERPNext `SalesInvoice.get_gl_entries` + `merge_similar_entries`:
/// 1. Receivable Debit (`debit_to`, `party_type = Customer`, `against = income_accounts`)
/// 2. Income Credit (grouped by `(income_account, cost_center)`, `against = customer`)
/// 3. Round-Off (if `base_rounding_adjustment != 0`)
/// 4. POS Settlement (if `is_pos == true`: Receivable Credit + MoP Account Debit)
/// 5. Perpetual Inventory (if enabled: Warehouse Stock Credit + COGS Debit per `(wh_account, expense_account, cost_center)`)
/// Plus 1 PLE (Credit sale) or 2 PLEs (POS cash sale).
pub fn build_sale_gl_and_ple(
    spec: &SaleGlSpec,
) -> Result<(Vec<PendingGlEntry>, Vec<PendingPleEntry>), EngineError> {
    let prec = Some(spec.currency_precision);
    let rm = spec.rounding_method;

    let mut gl = Vec::with_capacity(8);
    let mut ple = Vec::with_capacity(2);

    // Aggregate income per (income_account, cost_center) while preserving deterministic order.
    let mut income_buckets: BTreeMap<(String, String), Decimal> = BTreeMap::new();
    let mut distinct_income_accounts: Vec<String> = Vec::new();
    for line in &spec.lines {
        if !distinct_income_accounts.contains(&line.income_account) {
            distinct_income_accounts.push(line.income_account.clone());
        }
        *income_buckets
            .entry((line.income_account.clone(), line.cost_center.clone()))
            .or_insert(Decimal::ZERO) += line.base_net_amount;
    }
    let against_income = distinct_income_accounts.join(",");

    let payable = flt(spec.payable_total, prec, rm);

    // 1. Customer Receivable Debit
    if !payable.is_zero() {
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: Some(spec.due_date),
            account: spec.debit_to.clone(),
            account_currency: spec.currency.clone(),
            against: against_income,
            party_type: Some("Customer".to_string()),
            party: Some(spec.customer.clone()),
            voucher_type: "Sales Invoice".to_string(),
            voucher_no: spec.invoice_name.clone(),
            voucher_subtype: "Sales Invoice".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: Some("Sales Invoice".to_string()),
            against_voucher: Some(spec.invoice_name.clone()),
            voucher_detail_no: None,
            debit: payable,
            credit: Decimal::ZERO,
            cost_center: None,
            company: spec.company.clone(),
            remarks: None,
        });

        // PLE #1: Receivable creation
        ple.push(PendingPleEntry {
            posting_date: spec.posting_date,
            company: spec.company.clone(),
            account_type: "Receivable".to_string(),
            account: spec.debit_to.clone(),
            party_type: "Customer".to_string(),
            party: spec.customer.clone(),
            due_date: Some(spec.due_date),
            cost_center: None,
            voucher_type: "Sales Invoice".to_string(),
            voucher_no: spec.invoice_name.clone(),
            against_voucher_type: "Sales Invoice".to_string(),
            against_voucher_no: spec.invoice_name.clone(),
            amount: payable,
            account_currency: spec.currency.clone(),
            amount_in_account_currency: payable,
            remarks: None,
        });
    }

    // 2. Income Credit (per (income_account, cost_center))
    for ((income_account, cost_center), raw_amount) in income_buckets {
        let amt = flt(raw_amount, prec, rm);
        if amt.is_zero() {
            continue;
        }
        let (debit, credit) = if amt > Decimal::ZERO {
            (Decimal::ZERO, amt)
        } else {
            (-amt, Decimal::ZERO)
        };
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: None,
            account: income_account,
            account_currency: spec.currency.clone(),
            against: spec.customer.clone(),
            party_type: None,
            party: None,
            voucher_type: "Sales Invoice".to_string(),
            voucher_no: spec.invoice_name.clone(),
            voucher_subtype: "Sales Invoice".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: None,
            against_voucher: None,
            voucher_detail_no: None,
            debit,
            credit,
            cost_center: Some(cost_center),
            company: spec.company.clone(),
            remarks: None,
        });
    }

    // 3. Round Off (only if base_rounding_adjustment != 0)
    let round_adj = flt(spec.base_rounding_adjustment, prec, rm);
    if !round_adj.is_zero() {
        let round_account = spec
            .round_off_account
            .clone()
            .ok_or_else(|| EngineError::Validation("Round Off Account is required".to_string()))?;
        let round_cc = spec
            .round_off_cost_center
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                EngineError::Validation("Round Off Cost Center is required".to_string())
            })?;
        let (debit, credit) = if round_adj > Decimal::ZERO {
            (Decimal::ZERO, round_adj)
        } else {
            (-round_adj, Decimal::ZERO)
        };
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: None,
            account: round_account,
            account_currency: spec.currency.clone(),
            against: spec.customer.clone(),
            party_type: None,
            party: None,
            voucher_type: "Sales Invoice".to_string(),
            voucher_no: spec.invoice_name.clone(),
            voucher_subtype: "Sales Invoice".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: None,
            against_voucher: None,
            voucher_detail_no: None,
            debit,
            credit,
            cost_center: Some(round_cc),
            company: spec.company.clone(),
            remarks: None,
        });
    }

    // 4. POS Payment Settlement
    if spec.is_pos {
        let paid = flt(spec.paid_amount, prec, rm);
        if !paid.is_zero() {
            let mop_account = spec.mop_account.clone().ok_or_else(|| {
                EngineError::Validation("Mode of Payment account is required for POS".to_string())
            })?;

            // Receivable Settlement Credit
            gl.push(PendingGlEntry {
                posting_date: spec.posting_date,
                transaction_date: None,
                fiscal_year: spec.fiscal_year.clone(),
                due_date: None,
                account: spec.debit_to.clone(),
                account_currency: spec.currency.clone(),
                against: mop_account.clone(),
                party_type: Some("Customer".to_string()),
                party: Some(spec.customer.clone()),
                voucher_type: "Sales Invoice".to_string(),
                voucher_no: spec.invoice_name.clone(),
                voucher_subtype: "Sales Invoice".to_string(),
                transaction_currency: spec.currency.clone(),
                against_voucher_type: Some("Sales Invoice".to_string()),
                against_voucher: Some(spec.invoice_name.clone()),
                voucher_detail_no: None,
                debit: Decimal::ZERO,
                credit: paid,
                cost_center: None,
                company: spec.company.clone(),
                remarks: None,
            });

            // Mode of Payment (Cash/Bank) Debit
            gl.push(PendingGlEntry {
                posting_date: spec.posting_date,
                transaction_date: None,
                fiscal_year: spec.fiscal_year.clone(),
                due_date: None,
                account: mop_account,
                account_currency: spec.currency.clone(),
                against: spec.customer.clone(),
                party_type: None,
                party: None,
                voucher_type: "Sales Invoice".to_string(),
                voucher_no: spec.invoice_name.clone(),
                voucher_subtype: "Sales Invoice".to_string(),
                transaction_currency: spec.currency.clone(),
                against_voucher_type: None,
                against_voucher: None,
                voucher_detail_no: None,
                debit: paid,
                credit: Decimal::ZERO,
                cost_center: None,
                company: spec.company.clone(),
                remarks: None,
            });

            // PLE #2: Receivable Settlement (-paid; due_date and cost_center are None like ERPNext!)
            ple.push(PendingPleEntry {
                posting_date: spec.posting_date,
                company: spec.company.clone(),
                account_type: "Receivable".to_string(),
                account: spec.debit_to.clone(),
                party_type: "Customer".to_string(),
                party: spec.customer.clone(),
                due_date: None,
                cost_center: None,
                voucher_type: "Sales Invoice".to_string(),
                voucher_no: spec.invoice_name.clone(),
                against_voucher_type: "Sales Invoice".to_string(),
                against_voucher_no: spec.invoice_name.clone(),
                amount: -paid,
                account_currency: spec.currency.clone(),
                amount_in_account_currency: -paid,
                remarks: None,
            });
        }
    }

    // 5. Perpetual Inventory (Warehouse Stock Credit + COGS Debit)
    // Exact match to ERPNext `StockController.get_gl_entries` + `merge_similar_entries`:
    // ERPNext calls `flt(sle.stock_value_difference, precision)` on the SIGNED (negative for sales)
    // value BEFORE negating for COGS, which matters for `.xx5` ties under `Banker's Rounding (legacy)`!
    if spec.enable_perpetual_inventory {
        let mut stock_credit_by_key: BTreeMap<(String, String), (Decimal, Vec<String>)> =
            BTreeMap::new();
        let mut cogs_debit_by_key: BTreeMap<(String, String), (Decimal, Vec<String>)> =
            BTreeMap::new();

        for line in &spec.lines {
            let signed_rounded = flt(line.stock_value_difference, prec, rm);
            let cogs_val = clean_zero(-signed_rounded);
            if cogs_val.is_zero() {
                continue;
            }
            let wh_entry = stock_credit_by_key
                .entry((line.warehouse_account.clone(), line.cost_center.clone()))
                .or_insert_with(|| (Decimal::ZERO, Vec::new()));
            wh_entry.0 += cogs_val;
            if !wh_entry.1.contains(&line.expense_account) {
                wh_entry.1.push(line.expense_account.clone());
            }

            let cogs_entry = cogs_debit_by_key
                .entry((line.expense_account.clone(), line.cost_center.clone()))
                .or_insert_with(|| (Decimal::ZERO, Vec::new()));
            cogs_entry.0 += cogs_val;
            if !cogs_entry.1.contains(&line.warehouse_account) {
                cogs_entry.1.push(line.warehouse_account.clone());
            }
        }

        // Emit Stock Credit(s) then COGS Debit(s) — exact order seen on live ACC-SINV-2026-317829!
        for ((wh_account, cost_center), (amount, against_list)) in stock_credit_by_key {
            let amt = clean_zero(flt(amount, prec, rm));
            if amt.is_zero() {
                continue;
            }
            let (debit, credit) = if amt > Decimal::ZERO {
                (Decimal::ZERO, amt)
            } else {
                (-amt, Decimal::ZERO)
            };
            gl.push(PendingGlEntry {
                posting_date: spec.posting_date,
                transaction_date: None,
                fiscal_year: spec.fiscal_year.clone(),
                due_date: None,
                account: wh_account,
                account_currency: spec.currency.clone(),
                against: against_list.join(", "),
                party_type: None,
                party: None,
                voucher_type: "Sales Invoice".to_string(),
                voucher_no: spec.invoice_name.clone(),
                voucher_subtype: "Sales Invoice".to_string(),
                transaction_currency: spec.currency.clone(),
                against_voucher_type: None,
                against_voucher: None,
                voucher_detail_no: None,
                debit,
                credit,
                cost_center: Some(cost_center),
                company: spec.company.clone(),
                remarks: Some("Accounting Entry for Stock".to_string()),
            });
        }

        for ((expense_account, cost_center), (amount, against_list)) in cogs_debit_by_key {
            let amt = clean_zero(flt(amount, prec, rm));
            if amt.is_zero() {
                continue;
            }
            let (debit, credit) = if amt > Decimal::ZERO {
                (amt, Decimal::ZERO)
            } else {
                (Decimal::ZERO, -amt)
            };
            gl.push(PendingGlEntry {
                posting_date: spec.posting_date,
                transaction_date: None,
                fiscal_year: spec.fiscal_year.clone(),
                due_date: None,
                account: expense_account,
                account_currency: spec.currency.clone(),
                against: against_list.join(", "),
                party_type: None,
                party: None,
                voucher_type: "Sales Invoice".to_string(),
                voucher_no: spec.invoice_name.clone(),
                voucher_subtype: "Sales Invoice".to_string(),
                transaction_currency: spec.currency.clone(),
                against_voucher_type: None,
                against_voucher: None,
                voucher_detail_no: None,
                debit,
                credit,
                cost_center: Some(cost_center),
                company: spec.company.clone(),
                remarks: Some("Accounting Entry for Stock".to_string()),
            });
        }
    }

    assert_gl_balanced(&gl)?;
    Ok((gl, ple))
}

/// Per-row outgoing and incoming SLE value differences for a Material Transfer `Stock Entry`.
#[derive(Debug, Clone, Copy)]
pub struct TransferGlRow {
    /// Outgoing SLE `stock_value_difference` (negative for outward transfer leg).
    pub out_stock_value_difference: Decimal,
    /// Incoming SLE `stock_value_difference` (positive for inward transfer leg).
    pub in_stock_value_difference: Decimal,
}

/// Inputs for Material Transfer Stock Entry GL entries.
#[derive(Debug, Clone)]
pub struct TransferGlSpec {
    pub company: String,
    pub currency: String,
    pub fiscal_year: String,
    pub posting_date: NaiveDate,
    pub stock_entry_name: String,
    pub source_warehouse_account: String,
    pub target_warehouse_account: String,
    pub stock_adjustment_account: String,
    pub cost_center: String,
    pub enable_perpetual_inventory: bool,
    pub currency_precision: i32,
    pub rounding_method: RoundingMethod,
    /// Per-row outgoing & incoming SLE `stock_value_difference` pairs.
    pub rows: Vec<TransferGlRow>,
}

/// Builds balanced Material Transfer GL entries from signed stock-ledger amounts.
/// A residual between distinct inventory accounts has an order-dependent ERPNext
/// counterpart. Native posting must check eligibility before using those entries.
pub fn build_transfer_gl(spec: &TransferGlSpec) -> Result<Vec<PendingGlEntry>, EngineError> {
    if !spec.enable_perpetual_inventory {
        return Ok(Vec::new());
    }

    let prec = Some(spec.currency_precision);
    let rm = spec.rounding_method;

    let mut source_credit = Decimal::ZERO;
    let mut target_debit = Decimal::ZERO;
    for row in &spec.rows {
        // Round SIGNED `stock_value_difference` first (matching `StockController.get_gl_entries`),
        // then negate the outgoing leg so `.xx5` ties match `Banker's Rounding (legacy)`!
        source_credit += -flt(row.out_stock_value_difference, prec, rm);
        target_debit += flt(row.in_stock_value_difference, prec, rm);
    }
    source_credit = clean_zero(flt(source_credit, prec, rm));
    target_debit = clean_zero(flt(target_debit, prec, rm));

    let mut gl = Vec::with_capacity(3);

    if spec.source_warehouse_account == spec.target_warehouse_account {
        // Same inventory account: net debit - credit; only emit if rounding residual != 0.
        let net = clean_zero(target_debit - source_credit);
        if net.is_zero() {
            return Ok(gl);
        }
        let (wh_debit, wh_credit, adj_debit, adj_credit) = if net > Decimal::ZERO {
            (net, Decimal::ZERO, Decimal::ZERO, net)
        } else {
            (Decimal::ZERO, -net, -net, Decimal::ZERO)
        };
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: None,
            account: spec.target_warehouse_account.clone(),
            account_currency: spec.currency.clone(),
            against: spec.stock_adjustment_account.clone(),
            party_type: None,
            party: None,
            voucher_type: "Stock Entry".to_string(),
            voucher_no: spec.stock_entry_name.clone(),
            voucher_subtype: "Material Transfer".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: None,
            against_voucher: None,
            voucher_detail_no: None,
            debit: wh_debit,
            credit: wh_credit,
            cost_center: Some(spec.cost_center.clone()),
            company: spec.company.clone(),
            remarks: Some("Accounting Entry for Stock".to_string()),
        });
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: None,
            account: spec.stock_adjustment_account.clone(),
            account_currency: spec.currency.clone(),
            against: spec.target_warehouse_account.clone(),
            party_type: None,
            party: None,
            voucher_type: "Stock Entry".to_string(),
            voucher_no: spec.stock_entry_name.clone(),
            voucher_subtype: "Material Transfer".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: None,
            against_voucher: None,
            voucher_detail_no: None,
            debit: adj_debit,
            credit: adj_credit,
            cost_center: Some(spec.cost_center.clone()),
            company: spec.company.clone(),
            remarks: Some("Accounting Entry for Stock".to_string()),
        });
        assert_gl_balanced(&gl)?;
        return Ok(gl);
    }

    if !target_debit.is_zero() {
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: None,
            account: spec.target_warehouse_account.clone(),
            account_currency: spec.currency.clone(),
            against: spec.stock_adjustment_account.clone(),
            party_type: None,
            party: None,
            voucher_type: "Stock Entry".to_string(),
            voucher_no: spec.stock_entry_name.clone(),
            voucher_subtype: "Material Transfer".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: None,
            against_voucher: None,
            voucher_detail_no: None,
            debit: target_debit,
            credit: Decimal::ZERO,
            cost_center: Some(spec.cost_center.clone()),
            company: spec.company.clone(),
            remarks: Some("Accounting Entry for Stock".to_string()),
        });
    }

    if !source_credit.is_zero() {
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: None,
            account: spec.source_warehouse_account.clone(),
            account_currency: spec.currency.clone(),
            against: spec.stock_adjustment_account.clone(),
            party_type: None,
            party: None,
            voucher_type: "Stock Entry".to_string(),
            voucher_no: spec.stock_entry_name.clone(),
            voucher_subtype: "Material Transfer".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: None,
            against_voucher: None,
            voucher_detail_no: None,
            debit: Decimal::ZERO,
            credit: source_credit,
            cost_center: Some(spec.cost_center.clone()),
            company: spec.company.clone(),
            remarks: Some("Accounting Entry for Stock".to_string()),
        });
    }

    let residual = clean_zero(target_debit - source_credit);
    if !residual.is_zero() {
        let (adj_debit, adj_credit) = if residual > Decimal::ZERO {
            (Decimal::ZERO, residual)
        } else {
            (-residual, Decimal::ZERO)
        };
        gl.push(PendingGlEntry {
            posting_date: spec.posting_date,
            transaction_date: None,
            fiscal_year: spec.fiscal_year.clone(),
            due_date: None,
            account: spec.stock_adjustment_account.clone(),
            account_currency: spec.currency.clone(),
            against: spec.source_warehouse_account.clone(),
            party_type: None,
            party: None,
            voucher_type: "Stock Entry".to_string(),
            voucher_no: spec.stock_entry_name.clone(),
            voucher_subtype: "Material Transfer".to_string(),
            transaction_currency: spec.currency.clone(),
            against_voucher_type: None,
            against_voucher: None,
            voucher_detail_no: None,
            debit: adj_debit,
            credit: adj_credit,
            cost_center: Some(spec.cost_center.clone()),
            company: spec.company.clone(),
            remarks: Some("Accounting Entry for Stock".to_string()),
        });
    }

    assert_gl_balanced(&gl)?;
    Ok(gl)
}

fn proven_transfer_adjustment_shape(
    spec: &TransferGlSpec,
    entries: &[PendingGlEntry],
) -> bool {
    if spec.source_warehouse_account == spec.target_warehouse_account
        || spec.stock_adjustment_account == spec.source_warehouse_account
        || spec.stock_adjustment_account == spec.target_warehouse_account
        || entries.len() != 3
    {
        return false;
    }
    let source_rows: Vec<_> = entries
        .iter()
        .filter(|row| row.account == spec.source_warehouse_account)
        .collect();
    let target_rows: Vec<_> = entries
        .iter()
        .filter(|row| row.account == spec.target_warehouse_account)
        .collect();
    let adjustment_rows: Vec<_> = entries
        .iter()
        .filter(|row| row.account == spec.stock_adjustment_account)
        .collect();
    if source_rows.len() != 1 || target_rows.len() != 1 || adjustment_rows.len() != 1 {
        return false;
    }
    let source = source_rows[0];
    let target = target_rows[0];
    let adjustment = adjustment_rows[0];
    source.debit == Decimal::ZERO
        && source.credit > Decimal::ZERO
        && target.debit > Decimal::ZERO
        && target.credit == Decimal::ZERO
        && ((adjustment.debit > Decimal::ZERO && adjustment.credit == Decimal::ZERO)
            || (adjustment.credit > Decimal::ZERO && adjustment.debit == Decimal::ZERO))
        && adjustment.against == spec.source_warehouse_account
}

pub(crate) fn build_native_transfer_gl(
    spec: &TransferGlSpec,
) -> Result<EngineOutcome<Vec<PendingGlEntry>>, EngineError> {
    let entries = build_transfer_gl(spec)?;
    if spec.source_warehouse_account != spec.target_warehouse_account
        && entries
            .iter()
            .any(|row| row.account == spec.stock_adjustment_account)
        && !proven_transfer_adjustment_shape(spec, &entries)
    {
        return Ok(EngineOutcome::Fallback(
            FallbackReason::TransferAdjustmentAccountOrder,
        ));
    }
    Ok(EngineOutcome::Handled(entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn base_sale_spec(is_pos: bool, round_adj: Decimal) -> SaleGlSpec {
        let base_net = dec("76.18");
        let payable = base_net + round_adj;
        SaleGlSpec {
            company: "Khit Me Distribution".to_string(),
            currency: "USD".to_string(),
            fiscal_year: "2026".to_string(),
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            due_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            invoice_name: "ACC-SINV-2026-317830".to_string(),
            customer: "KM-CUST-0030".to_string(),
            debit_to: "Debtors - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
            round_off_account: Some("Round Off - KMD".to_string()),
            round_off_cost_center: Some("Main - KMD".to_string()),
            payable_total: payable,
            base_rounding_adjustment: round_adj,
            is_pos,
            mop_account: if is_pos {
                Some("Cash - KMD".to_string())
            } else {
                None
            },
            paid_amount: if is_pos { payable } else { Decimal::ZERO },
            enable_perpetual_inventory: true,
            currency_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
            lines: vec![SaleGlLine {
                income_account: "Sales - KMD".to_string(),
                expense_account: "Cost of Goods Sold - KMD".to_string(),
                warehouse_account: "Stock - Shop 1 - KMD".to_string(),
                cost_center: "Main - KMD".to_string(),
                base_net_amount: base_net,
                stock_value_difference: dec("-58.21"),
            }],
        }
    }

    #[test]
    fn credit_sale_produces_4_gl_and_1_ple_balanced() {
        let (gl, ple) = build_sale_gl_and_ple(&base_sale_spec(false, Decimal::ZERO)).unwrap();
        assert_eq!(gl.len(), 4);
        assert_eq!(ple.len(), 1);
        assert_eq!(ple[0].amount, dec("76.18"));
        assert_gl_balanced(&gl).unwrap();
        assert_eq!(gl[0].account, "Debtors - KMD");
        assert_eq!(gl[0].debit, dec("76.18"));
        assert_eq!(gl[1].account, "Sales - KMD");
        assert_eq!(gl[1].credit, dec("76.18"));
        assert_eq!(gl[2].account, "Stock - Shop 1 - KMD");
        assert_eq!(gl[2].credit, dec("58.21"));
        assert_eq!(gl[3].account, "Cost of Goods Sold - KMD");
        assert_eq!(gl[3].debit, dec("58.21"));
    }

    #[test]
    fn pos_cash_sale_with_round_off_produces_7_gl_and_2_ple_balanced() {
        let (gl, ple) = build_sale_gl_and_ple(&base_sale_spec(true, dec("0.02"))).unwrap();
        assert_eq!(gl.len(), 7);
        assert_eq!(ple.len(), 2);
        assert_eq!(ple[0].amount, dec("76.20"));
        assert_eq!(ple[1].amount, dec("-76.20"));
        assert_gl_balanced(&gl).unwrap();
        let round_gl = gl.iter().find(|r| r.account == "Round Off - KMD").unwrap();
        assert_eq!(round_gl.credit, dec("0.02"));
        let cash_gl = gl.iter().find(|r| r.account == "Cash - KMD").unwrap();
        assert_eq!(cash_gl.debit, dec("76.20"));
        assert_eq!(cash_gl.cost_center, None);
        assert_eq!(gl[0].cost_center, None); // Debtors Debit
        assert_eq!(ple[0].cost_center, None);
        assert_eq!(ple[0].due_date, Some(NaiveDate::from_ymd_opt(2026, 12, 5).unwrap()));
        assert_eq!(ple[1].cost_center, None);
        assert_eq!(ple[1].due_date, None); // POS settlement PLE due_date is None!
    }

    #[test]
    fn negative_half_cent_sle_diff_rounds_signed_matching_erpnext_legacy() {
        // Under Banker's Rounding (legacy), flt(-12.345, 2) == -12.34 (rounds toward +inf),
        // so ERPNext StockController.get_gl_entries books COGS = -(-12.34) = 12.34, NOT 12.35!
        let mut spec = base_sale_spec(false, Decimal::ZERO);
        spec.lines[0].stock_value_difference = dec("-12.345");
        let (gl, _) = build_sale_gl_and_ple(&spec).unwrap();
        assert_gl_balanced(&gl).unwrap();
        let cogs = gl.iter().find(|r| r.account == "Cost of Goods Sold - KMD").unwrap();
        let stock = gl.iter().find(|r| r.account == "Stock - Shop 1 - KMD").unwrap();
        assert_eq!(cogs.debit, dec("12.34"));
        assert_eq!(stock.credit, dec("12.34"));
    }

    #[test]
    fn material_transfer_uses_stock_adjustment_against() {
        let spec = TransferGlSpec {
            company: "Khit Me Distribution".to_string(),
            currency: "USD".to_string(),
            fiscal_year: "2026".to_string(),
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            stock_entry_name: "MAT-STE-2026-08216".to_string(),
            source_warehouse_account: "Stock - Dist Hub 1 - KMD".to_string(),
            target_warehouse_account: "Stock - Shop 1 - KMD".to_string(),
            stock_adjustment_account: "Stock Adjustment - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
            enable_perpetual_inventory: true,
            currency_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
            rows: vec![
                TransferGlRow {
                    out_stock_value_difference: dec("-26.46"),
                    in_stock_value_difference: dec("26.46"),
                },
                TransferGlRow {
                    out_stock_value_difference: dec("-13.54"),
                    in_stock_value_difference: dec("13.54"),
                },
            ],
        };
        let gl = build_transfer_gl(&spec).unwrap();
        assert_eq!(gl.len(), 2);
        assert_gl_balanced(&gl).unwrap();
        assert_eq!(gl[0].account, "Stock - Shop 1 - KMD");
        assert_eq!(gl[0].debit, dec("40.00"));
        assert_eq!(gl[0].against, "Stock Adjustment - KMD");
        assert_eq!(gl[1].account, "Stock - Dist Hub 1 - KMD");
        assert_eq!(gl[1].credit, dec("40.00"));
        assert!(matches!(
            build_native_transfer_gl(&spec).unwrap(),
            EngineOutcome::Handled(_)
        ));
        assert_eq!(gl[1].against, "Stock Adjustment - KMD");
    }

    #[test]
    fn material_transfer_with_1_cent_sle_residual_emits_stock_adjustment_row() {
        // Exact scenario from oracle_vectors.json::direct_transfer_10_lines:
        // out rounds to 0.74, in rounds to 0.75 -> 0.01 credit to Stock Adjustment - KMD.
        let spec = TransferGlSpec {
            company: "Khit Me Distribution".to_string(),
            currency: "USD".to_string(),
            fiscal_year: "2026".to_string(),
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            stock_entry_name: "MAT-STE-2026-08216".to_string(),
            source_warehouse_account: "Stock - Dist Hub 1 - KMD".to_string(),
            target_warehouse_account: "Stock - Shop 2 - KMD".to_string(),
            stock_adjustment_account: "Stock Adjustment - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
            enable_perpetual_inventory: true,
            currency_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
            rows: vec![TransferGlRow {
                out_stock_value_difference: dec("-0.744"),
                in_stock_value_difference: dec("0.7452"),
            }],
        };
        let gl = build_transfer_gl(&spec).unwrap();
        assert_eq!(gl.len(), 3);
        assert_gl_balanced(&gl).unwrap();
        assert_eq!(gl[0].account, "Stock - Shop 2 - KMD");
        assert_eq!(gl[0].debit, dec("0.75"));
        assert_eq!(gl[1].account, "Stock - Dist Hub 1 - KMD");
        assert_eq!(gl[1].credit, dec("0.74"));
        assert_eq!(gl[2].account, "Stock Adjustment - KMD");
        assert_eq!(gl[2].credit, dec("0.01"));
        assert_eq!(gl[2].against, "Stock - Dist Hub 1 - KMD");
        assert!(matches!(
            build_native_transfer_gl(&spec).unwrap(),
            EngineOutcome::Handled(_)
        ));
        let mut reversed = spec;
        reversed.rows[0].in_stock_value_difference = dec("0.73");
        assert!(matches!(
            build_native_transfer_gl(&reversed).unwrap(),
            EngineOutcome::Handled(ref entries)
                if entries.iter().any(|row| row.account == "Stock Adjustment - KMD"
                    && row.debit == dec("0.01")
                    && row.against == "Stock - Dist Hub 1 - KMD")
        ));
        reversed.target_warehouse_account = reversed.source_warehouse_account.clone();
        assert!(matches!(
            build_native_transfer_gl(&reversed).unwrap(),
            EngineOutcome::Handled(entries) if entries.len() == 2
        ));
    }

    #[test]
    fn transfer_adjustment_shape_fails_closed_on_collision_or_unexpected_rows() {
        let mut spec = TransferGlSpec {
            company: "Khit Me Distribution".to_string(),
            currency: "USD".to_string(),
            fiscal_year: "2026".to_string(),
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            stock_entry_name: "MAT-STE-2026-08216".to_string(),
            source_warehouse_account: "Stock - Dist Hub 1 - KMD".to_string(),
            target_warehouse_account: "Stock - Shop 2 - KMD".to_string(),
            stock_adjustment_account: "Stock Adjustment - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
            enable_perpetual_inventory: true,
            currency_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
            rows: vec![TransferGlRow {
                out_stock_value_difference: dec("-0.744"),
                in_stock_value_difference: dec("0.7452"),
            }],
        };
        let entries = build_transfer_gl(&spec).unwrap();
        assert!(proven_transfer_adjustment_shape(&spec, &entries));

        let mut extra_rows = entries.clone();
        extra_rows.push(extra_rows[0].clone());
        assert!(!proven_transfer_adjustment_shape(&spec, &extra_rows));

        spec.stock_adjustment_account = spec.source_warehouse_account.clone();
        assert!(matches!(
            build_native_transfer_gl(&spec).unwrap(),
            EngineOutcome::Fallback(FallbackReason::TransferAdjustmentAccountOrder)
        ));
    }

    #[test]
    fn same_account_transfer_emits_zero_gl_rows() {
        let spec = TransferGlSpec {
            company: "Khit Me Distribution".to_string(),
            currency: "USD".to_string(),
            fiscal_year: "2026".to_string(),
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            stock_entry_name: "MAT-STE-2026-08217".to_string(),
            source_warehouse_account: "Stock In Hand - KMD".to_string(),
            target_warehouse_account: "Stock In Hand - KMD".to_string(),
            stock_adjustment_account: "Stock Adjustment - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
            enable_perpetual_inventory: true,
            currency_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
            rows: vec![TransferGlRow {
                out_stock_value_difference: dec("-26.46"),
                in_stock_value_difference: dec("26.46"),
            }],
        };
        assert!(build_transfer_gl(&spec).unwrap().is_empty());
    }
}
