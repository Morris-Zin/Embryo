//! Strict Fail-Closed Set A Precondition Gate.
//!
//! Every single check in `khitmee-edge-contract.md` §3.1 and `verifier` audit #22 §1 is
//! evaluated purely over the locked transaction snapshot. If ANY precondition fails,
//! `DirectLedgerEngine` rolls back the MariaDB transaction (0 writes, 0 `tabSeries` burn)
//! and returns `EngineOutcome::Fallback(reason)` so `khitmee-edge` transparently proxies
//! the exact original HTTP request to the unmodified ERPNext Oracle.

use chrono::{NaiveDate, NaiveDateTime};
use khitmee_proto::{
    AuthContext, EngineError, FallbackReason, RoundingMethod, TransferMode, ValuationMethod,
    wire::{SubmitSaleRequest, SubmitTransferRequest, VoucherItemInput},
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct AccountSnapshot {
    pub account_type: String,
    pub report_type: String,
    pub is_group: bool,
    pub disabled: bool,
    pub is_frozen: bool,
    pub account_currency: String,
    pub balance_must_be: String,
}

#[derive(Debug, Clone)]
pub struct GlobalAndCompanySnapshot {
    pub company: String,
    pub company_currency: String,
    pub company_valuation_method: Option<String>,
    pub enable_perpetual_inventory: bool,
    pub enable_item_wise_inventory_account: bool,
    pub default_receivable_account: Option<String>,
    pub default_income_account: Option<String>,
    pub default_expense_account: Option<String>,
    pub default_inventory_account: Option<String>,
    pub stock_adjustment_account: Option<String>,
    pub round_off_account: Option<String>,
    pub round_off_cost_center: Option<String>,
    pub cost_center: Option<String>,
    pub default_letter_head: Option<String>,
    pub sample_retention_warehouse: Option<String>,
    pub reporting_currency: Option<String>,
    pub currency_fraction: Option<String>,
    pub currency_fraction_units: Option<i32>,
    pub allow_negative_stock: bool,
    pub auto_insert_price_list_rate_if_missing: bool,
    pub update_existing_price_list_rate: bool,
    pub stock_frozen_upto_days: i32,
    pub allow_multiple_items: bool,
    pub validate_selling_price: bool,
    pub so_required: bool,
    pub dn_required: bool,
    pub enable_discount_accounting: bool,
    pub sales_update_each_transaction: bool,
    pub disable_rounded_total: bool,
    pub smallest_currency_fraction_value: Decimal,
    pub currency_precision: i32,
    pub float_precision: i32,
    pub profit_day_currency_precision: i32,
    pub profit_day_float_precision: i32,
    pub rounding_method: RoundingMethod,
    pub acc_frozen_upto: Option<NaiveDate>,
    pub stock_frozen_upto: Option<NaiveDate>,
    pub accounting_period_closed: bool,
    pub period_or_stock_closing_exists: bool,
    pub disabled_or_frozen_accounts: BTreeSet<String>,
    pub company_accounts: Option<BTreeMap<String, AccountSnapshot>>,
    pub valid_cost_centers: Option<BTreeSet<String>>,
    pub fiscal_year: Option<String>,
    pub active_pricing_rules_exist: bool,
    pub active_accounting_dimensions_exist: bool,
    pub default_sales_tax_template_exists: bool,
    pub item_group_tax_templates_exist: bool,
    pub company_has_credit_limit: bool,
    pub company_payment_terms: Option<String>,
    pub naming_series_customized: bool,
    pub active_server_script_or_workflow_exists: bool,
    pub governance_or_allocation_rule_exists: bool,
}

#[derive(Debug, Clone)]
pub struct CustomerSnapshot {
    pub name: String,
    pub customer_name: String,
    pub customer_group: Option<String>,
    pub territory: Option<String>,
    pub default_currency: Option<String>,
    pub disabled: bool,
    pub is_frozen: bool,
    pub on_hold: bool,
    pub release_date: Option<NaiveDate>,
    pub is_internal_customer: bool,
    pub represents_company: Option<String>,
    pub loyalty_program: Option<String>,
    pub payment_terms: Option<String>,
    pub default_sales_partner: Option<String>,
    pub tax_category: Option<String>,
    pub tax_withholding_category: Option<String>,
    pub tax_withholding_group: Option<String>,
    pub language: Option<String>,
    pub has_credit_limit: bool,
    pub has_party_account_override: bool,
    pub has_party_specific_item: bool,
    pub has_allowed_company_restriction: bool,
    pub has_sales_team: bool,
}

/// Warehouse master loaded inside the transaction.
#[derive(Debug, Clone)]
pub struct WarehouseSnapshot {
    pub name: String,
    pub company: String,
    pub is_group: bool,
    pub disabled: bool,
    pub account: Option<String>,
    pub parent_warehouse: Option<String>,
    pub warehouse_type: Option<String>,
}

/// Price List master loaded inside the transaction.
#[derive(Debug, Clone)]
pub struct PriceListSnapshot {
    pub name: String,
    pub selling: bool,
    pub enabled: bool,
    pub currency: Option<String>,
    pub price_not_uom_dependent: bool,
}

/// Mode of Payment + Company account loaded inside the transaction.
#[derive(Debug, Clone)]
pub struct ModeOfPaymentSnapshot {
    pub name: String,
    pub enabled: bool,
    pub payment_type: Option<String>,
    pub default_account: Option<String>,
    pub account_currency: Option<String>,
}

/// Item master + per-item Set A exclusion flags loaded inside the transaction.
#[derive(Debug, Clone)]
pub struct ItemSnapshot {
    pub name: String,
    pub item_code: String,
    pub item_name: String,
    pub description: Option<String>,
    pub item_group: Option<String>,
    pub brand: Option<String>,
    pub stock_uom: String,
    pub disabled: bool,
    pub end_of_life: Option<NaiveDate>,
    pub has_variants: bool,
    pub is_stock_item: bool,
    pub is_sales_item: bool,
    pub is_fixed_asset: bool,
    pub has_serial_no: bool,
    pub has_batch_no: bool,
    pub allow_negative_stock: bool,
    pub enable_deferred_revenue: bool,
    pub valuation_method: Option<String>,
    pub grant_commission: bool,
    pub max_discount: Decimal,
    pub delivered_by_supplier: bool,
    pub inspection_required_before_delivery: bool,
    pub is_customer_provided_item: bool,
    pub image: Option<String>,
    pub company_total_stock: Option<Decimal>,
    pub barcode: Option<String>,
    pub income_account_override: Option<String>,
    pub expense_account_override: Option<String>,
    pub selling_cost_center_override: Option<String>,
    pub buying_cost_center_override: Option<String>,
    pub has_group_or_brand_default_override: bool,
    pub has_item_tax_template: bool,
    pub is_product_bundle: bool,
}

#[derive(Debug, Clone)]
pub struct ItemPriceCandidate {
    pub item_code: String,
    pub uom: Option<String>,
    pub customer: Option<String>,
    pub currency: Option<String>,
    pub packing_unit: i32,
    pub price_list_rate: Decimal,
    pub valid_from: Option<NaiveDate>,
    pub modified: Option<NaiveDateTime>,
}

/// Pre-transaction Bin + prior SLE state for a locked `(item_code, warehouse)`.
#[derive(Debug, Clone)]
pub struct BinAndSleSnapshot {
    pub bin_name: String,
    pub actual_qty: Decimal,
    pub ordered_qty: Decimal,
    pub indented_qty: Decimal,
    pub planned_qty: Decimal,
    pub reserved_qty: Decimal,
    pub reserved_qty_for_production: Decimal,
    pub reserved_qty_for_sub_contract: Decimal,
    pub reserved_qty_for_production_plan: Decimal,
    pub valuation_rate: Decimal,
    pub stock_value: Decimal,
    pub prev_sle_qty: Option<Decimal>,
    pub prev_sle_valuation_rate: Option<Decimal>,
    pub prev_sle_stock_value: Option<Decimal>,
    pub prev_sle_stock_queue: Option<String>,
    pub has_future_sle: bool,
    pub has_active_stock_reservation: bool,
    pub has_adjustment_sle: bool,
}

/// Complete locked snapshot for `submit_sale` Set A gate validation.
#[derive(Debug, Clone)]
pub struct SaleGateSnapshot {
    pub posting_date: NaiveDate,
    pub global: GlobalAndCompanySnapshot,
    pub warehouse: Option<WarehouseSnapshot>,
    pub customer: Option<CustomerSnapshot>,
    pub price_list: Option<PriceListSnapshot>,
    pub payment_mode: Option<ModeOfPaymentSnapshot>,
    pub items: BTreeMap<String, ItemSnapshot>,
    /// Keyed by `(item_code, uom) -> conversion_factor`.
    pub uom_conversions: BTreeMap<(String, String), Decimal>,
    /// Keyed by `uom -> must_be_whole_number`.
    pub uom_whole_number: BTreeMap<String, bool>,
    /// Ordered by `modified DESC` matching ERPNext `Item Price` lookup.
    pub item_prices: Vec<ItemPriceCandidate>,
    /// Keyed by `(item_code, warehouse)`.
    pub bins: BTreeMap<(String, String), BinAndSleSnapshot>,
    /// Selected warehouses and their ancestor chain, keyed by warehouse name.
    pub warehouses: BTreeMap<String, WarehouseSnapshot>,
}

/// Complete locked snapshot for `submit_transfer` Set A gate validation.
#[derive(Debug, Clone)]
pub struct TransferGateSnapshot {
    pub posting_date: NaiveDate,
    pub global: GlobalAndCompanySnapshot,
    pub source_warehouse: Option<WarehouseSnapshot>,
    pub target_warehouse: Option<WarehouseSnapshot>,
    pub items: BTreeMap<String, ItemSnapshot>,
    pub uom_conversions: BTreeMap<(String, String), Decimal>,
    pub uom_whole_number: BTreeMap<String, bool>,
    pub bins: BTreeMap<(String, String), BinAndSleSnapshot>,
    /// Selected warehouses and their ancestor chains, keyed by warehouse name.
    pub warehouses: BTreeMap<String, WarehouseSnapshot>,
}

/// Validated, resolved per-line sale data produced by `validate_sale_set_a`.
#[derive(Debug, Clone)]
pub struct ValidatedSaleLine {
    pub idx: i32,
    pub item_code: String,
    pub item_name: String,
    pub description: String,
    pub item_group: Option<String>,
    pub brand: Option<String>,
    pub barcode: Option<String>,
    pub qty: Decimal,
    pub uom: String,
    pub stock_uom: String,
    pub conversion_factor: Decimal,
    pub stock_qty: Decimal,
    pub price_list_rate: Decimal,
    pub rate: Decimal,
    pub valuation_method: ValuationMethod,
    pub income_account: String,
    pub expense_account: String,
    pub warehouse_account: String,
    pub cost_center: String,
    pub grant_commission: bool,
}

/// Validated, resolved per-line transfer data produced by `validate_transfer_set_a`.
#[derive(Debug, Clone)]
pub struct ValidatedTransferLine {
    pub idx: i32,
    pub item_code: String,
    pub item_name: String,
    pub description: String,
    pub item_group: Option<String>,
    pub barcode: Option<String>,
    pub qty: Decimal,
    pub uom: String,
    pub stock_uom: String,
    pub conversion_factor: Decimal,
    pub transfer_qty: Decimal,
    pub valuation_method: ValuationMethod,
}

/// Quick auth & basic request sanity gate (pre-transaction).
///
/// Returns:
/// - `Err(EngineError::Permission)` for Guest/disabled user
/// - `Err(EngineError::Validation)` for invalid basic inputs (empty items, non-positive qty)
/// - `Ok(Some(FallbackReason))` if user has restricted permissions/hooks -> fail closed to Oracle
/// - `Ok(None)` if eligible to proceed into Set A transaction.
pub fn precheck_auth_and_items(
    auth: &AuthContext,
    items: &[VoucherItemInput],
    required_doctypes: &[&str],
) -> Result<Option<FallbackReason>, EngineError> {
    if auth.is_guest() || !auth.enabled {
        return Err(EngineError::Permission(
            "Please log in to use the counter.".to_string(),
        ));
    }

    if items.is_empty() {
        return Err(EngineError::Validation(
            "At least one item is required".to_string(),
        ));
    }
    for row in items {
        let code = row.item_code.trim();
        if code.is_empty() {
            return Err(EngineError::Validation(
                "Item Code is required in every row".to_string(),
            ));
        }
        if row.qty <= Decimal::ZERO {
            return Err(EngineError::Validation(format!(
                "Qty must be positive for item {code}"
            )));
        }
    }

    if !auth.is_administrator() {
        if auth.is_restricted
            || auth.has_item_permission_restrictions()
            || !auth.user_permissions.is_empty()
        {
            return Ok(Some(FallbackReason::RestrictedUserPermissions));
        }
        for dt in required_doctypes {
            if auth.has_user_permissions_for(dt) {
                return Ok(Some(FallbackReason::RestrictedUserPermissions));
            }
        }
    }

    Ok(None)
}

fn validate_ledger_precision(
    settings: &GlobalAndCompanySnapshot,
    quantities: &[Decimal],
) -> Result<(), FallbackReason> {
    if quantities
        .iter()
        .any(|qty| qty.normalize().scale() as i32 > settings.profit_day_float_precision)
    {
        return Err(FallbackReason::UnknownEdgeCase(
            "stock_qty_exceeds_ledger_precision".into(),
        ));
    }
    Ok(())
}

/// Validate EVERY Set A precondition for `submit_sale` against the locked snapshot.
///
/// On ANY violation, returns `Err(FallbackReason)` so caller rolls back cleanly with 0 writes.
pub fn validate_sale_set_a(
    req: &SubmitSaleRequest,
    snap: &SaleGateSnapshot,
) -> Result<Vec<ValidatedSaleLine>, FallbackReason> {
    let g = &snap.global;

    // 1. Perpetual inventory & accounting environment checks
    if !g.enable_perpetual_inventory {
        return Err(FallbackReason::UnknownEdgeCase(
            "perpetual_inventory_disabled".to_string(),
        ));
    }
    if g.enable_item_wise_inventory_account {
        return Err(FallbackReason::UnknownEdgeCase(
            "item_wise_inventory_account".to_string(),
        ));
    }
    if g.allow_negative_stock {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }
    if g.active_accounting_dimensions_exist
        || g.naming_series_customized
        || g.active_server_script_or_workflow_exists
        || g.governance_or_allocation_rule_exists
        || g.validate_selling_price
        || g.so_required
        || g.dn_required
        || g.sales_update_each_transaction
        || (req.override_rate && g.update_existing_price_list_rate)
    {
        return Err(FallbackReason::CustomDocTypeHooks);
    }
    if g.default_sales_tax_template_exists
        || g.item_group_tax_templates_exist
        || non_empty(g.company_payment_terms.as_deref()).is_some()
        || (req.override_rate && g.enable_discount_accounting)
    {
        return Err(FallbackReason::TaxesOrDiscountsPresent);
    }
    if let Some(rep_ccy) = non_empty(g.reporting_currency.as_deref())
        && rep_ccy != g.company_currency
    {
        return Err(FallbackReason::MultiCurrency);
    }
    if g.active_pricing_rules_exist {
        return Err(FallbackReason::PricingRulesActive);
    }
    if g.acc_frozen_upto.is_some_and(|d| snap.posting_date <= d)
        || g.stock_frozen_upto.is_some_and(|d| snap.posting_date <= d)
        || g.stock_frozen_upto_days > 0
        || g.accounting_period_closed
        || g.period_or_stock_closing_exists
    {
        return Err(FallbackReason::PeriodOrStockFrozen);
    }
    if g.fiscal_year.as_deref().unwrap_or("").is_empty() {
        return Err(FallbackReason::PeriodOrStockFrozen);
    }
    let debit_to = non_empty(g.default_receivable_account.as_deref())
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    validate_touched_account(g, debit_to, AccountRole::Receivable)?;
    if !g.disable_rounded_total {
        let round_off = non_empty(g.round_off_account.as_deref())
            .ok_or(FallbackReason::MissingBinOrMasterData)?;
        let round_cc = non_empty(g.round_off_cost_center.as_deref())
            .ok_or(FallbackReason::MissingBinOrMasterData)?;
        validate_touched_account(g, round_off, AccountRole::Standard)?;
        validate_touched_cost_center(g, round_cc)?;
    }
    let default_income = non_empty(g.default_income_account.as_deref())
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    let default_expense = non_empty(g.default_expense_account.as_deref())
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    let default_cc = non_empty(g.cost_center.as_deref())
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    validate_touched_cost_center(g, default_cc)?;

    let wh = snap
        .warehouse
        .as_ref()
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    if wh.disabled || wh.is_group || wh.company != g.company {
        return Err(FallbackReason::MissingBinOrMasterData);
    }
    if non_empty(g.sample_retention_warehouse.as_deref()) == Some(wh.name.as_str()) {
        return Err(FallbackReason::CustomDocTypeHooks);
    }
    let wh_account = resolve_warehouse_account(
        wh,
        &snap.warehouses,
        g.default_inventory_account.as_deref(),
    )
    .ok_or(FallbackReason::MissingBinOrMasterData)?;
    validate_touched_account(g, wh_account.as_str(), AccountRole::Standard)?;

    let cust = snap
        .customer
        .as_ref()
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    if cust.disabled
        || cust.is_frozen
        || (cust.on_hold && cust.release_date.is_none_or(|d| d > snap.posting_date))
    {
        return Err(FallbackReason::MissingBinOrMasterData);
    }
    if cust.is_internal_customer || non_empty(cust.represents_company.as_deref()).is_some() {
        return Err(FallbackReason::UnknownEdgeCase(
            "internal_customer".to_string(),
        ));
    }
    if non_empty(cust.loyalty_program.as_deref()).is_some()
        || non_empty(cust.payment_terms.as_deref()).is_some()
        || non_empty(cust.default_sales_partner.as_deref()).is_some()
        || non_empty(cust.tax_category.as_deref()).is_some()
        || non_empty(cust.tax_withholding_category.as_deref()).is_some()
        || non_empty(cust.tax_withholding_group.as_deref()).is_some()
    {
        return Err(FallbackReason::TaxesOrDiscountsPresent);
    }
    if cust.has_party_account_override
        || cust.has_party_specific_item
        || cust.has_allowed_company_restriction
        || cust.has_sales_team
    {
        return Err(FallbackReason::CustomDocTypeHooks);
    }
    if cust.has_credit_limit || g.company_has_credit_limit {
        return Err(FallbackReason::UnknownEdgeCase(
            "customer_credit_limit".to_string(),
        ));
    }
    if let Some(cust_ccy) = non_empty(cust.default_currency.as_deref())
        && cust_ccy != g.company_currency
    {
        return Err(FallbackReason::MultiCurrency);
    }

    // 4. Price List checks
    let pl = snap
        .price_list
        .as_ref()
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    if !pl.enabled || !pl.selling {
        return Err(FallbackReason::MissingBinOrMasterData);
    }
    if let Some(pl_ccy) = non_empty(pl.currency.as_deref())
        && pl_ccy != g.company_currency
    {
        return Err(FallbackReason::MultiCurrency);
    }

    // 5. Mode of Payment checks (#22 §1)
    let is_pos = req
        .payment_mode
        .as_deref()
        .is_some_and(|m| !m.trim().is_empty());
    if is_pos {
        let mop = snap
            .payment_mode
            .as_ref()
            .ok_or(FallbackReason::MissingBinOrMasterData)?;
        let mop_acct = non_empty(mop.default_account.as_deref())
            .ok_or(FallbackReason::MissingBinOrMasterData)?;
        if !mop.enabled {
            return Err(FallbackReason::MissingBinOrMasterData);
        }
        validate_touched_account(g, mop_acct, AccountRole::Standard)?;
        if let Some(acct_ccy) = non_empty(mop.account_currency.as_deref())
            && acct_ccy != g.company_currency
        {
            return Err(FallbackReason::MultiCurrency);
        }
    }

    let mut seen_item_codes: BTreeSet<&str> = BTreeSet::new();
    let mut cumulative_stock_qty: BTreeMap<(&str, &str), Decimal> = BTreeMap::new();
    let mut validated = Vec::with_capacity(req.items.len());

    for (i, row) in req.items.iter().enumerate() {
        let code = row.item_code.trim();
        let is_duplicate_item = !seen_item_codes.insert(code);
        if is_duplicate_item && !g.allow_multiple_items {
            return Err(FallbackReason::UnknownEdgeCase(
                "duplicate_item_not_allowed".to_string(),
            ));
        }
        if row.qty != crate::rounding::flt(row.qty, Some(g.float_precision), g.rounding_method) {
            return Err(FallbackReason::UnknownEdgeCase(
                "qty_exceeds_float_precision".to_string(),
            ));
        }
        let item = snap
            .items
            .get(code)
            .ok_or(FallbackReason::MissingBinOrMasterData)?;

        if item.disabled
            || item.has_variants
            || !item.is_sales_item
            || item.delivered_by_supplier
            || item.inspection_required_before_delivery
            || item.is_customer_provided_item
            || item.end_of_life.is_some_and(|eol| eol <= snap.posting_date)
        {
            return Err(FallbackReason::MissingBinOrMasterData);
        }
        if req.override_rate && item.max_discount > Decimal::ZERO {
            return Err(FallbackReason::TaxesOrDiscountsPresent);
        }
        if !item.is_stock_item || item.is_fixed_asset {
            return Err(FallbackReason::NonStockItem);
        }
        if item.has_serial_no || item.has_batch_no {
            return Err(FallbackReason::TrackedStockItem);
        }
        if item.allow_negative_stock {
            return Err(FallbackReason::NegativeStockOrZeroBalance);
        }
        if item.is_product_bundle {
            return Err(FallbackReason::ProductBundle);
        }
        if item.has_item_tax_template || item.enable_deferred_revenue {
            return Err(FallbackReason::TaxesOrDiscountsPresent);
        }
        if item.has_group_or_brand_default_override {
            return Err(FallbackReason::CustomDocTypeHooks);
        }

        let val_method_str = non_empty(item.valuation_method.as_deref())
            .or_else(|| non_empty(g.company_valuation_method.as_deref()));
        let valuation_method = ValuationMethod::from_erpnext_str(val_method_str)
            .ok_or(FallbackReason::UnsupportedValuationMethod)?;
        if is_duplicate_item && valuation_method == ValuationMethod::Fifo {
            return Err(FallbackReason::UnknownEdgeCase(
                "duplicate_fifo_item_in_voucher".to_string(),
            ));
        }

        // UOM & conversion factor (#22 §1)
        let uom = row
            .uom
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&item.stock_uom)
            .to_string();
        let conversion_factor = if uom == item.stock_uom {
            Decimal::ONE
        } else {
            *snap
                .uom_conversions
                .get(&(code.to_string(), uom.clone()))
                .filter(|cf| **cf > Decimal::ZERO)
                .ok_or(FallbackReason::MissingBinOrMasterData)?
        };
        // Enforce `tabUOM.must_be_whole_number` for both transaction UOM and stock UOM
        if snap.uom_whole_number.get(&uom).copied().unwrap_or(false) && !row.qty.fract().is_zero() {
            return Err(FallbackReason::UnknownEdgeCase(
                "uom_must_be_whole_number".to_string(),
            ));
        }
        let stock_qty = crate::valuation::compute_stock_qty(
            row.qty,
            conversion_factor,
            g.float_precision,
            g.rounding_method,
        );
        if stock_qty <= Decimal::ZERO {
            return Err(FallbackReason::UnknownEdgeCase(
                "non_positive_stock_qty".to_string(),
            ));
        }
        if snap
            .uom_whole_number
            .get(&item.stock_uom)
            .copied()
            .unwrap_or(false)
            && !stock_qty.fract().is_zero()
        {
            return Err(FallbackReason::UnknownEdgeCase(
                "stock_uom_must_be_whole_number".to_string(),
            ));
        }

        // Resolve Item Price (and check packing_unit == 0)
        let resolved_pl_rate = resolve_item_price(
            &snap.item_prices,
            code,
            &uom,
            &item.stock_uom,
            &cust.name,
            &g.company_currency,
            conversion_factor,
            !pl.price_not_uom_dependent,
        )?;

        let (price_list_rate, rate) = if req.override_rate
            && let Some(override_r) = row.rate
        {
            let pl_raw = resolved_pl_rate.ok_or(FallbackReason::MissingBinOrMasterData)?;
            let pl_rate =
                crate::rounding::flt(pl_raw, Some(g.currency_precision), g.rounding_method);
            let rounded_override =
                crate::rounding::flt(override_r, Some(g.currency_precision), g.rounding_method);
            (pl_rate, rounded_override)
        } else {
            let pl_raw = resolved_pl_rate.ok_or(FallbackReason::MissingBinOrMasterData)?;
            let pl_rate =
                crate::rounding::flt(pl_raw, Some(g.currency_precision), g.rounding_method);
            (pl_rate, pl_rate)
        };

        // Fail closed if rate <= 0 (#22 §1)
        if rate <= Decimal::ZERO {
            return Err(FallbackReason::UnknownEdgeCase(
                "non_positive_rate".to_string(),
            ));
        }

        // Bin + future SLE + reservation + adjustment SLE + Bin/SLE drift checks
        let bin_key = (code.to_string(), wh.name.clone());
        let bin = snap
            .bins
            .get(&bin_key)
            .ok_or(FallbackReason::MissingBinOrMasterData)?;
        if bin.has_future_sle {
            return Err(FallbackReason::FutureSlePresent);
        }
        if bin.has_active_stock_reservation {
            return Err(FallbackReason::StockReservationActive);
        }
        if bin.has_adjustment_sle {
            return Err(FallbackReason::ActiveStockReconciliationAdjustment);
        }
        if has_bin_sle_drift(bin) {
            return Err(FallbackReason::UnknownEdgeCase(
                "bin_sle_qty_drift".to_string(),
            ));
        }

        validate_ledger_precision(g, &[stock_qty, bin.actual_qty])?;
        let total_needed = cumulative_stock_qty
            .entry((code, wh.name.as_str()))
            .or_insert(Decimal::ZERO);
        *total_needed += stock_qty;
        if *total_needed > bin.actual_qty {
            return Err(FallbackReason::NegativeStockOrZeroBalance);
        }

        let income_account = non_empty(item.income_account_override.as_deref())
            .unwrap_or(default_income)
            .to_string();
        let expense_account = non_empty(item.expense_account_override.as_deref())
            .unwrap_or(default_expense)
            .to_string();
        validate_touched_account(g, income_account.as_str(), AccountRole::Standard)?;
        validate_touched_account(g, expense_account.as_str(), AccountRole::Standard)?;
        let cost_center = non_empty(item.selling_cost_center_override.as_deref())
            .unwrap_or(default_cc)
            .to_string();
        validate_touched_cost_center(g, cost_center.as_str())?;

        validated.push(ValidatedSaleLine {
            idx: (i + 1) as i32,
            item_code: item.item_code.clone(),
            item_name: item.item_name.clone(),
            description: item
                .description
                .clone()
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| item.item_name.clone()),
            item_group: item.item_group.clone(),
            brand: item.brand.clone(),
            barcode: item.barcode.clone(),
            qty: row.qty,
            uom,
            stock_uom: item.stock_uom.clone(),
            conversion_factor,
            stock_qty,
            price_list_rate,
            rate,
            valuation_method,
            income_account,
            expense_account,
            warehouse_account: wh_account.clone(),
            cost_center,
            grant_commission: item.grant_commission,
        });
    }

    Ok(validated)
}

/// Validate EVERY Set A precondition for `submit_transfer` against the locked snapshot.
pub fn validate_transfer_set_a(
    req: &SubmitTransferRequest,
    snap: &TransferGateSnapshot,
) -> Result<Vec<ValidatedTransferLine>, FallbackReason> {
    // Only `direct` transfers run on Set A fast path; `dispatch` & `receive` delegate to Oracle (#22 §1).
    if req.transfer_mode != TransferMode::Direct {
        return Err(FallbackReason::UnsupportedTransferMode);
    }

    let g = &snap.global;
    if !g.enable_perpetual_inventory {
        return Err(FallbackReason::UnknownEdgeCase(
            "perpetual_inventory_disabled".to_string(),
        ));
    }
    if g.enable_item_wise_inventory_account {
        return Err(FallbackReason::UnknownEdgeCase(
            "item_wise_inventory_account".to_string(),
        ));
    }
    if g.allow_negative_stock {
        return Err(FallbackReason::NegativeStockOrZeroBalance);
    }
    if g.active_accounting_dimensions_exist
        || g.naming_series_customized
        || g.active_server_script_or_workflow_exists
        || g.governance_or_allocation_rule_exists
    {
        return Err(FallbackReason::CustomDocTypeHooks);
    }
    if let Some(rep_ccy) = non_empty(g.reporting_currency.as_deref())
        && rep_ccy != g.company_currency
    {
        return Err(FallbackReason::MultiCurrency);
    }
    if g.acc_frozen_upto.is_some_and(|d| snap.posting_date <= d)
        || g.stock_frozen_upto.is_some_and(|d| snap.posting_date <= d)
        || g.stock_frozen_upto_days > 0
        || g.accounting_period_closed
        || g.period_or_stock_closing_exists
    {
        return Err(FallbackReason::PeriodOrStockFrozen);
    }
    if g.fiscal_year.as_deref().unwrap_or("").is_empty() {
        return Err(FallbackReason::PeriodOrStockFrozen);
    }
    let stock_adj = non_empty(g.stock_adjustment_account.as_deref())
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    validate_touched_account(g, stock_adj, AccountRole::StockAdjustment)?;
    let default_cc = non_empty(g.cost_center.as_deref())
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    validate_touched_cost_center(g, default_cc)?;

    let src = snap
        .source_warehouse
        .as_ref()
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    let dst = snap
        .target_warehouse
        .as_ref()
        .ok_or(FallbackReason::MissingBinOrMasterData)?;
    if src.disabled || src.is_group || dst.disabled || dst.is_group {
        return Err(FallbackReason::MissingBinOrMasterData);
    }
    if src.name == dst.name || src.company != dst.company || src.company != g.company {
        return Err(FallbackReason::UnsupportedTransferMode);
    }
    if let Some(sample_wh) = non_empty(g.sample_retention_warehouse.as_deref())
        && (sample_wh == src.name || sample_wh == dst.name)
    {
        return Err(FallbackReason::CustomDocTypeHooks);
    }
    let src_acct = resolve_warehouse_account(
        src,
        &snap.warehouses,
        g.default_inventory_account.as_deref(),
    )
    .ok_or(FallbackReason::MissingBinOrMasterData)?;
    let dst_acct = resolve_warehouse_account(
        dst,
        &snap.warehouses,
        g.default_inventory_account.as_deref(),
    )
    .ok_or(FallbackReason::MissingBinOrMasterData)?;
    validate_touched_account(g, src_acct.as_str(), AccountRole::Standard)?;
    validate_touched_account(g, dst_acct.as_str(), AccountRole::Standard)?;

    let mut seen_item_codes: BTreeSet<&str> = BTreeSet::new();
    let mut cumulative_source_qty: BTreeMap<&str, Decimal> = BTreeMap::new();
    let mut validated = Vec::with_capacity(req.items.len());

    for (i, row) in req.items.iter().enumerate() {
        let code = row.item_code.trim();
        let is_duplicate_item = !seen_item_codes.insert(code);
        if row.qty != crate::rounding::flt(row.qty, Some(g.float_precision), g.rounding_method) {
            return Err(FallbackReason::UnknownEdgeCase(
                "qty_exceeds_float_precision".to_string(),
            ));
        }
        let item = snap
            .items
            .get(code)
            .ok_or(FallbackReason::MissingBinOrMasterData)?;

        if item.disabled
            || item.has_variants
            || item.is_customer_provided_item
            || item.end_of_life.is_some_and(|eol| eol <= snap.posting_date)
        {
            return Err(FallbackReason::MissingBinOrMasterData);
        }
        if !item.is_stock_item || item.is_fixed_asset {
            return Err(FallbackReason::NonStockItem);
        }
        if item.has_serial_no || item.has_batch_no {
            return Err(FallbackReason::TrackedStockItem);
        }
        if item.allow_negative_stock {
            return Err(FallbackReason::NegativeStockOrZeroBalance);
        }
        if item.has_group_or_brand_default_override
            || non_empty(item.expense_account_override.as_deref()).is_some()
            || non_empty(item.selling_cost_center_override.as_deref()).is_some()
            || non_empty(item.buying_cost_center_override.as_deref()).is_some()
        {
            return Err(FallbackReason::CustomDocTypeHooks);
        }

        let val_method_str = non_empty(item.valuation_method.as_deref())
            .or_else(|| non_empty(g.company_valuation_method.as_deref()));
        let valuation_method = ValuationMethod::from_erpnext_str(val_method_str)
            .ok_or(FallbackReason::UnsupportedValuationMethod)?;
        if is_duplicate_item && valuation_method == ValuationMethod::Fifo {
            return Err(FallbackReason::UnknownEdgeCase(
                "duplicate_fifo_item_in_voucher".to_string(),
            ));
        }

        let uom = row
            .uom
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&item.stock_uom)
            .to_string();
        let conversion_factor = if uom == item.stock_uom {
            Decimal::ONE
        } else {
            *snap
                .uom_conversions
                .get(&(code.to_string(), uom.clone()))
                .filter(|cf| **cf > Decimal::ZERO)
                .ok_or(FallbackReason::MissingBinOrMasterData)?
        };
        if snap.uom_whole_number.get(&uom).copied().unwrap_or(false) && !row.qty.fract().is_zero() {
            return Err(FallbackReason::UnknownEdgeCase(
                "uom_must_be_whole_number".to_string(),
            ));
        }
        let transfer_qty = crate::valuation::compute_stock_qty(
            row.qty,
            conversion_factor,
            g.float_precision,
            g.rounding_method,
        );
        if transfer_qty <= Decimal::ZERO {
            return Err(FallbackReason::UnknownEdgeCase(
                "non_positive_transfer_qty".to_string(),
            ));
        }
        if snap
            .uom_whole_number
            .get(&item.stock_uom)
            .copied()
            .unwrap_or(false)
            && !transfer_qty.fract().is_zero()
        {
            return Err(FallbackReason::UnknownEdgeCase(
                "stock_uom_must_be_whole_number".to_string(),
            ));
        }

        // Both source and target Bins must exist and be free of future SLEs / reservations / adjustments.
        let src_bin = snap
            .bins
            .get(&(code.to_string(), src.name.clone()))
            .ok_or(FallbackReason::MissingBinOrMasterData)?;
        let dst_bin = snap
            .bins
            .get(&(code.to_string(), dst.name.clone()))
            .ok_or(FallbackReason::MissingBinOrMasterData)?;
        if src_bin.has_future_sle || dst_bin.has_future_sle {
            return Err(FallbackReason::FutureSlePresent);
        }
        if src_bin.has_active_stock_reservation || dst_bin.has_active_stock_reservation {
            return Err(FallbackReason::StockReservationActive);
        }
        if src_bin.has_adjustment_sle || dst_bin.has_adjustment_sle {
            return Err(FallbackReason::ActiveStockReconciliationAdjustment);
        }
        if has_bin_sle_drift(src_bin) || has_bin_sle_drift(dst_bin) {
            return Err(FallbackReason::UnknownEdgeCase(
                "bin_sle_qty_drift".to_string(),
            ));
        }

        validate_ledger_precision(g, &[transfer_qty, src_bin.actual_qty, dst_bin.actual_qty])?;
        let needed = cumulative_source_qty
            .entry(code)
            .or_insert(Decimal::ZERO);
        *needed += transfer_qty;
        if *needed > src_bin.actual_qty {
            return Err(FallbackReason::NegativeStockOrZeroBalance);
        }

        validated.push(ValidatedTransferLine {
            idx: (i + 1) as i32,
            item_code: item.item_code.clone(),
            item_name: item.item_name.clone(),
            description: item
                .description
                .clone()
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| item.item_name.clone()),
            item_group: item.item_group.clone(),
            barcode: item.barcode.clone(),
            qty: row.qty,
            uom,
            stock_uom: item.stock_uom.clone(),
            conversion_factor,
            transfer_qty,
            valuation_method,
        });
    }

    Ok(validated)
}

/// Resolve selling `Item Price` with ERPNext's requested-UOM then stock-UOM fallback.
/// Rejects `packing_unit > 0` by returning `Err(FallbackReason)`!
fn resolve_item_price(
    candidates: &[ItemPriceCandidate],
    item_code: &str,
    requested_uom: &str,
    stock_uom: &str,
    customer: &str,
    company_currency: &str,
    conversion_factor: Decimal,
    scale_stock_rate: bool,
) -> Result<Option<Decimal>, FallbackReason> {
    let matching: Vec<&ItemPriceCandidate> = candidates
        .iter()
        .filter(|p| p.item_code == item_code)
        .collect();
    if matching.is_empty() {
        return Ok(None);
    }

    if matching.iter().any(|p| {
        p.currency
            .as_deref()
            .map(str::trim)
            .is_some_and(|c| !c.is_empty() && !c.eq_ignore_ascii_case(company_currency))
    }) {
        return Err(FallbackReason::MultiCurrency);
    }

    if matching.iter().any(|p| p.packing_unit != 0) {
        return Err(FallbackReason::UnknownEdgeCase(
            "packing_unit_price".to_string(),
        ));
    }

    fn select_price<'a>(
        rows: &[&'a ItemPriceCandidate],
        uom: &str,
        customer: &str,
    ) -> Option<&'a ItemPriceCandidate> {
        let mut eligible: Vec<&'a ItemPriceCandidate> = rows
            .iter()
            .copied()
            .filter(|p| {
                let c = p.customer.as_deref().map(str::trim).unwrap_or("");
                c == customer || c.is_empty()
            })
            .collect();
        eligible.sort_by(|a, b| {
            let a_cust = a.customer.as_deref().map(str::trim).unwrap_or("");
            let b_cust = b.customer.as_deref().map(str::trim).unwrap_or("");
            let a_uom = a.uom.as_deref().map(str::trim).unwrap_or("");
            let b_uom = b.uom.as_deref().map(str::trim).unwrap_or("");
            b_cust
                .cmp(a_cust)
                .then_with(|| b.valid_from.cmp(&a.valid_from))
                .then_with(|| (b_uom == uom).cmp(&(a_uom == uom)))
                .then_with(|| b_uom.cmp(a_uom))
                .then_with(|| b.modified.cmp(&a.modified))
        });
        eligible.into_iter().next()
    }

    let requested_rows: Vec<&ItemPriceCandidate> = matching
        .iter()
        .copied()
        .filter(|p| {
            let u = p.uom.as_deref().map(str::trim).unwrap_or("");
            u.is_empty() || u == requested_uom
        })
        .collect();
    let mut selected = select_price(&requested_rows, requested_uom, customer);

    if selected.is_none() && requested_uom != stock_uom {
        let stock_rows: Vec<&ItemPriceCandidate> = matching
            .iter()
            .copied()
            .filter(|p| {
                let u = p.uom.as_deref().map(str::trim).unwrap_or("");
                u.is_empty() || u == stock_uom
            })
            .collect();
        selected = select_price(&stock_rows, stock_uom, customer);
    }

    if let Some(p) = selected {
        let price_uom = p.uom.as_deref().map(str::trim).unwrap_or("");
        if scale_stock_rate
            && requested_uom != stock_uom
            && (price_uom.is_empty() || price_uom == stock_uom)
        {
            return Ok(Some(p.price_list_rate * conversion_factor));
        }
        return Ok(Some(p.price_list_rate));
    }

    Ok(None)
}

/// Canonical deduplicated sorted item codes (for Item-before-Bin locking).
pub fn ordered_item_codes<'a>(items: impl IntoIterator<Item = &'a VoucherItemInput>) -> Vec<String> {
    let set: BTreeSet<String> = items
        .into_iter()
        .map(|i| i.item_code.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    set.into_iter().collect()
}

/// Canonical deduplicated sorted `(item_code, warehouse)` pairs (for Item-before-Bin locking).
pub fn ordered_bin_pairs(
    item_codes: &[String],
    warehouses: &[&str],
) -> Vec<(String, String)> {
    let mut set: BTreeSet<(String, String)> = BTreeSet::new();
    for code in item_codes {
        for wh in warehouses {
            let w = wh.trim();
            if !code.is_empty() && !w.is_empty() {
                set.insert((code.clone(), w.to_string()));
            }
        }
    }
    set.into_iter().collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountRole {
    Standard,
    Receivable,
    StockAdjustment,
}

fn validate_touched_account(
    g: &GlobalAndCompanySnapshot,
    account_name: &str,
    role: AccountRole,
) -> Result<(), FallbackReason> {
    if g.disabled_or_frozen_accounts.contains(account_name) {
        return Err(FallbackReason::PeriodOrStockFrozen);
    }
    let Some(accounts) = g.company_accounts.as_ref() else {
        return Ok(());
    };
    let Some(acct) = accounts.get(account_name) else {
        return Err(FallbackReason::MissingBinOrMasterData);
    };
    if acct.disabled || acct.is_frozen {
        return Err(FallbackReason::PeriodOrStockFrozen);
    }
    if acct.is_group || !acct.balance_must_be.trim().is_empty() {
        return Err(FallbackReason::CustomDocTypeHooks);
    }
    if !acct.account_currency.trim().is_empty() && acct.account_currency.trim() != g.company_currency {
        return Err(FallbackReason::MultiCurrency);
    }
    match role {
        AccountRole::Standard => {}
        AccountRole::Receivable => {
            if acct.account_type.trim() != "Receivable"
                || acct.report_type.trim() != "Balance Sheet"
            {
                return Err(FallbackReason::CustomDocTypeHooks);
            }
        }
        AccountRole::StockAdjustment => {
            if acct.account_type.trim() == "Stock" {
                return Err(FallbackReason::CustomDocTypeHooks);
            }
        }
    }
    Ok(())
}

fn validate_touched_cost_center(
    g: &GlobalAndCompanySnapshot,
    cost_center_name: &str,
) -> Result<(), FallbackReason> {
    let Some(valid_ccs) = g.valid_cost_centers.as_ref() else {
        return Ok(());
    };
    if !valid_ccs.contains(cost_center_name) {
        return Err(FallbackReason::MissingBinOrMasterData);
    }
    Ok(())
}

#[inline]
fn non_empty(opt: Option<&str>) -> Option<&str> {
    opt.map(str::trim).filter(|s| !s.is_empty())
}

pub fn resolve_warehouse_account(
    warehouse: &WarehouseSnapshot,
    warehouses: &BTreeMap<String, WarehouseSnapshot>,
    default_inventory_account: Option<&str>,
) -> Option<String> {
    if let Some(account) = non_empty(warehouse.account.as_deref()) {
        return Some(account.to_string());
    }

    let mut parent_name = non_empty(warehouse.parent_warehouse.as_deref());
    let mut seen = BTreeSet::new();
    while let Some(name) = parent_name {
        if !seen.insert(name.to_string()) {
            return None;
        }
        let parent = warehouses.get(name)?;
        if parent.company != warehouse.company {
            return None;
        }
        if let Some(account) = non_empty(parent.account.as_deref()) {
            return Some(account.to_string());
        }
        parent_name = non_empty(parent.parent_warehouse.as_deref());
    }

    non_empty(default_inventory_account).map(str::to_string)
}

/// Fail-closed check for Bin vs latest SLE drift (#53 finding #5b):
/// - If a prior SLE exists, its `qty_after_transaction` must equal `tabBin.actual_qty`.
/// - If no prior SLE exists, `tabBin.actual_qty` must be zero.
#[inline]
fn has_bin_sle_drift(bin: &BinAndSleSnapshot) -> bool {
    match bin.prev_sle_qty {
        Some(prev_q) => prev_q != bin.actual_qty,
        None => !bin.actual_qty.is_zero(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_proto::PrinterType;
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn sample_global() -> GlobalAndCompanySnapshot {
        GlobalAndCompanySnapshot {
            company: "Khit Me Distribution".to_string(),
            company_currency: "USD".to_string(),
            company_valuation_method: Some("FIFO".to_string()),
            enable_perpetual_inventory: true,
            enable_item_wise_inventory_account: false,
            default_receivable_account: Some("Debtors - KMD".to_string()),
            default_income_account: Some("Sales - KMD".to_string()),
            default_expense_account: Some("Cost of Goods Sold - KMD".to_string()),
            default_inventory_account: Some("Stock In Hand - KMD".to_string()),
            stock_adjustment_account: Some("Stock Adjustment - KMD".to_string()),
            round_off_account: Some("Round Off - KMD".to_string()),
            round_off_cost_center: Some("Main - KMD".to_string()),
            cost_center: Some("Main - KMD".to_string()),
            default_letter_head: None,
            sample_retention_warehouse: None,
            reporting_currency: None,
            currency_fraction: None,
            currency_fraction_units: None,
            allow_negative_stock: false,
            auto_insert_price_list_rate_if_missing: false,
            update_existing_price_list_rate: false,
            stock_frozen_upto_days: 0,
            allow_multiple_items: true,
            validate_selling_price: false,
            so_required: false,
            dn_required: false,
            enable_discount_accounting: false,
            sales_update_each_transaction: false,
            disable_rounded_total: false,
            smallest_currency_fraction_value: dec("0.01"),
            currency_precision: 2,
            float_precision: 3,
            profit_day_currency_precision: 3,
            profit_day_float_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
            acc_frozen_upto: None,
            stock_frozen_upto: None,
            accounting_period_closed: false,
            period_or_stock_closing_exists: false,
            disabled_or_frozen_accounts: BTreeSet::new(),
            company_accounts: None,
            valid_cost_centers: None,
            fiscal_year: Some("2026".to_string()),
            active_pricing_rules_exist: false,
            active_accounting_dimensions_exist: false,
            default_sales_tax_template_exists: false,
            item_group_tax_templates_exist: false,
            company_has_credit_limit: false,
            company_payment_terms: None,
            naming_series_customized: false,
            active_server_script_or_workflow_exists: false,
            governance_or_allocation_rule_exists: false,
        }
    }

    fn sample_sale_snap() -> (SubmitSaleRequest, SaleGateSnapshot) {
        let req = SubmitSaleRequest {
            client_voucher_id: "cv-1".to_string(),
            warehouse: "Shop 1 - KMD".to_string(),
            customer: "KM-CUST-0030".to_string(),
            price_list: "Standard Selling".to_string(),
            items: vec![VoucherItemInput {
                item_code: "KM-00001".to_string(),
                qty: dec("2"),
                uom: Some("Nos".to_string()),
                rate: None,
            }],
            payment_mode: Some("Cash".to_string()),
            printer_type: PrinterType::Voucher,
            override_rate: false,
            displayed_terms: None,
            corrects_client_voucher_id: None,
        };
        let mut items = BTreeMap::new();
        items.insert(
            "KM-00001".to_string(),
            ItemSnapshot {
                name: "KM-00001".to_string(),
                item_code: "KM-00001".to_string(),
                item_name: "Test Item".to_string(),
                description: Some("Test Item".to_string()),
                item_group: Some("Products".to_string()),
                brand: None,
                stock_uom: "Nos".to_string(),
                disabled: false,
                end_of_life: None,
                has_variants: false,
                is_stock_item: true,
                is_sales_item: true,
                is_fixed_asset: false,
                has_serial_no: false,
                has_batch_no: false,
                allow_negative_stock: false,
                enable_deferred_revenue: false,
                valuation_method: None,
                grant_commission: true,
                max_discount: Decimal::ZERO,
                delivered_by_supplier: false,
                inspection_required_before_delivery: false,
                is_customer_provided_item: false,
                image: None,
                company_total_stock: None,
                barcode: None,
                income_account_override: None,
                expense_account_override: None,
                selling_cost_center_override: None,
                buying_cost_center_override: None,
                has_group_or_brand_default_override: false,
                has_item_tax_template: false,
                is_product_bundle: false,
            },
        );
        let mut bins = BTreeMap::new();
        bins.insert(
            ("KM-00001".to_string(), "Shop 1 - KMD".to_string()),
            BinAndSleSnapshot {
                bin_name: "bin1234567".to_string(),
                actual_qty: dec("10"),
                ordered_qty: Decimal::ZERO,
                indented_qty: Decimal::ZERO,
                planned_qty: Decimal::ZERO,
                reserved_qty: Decimal::ZERO,
                reserved_qty_for_production: Decimal::ZERO,
                reserved_qty_for_sub_contract: Decimal::ZERO,
                reserved_qty_for_production_plan: Decimal::ZERO,
                valuation_rate: dec("25"),
                stock_value: dec("250"),
                prev_sle_qty: Some(dec("10")),
                prev_sle_valuation_rate: Some(dec("25")),
                prev_sle_stock_value: Some(dec("250")),
                prev_sle_stock_queue: Some("[[10.0, 25.0]]".to_string()),
                has_future_sle: false,
                has_active_stock_reservation: false,
                has_adjustment_sle: false,
            },
        );
        let warehouse = WarehouseSnapshot {
            name: "Shop 1 - KMD".to_string(),
            company: "Khit Me Distribution".to_string(),
            is_group: false,
            disabled: false,
            account: Some("Stock - Shop 1 - KMD".to_string()),
            parent_warehouse: None,
            warehouse_type: None,
        };
        let mut warehouses = BTreeMap::new();
        warehouses.insert(warehouse.name.clone(), warehouse.clone());
        let snap = SaleGateSnapshot {
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            global: sample_global(),
            warehouse: Some(warehouse),
            customer: Some(CustomerSnapshot {
                name: "KM-CUST-0030".to_string(),
                customer_name: "Customer 30".to_string(),
                customer_group: Some("Commercial".to_string()),
                territory: Some("All Territories".to_string()),
                default_currency: Some("USD".to_string()),
                disabled: false,
                is_frozen: false,
                on_hold: false,
                release_date: None,
                is_internal_customer: false,
                represents_company: None,
                loyalty_program: None,
                payment_terms: None,
                default_sales_partner: None,
                tax_category: None,
                tax_withholding_category: None,
                tax_withholding_group: None,
                language: None,
                has_credit_limit: false,
                has_party_account_override: false,
                has_party_specific_item: false,
                has_allowed_company_restriction: false,
                has_sales_team: false,
            }),
            price_list: Some(PriceListSnapshot {
                name: "Standard Selling".to_string(),
                selling: true,
                enabled: true,
                currency: Some("USD".to_string()),
                price_not_uom_dependent: false,
            }),
            payment_mode: Some(ModeOfPaymentSnapshot {
                name: "Cash".to_string(),
                enabled: true,
                payment_type: Some("Cash".to_string()),
                default_account: Some("Cash - KMD".to_string()),
                account_currency: Some("USD".to_string()),
            }),
            items,
            uom_conversions: BTreeMap::new(),
            uom_whole_number: BTreeMap::new(),
            item_prices: vec![ItemPriceCandidate {
                item_code: "KM-00001".to_string(),
                uom: Some("Nos".to_string()),
                customer: None,
                currency: Some("USD".to_string()),
                packing_unit: 0,
                price_list_rate: dec("38.09"),
                valid_from: None,
                modified: None,
            }],
            bins,
            warehouses,
        };
        (req, snap)
    }

    #[test]
    fn clean_set_a_sale_passes_gate() {
        let (req, snap) = sample_sale_snap();
        let lines = validate_sale_set_a(&req, &snap).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].rate, dec("38.09"));
        assert_eq!(lines[0].stock_qty, dec("2"));
        assert_eq!(lines[0].warehouse_account, "Stock - Shop 1 - KMD");
    }

    #[test]
    fn sale_requires_ledger_precision_for_the_remaining_stock() {
        let (mut req, mut snap) = sample_sale_snap();
        req.items[0].qty = dec("9.996");
        snap.global.profit_day_float_precision = 3;
        let line = validate_sale_set_a(&req, &snap).unwrap().remove(0);
        assert_eq!(line.stock_qty, dec("9.996"));
        let bin = snap.bins.values().next().unwrap();
        let mut state = crate::valuation::WarehouseValuationState::from_prev_sle(
            bin.actual_qty,
            bin.valuation_rate,
            bin.stock_value,
            bin.prev_sle_stock_queue.as_deref(),
        )
        .unwrap();
        let ctx = crate::valuation::ValuationContext {
            valuation_method: line.valuation_method,
            currency_precision: snap.global.currency_precision,
            float_precision: snap.global.profit_day_float_precision,
            rounding_method: snap.global.rounding_method,
        };
        let sale = crate::valuation::process_outgoing(&mut state, line.stock_qty, ctx).unwrap();
        assert_eq!(sale.qty_after_transaction, dec("0.004"));
        assert_eq!(sale.stock_value, dec("0.10"));
        assert_eq!(sale.stock_value_difference, dec("-249.90"));

        snap.global.profit_day_float_precision = 2;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase("stock_qty_exceeds_ledger_precision".into())
        );
    }

    #[test]
    fn sale_requires_ledger_precision_for_the_opening_balance() {
        let (req, mut snap) = sample_sale_snap();
        let bin = snap.bins.values_mut().next().unwrap();
        bin.actual_qty = dec("10.004");
        bin.prev_sle_qty = Some(bin.actual_qty);
        bin.prev_sle_stock_queue = Some("[[10.004, 25]]".into());
        bin.stock_value = dec("250.10");
        bin.prev_sle_stock_value = Some(bin.stock_value);
        snap.global.profit_day_float_precision = 2;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase("stock_qty_exceeds_ledger_precision".into())
        );
    }

    #[test]
    fn transfer_requires_ledger_precision_after_unit_conversion() {
        let (sale, mut snap) = sample_sale_snap();
        let mut target = snap.warehouse.clone().unwrap();
        target.name = "Shop 2 - KMD".into();
        target.account = Some("Stock - Shop 2 - KMD".into());
        let mut target_bin = snap.bins.values().next().unwrap().clone();
        target_bin.bin_name = "target".into();
        let code = sale.items[0].item_code.clone();
        snap.bins
            .insert((code.clone(), target.name.clone()), target_bin);
        snap.warehouses.insert(target.name.clone(), target.clone());
        let req = SubmitTransferRequest {
            client_voucher_id: "tr-fraction".into(),
            source_warehouse: sale.warehouse,
            target_warehouse: target.name.clone(),
            transfer_mode: TransferMode::Direct,
            outgoing_stock_entry: None,
            items: vec![VoucherItemInput {
                item_code: code.clone(),
                qty: Decimal::ONE,
                uom: Some("Sample".into()),
                rate: None,
            }],
            printer_type: PrinterType::Voucher,
        };
        let mut transfer = TransferGateSnapshot {
            posting_date: snap.posting_date,
            global: snap.global,
            source_warehouse: snap.warehouse,
            target_warehouse: Some(target),
            items: snap.items,
            uom_conversions: BTreeMap::from([((code, "Sample".into()), dec("0.004"))]),
            uom_whole_number: snap.uom_whole_number,
            bins: snap.bins,
            warehouses: snap.warehouses,
        };
        transfer.global.profit_day_float_precision = 3;
        assert_eq!(
            validate_transfer_set_a(&req, &transfer).unwrap()[0].transfer_qty,
            dec("0.004")
        );
        transfer.global.profit_day_float_precision = 2;
        assert_eq!(
            validate_transfer_set_a(&req, &transfer).unwrap_err(),
            FallbackReason::UnknownEdgeCase("stock_qty_exceeds_ledger_precision".into())
        );
    }

    #[test]
    fn sale_stock_account_inherits_nearest_parent_warehouse_account() {
        let (req, mut snap) = sample_sale_snap();
        let parent = WarehouseSnapshot {
            name: "Stores Parent - KMD".to_string(),
            company: "Khit Me Distribution".to_string(),
            is_group: true,
            disabled: false,
            account: Some("Stock - Parent - KMD".to_string()),
            parent_warehouse: None,
            warehouse_type: None,
        };
        let warehouse = snap.warehouse.as_mut().unwrap();
        warehouse.account = None;
        warehouse.parent_warehouse = Some(parent.name.clone());
        snap.warehouses.insert(warehouse.name.clone(), warehouse.clone());
        snap.warehouses.insert(parent.name.clone(), parent);

        let lines = validate_sale_set_a(&req, &snap).unwrap();
        assert_eq!(lines[0].warehouse_account, "Stock - Parent - KMD");
    }

    #[test]
    fn item_wise_inventory_accounting_fails_closed_for_sale_and_transfer() {
        let (req, mut snap) = sample_sale_snap();
        snap.global.enable_item_wise_inventory_account = true;
        assert!(matches!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase(ref s) if s == "item_wise_inventory_account"
        ));

        let req = SubmitTransferRequest {
            client_voucher_id: "tr-1".to_string(),
            source_warehouse: "Dist Hub 1 - KMD".to_string(),
            target_warehouse: "Shop 1 - KMD".to_string(),
            transfer_mode: TransferMode::Direct,
            outgoing_stock_entry: None,
            items: vec![],
            printer_type: PrinterType::Voucher,
        };
        let snap = TransferGateSnapshot {
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            global: sample_global(),
            source_warehouse: None,
            target_warehouse: None,
            items: BTreeMap::new(),
            uom_conversions: BTreeMap::new(),
            uom_whole_number: BTreeMap::new(),
            bins: BTreeMap::new(),
            warehouses: BTreeMap::new(),
        };
        let mut snap = snap;
        snap.global.enable_item_wise_inventory_account = true;
        assert!(matches!(
            validate_transfer_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase(ref s) if s == "item_wise_inventory_account"
        ));
    }

    #[test]
    fn warehouse_account_resolution_fails_closed_on_cycle_or_missing_parent() {
        let (req, mut snap) = sample_sale_snap();
        let warehouse = snap.warehouse.as_mut().unwrap();
        warehouse.account = None;
        warehouse.parent_warehouse = Some("Missing Parent - KMD".to_string());
        snap.warehouses.insert(warehouse.name.clone(), warehouse.clone());
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::MissingBinOrMasterData
        );

        let parent = WarehouseSnapshot {
            name: "Missing Parent - KMD".to_string(),
            company: "Khit Me Distribution".to_string(),
            is_group: true,
            disabled: false,
            account: None,
            parent_warehouse: Some("Missing Parent - KMD".to_string()),
            warehouse_type: None,
        };
        snap.warehouses.insert(parent.name.clone(), parent);
        assert!(matches!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::MissingBinOrMasterData
        ));
    }

    #[test]
    fn requested_uom_price_beats_customer_stock_uom_price() {
        let prices = vec![
            ItemPriceCandidate {
                item_code: "KM-00001".to_string(),
                uom: Some("Nos".to_string()),
                customer: Some("KM-CUST-0030".to_string()),
                currency: Some("USD".to_string()),
                packing_unit: 0,
                price_list_rate: dec("500"),
                valid_from: None,
                modified: None,
            },
            ItemPriceCandidate {
                item_code: "KM-00001".to_string(),
                uom: Some("Box".to_string()),
                customer: None,
                currency: Some("USD".to_string()),
                packing_unit: 0,
                price_list_rate: dec("4500"),
                valid_from: None,
                modified: None,
            },
        ];

        let resolved = resolve_item_price(
            &prices,
            "KM-00001",
            "Box",
            "Nos",
            "KM-CUST-0030",
            "USD",
            dec("10"),
            true,
        )
        .unwrap();

        assert_eq!(resolved, Some(dec("4500")));
    }

    #[test]
    fn stock_uom_price_fallback_scales_to_requested_uom() {
        let prices = vec![ItemPriceCandidate {
            item_code: "KM-00001".to_string(),
            uom: Some("Nos".to_string()),
            customer: None,
            currency: Some("USD".to_string()),
            packing_unit: 0,
            price_list_rate: dec("500"),
            valid_from: None,
            modified: None,
        }];

        let resolved = resolve_item_price(
            &prices,
            "KM-00001",
            "Box",
            "Nos",
            "KM-CUST-0030",
            "USD",
            dec("10"),
            true,
        )
        .unwrap();

        assert_eq!(resolved, Some(dec("5000")));

        let resolved = resolve_item_price(
            &prices,
            "KM-00001",
            "Box",
            "Nos",
            "KM-CUST-0030",
            "USD",
            dec("10"),
            false,
        )
        .unwrap();

        assert_eq!(resolved, Some(dec("500")));
    }

    #[test]
    fn set_a_gate_fails_closed_on_every_exclusion() {
        // Tracked item
        let (req, mut snap) = sample_sale_snap();
        snap.items.get_mut("KM-00001").unwrap().has_batch_no = true;
        assert_eq!(validate_sale_set_a(&req, &snap).unwrap_err(), FallbackReason::TrackedStockItem);

        // Product bundle
        let (req, mut snap) = sample_sale_snap();
        snap.items.get_mut("KM-00001").unwrap().is_product_bundle = true;
        assert_eq!(validate_sale_set_a(&req, &snap).unwrap_err(), FallbackReason::ProductBundle);

        // Future SLE
        let (req, mut snap) = sample_sale_snap();
        snap.bins
            .get_mut(&("KM-00001".to_string(), "Shop 1 - KMD".to_string()))
            .unwrap()
            .has_future_sle = true;
        assert_eq!(validate_sale_set_a(&req, &snap).unwrap_err(), FallbackReason::FutureSlePresent);

        // Negative stock
        let (mut req, snap) = sample_sale_snap();
        req.items[0].qty = dec("11");
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::NegativeStockOrZeroBalance
        );

        let (mut req, mut snap) = sample_sale_snap();
        snap.global.active_pricing_rules_exist = true;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PricingRulesActive
        );
        req.override_rate = true;
        req.items[0].rate = Some(dec("35.00"));
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PricingRulesActive
        );

        // Customer credit limit on credit sale fails closed
        let (mut req, mut snap) = sample_sale_snap();
        req.payment_mode = None;
        snap.customer.as_mut().unwrap().has_credit_limit = true;
        assert!(matches!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase(_)
        ));

        // Packing unit > 0 fails closed
        let (req, mut snap) = sample_sale_snap();
        snap.item_prices[0].packing_unit = 12;
        assert!(matches!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase(_)
        ));

        // Alternate UOM with must_be_whole_number rejects fractional qty
        let (mut req, mut snap) = sample_sale_snap();
        req.items[0].uom = Some("Box".to_string());
        req.items[0].qty = dec("1.5");
        snap.uom_conversions
            .insert(("KM-00001".to_string(), "Box".to_string()), dec("12"));
        snap.uom_whole_number.insert("Box".to_string(), true);
        assert!(matches!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase(_)
        ));

        // Customized naming series fails closed (#53 finding #4)
        let (req, mut snap) = sample_sale_snap();
        snap.global.naming_series_customized = true;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::CustomDocTypeHooks
        );

        // override_rate with missing Item Price & auto_insert_price_list_rate_if_missing=1 fails closed (#53 finding #5a)
        let (mut req, mut snap) = sample_sale_snap();
        req.override_rate = true;
        req.items[0].rate = Some(dec("40.00"));
        snap.item_prices.clear();
        snap.global.auto_insert_price_list_rate_if_missing = true;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::MissingBinOrMasterData
        );

        // Bin vs SLE qty drift fails closed (#53 finding #5b)
        let (req, mut snap) = sample_sale_snap();
        snap.bins
            .get_mut(&("KM-00001".to_string(), "Shop 1 - KMD".to_string()))
            .unwrap()
            .prev_sle_qty = Some(dec("9"));
        assert!(matches!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase(ref s) if s == "bin_sle_qty_drift"
        ));

        let (mut req, mut snap) = sample_sale_snap();
        req.payment_mode = None;
        snap.global.company_has_credit_limit = true;
        assert!(matches!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnknownEdgeCase(ref s) if s == "customer_credit_limit"
        ));

        let (req, mut snap) = sample_sale_snap();
        snap.global.company_payment_terms = Some("Net 15".to_string());
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::TaxesOrDiscountsPresent
        );

        let (req, mut snap) = sample_sale_snap();
        snap.global.item_group_tax_templates_exist = true;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::TaxesOrDiscountsPresent
        );

        let (req, mut snap) = sample_sale_snap();
        snap.global.active_server_script_or_workflow_exists = true;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::CustomDocTypeHooks
        );

        let (req, mut snap) = sample_sale_snap();
        snap.global.accounting_period_closed = true;
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PeriodOrStockFrozen
        );

        let (req, mut snap) = sample_sale_snap();
        snap.items.get_mut("KM-00001").unwrap().end_of_life =
            Some(NaiveDate::from_ymd_opt(2026, 12, 5).unwrap());
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::MissingBinOrMasterData
        );

        let (req, mut snap) = sample_sale_snap();
        snap.global
            .disabled_or_frozen_accounts
            .insert("Sales - KMD".to_string());
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PeriodOrStockFrozen
        );

        let (req, mut snap) = sample_sale_snap();
        snap.global
            .disabled_or_frozen_accounts
            .insert("Debtors - KMD".to_string());
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PeriodOrStockFrozen
        );

        let (req, mut snap) = sample_sale_snap();
        snap.global
            .disabled_or_frozen_accounts
            .insert("Cash - KMD".to_string());
        assert_eq!(
            validate_sale_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PeriodOrStockFrozen
        );
    }

    #[test]
    fn transfer_gate_rejects_closed_period_eol_disabled_account_and_item_defaults() {
        let base_snap = || {
            let mut items = BTreeMap::new();
            items.insert(
                "KM-00001".to_string(),
                ItemSnapshot {
                    name: "KM-00001".to_string(),
                    item_code: "KM-00001".to_string(),
                    item_name: "Test Item".to_string(),
                    description: Some("Test Item".to_string()),
                    item_group: Some("Products".to_string()),
                    brand: None,
                    stock_uom: "Nos".to_string(),
                    disabled: false,
                    end_of_life: None,
                    has_variants: false,
                    is_stock_item: true,
                    is_sales_item: true,
                    is_fixed_asset: false,
                    has_serial_no: false,
                    has_batch_no: false,
                    allow_negative_stock: false,
                    enable_deferred_revenue: false,
                    valuation_method: None,
                    grant_commission: true,
                    max_discount: Decimal::ZERO,
                    delivered_by_supplier: false,
                    inspection_required_before_delivery: false,
                    is_customer_provided_item: false,
                    image: None,
                    company_total_stock: None,
                    barcode: None,
                    income_account_override: None,
                    expense_account_override: None,
                    selling_cost_center_override: None,
                    buying_cost_center_override: None,
                    has_group_or_brand_default_override: false,
                    has_item_tax_template: false,
                    is_product_bundle: false,
                },
            );
            let src = WarehouseSnapshot {
                name: "Dist Hub 1 - KMD".to_string(),
                company: "Khit Me Distribution".to_string(),
                is_group: false,
                disabled: false,
                account: Some("Stock - Dist Hub 1 - KMD".to_string()),
                parent_warehouse: None,
                warehouse_type: None,
            };
            let dst = WarehouseSnapshot {
                name: "Shop 1 - KMD".to_string(),
                company: "Khit Me Distribution".to_string(),
                is_group: false,
                disabled: false,
                account: Some("Stock - Shop 1 - KMD".to_string()),
                parent_warehouse: None,
                warehouse_type: None,
            };
            let mut warehouses = BTreeMap::new();
            warehouses.insert(src.name.clone(), src.clone());
            warehouses.insert(dst.name.clone(), dst.clone());
            TransferGateSnapshot {
                posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
                global: sample_global(),
                source_warehouse: Some(src),
                target_warehouse: Some(dst),
                items,
                uom_conversions: BTreeMap::new(),
                uom_whole_number: BTreeMap::new(),
                bins: BTreeMap::new(),
                warehouses,
            }
        };
        let req = SubmitTransferRequest {
            client_voucher_id: "tr-guards".to_string(),
            source_warehouse: "Dist Hub 1 - KMD".to_string(),
            target_warehouse: "Shop 1 - KMD".to_string(),
            transfer_mode: TransferMode::Direct,
            outgoing_stock_entry: None,
            items: vec![VoucherItemInput {
                item_code: "KM-00001".to_string(),
                qty: dec("1"),
                uom: Some("Nos".to_string()),
                rate: None,
            }],
            printer_type: PrinterType::Voucher,
        };

        let mut snap = base_snap();
        snap.global.accounting_period_closed = true;
        assert_eq!(
            validate_transfer_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PeriodOrStockFrozen
        );

        let mut snap = base_snap();
        snap.global
            .disabled_or_frozen_accounts
            .insert("Stock - Shop 1 - KMD".to_string());
        assert_eq!(
            validate_transfer_set_a(&req, &snap).unwrap_err(),
            FallbackReason::PeriodOrStockFrozen
        );

        let mut snap = base_snap();
        snap.items.get_mut("KM-00001").unwrap().end_of_life =
            Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap());
        assert_eq!(
            validate_transfer_set_a(&req, &snap).unwrap_err(),
            FallbackReason::MissingBinOrMasterData
        );

        let mut snap = base_snap();
        snap.items.get_mut("KM-00001").unwrap().expense_account_override =
            Some("Administrative Expenses - KMD".to_string());
        assert_eq!(
            validate_transfer_set_a(&req, &snap).unwrap_err(),
            FallbackReason::CustomDocTypeHooks
        );
    }

    #[test]
    fn transfer_gate_rejects_active_server_script_or_workflow() {
        let req = SubmitTransferRequest {
            client_voucher_id: "tr-hook".to_string(),
            source_warehouse: "Dist Hub 1 - KMD".to_string(),
            target_warehouse: "Shop 1 - KMD".to_string(),
            transfer_mode: TransferMode::Direct,
            outgoing_stock_entry: None,
            items: vec![],
            printer_type: PrinterType::Voucher,
        };
        let mut global = sample_global();
        global.active_server_script_or_workflow_exists = true;
        let snap = TransferGateSnapshot {
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            global,
            source_warehouse: None,
            target_warehouse: None,
            items: BTreeMap::new(),
            uom_conversions: BTreeMap::new(),
            uom_whole_number: BTreeMap::new(),
            bins: BTreeMap::new(),
            warehouses: BTreeMap::new(),
        };
        assert_eq!(
            validate_transfer_set_a(&req, &snap).unwrap_err(),
            FallbackReason::CustomDocTypeHooks
        );
    }

    #[test]
    fn transfer_gate_rejects_dispatch_and_receive() {
        let req = SubmitTransferRequest {
            client_voucher_id: "tr-1".to_string(),
            source_warehouse: "Dist Hub 1 - KMD".to_string(),
            target_warehouse: "Shop 1 - KMD".to_string(),
            transfer_mode: TransferMode::Dispatch,
            outgoing_stock_entry: None,
            items: vec![],
            printer_type: PrinterType::Voucher,
        };
        let snap = TransferGateSnapshot {
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            global: sample_global(),
            source_warehouse: None,
            target_warehouse: None,
            items: BTreeMap::new(),
            uom_conversions: BTreeMap::new(),
            uom_whole_number: BTreeMap::new(),
            bins: BTreeMap::new(),
            warehouses: BTreeMap::new(),
        };
        assert_eq!(
            validate_transfer_set_a(&req, &snap).unwrap_err(),
            FallbackReason::UnsupportedTransferMode
        );
    }

    #[test]
    fn batch_b_sale_gates_reject_wave4_exclusions() {
        let (mut req, mut snap) = sample_sale_snap();
        snap.global.allow_multiple_items = false;
        req.items.push(req.items[0].clone());
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::UnknownEdgeCase(_))
        ));

        let (mut req, mut snap) = sample_sale_snap();
        req.override_rate = true;
        req.items[0].rate = Some(dec("10"));
        snap.items.get_mut("KM-00001").unwrap().max_discount = dec("5");
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::TaxesOrDiscountsPresent)
        ));

        let (req, mut snap) = sample_sale_snap();
        snap.customer.as_mut().unwrap().on_hold = true;
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::MissingBinOrMasterData)
        ));

        let (req, mut snap) = sample_sale_snap();
        assert!(req.payment_mode.is_some());
        snap.customer.as_mut().unwrap().has_credit_limit = true;
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::UnknownEdgeCase(_))
        ));

        let (mut req, mut snap) = sample_sale_snap();
        req.override_rate = true;
        req.items[0].rate = Some(dec("10"));
        snap.item_prices.clear();
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::MissingBinOrMasterData)
        ));

        let (mut req, mut snap) = sample_sale_snap();
        snap.global.allow_multiple_items = true;
        req.items.push(req.items[0].clone());
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::UnknownEdgeCase(_))
        ));

        let (mut req, snap) = sample_sale_snap();
        req.items[0].qty = dec("1.2345");
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::UnknownEdgeCase(_))
        ));

        let (req, mut snap) = sample_sale_snap();
        snap.global.round_off_cost_center = None;
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::MissingBinOrMasterData)
        ));

        let (req, mut snap) = sample_sale_snap();
        snap.global.period_or_stock_closing_exists = true;
        assert!(matches!(
            validate_sale_set_a(&req, &snap),
            Err(FallbackReason::PeriodOrStockFrozen)
        ));
    }

    #[test]
    fn item_price_prefers_latest_valid_from_over_modified() {
        let prices = vec![
            ItemPriceCandidate {
                item_code: "KM-00001".to_string(),
                uom: Some("Nos".to_string()),
                customer: None,
                currency: Some("USD".to_string()),
                packing_unit: 0,
                price_list_rate: dec("100"),
                valid_from: NaiveDate::from_ymd_opt(2026, 1, 1),
                modified: NaiveDate::from_ymd_opt(2026, 12, 1)
                    .unwrap()
                    .and_hms_opt(10, 0, 0),
            },
            ItemPriceCandidate {
                item_code: "KM-00001".to_string(),
                uom: Some("Nos".to_string()),
                customer: None,
                currency: Some("USD".to_string()),
                packing_unit: 0,
                price_list_rate: dec("200"),
                valid_from: NaiveDate::from_ymd_opt(2026, 6, 1),
                modified: NaiveDate::from_ymd_opt(2026, 2, 1)
                    .unwrap()
                    .and_hms_opt(10, 0, 0),
            },
        ];
        let resolved = resolve_item_price(
            &prices,
            "KM-00001",
            "Nos",
            "Nos",
            "KM-CUST-0030",
            "USD",
            Decimal::ONE,
            true,
        )
        .unwrap();
        assert_eq!(resolved, Some(dec("200")));
    }

    #[test]
    fn item_price_rejects_mismatched_currency() {
        let prices = vec![ItemPriceCandidate {
            item_code: "KM-00001".to_string(),
            uom: Some("Nos".to_string()),
            customer: None,
            currency: Some("MMK".to_string()),
            packing_unit: 0,
            price_list_rate: dec("100000"),
            valid_from: None,
            modified: None,
        }];
        let err = resolve_item_price(
            &prices,
            "KM-00001",
            "Nos",
            "Nos",
            "KM-CUST-0030",
            "USD",
            Decimal::ONE,
            true,
        )
        .unwrap_err();
        assert!(matches!(err, FallbackReason::MultiCurrency));
    }
}
