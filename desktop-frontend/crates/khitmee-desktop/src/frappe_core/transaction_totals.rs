use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::write_path::value_is_truthy;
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

fn remove_field(row: &mut Value, field: &str) {
    if let Some(object) = row.as_object_mut() {
        object.remove(field);
    }
}

pub(crate) fn round_js(value: f64, precision: usize) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let factor = 10_f64.powi(precision as i32);
    let scaled = ((value.abs() * factor) * 100_000_000.0).round() / 100_000_000.0;
    let rounded = if precision == 0 {
        scaled.round_ties_even()
    } else {
        scaled.round()
    } * value.signum()
        / factor;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn field_precision(field: &str, defaults: &SysDefaults) -> usize {
    match field {
        "conversion_rate" | "plc_conversion_rate" | "conversion_factor" => 9,
        "qty"
        | "stock_qty"
        | "rejected_qty"
        | "total_qty"
        | "total_weight"
        | "weight_per_unit"
        | "margin_rate_or_amount"
        | "discount_percentage"
        | "additional_discount_percentage" => defaults.float_precision,
        _ if field.ends_with("percentage") => defaults.float_precision,
        "rate_with_margin"
        | "discount_amount"
        | "amount"
        | "net_rate"
        | "net_amount"
        | "price_list_rate"
        | "tax_amount"
        | "tax_amount_after_discount_amount"
        | "total"
        | "grand_total"
        | "total_taxes_and_charges"
        | "rounding_adjustment"
        | "rounded_total"
        | "distributed_discount_amount" => defaults.currency_precision,
        _ if field.starts_with("base_") => defaults.currency_precision,
        _ => defaults.currency_precision,
    }
}

fn rounded_field(value: f64, field: &str, defaults: &SysDefaults) -> f64 {
    round_js(value, field_precision(field, defaults))
}

fn money(value: f64, defaults: &SysDefaults) -> f64 {
    round_js(value, defaults.currency_precision)
}

fn float(value: f64, defaults: &SysDefaults) -> f64 {
    round_js(value, defaults.float_precision)
}

fn set_base(row: &mut Value, conversion_rate: f64, fields: &[&str], defaults: &SysDefaults) {
    for field in fields {
        let source = rounded_field(num(row.get(field)), field, defaults);
        let base_field = format!("base_{field}");
        put(
            row,
            &base_field,
            rounded_field(source * conversion_rate, &base_field, defaults),
        );
    }
}

pub(crate) fn apply_pricing_rule_on_item(item: &mut Value, defaults: &SysDefaults) {
    let mut effective_rate = num(item.get("price_list_rate"));
    if matches!(txt(item.get("parenttype")), "Sales Order" | "Quotation")
        && num(item.get("blanket_order_rate")) != 0.0
    {
        let conversion = num(item.get("conversion_factor"));
        effective_rate =
            num(item.get("blanket_order_rate")) * if conversion != 0.0 { conversion } else { 1.0 };
    }
    let margin = num(item.get("margin_rate_or_amount"));
    let with_margin = if txt(item.get("margin_type")) == "Percentage" {
        effective_rate * (1.0 + margin / 100.0)
    } else {
        effective_rate + margin
    };
    let with_margin = rounded_field(with_margin, "rate_with_margin", defaults);
    put(item, "rate_with_margin", with_margin);
    if num(item.get("discount_percentage")) != 0.0 {
        let amount = rounded_field(
            with_margin * num(item.get("discount_percentage")) / 100.0,
            "discount_amount",
            defaults,
        );
        put(item, "discount_amount", amount);
    }
    let mut rate = with_margin;
    if num(item.get("discount_amount")) != 0.0 {
        rate -= num(item.get("discount_amount"));
    }
    put(item, "rate", rounded_field(rate, "rate", defaults));
}

struct TotalsCalculator<'a> {
    doc: Value,
    items: Vec<Value>,
    defaults: &'a SysDefaults,
}

impl<'a> TotalsCalculator<'a> {
    fn new(source: &Value, defaults: &'a SysDefaults) -> Self {
        Self {
            doc: source.clone(),
            items: source["items"].as_array().cloned().unwrap_or_default(),
            defaults,
        }
    }

    fn calculate(mut self) -> Value {
        self.validate_conversion_rate();
        self.calculate_item_values();
        self.calculate_net_total();
        self.doc["grand_total"] = self.doc["net_total"].clone();
        self.doc["base_grand_total"] = self.doc["base_net_total"].clone();
        self.set_rounded_total();
        self.cleanup();
        self.doc["items"] = Value::Array(self.items);
        self.doc
    }

    fn ledger_indexes(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                (txt(self.doc.get("doctype")) != "Quotation"
                    || !value_is_truthy(item.get("is_alternative")))
                .then_some(index)
            })
            .collect()
    }

    fn conversion_rate(&self) -> f64 {
        num(self.doc.get("conversion_rate"))
    }

    fn validate_conversion_rate(&mut self) {
        let conversion = rounded_field(
            num(self.doc.get("conversion_rate")),
            "conversion_rate",
            self.defaults,
        );
        put(&mut self.doc, "conversion_rate", conversion);
        if conversion == 0.0 && txt(self.doc.get("currency")) == self.defaults.default_currency {
            put(&mut self.doc, "conversion_rate", 1.0);
        }
    }

    fn calculate_item_values(&mut self) {
        let conversion_rate = self.conversion_rate();
        let is_return = value_is_truthy(self.doc.get("is_return"));
        let is_debit_note = value_is_truthy(self.doc.get("is_debit_note"));
        let doctype = txt(self.doc.get("doctype")).to_owned();
        for item in &mut self.items {
            for field in [
                "qty",
                "rate",
                "price_list_rate",
                "discount_amount",
                "discount_percentage",
                "margin_rate_or_amount",
            ] {
                if item.get(field).is_some() {
                    let rounded = rounded_field(num(item.get(field)), field, self.defaults);
                    put(item, field, rounded);
                }
            }
            item["_mapped_discount_inclusive_amount"] = json!(0);
            item["net_rate"] = item.get("rate").cloned().unwrap_or(json!(0.0));
            if item.get("qty").is_none() {
                item["qty"] = json!(if is_return { -1.0 } else { 1.0 });
            }
            let amount = if !(is_return || is_debit_note) {
                rounded_field(
                    num(item.get("rate")) * num(item.get("qty")),
                    "amount",
                    self.defaults,
                )
            } else {
                let mut qty = num(item.get("qty"));
                if qty == 0.0 {
                    qty = if is_debit_note { 1.0 } else { -1.0 };
                    if doctype != "Purchase Receipt" && num(self.doc.get("is_return")) == 1.0 {
                        qty = num(item.get("qty"));
                    }
                }
                rounded_field(num(item.get("rate")) * qty, "amount", self.defaults)
            };
            put(item, "amount", amount);
            put(item, "net_amount", amount);
            put(item, "item_tax_amount", 0.0);
            put(
                item,
                "total_weight",
                num(item.get("weight_per_unit")) * num(item.get("stock_qty")),
            );
            set_base(
                item,
                conversion_rate,
                &[
                    "price_list_rate",
                    "rate",
                    "amount",
                    "net_rate",
                    "net_amount",
                ],
                self.defaults,
            );
        }
    }

    fn calculate_net_total(&mut self) {
        let mut total_qty = 0.0;
        let mut total = 0.0;
        let mut base_total = 0.0;
        let mut net_total = 0.0;
        let mut base_net_total = 0.0;
        for index in self.ledger_indexes() {
            let item = &self.items[index];
            total += num(item.get("amount"));
            total_qty += num(item.get("qty"));
            base_total += num(item.get("base_amount"));
            net_total += num(item.get("net_amount"));
            base_net_total += num(item.get("base_net_amount"));
        }
        put(
            &mut self.doc,
            "total",
            rounded_field(total, "total", self.defaults),
        );
        put(&mut self.doc, "total_qty", total_qty);
        put(
            &mut self.doc,
            "base_total",
            rounded_field(base_total, "base_total", self.defaults),
        );
        put(
            &mut self.doc,
            "net_total",
            rounded_field(net_total, "net_total", self.defaults),
        );
        put(
            &mut self.doc,
            "base_net_total",
            rounded_field(base_net_total, "base_net_total", self.defaults),
        );
    }

    fn set_rounded_total(&mut self) {
        let disabled = value_is_truthy(self.doc.get("disable_rounded_total"));
        if disabled {
            put(&mut self.doc, "rounded_total", 0.0);
            put(&mut self.doc, "rounding_adjustment", 0.0);
        } else {
            let rounded = round_based_on_smallest_currency_fraction(
                num(self.doc.get("grand_total")),
                self.defaults,
            );
            let rounded = rounded_field(rounded, "rounded_total", self.defaults);
            let adjustment = rounded - num(self.doc.get("grand_total"));
            put(&mut self.doc, "rounded_total", rounded);
            put(
                &mut self.doc,
                "rounding_adjustment",
                rounded_field(adjustment, "rounding_adjustment", self.defaults),
            );
        }
        let conversion_rate = self.conversion_rate();
        set_base(
            &mut self.doc,
            conversion_rate,
            &["rounding_adjustment", "rounded_total"],
            self.defaults,
        );
        let base_grand = num(self.doc.get("base_grand_total"));
        if num(self.doc.get("rounding_adjustment")) != 0.0 {
            let base_adjustment = num(self.doc.get("base_rounded_total")) - base_grand;
            put(
                &mut self.doc,
                "base_rounding_adjustment",
                rounded_field(base_adjustment, "base_rounding_adjustment", self.defaults),
            );
        } else if num(self.doc.get("rounded_total")) != 0.0 {
            let base_rounded = base_grand + num(self.doc.get("base_rounding_adjustment"));
            put(
                &mut self.doc,
                "base_rounded_total",
                rounded_field(base_rounded, "base_rounded_total", self.defaults),
            );
        }
    }

    fn cleanup(&mut self) {
        self.doc["base_in_words"] = json!("");
        self.doc["in_words"] = json!("");
        for item in &mut self.items {
            if !matches!(
                txt(item.get("doctype")),
                "Purchase Invoice Item" | "Purchase Receipt Item"
            ) {
                remove_field(item, "item_tax_amount");
            }
        }
    }
}

fn round_based_on_smallest_currency_fraction(value: f64, defaults: &SysDefaults) -> f64 {
    if let Some(fraction) = defaults
        .smallest_currency_fraction_value
        .filter(|fraction| *fraction > 0.0)
    {
        let precision = defaults.currency_precision;
        let multiplier = 10_f64.powi(precision as i32);
        let remainder = if precision != 0 {
            ((value * multiplier) % (fraction * multiplier)) / multiplier
        } else {
            value % fraction
        };
        let remainder = round_js(remainder, precision);
        if remainder > fraction / 2.0 {
            value + fraction - remainder
        } else {
            value - remainder
        }
    } else {
        value.round()
    }
}

pub(crate) fn calculate_transaction_totals(source: &Value, defaults: &SysDefaults) -> Value {
    TotalsCalculator::new(source, defaults).calculate()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn margin_and_discount_item_math_matches_desk() {
        let mut item = json!({"price_list_rate":100.0, "margin_type":"Percentage", "margin_rate_or_amount":10, "discount_percentage":5});
        apply_pricing_rule_on_item(&mut item, &defaults());
        assert_eq!(item["rate_with_margin"].as_f64(), Some(110.0));
        assert_eq!(item["discount_amount"].as_f64(), Some(5.5));
        assert_eq!(item["rate"].as_f64(), Some(104.5));
    }

    fn defaults() -> SysDefaults {
        SysDefaults {
            smallest_currency_fraction_value: Some(0.01),
            ..SysDefaults::default()
        }
    }

    #[test]
    fn transaction_item_values_round_before_multiplication() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1,
            "items":[{"doctype":"Sales Order Item", "qty":3, "rate":7.025, "conversion_factor":1}],
            "taxes":[]});
        let out = calculate_transaction_totals(&doc, &defaults());
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(21.09));
        assert_eq!(out["net_total"].as_f64(), Some(21.09));
        assert_eq!(out["grand_total"].as_f64(), Some(21.09));
        assert_eq!(out["rounded_total"].as_f64(), Some(21.09));
    }
}
