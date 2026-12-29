use std::collections::HashMap;

use super::boot::{frappe_company_currency, frappe_fields, frappe_root_meta_ref};
use khitmee_erp::sysdefaults::{number_format_precision, SysDefaults};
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
    round_row_wise_tax: bool,
    company_currency: &'a str,
    smallest_currency_fraction: Option<f64>,
    metadata: Option<&'a Value>,
    bill_rejected_purchase_invoice_qty: bool,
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
            round_row_wise_tax: num(sys.get("round_row_wise_tax")) != 0.0,
            company_currency,
            smallest_currency_fraction,
            metadata: self.metadata,
            bill_rejected_purchase_invoice_qty: num(
                sys.get("set_valuation_rate_for_rejected_materials")
            ) != 0.0
                && num(sys.get("bill_for_rejected_quantity_in_purchase_invoice")) != 0.0,
        }
    }
}

fn numeric_precision(value: &Value) -> Option<usize> {
    value
        .as_u64()
        .map(|value| value as usize)
        .or_else(|| value.as_str()?.trim().parse().ok())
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
        | "received_qty"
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

pub(crate) fn rounded_field(
    value: f64,
    field: &str,
    row: &Value,
    defaults: &TransactionPrecision<'_>,
) -> f64 {
    round_js(
        value,
        field_precision(field, row, defaults),
        defaults.rounding_method,
    )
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

pub(super) const NOT_APPLICABLE_TAX: &str = "N/A";

pub(super) fn item_tax_map_entries(value: &Value) -> Vec<(String, Value)> {
    struct TaxMapEntries(Vec<(String, Value)>);

    impl<'de> serde::Deserialize<'de> for TaxMapEntries {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct EntriesVisitor;

            impl<'de> serde::de::Visitor<'de> for EntriesVisitor {
                type Value = TaxMapEntries;

                fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    formatter.write_str("an item tax map")
                }

                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Self::Value, A::Error> {
                    let mut entries = Vec::new();
                    while let Some(entry) = map.next_entry()? {
                        entries.push(entry);
                    }
                    Ok(TaxMapEntries(entries))
                }
            }
            deserializer.deserialize_map(EntriesVisitor)
        }
    }

    match value {
        Value::Object(map) => map.clone().into_iter().collect(),
        Value::String(raw) => serde_json::from_str::<TaxMapEntries>(raw)
            .map(|entries| entries.0)
            .unwrap_or_default(),
        _ => Vec::new(),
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

fn tax_rate(
    tax: &Value,
    item_map: &Map<String, Value>,
    defaults: &TransactionPrecision<'_>,
) -> Option<f64> {
    let account = txt(tax.get("account_head"));
    if let Some(value) = item_map.get(account) {
        if value.as_str() == Some(NOT_APPLICABLE_TAX) {
            return None;
        }
        return Some(rounded_field(num(Some(value)), "rate", tax, defaults));
    }
    Some(rounded_field(num(tax.get("rate")), "rate", tax, defaults))
}

fn tax_key(tax: &Value) -> i64 {
    num(tax.get("idx")).round() as i64
}

fn tax_group_key(item_map: &Map<String, Value>) -> String {
    let mut entries = item_map.iter().collect::<Vec<_>>();
    entries.sort_by(|(left, _), (right, _)| left.cmp(right));
    entries
        .into_iter()
        .map(|(key, value)| format!("{key}={}", serde_json::to_string(value).unwrap_or_default()))
        .collect::<Vec<_>>()
        .join("|")
}

fn row_id(tax: &Value) -> usize {
    let configured = num(tax.get("row_id")) as usize;
    if configured != 0 {
        configured
    } else {
        (num(tax.get("idx")) as usize).saturating_sub(1)
    }
}

fn signed_tax_amount(amount: f64, tax: &Value) -> f64 {
    let mut amount = amount;
    if !txt(tax.get("category")).is_empty() {
        if txt(tax.get("category")) == "Valuation" {
            amount = 0.0;
        }
        if txt(tax.get("add_deduct_tax")) == "Deduct" {
            amount *= -1.0;
        }
    }
    amount
}

#[derive(Clone, Copy, Default)]
struct ActualDistribution {
    net_total: f64,
    last_idx: usize,
}

struct TotalsCalculator<'a> {
    doc: Value,
    items: Vec<Value>,
    taxes: Vec<Value>,
    defaults: &'a TransactionPrecision<'a>,
    discount_amount_applied: bool,
    grand_total_diff: f64,
    grand_total_for_distributing_discount: Option<f64>,
    actual_tax_distribution: HashMap<i64, ActualDistribution>,
    round_row_wise_tax: bool,
}

impl<'a> TotalsCalculator<'a> {
    fn new(source: &Value, defaults: &'a TransactionPrecision<'a>) -> Self {
        Self {
            doc: source.clone(),
            items: source
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            taxes: source
                .get("taxes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            defaults,
            discount_amount_applied: false,
            grand_total_diff: 0.0,
            grand_total_for_distributing_discount: None,
            actual_tax_distribution: HashMap::new(),
            round_row_wise_tax: defaults.round_row_wise_tax,
        }
    }

    fn calculate(mut self) -> Value {
        self.calculate_discounted_totals();
        self.calculate_invoice_balances();
        self.calculate_commission();
        self.finish()
    }

    fn finish(mut self) -> Value {
        self.cleanup();
        self.doc["items"] = Value::Array(self.items);
        self.doc["taxes"] = Value::Array(self.taxes);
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

    // taxes_and_totals.js: calculate_discounted_totals
    fn calculate_discounted_totals(&mut self) {
        self.discount_amount_applied = false;
        self.grand_total_for_distributing_discount = None;
        self.calculate_core();
        self.calculate_discount_amount();
        if txt(self.doc.get("apply_discount_on")) == "Grand Total"
            && value_is_truthy(self.doc.get("is_cash_or_non_trade_discount"))
        {
            let discount = num(self.doc.get("discount_amount"));
            let base_discount = num(self.doc.get("base_discount_amount"));
            let grand_total = num(self.doc.get("grand_total")) - discount;
            let base_grand_total = num(self.doc.get("base_grand_total")) - base_discount;
            put(&mut self.doc, "grand_total", grand_total);
            put(&mut self.doc, "base_grand_total", base_grand_total);
            put(&mut self.doc, "rounding_adjustment", 0.0);
            put(&mut self.doc, "base_rounding_adjustment", 0.0);
            self.set_rounded_total();
        }
    }

    fn calculate_core(&mut self) {
        self.calculate_item_values();
        self.initialize_taxes();
        self.determine_exclusive_rate();
        self.apply_mapped_additional_discount();
        self.calculate_net_total();
        self.calculate_taxes();
        self.adjust_grand_total_for_inclusive_tax();
        self.calculate_totals();
    }

    fn validate_conversion_rate(&mut self) -> Result<(), String> {
        let conversion = rounded_field(
            num(self.doc.get("conversion_rate")),
            "conversion_rate",
            &self.doc,
            self.defaults,
        );
        put(&mut self.doc, "conversion_rate", conversion);
        if conversion != 0.0 {
            return Ok(());
        }
        let currency = txt(self.doc.get("currency"));
        let company_currency = self.defaults.company_currency;
        if currency == company_currency {
            put(&mut self.doc, "conversion_rate", 1.0);
            return Ok(());
        }
        let label = self
            .defaults
            .metadata
            .and_then(|meta| frappe_root_meta_ref(meta, txt(self.doc.get("doctype"))))
            .and_then(|meta| {
                frappe_fields(meta)
                    .iter()
                    .find(|field| field["fieldname"] == "conversion_rate")
            })
            .and_then(|field| field["label"].as_str())
            .unwrap_or("Exchange Rate");
        Err(format!("{label} is mandatory. Maybe Currency Exchange record is not created for {currency} to {company_currency}"))
    }

    fn calculate_item_values(&mut self) {
        if self.discount_amount_applied {
            return;
        }
        let conversion_rate = self.conversion_rate();
        let is_return = value_is_truthy(self.doc.get("is_return"));
        let is_debit_note = value_is_truthy(self.doc.get("is_debit_note"));
        let doctype = txt(self.doc.get("doctype")).to_owned();
        let internal_transfer = value_is_truthy(self.doc.get("is_internal_supplier"))
            && self.doc["represents_company"] == self.doc["company"];
        let bill_rejected_qty = doctype == "Purchase Invoice"
            && value_is_truthy(self.doc.get("update_stock"))
            && !internal_transfer
            && self.defaults.bill_rejected_purchase_invoice_qty;
        for item in &mut self.items {
            for field in [
                "qty",
                "rejected_qty",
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
                let mut billed_qty = num(item.get("qty"));
                if bill_rejected_qty {
                    billed_qty += num(item.get("rejected_qty"));
                }
                rounded_field(
                    num(item.get("rate")) * billed_qty,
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

    fn initialize_taxes(&mut self) {
        for tax in &mut self.taxes {
            if !value_is_truthy(tax.get("dont_recompute_tax")) {
                tax["item_wise_tax_detail"] = json!({});
            }
            for field in [
                "net_amount",
                "total",
                "tax_amount_after_discount_amount",
                "tax_amount_for_current_item",
                "grand_total_for_current_item",
                "tax_fraction_for_current_item",
                "grand_total_fraction_for_current_item",
            ] {
                put(tax, field, 0.0);
            }
            if txt(tax.get("charge_type")) != "Actual"
                && !(self.discount_amount_applied
                    && txt(self.doc.get("apply_discount_on")) == "Grand Total")
            {
                put(tax, "tax_amount", 0.0);
            }
        }
    }

    fn determine_exclusive_rate(&mut self) {
        if !self
            .taxes
            .iter()
            .any(|tax| value_is_truthy(tax.get("included_in_print_rate")))
        {
            return;
        }
        let mut net_totals: HashMap<String, (f64, f64)> = HashMap::new();
        let conversion_rate = self.conversion_rate();
        let discount_applied = self.discount_amount_applied;
        let round_row_wise = self.round_row_wise_tax;
        let doctype = txt(self.doc.get("doctype")).to_owned();
        let taxes = &mut self.taxes;
        for item in &mut self.items {
            if !discount_applied {
                item["_unrounded_net_amount"] = Value::Null;
            }
            let item_tax_map = tax_map(&item["item_tax_rate"]);
            let mut total_tax_slope = 0.0;
            let mut total_tax_intercept = 0.0;
            for tax_index in 0..taxes.len() {
                let (slope, intercept) =
                    current_tax_fraction(taxes, tax_index, &item_tax_map, item, self.defaults);
                put(
                    taxes.get_mut(tax_index).expect("tax index"),
                    "tax_fraction_for_current_item",
                    slope,
                );
                put(
                    taxes.get_mut(tax_index).expect("tax index"),
                    "inclusive_amount_per_qty",
                    intercept,
                );
                if tax_index == 0 {
                    put(
                        taxes.get_mut(tax_index).expect("tax index"),
                        "grand_total_fraction_for_current_item",
                        1.0 + slope,
                    );
                    put(
                        taxes.get_mut(tax_index).expect("tax index"),
                        "grand_total_amount_per_qty",
                        intercept,
                    );
                } else {
                    let previous = &taxes[tax_index - 1];
                    let grand_fraction =
                        num(previous.get("grand_total_fraction_for_current_item")) + slope;
                    let grand_intercept =
                        num(previous.get("grand_total_amount_per_qty")) + intercept;
                    put(
                        taxes.get_mut(tax_index).expect("tax index"),
                        "grand_total_fraction_for_current_item",
                        grand_fraction,
                    );
                    put(
                        taxes.get_mut(tax_index).expect("tax index"),
                        "grand_total_amount_per_qty",
                        grand_intercept,
                    );
                }
                total_tax_slope += slope;
                total_tax_intercept += intercept * num(item.get("qty"));
            }
            let stock_qty = num(item.get("qty")) * {
                let conversion = num(item.get("conversion_factor"));
                if conversion != 0.0 {
                    conversion
                } else {
                    1.0
                }
            };
            put(
                item,
                "_mapped_discount_inclusive_amount",
                num(item.get("mapped_additional_discount_amount"))
                    * stock_qty
                    * (1.0 + total_tax_slope),
            );
            if !discount_applied
                && num(item.get("qty")) != 0.0
                && (total_tax_intercept != 0.0 || total_tax_slope != 0.0)
            {
                let amount = num(item.get("amount")) - total_tax_intercept;
                let unrounded = amount / (1.0 + total_tax_slope);
                item["_unrounded_net_amount"] = json!(unrounded);
                let mut net_amount = rounded_field(unrounded, "net_amount", item, self.defaults);
                if !round_row_wise
                    && !(doctype == "Quotation" && value_is_truthy(item.get("is_alternative")))
                {
                    let key = tax_group_key(&item_tax_map);
                    let totals = net_totals.entry(key).or_default();
                    totals.0 += unrounded;
                    net_amount = rounded_field(
                        rounded_field(totals.0, "net_amount", item, self.defaults) - totals.1,
                        "net_amount",
                        item,
                        self.defaults,
                    );
                    totals.1 += net_amount;
                }
                put(item, "net_amount", net_amount);
                put(
                    item,
                    "net_rate",
                    rounded_field(
                        net_amount / num(item.get("qty")),
                        "net_rate",
                        item,
                        self.defaults,
                    ),
                );
                put(
                    item,
                    "discount_percentage",
                    rounded_field(
                        num(item.get("discount_percentage")),
                        "discount_percentage",
                        item,
                        self.defaults,
                    ),
                );
                set_base(
                    item,
                    conversion_rate,
                    &["net_rate", "net_amount"],
                    self.defaults,
                );
            }
        }
    }

    fn has_mapped_discount(&self) -> bool {
        !value_is_truthy(self.doc.get("is_consolidated"))
            && self
                .ledger_indexes()
                .into_iter()
                .any(|index| num(self.items[index].get("mapped_additional_discount_amount")) != 0.0)
    }

    fn apply_mapped_additional_discount(&mut self) {
        if self.discount_amount_applied || !self.has_mapped_discount() {
            return;
        }
        let conversion_rate = self.conversion_rate();
        let mut discount = 0.0;
        for index in self.ledger_indexes() {
            let item = &mut self.items[index];
            let conversion = num(item.get("conversion_factor"));
            let stock_qty = num(item.get("qty")) * if conversion != 0.0 { conversion } else { 1.0 };
            let distributed = rounded_field(
                num(item.get("mapped_additional_discount_amount")) * stock_qty,
                "distributed_discount_amount",
                item,
                self.defaults,
            );
            put(item, "distributed_discount_amount", distributed);
            if distributed == 0.0 {
                continue;
            }
            discount += distributed;
            let net_amount = rounded_field(
                num(item.get("net_amount")) - distributed,
                "net_amount",
                item,
                self.defaults,
            );
            put(item, "net_amount", net_amount);
            put(
                item,
                "net_rate",
                if num(item.get("qty")) != 0.0 {
                    rounded_field(
                        net_amount / num(item.get("qty")),
                        "net_rate",
                        item,
                        self.defaults,
                    )
                } else {
                    0.0
                },
            );
            item["_unrounded_net_amount"] = Value::Null;
            set_base(
                item,
                conversion_rate,
                &["net_rate", "net_amount"],
                self.defaults,
            );
        }
        self.doc["apply_discount_on"] = json!("Net Total");
        put(&mut self.doc, "additional_discount_percentage", 0.0);
        let discount = rounded_field(discount, "discount_amount", &self.doc, self.defaults);
        put(&mut self.doc, "discount_amount", discount);
        set_base(
            &mut self.doc,
            conversion_rate,
            &["discount_amount"],
            self.defaults,
        );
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

    fn set_actual_tax_distribution(&mut self) {
        self.actual_tax_distribution.clear();
        let indexes = self.ledger_indexes();
        let maps = indexes
            .iter()
            .map(|index| tax_map(&self.items[*index]["item_tax_rate"]))
            .collect::<Vec<_>>();
        for tax in &self.taxes {
            if txt(tax.get("charge_type")) != "Actual" {
                continue;
            }
            let mut distribution = ActualDistribution::default();
            let mut found = false;
            for (position, (index, item_map)) in indexes.iter().zip(&maps).enumerate() {
                if tax_rate(tax, item_map, self.defaults).is_some() {
                    distribution.net_total += num(self.items[*index].get("net_amount"));
                    distribution.last_idx = position;
                    found = true;
                }
            }
            if !found {
                distribution.last_idx = indexes.len().saturating_sub(1);
            }
            self.actual_tax_distribution
                .insert(tax_key(tax), distribution);
        }
    }

    fn calculate_taxes(&mut self) {
        self.grand_total_diff = 0.0;
        if self.taxes.is_empty() {
            return;
        }
        let mut actual_tax_dict = self
            .taxes
            .iter()
            .filter(|tax| txt(tax.get("charge_type")) == "Actual")
            .map(|tax| {
                (
                    tax_key(tax),
                    rounded_field(num(tax.get("tax_amount")), "tax_amount", tax, self.defaults),
                )
            })
            .collect::<HashMap<_, _>>();
        self.set_actual_tax_distribution();
        let indexes = self.ledger_indexes();
        for (position, item_index) in indexes.iter().enumerate() {
            let item = self.items[*item_index].clone();
            let item_tax_map = tax_map(&item["item_tax_rate"]);
            for tax_index in 0..self.taxes.len() {
                let (mut current_net, mut current_tax) = current_tax_amount(
                    &mut self.taxes,
                    tax_index,
                    &item,
                    &item_tax_map,
                    &self.actual_tax_distribution,
                    self.defaults,
                );
                if self.round_row_wise_tax {
                    current_tax = rounded_field(
                        current_tax,
                        "tax_amount",
                        &self.taxes[tax_index],
                        self.defaults,
                    );
                    current_net = rounded_field(
                        current_net,
                        "net_amount",
                        &self.taxes[tax_index],
                        self.defaults,
                    );
                }
                let key = tax_key(&self.taxes[tax_index]);
                if txt(self.taxes[tax_index].get("charge_type")) == "Actual" {
                    let remainder =
                        actual_tax_dict.get(&key).copied().unwrap_or_default() - current_tax;
                    actual_tax_dict.insert(key, remainder);
                    if position
                        == self
                            .actual_tax_distribution
                            .get(&key)
                            .map(|distribution| distribution.last_idx)
                            .unwrap_or_default()
                    {
                        current_tax += remainder;
                    }
                }
                if txt(self.taxes[tax_index].get("charge_type")) != "Actual"
                    && !(self.discount_amount_applied
                        && txt(self.doc.get("apply_discount_on")) == "Grand Total")
                {
                    let tax_amount = num(self.taxes[tax_index].get("tax_amount")) + current_tax;
                    let net_amount = num(self.taxes[tax_index].get("net_amount")) + current_net;
                    put(&mut self.taxes[tax_index], "tax_amount", tax_amount);
                    put(&mut self.taxes[tax_index], "net_amount", net_amount);
                }
                put(
                    &mut self.taxes[tax_index],
                    "tax_amount_for_current_item",
                    current_tax,
                );
                let after_discount =
                    num(self.taxes[tax_index].get("tax_amount_after_discount_amount"))
                        + current_tax;
                put(
                    &mut self.taxes[tax_index],
                    "tax_amount_after_discount_amount",
                    after_discount,
                );
                let signed = signed_tax_amount(current_tax, &self.taxes[tax_index]);
                let grand = if tax_index == 0 {
                    num(item.get("net_amount")) + signed
                } else {
                    num(self.taxes[tax_index - 1].get("grand_total_for_current_item")) + signed
                };
                put(
                    &mut self.taxes[tax_index],
                    "grand_total_for_current_item",
                    grand,
                );
            }
        }

        if txt(self.doc.get("apply_discount_on")) == "Grand Total"
            && (self.discount_amount_applied
                || num(self.doc.get("discount_amount")) != 0.0
                || num(self.doc.get("additional_discount_percentage")) != 0.0)
        {
            for index in 0..self.taxes.len() {
                if self.discount_amount_applied {
                    let rounded = rounded_field(
                        num(self.taxes[index].get("tax_amount_after_discount_amount")),
                        "tax_amount_after_discount_amount",
                        &self.taxes[index],
                        self.defaults,
                    );
                    put(
                        &mut self.taxes[index],
                        "tax_amount_after_discount_amount",
                        rounded,
                    );
                }
                self.set_cumulative_total(index);
            }
            if !self.discount_amount_applied {
                self.grand_total_for_distributing_discount =
                    self.taxes.last().map(|tax| num(tax.get("total")));
            } else {
                self.grand_total_diff = rounded_field(
                    self.grand_total_for_distributing_discount
                        .unwrap_or_default()
                        - num(self.doc.get("discount_amount"))
                        - self
                            .taxes
                            .last()
                            .map(|tax| num(tax.get("total")))
                            .unwrap_or_default(),
                    "grand_total",
                    &self.doc,
                    self.defaults,
                );
            }
        }

        for index in 0..self.taxes.len() {
            for field in [
                "tax_amount",
                "net_amount",
                "tax_amount_after_discount_amount",
            ] {
                let rounded = rounded_field(
                    num(self.taxes[index].get(field)),
                    field,
                    &self.taxes[index],
                    self.defaults,
                );
                put(&mut self.taxes[index], field, rounded);
            }
            let conversion_rate = self.conversion_rate();
            set_base(
                &mut self.taxes[index],
                conversion_rate,
                &[
                    "tax_amount",
                    "tax_amount_after_discount_amount",
                    "net_amount",
                ],
                self.defaults,
            );
            self.set_cumulative_total(index);
            let conversion_rate = self.conversion_rate();
            set_base(
                &mut self.taxes[index],
                conversion_rate,
                &["total"],
                self.defaults,
            );
        }
    }

    fn set_cumulative_total(&mut self, row_index: usize) {
        let amount = signed_tax_amount(
            num(self.taxes[row_index].get("tax_amount_after_discount_amount")),
            &self.taxes[row_index],
        );
        let base = if row_index == 0 {
            num(self.doc.get("net_total"))
        } else {
            num(self.taxes[row_index - 1].get("total"))
        };
        let total = rounded_field(
            base + amount,
            "total",
            &self.taxes[row_index],
            self.defaults,
        );
        put(&mut self.taxes[row_index], "total", total);
    }

    fn adjust_grand_total_for_inclusive_tax(&mut self) {
        let Some(last_tax) = self.taxes.last() else {
            return;
        };
        if !self
            .taxes
            .iter()
            .any(|tax| value_is_truthy(tax.get("included_in_print_rate")))
        {
            return;
        }
        let non_inclusive: f64 = self
            .taxes
            .iter()
            .filter(|tax| !value_is_truthy(tax.get("included_in_print_rate")))
            .map(|tax| {
                let mut amount = if txt(tax.get("category")) == "Valuation" {
                    0.0
                } else {
                    num(tax.get("tax_amount_after_discount_amount"))
                };
                if txt(tax.get("add_deduct_tax")) == "Deduct" {
                    amount *= -1.0;
                }
                amount
            })
            .sum();
        let last_total = rounded_field(
            num(last_tax.get("total")),
            "grand_total",
            &self.doc,
            self.defaults,
        );
        let mapped_inclusive: f64 = self
            .ledger_indexes()
            .into_iter()
            .map(|index| num(self.items[index].get("_mapped_discount_inclusive_amount")))
            .sum();
        let mut diff = num(self.doc.get("total")) + non_inclusive - last_total - mapped_inclusive;
        if self.discount_amount_applied && num(self.doc.get("discount_amount")) != 0.0 {
            diff -= num(self.doc.get("discount_amount"));
        }
        let diff = rounded_field(diff, "rounding_adjustment", &self.doc, self.defaults);
        let tolerance =
            5.0 / 10_f64.powi(field_precision("tax_amount", last_tax, self.defaults) as i32);
        self.grand_total_diff = if diff != 0.0 && diff.abs() <= tolerance {
            diff
        } else {
            0.0
        };
        if !self.discount_amount_applied {
            if let Some(total) = self.grand_total_for_distributing_discount.as_mut() {
                *total += self.grand_total_diff;
            }
        }
    }

    fn calculate_totals(&mut self) {
        let grand = self
            .taxes
            .last()
            .map(|tax| num(tax.get("total")) + self.grand_total_diff)
            .unwrap_or_else(|| num(self.doc.get("net_total")));
        put(&mut self.doc, "grand_total", grand);
        let total_taxes = rounded_field(
            num(self.doc.get("grand_total"))
                - num(self.doc.get("net_total"))
                - self.grand_total_diff,
            "total_taxes_and_charges",
            &self.doc,
            self.defaults,
        );
        put(&mut self.doc, "total_taxes_and_charges", total_taxes);
        let conversion_rate = self.conversion_rate();
        let selling = matches!(
            txt(self.doc.get("doctype")),
            "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice" | "POS Invoice"
        );
        if selling {
            let base_grand = if total_taxes != 0.0 {
                num(self.doc.get("grand_total")) * conversion_rate
            } else {
                num(self.doc.get("base_net_total"))
            };
            put(&mut self.doc, "base_grand_total", base_grand);
        } else {
            let mut charges_added = 0.0;
            let mut charges_deducted = 0.0;
            for tax in &self.taxes {
                if matches!(txt(tax.get("category")), "Valuation and Total" | "Total") {
                    let amount = num(tax.get("tax_amount_after_discount_amount"));
                    if txt(tax.get("add_deduct_tax")) == "Add" {
                        charges_added += amount;
                    } else {
                        charges_deducted += amount;
                    }
                }
            }
            for (field, charges) in [
                ("taxes_and_charges_added", charges_added),
                ("taxes_and_charges_deducted", charges_deducted),
            ] {
                let charges = rounded_field(charges, field, &self.doc, self.defaults);
                put(&mut self.doc, field, charges);
            }
            let has_charges = num(self.doc.get("taxes_and_charges_added")) != 0.0
                || num(self.doc.get("taxes_and_charges_deducted")) != 0.0;
            let base_grand = if has_charges {
                num(self.doc.get("grand_total")) * conversion_rate
            } else {
                num(self.doc.get("base_net_total"))
            };
            put(&mut self.doc, "base_grand_total", base_grand);
            set_base(
                &mut self.doc,
                conversion_rate,
                &["taxes_and_charges_added", "taxes_and_charges_deducted"],
                self.defaults,
            );
        }
        set_base(
            &mut self.doc,
            conversion_rate,
            &["total_taxes_and_charges"],
            self.defaults,
        );
        for field in ["grand_total", "base_grand_total"] {
            let value = rounded_field(num(self.doc.get(field)), field, &self.doc, self.defaults);
            put(&mut self.doc, field, value);
        }
        self.set_rounded_total();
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

    fn calculate_discount_amount(&mut self) {
        if self.has_mapped_discount() {
            return;
        }
        if num(self.doc.get("additional_discount_percentage")) != 0.0 {
            let base_field = if txt(self.doc.get("apply_discount_on")) == "Grand Total" {
                "grand_total"
            } else {
                "net_total"
            };
            let discount = rounded_field(
                num(self.doc.get(base_field)) * num(self.doc.get("additional_discount_percentage"))
                    / 100.0,
                "discount_amount",
                &self.doc,
                self.defaults,
            );
            put(&mut self.doc, "discount_amount", discount);
        }
        self.apply_discount_amount();
    }

    fn apply_discount_amount(&mut self) {
        put(&mut self.doc, "base_discount_amount", 0.0);
        let discount = num(self.doc.get("discount_amount"));
        if discount == 0.0 {
            return;
        }
        let base_discount = discount * self.conversion_rate();
        let base_discount = rounded_field(
            base_discount,
            "base_discount_amount",
            &self.doc,
            self.defaults,
        );
        put(&mut self.doc, "base_discount_amount", base_discount);
        if txt(self.doc.get("apply_discount_on")) == "Grand Total"
            && value_is_truthy(self.doc.get("is_cash_or_non_trade_discount"))
        {
            return;
        }
        let total = self.total_for_discount_amount();
        if total == 0.0 {
            return;
        }
        let use_unrounded = txt(self.doc.get("apply_discount_on")) == "Grand Total"
            && !self.round_row_wise_tax
            && self
                .taxes
                .iter()
                .any(|tax| value_is_truthy(tax.get("included_in_print_rate")));
        let mut net_totals: HashMap<String, (f64, f64)> = HashMap::new();
        let conversion_rate = self.conversion_rate();
        for index in self.ledger_indexes() {
            let item = &mut self.items[index];
            let item_map = tax_map(&item["item_tax_rate"]);
            let key = if use_unrounded {
                tax_group_key(&item_map)
            } else {
                String::new()
            };
            let net_amount =
                if use_unrounded && !item.get("_unrounded_net_amount").is_none_or(Value::is_null) {
                    num(item.get("_unrounded_net_amount"))
                } else {
                    num(item.get("net_amount"))
                };
            let adjusted = net_amount - discount * net_amount / total;
            if use_unrounded {
                item["_unrounded_net_amount"] = json!(adjusted);
            } else {
                item["_unrounded_net_amount"] = Value::Null;
            }
            let totals = net_totals.entry(key).or_default();
            totals.0 += adjusted;
            let mut rounded_net = rounded_field(adjusted, "net_amount", item, self.defaults);
            totals.1 += rounded_net;
            let rounding_difference =
                rounded_field(totals.0 - totals.1, "net_total", &self.doc, self.defaults);
            if rounding_difference != 0.0 {
                rounded_net = rounded_field(
                    rounded_net + rounding_difference,
                    "net_amount",
                    item,
                    self.defaults,
                );
                totals.1 += rounding_difference;
            }
            put(item, "net_amount", rounded_net);
            put(
                item,
                "net_rate",
                if num(item.get("qty")) != 0.0 {
                    rounded_field(
                        rounded_net / num(item.get("qty")),
                        "net_rate",
                        item,
                        self.defaults,
                    )
                } else {
                    0.0
                },
            );
            set_base(
                item,
                conversion_rate,
                &["net_rate", "net_amount"],
                self.defaults,
            );
        }
        self.discount_amount_applied = true;
        self.calculate_core();
    }

    fn total_for_discount_amount(&self) -> f64 {
        if txt(self.doc.get("apply_discount_on")) == "Net Total" || self.taxes.is_empty() {
            return num(self.doc.get("net_total"));
        }
        let mut total_actual_tax = 0.0;
        let mut actual_taxes: HashMap<i64, (f64, f64)> = HashMap::new();
        for tax in &self.taxes {
            let update = |amount: f64, total: &mut f64, values: &mut HashMap<i64, (f64, f64)>| {
                let mut amount = amount;
                if txt(tax.get("add_deduct_tax")) == "Deduct" {
                    amount *= -1.0;
                }
                if txt(tax.get("category")) != "Valuation" {
                    *total += amount;
                }
                values.insert(tax_key(tax), (amount, *total));
            };
            if matches!(txt(tax.get("charge_type")), "Actual" | "On Item Quantity") {
                update(
                    num(tax.get("tax_amount")),
                    &mut total_actual_tax,
                    &mut actual_taxes,
                );
                continue;
            }
            let reference = num(tax.get("row_id")) as i64;
            let Some(base) = actual_taxes
                .get(&reference)
                .copied()
                .filter(|_| reference != 0)
            else {
                continue;
            };
            let base_amount = if txt(tax.get("charge_type")) == "On Previous Row Amount" {
                base.0
            } else {
                base.1
            };
            update(
                base_amount * num(tax.get("rate")) / 100.0,
                &mut total_actual_tax,
                &mut actual_taxes,
            );
        }
        self.grand_total_for_distributing_discount
            .unwrap_or_else(|| num(self.doc.get("grand_total")))
            - total_actual_tax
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
        for tax in &mut self.taxes {
            for field in [
                "tax_amount_for_current_item",
                "grand_total_for_current_item",
                "tax_fraction_for_current_item",
                "grand_total_fraction_for_current_item",
            ] {
                remove_field(tax, field);
            }
        }
    }

    fn calculate_commission(&mut self) {
        if self.doc.get("commission_rate").is_none() || num(self.doc.get("docstatus")) == 1.0 {
            return;
        }
        let eligible: f64 = self
            .items
            .iter()
            .filter(|item| value_is_truthy(item.get("grant_commission")))
            .map(|item| num(item.get("base_net_amount")))
            .sum();
        let commission = eligible * num(self.doc.get("commission_rate")).min(100.0) / 100.0;
        put(&mut self.doc, "amount_eligible_for_commission", eligible);
        let commission = rounded_field(commission, "total_commission", &self.doc, self.defaults);
        put(&mut self.doc, "total_commission", commission);
    }

    fn calculate_invoice_balances(&mut self) {
        let doctype = txt(self.doc.get("doctype"));
        if !matches!(
            doctype,
            "Sales Invoice" | "Purchase Invoice" | "POS Invoice"
        ) || value_is_truthy(self.doc.get("is_return"))
            || num(self.doc.get("docstatus")) >= 2.0
        {
            return;
        }
        let advance: f64 = self.doc["advances"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                rounded_field(
                    num(row.get("allocated_amount")),
                    "allocated_amount",
                    row,
                    self.defaults,
                )
            })
            .sum();
        let advance = rounded_field(advance, "total_advance", &self.doc, self.defaults);
        put(&mut self.doc, "total_advance", advance);
        if num(self.doc.get("docstatus")) > 0.0
            || self.doc["represents_company"] == self.doc["company"]
        {
            return;
        }
        if value_is_truthy(self.doc.get("write_off_outstanding_amount_automatically")) {
            put(&mut self.doc, "write_off_amount", 0.0);
        }
        let same_currency = self.doc["party_account_currency"] == self.doc["currency"];
        let (rounded, grand, write_off, paid) = if same_currency {
            (
                "rounded_total",
                "grand_total",
                "write_off_amount",
                "paid_amount",
            )
        } else {
            (
                "base_rounded_total",
                "base_grand_total",
                "base_write_off_amount",
                "base_paid_amount",
            )
        };
        let payable = num(self.doc.get(rounded));
        let payable = if payable == 0.0 {
            num(self.doc.get(grand))
        } else {
            payable
        };
        let outstanding =
            payable - advance - num(self.doc.get(write_off)) - num(self.doc.get(paid))
                + num(self.doc.get(if same_currency {
                    "change_amount"
                } else {
                    "base_change_amount"
                }));
        let outstanding =
            rounded_field(outstanding, "outstanding_amount", &self.doc, self.defaults);
        put(&mut self.doc, "outstanding_amount", outstanding);
    }
}

fn current_tax_fraction(
    taxes: &[Value],
    tax_index: usize,
    item_tax_map: &Map<String, Value>,
    item: &Value,
    defaults: &TransactionPrecision<'_>,
) -> (f64, f64) {
    let tax = &taxes[tax_index];
    if !value_is_truthy(tax.get("included_in_print_rate")) {
        return (0.0, 0.0);
    }
    let Some(rate) = tax_rate(tax, item_tax_map, defaults) else {
        return (0.0, 0.0);
    };
    let (mut slope, mut intercept) = match txt(tax.get("charge_type")) {
        "On Net Total" => (rate / 100.0, 0.0),
        "On Previous Row Amount" => {
            let row = taxes.get(row_id(tax).saturating_sub(1));
            (
                rate / 100.0
                    * row
                        .map(|row| num(row.get("tax_fraction_for_current_item")))
                        .unwrap_or_default(),
                rate / 100.0
                    * row
                        .map(|row| num(row.get("inclusive_amount_per_qty")))
                        .unwrap_or_default(),
            )
        }
        "On Previous Row Total" => {
            let row = taxes.get(row_id(tax).saturating_sub(1));
            (
                rate / 100.0
                    * row
                        .map(|row| num(row.get("grand_total_fraction_for_current_item")))
                        .unwrap_or_default(),
                rate / 100.0
                    * row
                        .map(|row| num(row.get("grand_total_amount_per_qty")))
                        .unwrap_or_default(),
            )
        }
        "On Item Quantity" => (0.0, rate),
        _ => {
            let qty = num(item.get("qty"));
            let qty = if qty != 0.0 { qty } else { 1.0 };
            (0.0, rate / 100.0 * num(item.get("net_amount")) / qty)
        }
    };
    if txt(tax.get("add_deduct_tax")) == "Deduct" {
        slope *= -1.0;
        intercept *= -1.0;
    }
    (slope, intercept)
}

fn current_tax_amount(
    taxes: &mut [Value],
    tax_index: usize,
    item: &Value,
    item_tax_map: &Map<String, Value>,
    distributions: &HashMap<i64, ActualDistribution>,
    defaults: &TransactionPrecision<'_>,
) -> (f64, f64) {
    let Some(rate) = tax_rate(&taxes[tax_index], item_tax_map, defaults) else {
        return (0.0, 0.0);
    };
    if matches!(
        txt(taxes[tax_index].get("charge_type")),
        "On Previous Row Amount" | "On Previous Row Total"
    ) && num(taxes[tax_index].get("row_id")) == 0.0
    {
        let fallback = (num(taxes[tax_index].get("idx")) as usize).saturating_sub(1);
        taxes[tax_index]["row_id"] = json!(fallback);
    }
    match txt(taxes[tax_index].get("charge_type")) {
        "Actual" => {
            let key = tax_key(&taxes[tax_index]);
            let distribution = distributions.get(&key).copied().unwrap_or_default();
            let actual = rounded_field(
                num(taxes[tax_index].get("tax_amount")),
                "tax_amount",
                &taxes[tax_index],
                defaults,
            );
            let amount = if distribution.net_total != 0.0 {
                num(item.get("net_amount")) * actual / distribution.net_total
            } else {
                0.0
            };
            (num(item.get("net_amount")), amount)
        }
        "On Net Total" => {
            let current_net =
                if item_tax_map.contains_key(txt(taxes[tax_index].get("account_head"))) {
                    num(item.get("net_amount"))
                } else {
                    0.0
                };
            let use_unrounded = value_is_truthy(taxes[tax_index].get("included_in_print_rate"))
                && !item.get("_unrounded_net_amount").is_none_or(Value::is_null);
            let base = if use_unrounded {
                num(item.get("_unrounded_net_amount"))
            } else {
                num(item.get("net_amount"))
            };
            (current_net, rate / 100.0 * base)
        }
        "On Previous Row Amount" => {
            let base = taxes
                .get(row_id(&taxes[tax_index]).saturating_sub(1))
                .map(|row| num(row.get("tax_amount_for_current_item")))
                .unwrap_or_default();
            (base, rate / 100.0 * base)
        }
        "On Previous Row Total" => {
            let base = taxes
                .get(row_id(&taxes[tax_index]).saturating_sub(1))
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

// taxes_and_totals.js: calculate_taxes_and_totals
pub(crate) fn calculate_transaction_totals(
    source: &Value,
    settings: &TransactionSettings<'_>,
) -> Result<Value, String> {
    let precision = settings.precision(source);
    let mut calculator = TotalsCalculator::new(source, &precision);
    calculator.validate_conversion_rate()?;
    Ok(calculator.calculate())
}

pub(super) fn calculate_transaction_discounted_totals(
    source: &Value,
    settings: &TransactionSettings<'_>,
) -> Value {
    let precision = settings.precision(source);
    let mut calculator = TotalsCalculator::new(source, &precision);
    calculator.calculate_discounted_totals();
    calculator.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calculate_example(doc: &Value, settings: &TransactionSettings<'_>) -> Value {
        let precision = settings.precision(doc);
        TotalsCalculator::new(doc, &precision).calculate()
    }

    fn defaults() -> SysDefaults {
        SysDefaults {
            smallest_currency_fraction_value: Some(0.01),
            ..SysDefaults::default()
        }
    }

    #[test]
    fn inclusive_net_discount_keeps_desk_small_gap_adjustment() {
        let doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
            "apply_discount_on": "Net Total", "discount_amount": 0.10,
            "items": [{"qty": 1, "rate": 110}],
            "taxes": [{"idx": 1, "charge_type": "On Net Total", "rate": 10,
                       "included_in_print_rate": 1, "account_head": "VAT"}]});
        let out = calculate_example(&doc, &settings(&defaults()));
        assert_eq!(out["net_total"].as_f64(), Some(99.90));
        assert_eq!(out["taxes"][0]["tax_amount"].as_f64(), Some(9.99));
        assert_eq!(out["grand_total"].as_f64(), Some(109.90));
    }

    #[test]
    fn discount_on_grand_total_excludes_fixed_fee_but_not_net_total_vat() {
        let doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
            "apply_discount_on": "Grand Total", "discount_amount": 21,
            "items": [{"qty": 1, "rate": 100}],
            "taxes": [{"idx": 1, "charge_type": "Actual", "tax_amount": 100},
                      {"idx": 2, "charge_type": "On Net Total", "rate": 10}]});
        let out = calculate_example(&doc, &settings(&defaults()));
        assert_eq!(out["net_total"].as_f64(), Some(80.91));
        assert_eq!(
            out["taxes"][0]["tax_amount_after_discount_amount"].as_f64(),
            Some(100.0)
        );
        assert_eq!(
            out["taxes"][1]["tax_amount_after_discount_amount"].as_f64(),
            Some(8.09)
        );
        assert_eq!(out["grand_total"].as_f64(), Some(189.0));
    }

    #[test]
    fn deducted_fixed_tax_uses_signed_discount_basis_and_unsigned_item_amount() {
        let mut doc = json!({"doctype": "Purchase Invoice", "conversion_rate": 1,
            "apply_discount_on": "Grand Total", "discount_amount": 21,
            "items": [{"qty": 1, "rate": 200}],
            "taxes": [{"idx": 1, "charge_type": "Actual", "tax_amount": 100,
                       "category": "Total", "add_deduct_tax": "Deduct"},
                      {"idx": 2, "charge_type": "On Previous Row Amount", "row_id": 1,
                       "rate": 20, "category": "Total", "add_deduct_tax": "Add"}]});
        for (charge_type, after_discount) in [
            ("On Previous Row Amount", 20.0),
            ("On Previous Row Total", 16.5),
        ] {
            doc["taxes"][1]["charge_type"] = json!(charge_type);
            let out = calculate_example(&doc, &settings(&defaults()));
            assert_eq!(out["net_total"].as_f64(), Some(182.5));
            assert_eq!(out["taxes"][1]["tax_amount"].as_f64(), Some(20.0));
            assert_eq!(
                out["taxes"][1]["tax_amount_after_discount_amount"].as_f64(),
                Some(after_discount)
            );
            assert_eq!(out["grand_total"].as_f64(), Some(99.0));
        }
    }

    #[test]
    fn item_rate_override_changes_linked_tax_amount_at_document_rate_discount_basis() {
        let doc = json!({"doctype": "Purchase Invoice", "conversion_rate": 1,
            "apply_discount_on": "Grand Total", "discount_amount": 23,
            "items": [{"qty": 1, "rate": 200, "item_tax_rate": "{\"Fixed\":5,\"Chain\":30}"}],
            "taxes": [{"idx": 1, "charge_type": "Actual", "tax_amount": 100, "account_head": "Fixed",
                       "category": "Total", "add_deduct_tax": "Add"},
                      {"idx": 2, "charge_type": "On Previous Row Amount", "row_id": 1, "account_head": "Chain",
                       "rate": 20, "category": "Total", "add_deduct_tax": "Add"}]});
        let out = calculate_example(&doc, &settings(&defaults()));
        assert_eq!(out["net_total"].as_f64(), Some(178.10));
        assert_eq!(
            out["taxes"][1]["tax_amount_after_discount_amount"].as_f64(),
            Some(30.0)
        );
        assert_eq!(out["grand_total"].as_f64(), Some(307.0));
    }

    #[test]
    fn purchase_inclusive_deduction_uses_desk_fraction_and_actual_bases() {
        let doc = json!({"doctype": "Purchase Invoice", "conversion_rate": 1,
            "items": [{"qty": 1, "rate": 92}],
            "taxes": [{"idx": 1, "charge_type": "On Net Total", "rate": 10,
                       "category": "Total", "add_deduct_tax": "Deduct", "included_in_print_rate": 1},
                      {"idx": 2, "charge_type": "On Previous Row Amount", "row_id": 1, "rate": 20,
                       "category": "Total", "add_deduct_tax": "Add", "included_in_print_rate": 1}]});
        let out = calculate_example(&doc, &settings(&defaults()));
        assert_eq!(out["net_total"].as_f64(), Some(104.55));
        assert_eq!(out["taxes"][0]["tax_amount"].as_f64(), Some(10.45));
        assert_eq!(out["taxes"][1]["tax_amount"].as_f64(), Some(2.09));
        assert_eq!(out["grand_total"].as_f64(), Some(96.19));
    }

    #[test]
    fn exclusive_taxes_and_totals_match_desk_rounding() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1,
            "items":[{"doctype":"Sales Order Item", "qty":3, "rate":7.025, "conversion_factor":1}],
            "taxes":[{"doctype":"Sales Taxes and Charges", "idx":1, "charge_type":"On Net Total", "account_head":"VAT", "rate":10}]});
        let out = calculate_transaction_totals(&doc, &settings(&defaults())).unwrap();
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(21.09));
        assert_eq!(out["net_total"].as_f64(), Some(21.09));
        assert_eq!(out["taxes"][0]["tax_amount"].as_f64(), Some(2.11));
        assert_eq!(out["grand_total"].as_f64(), Some(23.2));
        assert_eq!(out["rounded_total"].as_f64(), Some(23.2));
    }

    #[test]
    fn net_discount_is_distributed_before_tax() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1, "apply_discount_on":"Net Total", "additional_discount_percentage":10,
            "items":[{"doctype":"Sales Order Item", "qty":1, "rate":100, "conversion_factor":1},{"doctype":"Sales Order Item", "qty":1, "rate":50, "conversion_factor":1}],
            "taxes":[{"doctype":"Sales Taxes and Charges", "idx":1, "charge_type":"On Net Total", "account_head":"VAT", "rate":10}]});
        let out = calculate_transaction_totals(&doc, &settings(&defaults())).unwrap();
        assert_eq!(out["discount_amount"].as_f64(), Some(15.0));
        assert_eq!(out["items"][0]["net_amount"].as_f64(), Some(90.0));
        assert_eq!(out["items"][1]["net_amount"].as_f64(), Some(45.0));
        assert_eq!(out["grand_total"].as_f64(), Some(148.5));
    }

    #[test]
    fn actual_tax_amount_is_preserved_and_added_to_totals() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1,
            "items":[{"doctype":"Sales Order Item", "qty":1, "rate":100, "conversion_factor":1}],
            "taxes":[{"doctype":"Sales Taxes and Charges", "idx":1, "charge_type":"Actual", "account_head":"VAT", "tax_amount":30}]});
        let out = calculate_transaction_totals(&doc, &settings(&defaults())).unwrap();
        assert_eq!(out["taxes"][0]["tax_amount"].as_f64(), Some(30.0));
        assert_eq!(out["taxes"][0]["total"].as_f64(), Some(130.0));
        assert_eq!(out["grand_total"].as_f64(), Some(130.0));
    }

    #[test]
    fn margin_and_discount_item_math_matches_desk() {
        let mut item = json!({"price_list_rate":100.0, "margin_type":"Percentage", "margin_rate_or_amount":10, "discount_percentage":5});
        apply_pricing_rule_on_item(&mut item, &settings(&defaults()).precision(&Value::Null));
        assert_eq!(item["rate_with_margin"].as_f64(), Some(110.0));
        assert_eq!(item["discount_amount"].as_f64(), Some(5.5));
        assert_eq!(item["rate"].as_f64(), Some(104.5));
    }

    fn settings(defaults: &SysDefaults) -> TransactionSettings<'_> {
        TransactionSettings {
            defaults,
            boot: None,
            metadata: None,
        }
    }

    #[test]
    fn purchase_invoice_bills_rejected_qty_only_when_desk_does() {
        let defaults = defaults();
        let mut boot = json!({"sysdefaults": {
            "set_valuation_rate_for_rejected_materials": 1,
            "bill_for_rejected_quantity_in_purchase_invoice": 1
        }});
        let mut doc = json!({"doctype": "Purchase Invoice", "company": "Buyer",
            "conversion_rate": 1, "update_stock": 1,
            "items": [{"qty": 8, "rejected_qty": 2, "rate": 10}]});
        let calculate = |doc: &Value, boot: &Value| {
            calculate_transaction_totals(
                doc,
                &TransactionSettings {
                    defaults: &defaults,
                    boot: Some(boot),
                    metadata: None,
                },
            )
            .unwrap()
        };

        let billed = calculate(&doc, &boot);
        assert_eq!(billed["items"][0]["amount"].as_f64(), Some(100.0));
        assert_eq!(billed["items"][0]["base_net_amount"].as_f64(), Some(100.0));
        assert_eq!(billed["total_qty"].as_f64(), Some(8.0));
        assert_eq!(billed["grand_total"].as_f64(), Some(100.0));

        doc["is_internal_supplier"] = json!(1);
        doc["represents_company"] = json!("Buyer");
        assert_eq!(calculate(&doc, &boot)["grand_total"].as_f64(), Some(80.0));
        doc["represents_company"] = json!("Other Company");
        assert_eq!(calculate(&doc, &boot)["grand_total"].as_f64(), Some(100.0));
        doc["update_stock"] = json!(0);
        assert_eq!(calculate(&doc, &boot)["grand_total"].as_f64(), Some(80.0));
        doc["update_stock"] = json!(1);
        doc["is_return"] = json!(1);
        doc["items"][0]["qty"] = json!(-8);
        assert_eq!(calculate(&doc, &boot)["grand_total"].as_f64(), Some(-80.0));
        doc["is_return"] = json!(0);
        doc["items"][0]["qty"] = json!(8);
        for field in [
            "set_valuation_rate_for_rejected_materials",
            "bill_for_rejected_quantity_in_purchase_invoice",
        ] {
            boot["sysdefaults"][field] = json!(0);
            assert_eq!(calculate(&doc, &boot)["grand_total"].as_f64(), Some(80.0));
            boot["sysdefaults"][field] = json!(1);
        }
    }

    #[test]
    fn no_tax_grand_totals_use_their_own_docfield_precision() {
        let metadata = json!({"docs": [{"name": "Sales Order", "fields": [
            {"fieldname": "grand_total", "fieldtype": "Currency", "precision": "2"},
            {"fieldname": "base_grand_total", "fieldtype": "Currency", "precision": "1"}
        ]}]});
        let defaults = SysDefaults {
            currency_precision: 3,
            ..defaults()
        };
        let doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
            "items": [{"qty": 1, "rate": 20.375}]});
        let out = calculate_transaction_totals(
            &doc,
            &TransactionSettings {
                defaults: &defaults,
                boot: None,
                metadata: Some(&metadata),
            },
        )
        .unwrap();
        assert_eq!(out["net_total"].as_f64(), Some(20.375));
        assert_eq!(out["base_net_total"].as_f64(), Some(20.375));
        assert_eq!(out["grand_total"].as_f64(), Some(20.38));
        assert_eq!(out["base_grand_total"].as_f64(), Some(20.4));
    }

    #[test]
    fn transaction_item_values_round_before_multiplication() {
        let doc = json!({"doctype":"Sales Order", "currency":"MMK", "conversion_rate":1,
            "items":[{"doctype":"Sales Order Item", "qty":3, "rate":7.025, "conversion_factor":1}],
            "taxes":[]});
        let out = calculate_transaction_totals(&doc, &settings(&defaults())).unwrap();
        assert_eq!(out["items"][0]["amount"].as_f64(), Some(21.09));
        assert_eq!(out["net_total"].as_f64(), Some(21.09));
        assert_eq!(out["grand_total"].as_f64(), Some(21.09));
        assert_eq!(out["rounded_total"].as_f64(), Some(21.09));
    }

    #[test]
    fn cash_refunds_round_to_the_nearest_five_cents_like_sales() {
        let defaults = SysDefaults {
            smallest_currency_fraction_value: Some(0.05),
            ..SysDefaults::default()
        };
        for cents in 1000..1100 {
            for sign in [-1, 1] {
                let doc = json!({
                    "doctype": "Sales Invoice", "currency": "MMK", "conversion_rate": 1,
                    "is_return": i32::from(sign < 0),
                    "items": [{"qty": sign, "rate": f64::from(cents) / 100.0}]
                });
                let out = calculate_transaction_totals(&doc, &settings(&defaults)).unwrap();
                let expected = sign * ((cents + 2) / 5) * 5;
                for (field, amount) in [
                    ("rounded_total", expected),
                    ("base_rounded_total", expected),
                    ("rounding_adjustment", expected - sign * cents),
                    ("base_rounding_adjustment", expected - sign * cents),
                ] {
                    let actual = out[field].as_f64().unwrap();
                    assert!(
                        (actual * 100.0 - f64::from(amount)).abs() < 1e-7,
                        "{field} for {} cents was {actual}, expected {amount} cents",
                        sign * cents
                    );
                }
            }
        }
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
            .unwrap()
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

    #[test]
    fn taxes_honor_accounts_settings_row_rounding() {
        let defaults = defaults();
        let mut boot = json!({"sysdefaults": {"round_row_wise_tax": 1}});
        let doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
            "items": [{"qty": 1, "rate": 0.04}, {"qty": 1, "rate": 0.04}],
            "taxes": [{"idx": 1, "charge_type": "On Net Total", "account_head": "VAT", "rate": 10}]});
        let calculate = |boot: &Value| {
            calculate_example(
                &doc,
                &TransactionSettings {
                    defaults: &defaults,
                    boot: Some(boot),
                    metadata: None,
                },
            )
        };
        let rounded = calculate(&boot);
        assert_eq!(rounded["taxes"][0]["tax_amount"].as_f64(), Some(0.0));
        assert_eq!(rounded["grand_total"].as_f64(), Some(0.08));

        boot["sysdefaults"]["round_row_wise_tax"] = json!(0);
        let accumulated = calculate(&boot);
        assert_eq!(accumulated["taxes"][0]["tax_amount"].as_f64(), Some(0.01));
        assert_eq!(accumulated["grand_total"].as_f64(), Some(0.09));
    }

    #[test]
    fn inclusive_recalculation_clears_only_recomputed_legacy_tax_details() {
        let mut doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
            "items": [{"qty": 1, "rate": 110}],
            "taxes": [{"idx": 1, "charge_type": "On Net Total", "account_head": "VAT", "rate": 10,
                       "included_in_print_rate": 1, "item_wise_tax_detail": {"ITEM": [10, 9]}}],
            "item_wise_tax_details": [{"item_row": "ROW", "tax_row": "VAT-ROW", "amount": 9}]});
        let out = calculate_example(&doc, &settings(&defaults()));
        assert_eq!(out["net_total"].as_f64(), Some(100.0));
        assert_eq!(out["taxes"][0]["tax_amount"].as_f64(), Some(10.0));
        assert_eq!(out["grand_total"].as_f64(), Some(110.0));
        assert_eq!(out["taxes"][0]["item_wise_tax_detail"], json!({}));
        assert_eq!(out["item_wise_tax_details"], doc["item_wise_tax_details"]);

        doc["taxes"][0]["dont_recompute_tax"] = json!(1);
        let out = calculate_example(&doc, &settings(&defaults()));
        assert_eq!(
            out["taxes"][0]["item_wise_tax_detail"],
            doc["taxes"][0]["item_wise_tax_detail"]
        );
    }
}
