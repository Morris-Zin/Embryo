use super::transaction_totals::{apply_pricing_rule_on_item, calculate_transaction_totals, round_js};
use khitmee_erp::sysdefaults::SysDefaults;
use serde_json::{json, Value};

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

fn item_mut(doc: &mut Value, index: usize) -> Option<&mut Value> {
    doc.get_mut("items")?.as_array_mut()?.get_mut(index)
}

fn stock_uom_rate(doc: &mut Value, index: usize) {
    let Some(item) = item_mut(doc, index) else {
        return;
    };
    let conversion = num(item.get("conversion_factor"));
    let rate = num(item.get("rate"));
    if rate != 0.0 && conversion != 0.0 {
        put(item, "stock_uom_rate", rate / conversion);
    }
}

fn manual_rate(item: &mut Value, conversion_rate: f64, defaults: &SysDefaults) {
    let price = num(item.get("price_list_rate"));
    if price == 0.0 || num(item.get("blanket_order_rate")) != 0.0 {
        item["margin_type"] = json!("");
        for field in [
            "margin_rate_or_amount",
            "rate_with_margin",
            "discount_amount",
            "discount_percentage",
        ] {
            put(item, field, 0.0);
        }
    } else {
        let margin = num(item.get("margin_rate_or_amount"));
        let with_margin = if txt(item.get("margin_type")) == "Percentage" {
            price * (1.0 + margin / 100.0)
        } else {
            price + margin
        };
        let with_margin = round_js(with_margin, defaults.currency_precision);
        if num(item.get("discount_percentage")) != 0.0 {
            let discount = round_js(
                with_margin * num(item.get("discount_percentage")) / 100.0,
                defaults.currency_precision,
            );
            put(item, "discount_amount", discount);
        }
        let calculated = round_js(
            with_margin - num(item.get("discount_amount")),
            defaults.currency_precision,
        );
        let rate = round_js(num(item.get("rate")), defaults.currency_precision);
        if (calculated - rate).abs() > 0.0000001 {
            if rate > price {
                item["margin_type"] = json!("Amount");
                put(
                    item,
                    "margin_rate_or_amount",
                    round_js(rate - price, defaults.float_precision),
                );
                put(item, "rate_with_margin", rate);
                put(item, "discount_amount", 0.0);
                put(item, "discount_percentage", 0.0);
            } else {
                item["margin_type"] = json!("");
                put(item, "margin_rate_or_amount", 0.0);
                put(item, "rate_with_margin", price);
                put(
                    item,
                    "discount_amount",
                    round_js(price - rate, defaults.currency_precision),
                );
                put(item, "discount_percentage", 0.0);
            }
        }
    }
    put(
        item,
        "base_rate_with_margin",
        round_js(
            num(item.get("rate_with_margin")) * conversion_rate,
            defaults.currency_precision,
        ),
    );
}

pub(crate) fn apply_item_trigger(
    source: &Value,
    index: usize,
    field: &str,
    defaults: &SysDefaults,
) -> Result<Value, String> {
    let mut doc = source.clone();
    let conversion_rate = num(doc.get("conversion_rate"));
    match field {
        "price_list_rate"
        | "margin_type"
        | "margin_rate_or_amount"
        | "discount_percentage"
        | "discount_amount" => {
            if let Some(row) = item_mut(&mut doc, index) {
                if field == "discount_percentage" {
                    put(row, "discount_amount", 0.0);
                } else if field == "discount_amount" {
                    put(row, "discount_percentage", 0.0);
                }
                if field == "margin_type" && txt(row.get("margin_type")).is_empty() {
                    put(row, "margin_rate_or_amount", 0.0);
                }
                let selling = matches!(
                    txt(source.get("doctype")),
                    "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice"
                );
                if selling
                    && field.starts_with("discount_")
                    && num(row.get("price_list_rate")) == 0.0
                {
                    put(row, field, 0.0);
                } else {
                    let rate = num(row.get("rate"));
                    apply_pricing_rule_on_item(row, defaults);
                    if rate != num(row.get("rate")) {
                        manual_rate(row, conversion_rate, defaults);
                    }
                }
            }
            stock_uom_rate(&mut doc, index);
        }
        "rate" => {
            if let Some(row) = item_mut(&mut doc, index) {
                manual_rate(row, conversion_rate, defaults);
            }
            stock_uom_rate(&mut doc, index);
        }
        _ => {}
    }
    Ok(calculate_transaction_totals(&doc, defaults))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_rate_becomes_amount_margin_above_price_list() {
        let mut row = json!({"price_list_rate":100.0, "rate":125.0});
        manual_rate(&mut row, 1.0, &SysDefaults::default());
        assert_eq!(row["margin_type"], "Amount");
        assert_eq!(row["margin_rate_or_amount"].as_f64(), Some(25.0));
        assert_eq!(row["discount_amount"].as_f64(), Some(0.0));
    }

    #[test]
    fn manual_rate_below_price_list_becomes_discount_amount() {
        let mut row = json!({"price_list_rate":100.0, "rate":80.0});
        manual_rate(&mut row, 1.0, &SysDefaults::default());
        assert_eq!(row["margin_type"], "");
        assert_eq!(row["discount_amount"].as_f64(), Some(20.0));
        assert_eq!(row["rate_with_margin"].as_f64(), Some(100.0));
    }

    #[test]
    fn discount_edit_recalculates_rate_without_network() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1, "items":[{"qty":2, "price_list_rate":100, "discount_percentage":10, "conversion_factor":1}], "taxes":[]});
        let out = apply_item_trigger(
            &doc,
            0,
            "discount_percentage",
            &SysDefaults::default(),
        )
        .unwrap();
        assert_eq!(out["items"][0]["rate"].as_f64(), Some(90.0));
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(180.0));
        assert_eq!(out["grand_total"].as_f64(), Some(180.0));
    }
}
