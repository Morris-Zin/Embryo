use super::transaction_totals::{
    apply_pricing_rule_on_item, calculate_transaction_totals, rounded_field, TransactionPrecision,
    TransactionSettings,
};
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

fn manual_rate(item: &mut Value, conversion_rate: f64, defaults: &TransactionPrecision<'_>) {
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
        let with_margin = rounded_field(with_margin, "rate_with_margin", item, defaults);
        if num(item.get("discount_percentage")) != 0.0 {
            let discount = rounded_field(
                with_margin * num(item.get("discount_percentage")) / 100.0,
                "discount_amount",
                item,
                defaults,
            );
            put(item, "discount_amount", discount);
        }
        let calculated = rounded_field(
            with_margin - num(item.get("discount_amount")),
            "rate",
            item,
            defaults,
        );
        let rate = rounded_field(num(item.get("rate")), "rate", item, defaults);
        if (calculated - rate).abs() > 0.0000001 {
            if rate > price {
                item["margin_type"] = json!("Amount");
                let margin = rounded_field(rate - price, "margin_rate_or_amount", item, defaults);
                put(item, "margin_rate_or_amount", margin);
                put(item, "rate_with_margin", rate);
                put(item, "discount_amount", 0.0);
                put(item, "discount_percentage", 0.0);
            } else {
                item["margin_type"] = json!("");
                put(item, "margin_rate_or_amount", 0.0);
                put(item, "rate_with_margin", price);
                let discount = rounded_field(price - rate, "discount_amount", item, defaults);
                put(item, "discount_amount", discount);
                put(item, "discount_percentage", 0.0);
            }
        }
    }
    let base_rate = rounded_field(
        num(item.get("rate_with_margin")) * conversion_rate,
        "base_rate_with_margin",
        item,
        defaults,
    );
    put(item, "base_rate_with_margin", base_rate);
}

pub(crate) fn apply_item_trigger(
    source: &Value,
    index: usize,
    field: &str,
    settings: &TransactionSettings<'_>,
) -> Result<Value, String> {
    let mut doc = source.clone();
    let precision = settings.precision(source);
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
                    apply_pricing_rule_on_item(row, &precision);
                    if rate != num(row.get("rate")) {
                        manual_rate(row, conversion_rate, &precision);
                    }
                }
            }
            stock_uom_rate(&mut doc, index);
        }
        "rate" => {
            if let Some(row) = item_mut(&mut doc, index) {
                manual_rate(row, conversion_rate, &precision);
            }
            stock_uom_rate(&mut doc, index);
        }
        _ => {}
    }
    Ok(calculate_transaction_totals(&doc, settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::sysdefaults::SysDefaults;

    fn settings(defaults: &SysDefaults) -> TransactionSettings<'_> {
        TransactionSettings {
            defaults,
            boot: None,
            metadata: None,
        }
    }

    #[test]
    fn manual_rate_becomes_amount_margin_above_price_list() {
        let mut row = json!({"price_list_rate":100.0, "rate":125.0});
        manual_rate(
            &mut row,
            1.0,
            &settings(&SysDefaults::default()).precision(&Value::Null),
        );
        assert_eq!(row["margin_type"], "Amount");
        assert_eq!(row["margin_rate_or_amount"].as_f64(), Some(25.0));
        assert_eq!(row["discount_amount"].as_f64(), Some(0.0));
    }

    #[test]
    fn manual_rate_below_price_list_becomes_discount_amount() {
        let mut row = json!({"price_list_rate":100.0, "rate":80.0});
        manual_rate(
            &mut row,
            1.0,
            &settings(&SysDefaults::default()).precision(&Value::Null),
        );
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
            &settings(&SysDefaults::default()),
        )
        .unwrap();
        assert_eq!(out["items"][0]["rate"].as_f64(), Some(90.0));
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(180.0));
        assert_eq!(out["grand_total"].as_f64(), Some(180.0));
    }
}
