use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::write_path::value_is_truthy;
use serde_json::{json, Map, Value};

fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or_default(),
        Some(Value::String(s)) => s.trim().parse().unwrap_or_default(),
        Some(Value::Bool(v)) => u8::from(*v) as f64,
        _ => 0.0,
    }
}

fn txt(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

fn put(row: &mut Value, field: &str, value: f64) {
    row[field] = json!(if value == 0.0 { 0.0 } else { value });
}

pub(crate) fn round_js(value: f64, precision: usize) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let factor = 10_f64.powi(precision as i32);
    let rounded = (value * factor).round() / factor;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn tax_map(value: &Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map.clone(),
        Value::String(raw) if !raw.trim().is_empty() => serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|parsed| parsed.as_object().cloned())
            .unwrap_or_default(),
        _ => Map::new(),
    }
}

fn money(value: f64, defaults: &SysDefaults) -> f64 {
    round_js(value, defaults.currency_precision)
}

fn float(value: f64, defaults: &SysDefaults) -> f64 {
    round_js(value, defaults.float_precision)
}

fn base(value: f64, doc: &Value, defaults: &SysDefaults) -> f64 {
    money(value * num(doc.get("conversion_rate")).max(0.0), defaults)
}

fn set_base(row: &mut Value, doc: &Value, fields: &[&str], defaults: &SysDefaults) {
    for field in fields {
        let converted = base(num(row.get(field)), doc, defaults);
        put(row, &format!("base_{field}"), converted);
    }
}

pub(crate) fn apply_pricing_rule_on_item(item: &mut Value, defaults: &SysDefaults) {
    let price = num(item.get("price_list_rate"));
    let margin = num(item.get("margin_rate_or_amount"));
    let with_margin = if txt(item.get("margin_type")) == "Percentage" {
        price * (1.0 + margin / 100.0)
    } else {
        price + margin
    };
    let with_margin = money(with_margin, defaults);
    put(item, "rate_with_margin", with_margin);
    if num(item.get("discount_percentage")) != 0.0 {
        let amount = money(
            with_margin * num(item.get("discount_percentage")) / 100.0,
            defaults,
        );
        put(item, "discount_amount", amount);
    }
    let rate = money(with_margin - num(item.get("discount_amount")), defaults);
    put(item, "rate", rate);
}

fn tax_rate(tax: &Value, item_map: &Map<String, Value>, defaults: &SysDefaults) -> Option<f64> {
    let account = txt(tax.get("account_head"));
    if let Some(value) = item_map.get(account) {
        if value.as_str() == Some("N/A") {
            return None;
        }
        return Some(float(num(Some(value)), defaults));
    }
    Some(num(tax.get("rate")))
}

fn row_indexes(doc: &Value) -> Vec<usize> {
    doc.get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    (txt(doc.get("doctype")) != "Quotation"
                        || !value_is_truthy(item.get("is_alternative")))
                    .then_some(index)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn current_tax(
    items: &[Value],
    item_index: usize,
    taxes: &[Value],
    tax_index: usize,
    defaults: &SysDefaults,
) -> (f64, f64) {
    let item = &items[item_index];
    let tax = &taxes[tax_index];
    let map = tax_map(&item["item_tax_rate"]);
    let Some(rate) = tax_rate(tax, &map, defaults) else {
        return (0.0, 0.0);
    };
    let charge = txt(tax.get("charge_type"));
    match charge {
        "Actual" => {
            let applicable: f64 = items
                .iter()
                .filter(|candidate| {
                    tax_rate(tax, &tax_map(&candidate["item_tax_rate"]), defaults).is_some()
                })
                .map(|candidate| num(candidate.get("net_amount")))
                .sum();
            let tax_amount = money(num(tax.get("tax_amount")), defaults);
            (
                num(item.get("net_amount")),
                if applicable != 0.0 {
                    num(item.get("net_amount")) / applicable * tax_amount
                } else {
                    0.0
                },
            )
        }
        "On Net Total" => {
            let net = num(item.get("net_amount"));
            (
                if map.contains_key(txt(tax.get("account_head"))) {
                    net
                } else {
                    0.0
                },
                rate / 100.0 * net,
            )
        }
        "On Previous Row Amount" => {
            let row = num(tax.get("row_id")).max(1.0) as usize;
            let base = taxes
                .get(row.saturating_sub(1))
                .map(|row| num(row.get("tax_amount_for_current_item")))
                .unwrap_or_default();
            (base, rate / 100.0 * base)
        }
        "On Previous Row Total" => {
            let row = num(tax.get("row_id")).max(1.0) as usize;
            let base = taxes
                .get(row.saturating_sub(1))
                .map(|row| num(row.get("grand_total_for_current_item")))
                .unwrap_or_default();
            (base, rate / 100.0 * base)
        }
        "On Item Quantity" => (0.0, rate * num(item.get("qty"))),
        _ => {
            let base = num(item.get("net_amount"));
            (base, rate / 100.0 * base)
        }
    }
}

// Mirrors the exclusive-tax path of erpnext/public/js/controllers/taxes_and_totals.js.
pub(crate) fn calculate_transaction_totals(source: &Value, defaults: &SysDefaults) -> Value {
    let mut doc = source.clone();
    if num(doc.get("conversion_rate")) == 0.0
        && txt(doc.get("currency")) == defaults.default_currency
    {
        doc["conversion_rate"] = json!(1.0);
    }
    let mut items = doc
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut taxes = doc
        .get("taxes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    for item in &mut items {
        if item.get("qty").is_none_or(Value::is_null) {
            item["qty"] = json!(if value_is_truthy(doc.get("is_return")) {
                -1.0
            } else {
                1.0
            });
        }
        let amount = money(num(item.get("rate")) * num(item.get("qty")), defaults);
        item["net_rate"] = item.get("rate").cloned().unwrap_or(json!(0.0));
        put(item, "amount", amount);
        put(item, "net_amount", amount);
        put(
            item,
            "stock_qty",
            float(
                num(item.get("qty")) * num(item.get("conversion_factor")),
                defaults,
            ),
        );
        set_base(
            item,
            &doc,
            &[
                "price_list_rate",
                "rate",
                "amount",
                "net_rate",
                "net_amount",
            ],
            defaults,
        );
    }

    for tax in &mut taxes {
        for field in [
            "net_amount",
            "total",
            "tax_amount",
            "tax_amount_after_discount_amount",
            "tax_amount_for_current_item",
            "grand_total_for_current_item",
        ] {
            put(tax, field, 0.0);
        }
    }

    for field in [
        "total_qty",
        "total",
        "base_total",
        "net_total",
        "base_net_total",
    ] {
        put(&mut doc, field, 0.0);
    }
    for index in row_indexes(&doc) {
        let item = &items[index];
        for (target, source) in [
            ("total", "amount"),
            ("total_qty", "qty"),
            ("base_total", "base_amount"),
            ("net_total", "net_amount"),
            ("base_net_total", "base_net_amount"),
        ] {
            let accumulated = num(doc.get(target)) + num(item.get(source));
            put(&mut doc, target, accumulated);
        }
    }
    for field in ["total", "base_total", "net_total", "base_net_total"] {
        let rounded = money(num(doc.get(field)), defaults);
        put(&mut doc, field, rounded);
    }

    // Additional discounts are distributed proportionally over net amounts, then taxes run again.
    let mut discount = money(num(doc.get("discount_amount")), defaults);
    let percentage = num(doc.get("additional_discount_percentage"));
    if percentage != 0.0 {
        let base_field = if txt(doc.get("apply_discount_on")) == "Grand Total" {
            "grand_total"
        } else {
            "net_total"
        };
        discount = money(num(doc.get(base_field)) * percentage / 100.0, defaults);
        put(&mut doc, "discount_amount", discount);
    }
    if discount != 0.0
        && txt(doc.get("apply_discount_on")) == "Net Total"
        && num(doc.get("net_total")) != 0.0
    {
        let total = num(doc.get("net_total"));
        let mut distributed = 0.0;
        let indexes = row_indexes(&doc);
        for (position, index) in indexes.iter().enumerate() {
            let item = &mut items[*index];
            let net = num(item.get("net_amount"));
            let share = if position + 1 == indexes.len() {
                discount - distributed
            } else {
                money(discount * net / total, defaults)
            };
            distributed += share;
            let adjusted = money(net - share, defaults);
            put(item, "net_amount", adjusted);
            put(
                item,
                "net_rate",
                if num(item.get("qty")) != 0.0 {
                    money(adjusted / num(item.get("qty")), defaults)
                } else {
                    0.0
                },
            );
            set_base(item, &doc, &["net_rate", "net_amount"], defaults);
        }
        let adjusted_net = money(num(doc.get("net_total")) - discount, defaults);
        put(&mut doc, "net_total", adjusted_net);
        let adjusted_base_net = base(num(doc.get("net_total")), &doc, defaults);
        put(&mut doc, "base_net_total", adjusted_base_net);
    }
    let base_discount = base(discount, &doc, defaults);
    put(&mut doc, "base_discount_amount", base_discount);

    for item_index in row_indexes(&doc) {
        for tax_index in 0..taxes.len() {
            let previous_taxes = taxes.clone();
            let (current_net, mut current_tax) =
                current_tax(&items, item_index, &previous_taxes, tax_index, defaults);
            taxes[tax_index]["tax_amount_for_current_item"] = json!(current_tax);
            taxes[tax_index]["tax_amount"] =
                json!(num(taxes[tax_index].get("tax_amount")) + current_tax);
            taxes[tax_index]["tax_amount_after_discount_amount"] =
                json!(num(taxes[tax_index].get("tax_amount_after_discount_amount")) + current_tax);
            taxes[tax_index]["net_amount"] =
                json!(num(taxes[tax_index].get("net_amount")) + current_net);
            if txt(taxes[tax_index].get("category")) == "Valuation" {
                current_tax = 0.0;
            }
            if txt(taxes[tax_index].get("add_deduct_tax")) == "Deduct" {
                current_tax *= -1.0;
            }
            let item_net = num(items[item_index].get("net_amount"));
            let grand = if tax_index == 0 {
                item_net + current_tax
            } else {
                num(taxes[tax_index - 1].get("grand_total_for_current_item")) + current_tax
            };
            taxes[tax_index]["grand_total_for_current_item"] = json!(grand);
        }
    }
    for index in 0..taxes.len() {
        for field in [
            "tax_amount",
            "tax_amount_after_discount_amount",
            "net_amount",
        ] {
            let rounded = money(num(taxes[index].get(field)), defaults);
            put(&mut taxes[index], field, rounded);
        }
        let mut amount = num(taxes[index].get("tax_amount_after_discount_amount"));
        if txt(taxes[index].get("category")) == "Valuation" {
            amount = 0.0;
        }
        if txt(taxes[index].get("add_deduct_tax")) == "Deduct" {
            amount *= -1.0;
        }
        let base_total = if index == 0 {
            num(doc.get("net_total"))
        } else {
            num(taxes[index - 1].get("total"))
        };
        put(
            &mut taxes[index],
            "total",
            money(base_total + amount, defaults),
        );
        set_base(
            &mut taxes[index],
            &doc,
            &[
                "tax_amount",
                "tax_amount_after_discount_amount",
                "net_amount",
                "total",
            ],
            defaults,
        );
    }

    let grand = taxes
        .last()
        .map(|tax| num(tax.get("total")))
        .unwrap_or_else(|| num(doc.get("net_total")));
    put(&mut doc, "grand_total", money(grand, defaults));
    let total_taxes = money(
        num(doc.get("grand_total")) - num(doc.get("net_total")),
        defaults,
    );
    put(&mut doc, "total_taxes_and_charges", total_taxes);
    let base_grand = if num(doc.get("total_taxes_and_charges")) != 0.0 {
        base(num(doc.get("grand_total")), &doc, defaults)
    } else {
        num(doc.get("base_net_total"))
    };
    put(&mut doc, "base_grand_total", base_grand);
    let base_taxes = base(num(doc.get("total_taxes_and_charges")), &doc, defaults);
    put(&mut doc, "base_total_taxes_and_charges", base_taxes);

    let rounded = if value_is_truthy(doc.get("disable_rounded_total")) {
        0.0
    } else if let Some(fraction) = defaults
        .smallest_currency_fraction_value
        .filter(|fraction| *fraction > 0.0)
    {
        let remainder = num(doc.get("grand_total")) % fraction;
        if remainder > fraction / 2.0 {
            num(doc.get("grand_total")) + fraction - remainder
        } else {
            num(doc.get("grand_total")) - remainder
        }
    } else {
        num(doc.get("grand_total")).round()
    };
    put(&mut doc, "rounded_total", money(rounded, defaults));
    let adjustment = money(
        num(doc.get("rounded_total")) - num(doc.get("grand_total")),
        defaults,
    );
    put(&mut doc, "rounding_adjustment", adjustment);
    let base_rounded = base(num(doc.get("rounded_total")), &doc, defaults);
    put(&mut doc, "base_rounded_total", base_rounded);
    let base_adjustment = base(num(doc.get("rounding_adjustment")), &doc, defaults);
    put(&mut doc, "base_rounding_adjustment", base_adjustment);

    doc["items"] = Value::Array(items);
    doc["taxes"] = Value::Array(taxes);
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> SysDefaults {
        SysDefaults {
            smallest_currency_fraction_value: Some(0.01),
            ..SysDefaults::default()
        }
    }

    #[test]
    fn exclusive_taxes_and_totals_match_desk_rounding() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1,
            "items":[{"doctype":"Sales Order Item", "qty":3, "rate":7.025, "conversion_factor":1}],
            "taxes":[{"doctype":"Sales Taxes and Charges", "idx":1, "charge_type":"On Net Total", "account_head":"VAT", "rate":10}]});
        let out = calculate_transaction_totals(&doc, &defaults());
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(21.08));
        assert_eq!(out["net_total"].as_f64(), Some(21.08));
        assert_eq!(out["taxes"][0]["tax_amount"].as_f64(), Some(2.11));
        assert_eq!(out["grand_total"].as_f64(), Some(23.19));
        assert_eq!(out["rounded_total"].as_f64(), Some(23.19));
    }

    #[test]
    fn net_discount_is_distributed_before_tax() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1, "apply_discount_on":"Net Total", "additional_discount_percentage":10,
            "items":[{"doctype":"Sales Order Item", "qty":1, "rate":100, "conversion_factor":1},{"doctype":"Sales Order Item", "qty":1, "rate":50, "conversion_factor":1}],
            "taxes":[{"doctype":"Sales Taxes and Charges", "idx":1, "charge_type":"On Net Total", "account_head":"VAT", "rate":10}]});
        let out = calculate_transaction_totals(&doc, &defaults());
        assert_eq!(out["discount_amount"].as_f64(), Some(15.0));
        assert_eq!(out["items"][0]["net_amount"].as_f64(), Some(90.0));
        assert_eq!(out["items"][1]["net_amount"].as_f64(), Some(45.0));
        assert_eq!(out["grand_total"].as_f64(), Some(148.5));
    }

    #[test]
    fn margin_and_discount_item_math_matches_desk() {
        let mut item = json!({"price_list_rate":100.0, "margin_type":"Percentage", "margin_rate_or_amount":10, "discount_percentage":5});
        apply_pricing_rule_on_item(&mut item, &defaults());
        assert_eq!(item["rate_with_margin"].as_f64(), Some(110.0));
        assert_eq!(item["discount_amount"].as_f64(), Some(5.5));
        assert_eq!(item["rate"].as_f64(), Some(104.5));
    }
}
