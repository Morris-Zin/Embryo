use super::boot::{frappe_company_currency, frappe_fields, frappe_root_meta_ref};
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

#[derive(Clone, Copy, Default)]
pub(crate) enum RoundingMethod {
    #[default]
    Legacy,
    Bankers,
    Commercial,
}

impl RoundingMethod {
    fn from_boot(defaults: &Value) -> Self {
        match defaults["rounding_method"].as_str() {
            Some("Banker's Rounding") => Self::Bankers,
            Some("Commercial Rounding") => Self::Commercial,
            _ => Self::Legacy,
        }
    }
}

pub(crate) fn round_js(value: f64, precision: usize, method: RoundingMethod) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let factor = 10_f64.powi(precision as i32);
    let scaled = value.abs() * factor;
    let rounded = match method {
        RoundingMethod::Legacy => {
            let scaled = if (scaled.fract() - 0.5).abs() < 1e-8 {
                format!("{scaled:.8}").parse().unwrap_or(scaled)
            } else {
                scaled
            };
            if precision == 0 {
                scaled.round_ties_even()
            } else {
                scaled.round()
            }
        }
        RoundingMethod::Bankers => {
            let fraction = scaled.fract();
            let epsilon = 2_f64.powf(scaled.log2() - 52.0);
            let tie = if epsilon < 0.5 {
                (fraction - 0.5).abs() < epsilon
            } else {
                fraction == 0.5
            };
            if tie {
                let floor = scaled.floor();
                floor + floor % 2.0
            } else {
                scaled.round()
            }
        }
        RoundingMethod::Commercial => {
            let epsilon = 2_f64.powf(scaled.log2() - 52.0);
            (scaled + if epsilon < 0.25 { epsilon } else { 0.0 }).round()
        }
    } * value.signum()
        / factor;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

pub(crate) struct TransactionSettings<'a> {
    pub(crate) defaults: &'a SysDefaults,
    pub(crate) boot: Option<&'a Value>,
    pub(crate) metadata: Option<&'a Value>,
}

pub(crate) struct TransactionPrecision<'a> {
    pub(crate) currency_precision: usize,
    base_currency_precision: usize,
    pub(crate) float_precision: usize,
    pub(crate) rounding_method: RoundingMethod,
    company_currency: &'a str,
    smallest_currency_fraction: Option<f64>,
    metadata: Option<&'a Value>,
}

impl<'a> TransactionSettings<'a> {
    pub(crate) fn precision(&self, doc: &Value) -> TransactionPrecision<'a> {
        let sys = self.boot.map_or(&Value::Null, |boot| &boot["sysdefaults"]);
        let company_currency = frappe_company_currency(self.boot, doc)
            .filter(|code| !code.is_empty())
            .unwrap_or(&self.defaults.default_currency);
        let currency = doc["currency"].as_str().filter(|code| !code.is_empty());
        let field_currency = currency
            .or_else(|| sys["currency"].as_str())
            .or(Some("USD"));
        let currencies = self.boot.and_then(|boot| boot["docs"].as_array());
        let currency_doc = |code: &str| {
            currencies?
                .iter()
                .find(|row| row["doctype"] == ":Currency" && row["name"] == code)
        };
        let global_format = sys["number_format"]
            .as_str()
            .filter(|format| !format.is_empty())
            .unwrap_or(&self.defaults.number_format);
        let explicit_precision = self
            .boot
            .map_or(Some(self.defaults.currency_precision), |_| {
                numeric_precision(&sys["currency_precision"])
            });
        let currency_precision = |code: Option<&str>| {
            explicit_precision.unwrap_or_else(|| {
                let format = code
                    .and_then(currency_doc)
                    .filter(|_| num(sys.get("use_number_format_from_currency")) == 1.0)
                    .and_then(|record| record["number_format"].as_str())
                    .filter(|format| !format.is_empty())
                    .unwrap_or(global_format);
                number_format_precision(format)
            })
        };
        let smallest_currency_fraction = if self.boot.is_some() {
            currency
                .and_then(currency_doc)
                .map(|record| num(record.get("smallest_currency_fraction_value")))
                .filter(|fraction| fraction.is_finite() && *fraction != 0.0)
        } else if currency.is_none_or(|code| code == company_currency) {
            self.defaults.smallest_currency_fraction_value
        } else {
            None
        };
        TransactionPrecision {
            currency_precision: currency_precision(field_currency),
            base_currency_precision: currency_precision(Some(company_currency)),
            float_precision: if self.boot.is_some() {
                numeric_precision(&sys["float_precision"])
                    .filter(|precision| *precision != 0)
                    .unwrap_or(3)
            } else {
                self.defaults.float_precision
            },
            rounding_method: RoundingMethod::from_boot(sys),
            company_currency,
            smallest_currency_fraction,
            metadata: self.metadata,
        }
    }
}

fn numeric_precision(value: &Value) -> Option<usize> {
    value
        .as_u64()
        .map(|value| value as usize)
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn number_format_precision(format: &str) -> usize {
    let separator = match format {
        "#.###" | "#,###" => return 0,
        "#.###,##" | "# ###,##" => ',',
        _ => '.',
    };
    format.split(separator).nth(1).map_or(0, str::len)
}

fn field_precision(field: &str, row: &Value, defaults: &TransactionPrecision<'_>) -> usize {
    let currency_precision = if field.starts_with("base_") {
        defaults.base_currency_precision
    } else {
        defaults.currency_precision
    };
    if let Some(df) = defaults
        .metadata
        .and_then(|meta| frappe_root_meta_ref(meta, txt(row.get("doctype"))))
        .and_then(|meta| {
            frappe_fields(meta)
                .iter()
                .find(|df| df["fieldname"] == field)
        })
    {
        let precision = &df["precision"];
        if num(Some(precision)) != 0.0 || precision.as_str().is_some_and(|value| !value.is_empty())
        {
            return numeric_precision(precision).unwrap_or(0);
        }
        if df["fieldtype"] == "Currency" {
            return if df["options"] == "Company:company:default_currency" {
                defaults.base_currency_precision
            } else {
                currency_precision
            };
        }
        return defaults.float_precision;
    }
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
        _ => currency_precision,
    }
}

fn rounded_field(value: f64, field: &str, row: &Value, defaults: &TransactionPrecision<'_>) -> f64 {
    round_js(
        value,
        field_precision(field, row, defaults),
        defaults.rounding_method,
    )
}

fn money(value: f64, defaults: &TransactionPrecision<'_>) -> f64 {
    round_js(value, defaults.currency_precision, defaults.rounding_method)
}

fn float(value: f64, defaults: &TransactionPrecision<'_>) -> f64 {
    round_js(value, defaults.float_precision, defaults.rounding_method)
}

fn set_base(
    row: &mut Value,
    conversion_rate: f64,
    fields: &[&str],
    defaults: &TransactionPrecision<'_>,
) {
    for field in fields {
        let source = rounded_field(num(row.get(field)), field, row, defaults);
        let base_field = format!("base_{field}");
        let base = rounded_field(source * conversion_rate, &base_field, row, defaults);
        put(row, &base_field, base);
    }
}

pub(crate) fn apply_pricing_rule_on_item(item: &mut Value, defaults: &TransactionPrecision<'_>) {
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
    let with_margin = rounded_field(with_margin, "rate_with_margin", item, defaults);
    put(item, "rate_with_margin", with_margin);
    if num(item.get("discount_percentage")) != 0.0 {
        let amount = rounded_field(
            with_margin * num(item.get("discount_percentage")) / 100.0,
            "discount_amount",
            item,
            defaults,
        );
        put(item, "discount_amount", amount);
    }
    let mut rate = with_margin;
    if num(item.get("discount_amount")) != 0.0 {
        rate -= num(item.get("discount_amount"));
    }
    let rate = rounded_field(rate, "rate", item, defaults);
    put(item, "rate", rate);
}

struct TotalsCalculator<'a> {
    doc: Value,
    items: Vec<Value>,
    defaults: &'a TransactionPrecision<'a>,
}

impl<'a> TotalsCalculator<'a> {
    fn new(source: &Value, defaults: &'a TransactionPrecision<'a>) -> Self {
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
            &self.doc,
            self.defaults,
        );
        put(&mut self.doc, "conversion_rate", conversion);
        if conversion == 0.0 && txt(self.doc.get("currency")) == self.defaults.company_currency {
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
                    let rounded = rounded_field(num(item.get(field)), field, item, self.defaults);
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
                    item,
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
                rounded_field(num(item.get("rate")) * qty, "amount", item, self.defaults)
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
        for (field, value) in [
            ("total", total),
            ("base_total", base_total),
            ("net_total", net_total),
            ("base_net_total", base_net_total),
        ] {
            let value = rounded_field(value, field, &self.doc, self.defaults);
            put(&mut self.doc, field, value);
        }
        put(&mut self.doc, "total_qty", total_qty);
    }

    fn set_rounded_total(&mut self) {
        let disabled = value_is_truthy(self.doc.get("disable_rounded_total"));
        if disabled {
            put(&mut self.doc, "rounded_total", 0.0);
            put(&mut self.doc, "rounding_adjustment", 0.0);
        } else {
            let rounded = round_based_on_smallest_currency_fraction(
                num(self.doc.get("grand_total")),
                field_precision("rounded_total", &self.doc, self.defaults),
                self.defaults,
            );
            let adjustment = rounded - num(self.doc.get("grand_total"));
            let adjustment =
                rounded_field(adjustment, "rounding_adjustment", &self.doc, self.defaults);
            put(&mut self.doc, "rounded_total", rounded);
            put(&mut self.doc, "rounding_adjustment", adjustment);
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
            let base_adjustment = rounded_field(
                base_adjustment,
                "base_rounding_adjustment",
                &self.doc,
                self.defaults,
            );
            put(&mut self.doc, "base_rounding_adjustment", base_adjustment);
        } else if num(self.doc.get("rounded_total")) != 0.0 {
            let base_rounded = base_grand + num(self.doc.get("base_rounding_adjustment"));
            let base_rounded =
                rounded_field(base_rounded, "base_rounded_total", &self.doc, self.defaults);
            put(&mut self.doc, "base_rounded_total", base_rounded);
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

fn round_based_on_smallest_currency_fraction(
    value: f64,
    precision: usize,
    defaults: &TransactionPrecision<'_>,
) -> f64 {
    if let Some(fraction) = defaults.smallest_currency_fraction {
        let multiplier = 10_f64.powi(precision as i32);
        let remainder = if precision != 0 {
            ((value * multiplier) % (fraction * multiplier)) / multiplier
        } else {
            value % fraction
        };
        let remainder = round_js(remainder, precision, defaults.rounding_method);
        if remainder > fraction / 2.0 {
            value + (fraction - remainder)
        } else {
            value - remainder
        }
    } else {
        round_js(value, 0, defaults.rounding_method)
    }
}

pub(crate) fn calculate_transaction_totals(
    source: &Value,
    settings: &TransactionSettings<'_>,
) -> Value {
    TotalsCalculator::new(source, &settings.precision(source)).calculate()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn margin_and_discount_item_math_matches_desk() {
        let mut item = json!({"price_list_rate":100.0, "margin_type":"Percentage", "margin_rate_or_amount":10, "discount_percentage":5});
        apply_pricing_rule_on_item(&mut item, &settings(&defaults()).precision(&Value::Null));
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

    fn settings(defaults: &SysDefaults) -> TransactionSettings<'_> {
        TransactionSettings {
            defaults,
            boot: None,
            metadata: None,
        }
    }

    #[test]
    fn transaction_item_values_round_before_multiplication() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1,
            "items":[{"doctype":"Sales Order Item", "qty":3, "rate":7.025, "conversion_factor":1}],
            "taxes":[]});
        let out = calculate_transaction_totals(&doc, &settings(&defaults()));
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(21.09));
        assert_eq!(out["net_total"].as_f64(), Some(21.09));
        assert_eq!(out["grand_total"].as_f64(), Some(21.09));
        assert_eq!(out["rounded_total"].as_f64(), Some(21.09));
    }

    #[test]
    fn configured_rounding_matches_desk_halfway_values() {
        let methods = [
            "Banker's Rounding (legacy)",
            "Banker's Rounding",
            "Commercial Rounding",
        ];
        for (value, precision, expected) in [
            (2.5, 0, [2.0, 2.0, 3.0]),
            (3.5, 0, [4.0, 4.0, 4.0]),
            (-2.5, 0, [-2.0, -2.0, -3.0]),
            (7.025, 2, [7.03, 7.02, 7.03]),
            (-1.005, 2, [-1.01, -1.0, -1.01]),
            (7.02499999999, 2, [7.03, 7.02, 7.02]),
            (2.5000000001, 0, [2.0, 3.0, 3.0]),
        ] {
            for (method, expected) in methods.into_iter().zip(expected) {
                let defaults = json!({"rounding_method": method});
                assert_eq!(
                    round_js(value, precision, RoundingMethod::from_boot(&defaults)),
                    expected,
                    "{method}({value}, {precision})",
                );
            }
        }
    }

    #[test]
    fn foreign_currency_uses_its_format_and_fraction_with_company_base_precision() {
        let defaults = defaults();
        let mut boot = json!({
            "sysdefaults": {
                "number_format": "#,###", "use_number_format_from_currency": "1",
                "rounding_method": "Banker's Rounding"
            },
            "docs": [
                {"doctype": ":Company", "name": "Branch", "default_currency": "JPY"},
                {"doctype": ":Currency", "name": "JPY", "number_format": "#,###", "smallest_currency_fraction_value": 1},
                {"doctype": ":Currency", "name": "USD", "number_format": "#.###,##", "smallest_currency_fraction_value": "0.25"}
            ]
        });
        let metadata = json!({"docs": [{"name": "Sales Order Item", "fields": [
            {"fieldname": "rate", "fieldtype": "Currency", "precision": "3"}
        ]}]});
        let doc = json!({"doctype": "Sales Order", "company": "Branch", "currency": "USD", "conversion_rate": 2,
            "items": [{"doctype": "Sales Order Item", "qty": 1, "rate": 20.375}]});
        let calculate = |boot: &Value| {
            calculate_transaction_totals(
                &doc,
                &TransactionSettings {
                    defaults: &defaults,
                    boot: Some(boot),
                    metadata: Some(&metadata),
                },
            )
        };

        let out = calculate(&boot);
        assert_eq!(out["items"][0]["rate"].as_f64(), Some(20.375));
        assert_eq!(out["grand_total"].as_f64(), Some(20.38));
        assert_eq!(out["rounded_total"].as_f64(), Some(20.5));
        assert_eq!(out["base_grand_total"].as_f64(), Some(41.0));

        boot["sysdefaults"]["currency_precision"] = json!("3");
        let out = calculate(&boot);
        assert_eq!(out["grand_total"].as_f64(), Some(20.375));
        assert_eq!(out["rounded_total"].as_f64(), Some(20.25));
        assert_eq!(out["base_grand_total"].as_f64(), Some(40.75));
    }
}
