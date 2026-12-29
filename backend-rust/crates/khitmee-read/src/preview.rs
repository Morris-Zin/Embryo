//! `transaction_preview.recalculate` Set A fast path + exact ERPNext `flt()` rounding.
//!
//! Strictly fail-closed: handles ONLY simple unsaved Set A `Sales Invoice` previews
//! (single currency, zero taxes/discounts/pricing-rules/item-tax-templates, unrestricted user).
//! Any saved draft, other DocType, tax/discount/pricing rule, or multi-currency doc
//! returns `EngineOutcome::Fallback(...)` to the ERPNext Oracle.

use khitmee_proto::{AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, RoundingMethod};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{Map, Value, json};

/// Exact replica of Frappe `flt(num, precision, rounding_method)` (`frappe/utils/data.py` & contract §3.5).
pub fn erpnext_round(value: Decimal, precision: u32, method: RoundingMethod) -> Decimal {
    match method {
        RoundingMethod::Commercial => value.round_dp_with_strategy(precision, RoundingStrategy::MidpointAwayFromZero),
        RoundingMethod::Bankers => value.round_dp_with_strategy(precision, RoundingStrategy::MidpointNearestEven),
        RoundingMethod::BankersLegacy => {
            // Exact replica of Frappe `_bankers_rounding_legacy`:
            // - scale by 10^precision, round scaled to 8 decimals
            // - if decimal_part == 0.5:
            //     * precision == 0 -> round half to even
            //     * precision > 0  -> floor + 1 (toward +infinity!)
            // - else -> round half to even
            let multiplier = Decimal::from(10i64.pow(precision));
            let scaled = if precision != 0 {
                (value * multiplier).round_dp_with_strategy(8, RoundingStrategy::MidpointNearestEven)
            } else {
                value.round_dp_with_strategy(8, RoundingStrategy::MidpointNearestEven)
            };
            let floored = scaled.floor();
            let frac = scaled - floored;
            let half = Decimal::new(5, 1);

            let rounded_int = if frac == half {
                if precision == 0 {
                    scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven)
                } else {
                    floored + Decimal::ONE
                }
            } else {
                scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven)
            };

            if precision != 0 {
                (rounded_int / multiplier).normalize()
            } else {
                rounded_int.normalize()
            }
        }
    }
}

/// Fail-closed Set A preview recalculator matching `khitmee_ops.api.transaction_preview.recalculate`.
///
/// Only handles unsaved (`__islocal == 1`) single-currency `Sales Invoice` previews with:
/// - `field` in `{"qty", "rate", "items"}`
/// - zero taxes, zero additional discounts, zero pricing rules, zero item tax templates,
///   and `conversion_rate == 1`.
/// Everything else fails closed to the ERPNext Oracle (`EngineOutcome::Fallback`).
pub fn recalculate_preview(
    auth: &AuthContext,
    document: &Value,
    item_idx: Option<usize>,
    field: &str,
    currency_precision: u32,
    float_precision: u32,
    rounding_method: RoundingMethod,
) -> EngineResult<Value> {
    if auth.is_guest() || !auth.enabled {
        return Err(EngineError::Permission(
            "Please log in to use the counter.".to_string(),
        ));
    }
    if auth.is_restricted || auth.has_item_permission_restrictions() {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    let Some(obj) = document.as_object() else {
        return Err(EngineError::Validation(
            "Unsupported transaction type".to_string(),
        ));
    };

    let doctype = obj.get("doctype").and_then(Value::as_str).unwrap_or("");
    if doctype != "Sales Invoice" {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if !matches!(field, "qty" | "rate" | "items") {
        return Err(EngineError::Validation("Unsupported item edit".to_string()));
    }

    // Only unsaved draft docs without DB version checks take the pure in-memory fast path.
    let is_local = obj
        .get("__islocal")
        .and_then(|v| v.as_i64().or_else(|| v.as_bool().map(i64::from)))
        .unwrap_or(0)
        != 0;
    if !is_local {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    let docstatus = obj.get("docstatus").and_then(Value::as_i64).unwrap_or(0);
    if docstatus != 0 {
        return Err(EngineError::Validation(
            "Only draft transactions can be recalculated".to_string(),
        ));
    }

    // Fail-closed Set B checks: taxes, discounts, multi-currency, returns, or pricing rules.
    if check_flag(obj.get("is_return")) {
        return Ok(EngineOutcome::fallback(FallbackReason::ReturnOrDebitNote));
    }
    let conv_rate = json_to_decimal(obj.get("conversion_rate")).unwrap_or(Decimal::ONE);
    if conv_rate != Decimal::ONE {
        return Ok(EngineOutcome::fallback(FallbackReason::MultiCurrency));
    }
    if obj
        .get("taxes")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
        || non_empty_str(obj.get("taxes_and_charges"))
        || non_zero_decimal(obj.get("additional_discount_percentage"))
        || non_zero_decimal(obj.get("discount_amount"))
    {
        return Ok(EngineOutcome::fallback(
            FallbackReason::TaxesOrDiscountsPresent,
        ));
    }

    // `qty` edits call ERPNext `apply_price_list` + `apply_pricing_rule` -> delegate to Oracle
    // unless pricing rules are explicitly ignored and price is already populated.
    if field == "qty" && obj.get("ignore_pricing_rule").and_then(Value::as_i64).unwrap_or(0) == 0 {
        return Ok(EngineOutcome::fallback(FallbackReason::PricingRulesActive));
    }

    let mut doc = obj.clone();
    let items_val = doc.get("items").and_then(Value::as_array).cloned().unwrap_or_default();

    // Check every row for Set B attributes (pricing rules, item tax templates, mapped links).
    for row in &items_val {
        let Some(row_obj) = row.as_object() else {
            return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
        };
        if non_zero_decimal(row_obj.get("discount_percentage"))
            || non_zero_decimal(row_obj.get("discount_amount"))
            || non_zero_decimal(row_obj.get("mapped_additional_discount_amount"))
        {
            return Ok(EngineOutcome::fallback(
                FallbackReason::TaxesOrDiscountsPresent,
            ));
        }
        if non_empty_str(row_obj.get("pricing_rules"))
            || non_empty_str(row_obj.get("item_tax_template"))
            || non_empty_str(row_obj.get("dn_detail"))
            || non_empty_str(row_obj.get("so_detail"))
            || non_empty_str(row_obj.get("sales_invoice_item"))
        {
            return Ok(EngineOutcome::fallback(FallbackReason::PricingRulesActive));
        }
    }

    if field == "items" && items_val.is_empty() {
        clear_empty_invoice_totals(&mut doc);
        return Ok(EngineOutcome::handled(Value::Object(doc)));
    }

    let disable_rounded_total = check_flag(doc.get("disable_rounded_total"));
    if doc.contains_key("outstanding_amount") && !simple_credit_sale(&doc, disable_rounded_total) {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }

    let mut updated_items: Vec<Map<String, Value>> = items_val
        .into_iter()
        .filter_map(|v| v.as_object().cloned())
        .collect();

    if field == "qty" || field == "rate" {
        let target_idx = match item_idx {
            Some(idx) if idx >= 1 && idx <= updated_items.len() => idx - 1,
            _ => return Err(EngineError::Validation("Item row not found".to_string())),
        };
        let row = &mut updated_items[target_idx];
        if field == "rate" {
            apply_manual_rate(row, currency_precision, rounding_method);
        }
    }

    let mut total_qty = Decimal::ZERO;
    let mut total = Decimal::ZERO;

    for row in &mut updated_items {
        let qty = erpnext_round(
            json_to_decimal(row.get("qty")).unwrap_or(Decimal::ZERO),
            float_precision,
            rounding_method,
        );
        let cf = erpnext_round(
            json_to_decimal(row.get("conversion_factor")).unwrap_or(Decimal::ONE),
            float_precision,
            rounding_method,
        );
        let stock_qty = erpnext_round(qty * cf, float_precision, rounding_method);
        let rate = erpnext_round(
            json_to_decimal(row.get("rate")).unwrap_or(Decimal::ZERO),
            currency_precision,
            rounding_method,
        );
        let amount = erpnext_round(rate * qty, currency_precision, rounding_method);
        let stock_uom_rate = if !cf.is_zero() {
            erpnext_round(rate / cf, currency_precision, rounding_method)
        } else {
            Decimal::ZERO
        };

        total_qty += qty;
        total += amount;

        row.insert("qty".into(), dec_json(qty));
        row.insert("conversion_factor".into(), dec_json(cf));
        row.insert("stock_qty".into(), dec_json(stock_qty));
        row.insert("rate".into(), dec_json(rate));
        row.insert("base_rate".into(), dec_json(rate));
        row.insert("net_rate".into(), dec_json(rate));
        row.insert("base_net_rate".into(), dec_json(rate));
        row.insert("stock_uom_rate".into(), dec_json(stock_uom_rate));
        row.insert("amount".into(), dec_json(amount));
        row.insert("base_amount".into(), dec_json(amount));
        row.insert("net_amount".into(), dec_json(amount));
        row.insert("base_net_amount".into(), dec_json(amount));
    }

    let grand_total = erpnext_round(total, currency_precision, rounding_method);
    let rounded_total = if disable_rounded_total {
        Decimal::ZERO
    } else {
        erpnext_round(grand_total, 0, rounding_method)
    };
    let rounding_adjustment = if disable_rounded_total {
        Decimal::ZERO
    } else {
        erpnext_round(rounded_total - grand_total, currency_precision, rounding_method)
    };

    doc.insert(
        "items".into(),
        Value::Array(updated_items.into_iter().map(Value::Object).collect()),
    );
    if doc.contains_key("outstanding_amount") {
        doc.insert("outstanding_amount".into(), dec_json(grand_total));
    }
    doc.insert("total_qty".into(), dec_json(total_qty));
    doc.insert("total".into(), dec_json(grand_total));
    doc.insert("base_total".into(), dec_json(grand_total));
    doc.insert("net_total".into(), dec_json(grand_total));
    doc.insert("base_net_total".into(), dec_json(grand_total));
    doc.insert("grand_total".into(), dec_json(grand_total));
    doc.insert("base_grand_total".into(), dec_json(grand_total));
    doc.insert("rounded_total".into(), dec_json(rounded_total));
    doc.insert("base_rounded_total".into(), dec_json(rounded_total));
    doc.insert("rounding_adjustment".into(), dec_json(rounding_adjustment));
    doc.insert("base_rounding_adjustment".into(), dec_json(rounding_adjustment));

    Ok(EngineOutcome::handled(Value::Object(doc)))
}

fn apply_manual_rate(row: &mut Map<String, Value>, precision: u32, method: RoundingMethod) {
    let price = json_to_decimal(row.get("price_list_rate")).unwrap_or(Decimal::ZERO);
    let rate = erpnext_round(
        json_to_decimal(row.get("rate")).unwrap_or(Decimal::ZERO),
        precision,
        method,
    );
    if price.is_zero() || non_zero_decimal(row.get("blanket_order_rate")) {
        row.insert("margin_type".into(), json!(""));
        row.insert("margin_rate_or_amount".into(), json!(0));
        row.insert("rate_with_margin".into(), json!(0));
        row.insert("discount_percentage".into(), json!(0));
        row.insert("discount_amount".into(), json!(0));
        return;
    }

    row.insert("discount_percentage".into(), json!(0));
    if rate > price {
        let margin = erpnext_round(rate - price, precision, method);
        row.insert("margin_type".into(), json!("Amount"));
        row.insert("margin_rate_or_amount".into(), dec_json(margin));
        row.insert("rate_with_margin".into(), dec_json(rate));
        row.insert("discount_amount".into(), json!(0));
    } else {
        let discount = erpnext_round(price - rate, precision, method);
        row.insert("margin_type".into(), json!(""));
        row.insert("margin_rate_or_amount".into(), json!(0));
        row.insert("rate_with_margin".into(), dec_json(price));
        row.insert("discount_amount".into(), dec_json(discount));
    }
}

fn clear_empty_invoice_totals(doc: &mut Map<String, Value>) {
    for key in [
        "total_qty",
        "total_net_weight",
        "total",
        "base_total",
        "net_total",
        "base_net_total",
        "total_taxes_and_charges",
        "base_total_taxes_and_charges",
        "grand_total",
        "base_grand_total",
        "rounded_total",
        "base_rounded_total",
        "rounding_adjustment",
        "base_rounding_adjustment",
        "outstanding_amount",
    ] {
        doc.insert(key.into(), json!(0));
    }
    for key in ["in_words", "base_in_words", "other_charges_calculation"] {
        doc.insert(key.into(), json!(""));
    }
}

fn json_to_decimal(v: Option<&Value>) -> Option<Decimal> {
    match v? {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(Decimal::from(i))
            } else if let Some(f) = n.as_f64() {
                Decimal::from_f64(f)
            } else {
                None
            }
        }
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn simple_credit_sale(doc: &Map<String, Value>, disable_rounded_total: bool) -> bool {
    disable_rounded_total
        && !check_flag(doc.get("is_pos"))
        && ![
            "paid_amount",
            "change_amount",
            "write_off_amount",
            "total_advance",
        ]
        .iter()
        .any(|field| non_zero_decimal(doc.get(*field)))
        && !doc
            .get("advances")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        && doc.get("party_account_currency") == doc.get("currency")
        && (!non_empty_str(doc.get("company"))
            || doc.get("company") != doc.get("represents_company"))
}

fn check_flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(s)) if s.trim().eq_ignore_ascii_case("true") => true,
        _ => non_zero_decimal(value),
    }
}

fn non_empty_str(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn non_zero_decimal(v: Option<&Value>) -> bool {
    json_to_decimal(v).is_some_and(|d| !d.is_zero())
}

fn dec_json(d: Decimal) -> Value {
    json!(d.to_f64().unwrap_or(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn auth_admin() -> AuthContext {
        AuthContext {
            user: "Administrator".into(),
            site: "bench-loadtest.localhost".into(),
            sid: "sid".into(),
            csrf_token: Some("tok".into()),
            enabled: true,
            roles: BTreeSet::new(),
            user_permissions: BTreeMap::new(),
            docshares: vec![],
            is_restricted: false,
            item_permission_version: "plain:0:".into(),
        }
    }

    #[test]
    fn erpnext_bankers_legacy_rounding_matches_contract() {
        // Precision 0: half-to-even!
        assert_eq!(
            erpnext_round("2.5".parse().unwrap(), 0, RoundingMethod::BankersLegacy),
            Decimal::from(2)
        );
        assert_eq!(
            erpnext_round("3.5".parse().unwrap(), 0, RoundingMethod::BankersLegacy),
            Decimal::from(4)
        );
        // Precision > 0: decimal_part == 0.5 rounds toward +infinity!
        assert_eq!(
            erpnext_round("1.005".parse().unwrap(), 2, RoundingMethod::BankersLegacy),
            "1.01".parse::<Decimal>().unwrap()
        );
        assert_eq!(
            erpnext_round("1.025".parse().unwrap(), 2, RoundingMethod::BankersLegacy),
            "1.03".parse::<Decimal>().unwrap()
        );
        // Commercial rounding always rounds half away from zero
        assert_eq!(
            erpnext_round("2.5".parse().unwrap(), 0, RoundingMethod::Commercial),
            Decimal::from(3)
        );
    }

    #[test]
    fn quantity_edit_cannot_leave_the_previous_customer_balance() {
        let doc = json!({
            "doctype": "Sales Invoice", "__islocal": 1, "disable_rounded_total": 1,
            "customer": "Mira", "company": "Juniper", "currency": "USD",
            "party_account_currency": "USD", "outstanding_amount": 7.25,
            "items": [{"qty": 3, "rate": 7.25}], "ignore_pricing_rule": 1
        });
        let edit = |doc: &Value| {
            recalculate_preview(
                &auth_admin(),
                doc,
                Some(1),
                "qty",
                2,
                3,
                RoundingMethod::Commercial,
            )
            .unwrap()
        };
        let EngineOutcome::Handled(out) = edit(&doc) else {
            panic!("simple credit sale")
        };
        assert_eq!(out["outstanding_amount"], 21.75);
        for (key, value) in [
            ("paid_amount", json!(5)),
            ("disable_rounded_total", json!(false)),
            ("advances", json!([{"allocated_amount": 2.00}])),
            ("party_account_currency", json!("EUR")),
        ] {
            let mut changed = doc.clone();
            changed[key] = value;
            assert!(
                matches!(edit(&changed), EngineOutcome::Fallback(_)),
                "{key}"
            );
        }
    }

    #[test]
    fn preview_respects_disabled_rounding_on_a_discounted_sale() {
        for flag in [json!(true), json!(1), json!("1")] {
            let doc = json!({
                "doctype": "Sales Invoice", "__islocal": 1, "disable_rounded_total": flag,
                "items": [{"qty": 3, "rate": 7.25, "price_list_rate": 10.0}]
            });
            let EngineOutcome::Handled(out) = recalculate_preview(
                &auth_admin(),
                &doc,
                Some(1),
                "rate",
                2,
                3,
                RoundingMethod::Commercial,
            )
            .unwrap() else {
                panic!("simple manual rate should be supported")
            };
            assert_eq!(out["items"][0]["discount_amount"], 2.75);
            assert_eq!(out["grand_total"], 21.75);
            assert_eq!(out["rounded_total"], 0.0, "{flag}");
            assert_eq!(out["rounding_adjustment"], 0.0);
        }
    }

    #[test]
    fn return_flags_cannot_be_mistaken_for_an_ordinary_sale() {
        for flag in [json!(true), json!(1), json!("1")] {
            let doc = json!({
                "doctype": "Sales Invoice", "__islocal": 1, "is_return": flag,
                "items": [{"qty": -1, "rate": 7.25}]
            });
            let result = recalculate_preview(
                &auth_admin(),
                &doc,
                None,
                "items",
                2,
                3,
                RoundingMethod::Commercial,
            )
            .unwrap();
            assert!(
                matches!(
                    result,
                    EngineOutcome::Fallback(FallbackReason::ReturnOrDebitNote)
                ),
                "{result:?}"
            );
        }
    }

    #[test]
    fn rate_edit_does_not_replace_a_margin_and_percentage_with_a_markup() {
        let doc = json!({
            "doctype": "Sales Invoice", "__islocal": 1,
            "items": [{"qty": 3, "rate": 8.50, "price_list_rate": 8.0, "margin_type": "Percentage",
                "margin_rate_or_amount": 25, "discount_percentage": 15, "discount_amount": 1.50}]
        });
        let result = recalculate_preview(
            &auth_admin(),
            &doc,
            Some(1),
            "rate",
            2,
            3,
            RoundingMethod::Commercial,
        )
        .unwrap();
        assert!(
            matches!(
                result,
                EngineOutcome::Fallback(FallbackReason::TaxesOrDiscountsPresent)
            ),
            "{result:?}"
        );
    }

    #[test]
    fn preview_fails_closed_on_taxes_or_non_sales_invoice() {
        let auth = auth_admin();
        let taxed = json!({
            "doctype": "Sales Invoice",
            "__islocal": 1,
            "docstatus": 0,
            "taxes": [{"charge_type": "On Net Total", "rate": 5}],
            "items": [{"item_code": "KM-00001", "qty": 1, "rate": 10}]
        });
        let outcome = recalculate_preview(&auth, &taxed, Some(1), "rate", 2, 3, RoundingMethod::BankersLegacy).unwrap();
        assert!(matches!(
            outcome,
            EngineOutcome::Fallback(FallbackReason::TaxesOrDiscountsPresent)
        ));

        let pr = json!({"doctype": "Purchase Receipt", "__islocal": 1, "docstatus": 0, "items": []});
        let outcome_pr = recalculate_preview(&auth, &pr, None, "items", 2, 3, RoundingMethod::BankersLegacy).unwrap();
        assert!(matches!(
            outcome_pr,
            EngineOutcome::Fallback(FallbackReason::UnsupportedEndpoint)
        ));
    }

    #[test]
    fn preview_recalculates_clean_set_a_rate_edit_and_empty_items() {
        let auth = auth_admin();
        let doc = json!({
            "doctype": "Sales Invoice",
            "__islocal": 1,
            "docstatus": 0,
            "conversion_rate": 1,
            "items": [
                {"item_code": "KM-00001", "qty": 3, "conversion_factor": 1, "price_list_rate": 10.0, "rate": 12.50}
            ]
        });
        let EngineOutcome::Handled(out) =
            recalculate_preview(&auth, &doc, Some(1), "rate", 2, 3, RoundingMethod::BankersLegacy)
                .unwrap()
        else {
            panic!("expected Handled for clean Set A preview");
        };
        assert_eq!(out["grand_total"], 37.5);
        assert_eq!(out["rounded_total"], 38.0);
        assert_eq!(out["rounding_adjustment"], 0.5);
        assert_eq!(out["items"][0]["margin_type"], "Amount");
        assert_eq!(out["items"][0]["margin_rate_or_amount"], 2.5);

        let empty_doc = json!({"doctype": "Sales Invoice", "__islocal": 1, "docstatus": 0, "items": []});
        let EngineOutcome::Handled(cleared) =
            recalculate_preview(&auth, &empty_doc, None, "items", 2, 3, RoundingMethod::BankersLegacy)
                .unwrap()
        else {
            panic!("expected Handled for empty items clear");
        };
        assert_eq!(cleared["grand_total"], 0);
        assert_eq!(cleared["in_words"], "");
    }
}
