use crate::ErpClient;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SysDefaults {
    pub number_format: String,
    pub date_format: String,
    pub currency_precision: usize,
    pub float_precision: usize,
    pub default_currency: String,
    pub currency_symbol: String,
    pub currency_number_format: String,
    pub currency_symbol_on_right: bool,
    pub smallest_currency_fraction_value: Option<f64>,
}

impl Default for SysDefaults {
    fn default() -> Self {
        Self {
            number_format: "#,###.##".to_owned(),
            date_format: "yyyy-mm-dd".to_owned(),
            currency_precision: 2,
            float_precision: 3,
            default_currency: "MMK".to_owned(),
            currency_symbol: "MMK".to_owned(),
            currency_number_format: "#,###.##".to_owned(),
            currency_symbol_on_right: false,
            smallest_currency_fraction_value: None,
        }
    }
}

pub fn format_number_with_format(value: f64, precision: usize, number_format: &str) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let normalized = if value == 0.0 { 0.0 } else { value };
    let fixed = format!("{:.*}", precision, normalized);
    let negative = fixed.starts_with('-');
    let unsigned = fixed.strip_prefix('-').unwrap_or(&fixed);
    let (integer, fraction) = unsigned
        .split_once('.')
        .map(|(integer, fraction)| (integer, Some(fraction)))
        .unwrap_or((unsigned, None));
    let (group_separator, decimal_separator, indian_grouping) = match number_format.trim() {
        "#.###,##" => ('.', ',', false),
        "#,##,###.##" => (',', '.', true),
        "# ###.##" => (' ', '.', false),
        _ => (',', '.', false),
    };
    let grouped = group_digits(integer, group_separator, indian_grouping);
    let mut output = String::new();
    if negative {
        output.push('-');
    }
    output.push_str(&grouped);
    if let Some(fraction) = fraction.filter(|fraction| !fraction.is_empty()) {
        output.push(decimal_separator);
        output.push_str(fraction);
    }
    output
}

pub fn format_compact_number(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let abs = value.abs();
    if abs < 1_000.0 {
        return trim_compact_mantissa(value, "");
    }
    let (mut divisor, mut suffix) = if abs >= 1_000_000_000_000.0 {
        (1_000_000_000_000.0, "T")
    } else if abs >= 1_000_000_000.0 {
        (1_000_000_000.0, "B")
    } else if abs >= 1_000_000.0 {
        (1_000_000.0, "M")
    } else {
        (1_000.0, "K")
    };
    if suffix != "T" && abs / divisor >= 999.95 {
        match suffix {
            "K" => {
                divisor = 1_000_000.0;
                suffix = "M";
            }
            "M" => {
                divisor = 1_000_000_000.0;
                suffix = "B";
            }
            "B" => {
                divisor = 1_000_000_000_000.0;
                suffix = "T";
            }
            _ => {}
        }
    }
    trim_compact_mantissa(value / divisor, suffix)
}

fn trim_compact_mantissa(value: f64, suffix: &str) -> String {
    let normalized = if value == 0.0 { 0.0 } else { value };
    let mut mantissa = format!("{normalized:.1}");
    while mantissa.contains('.') && mantissa.ends_with('0') {
        mantissa.pop();
    }
    if mantissa.ends_with('.') {
        mantissa.pop();
    }
    format!("{mantissa}{suffix}")
}

fn group_digits(digits: &str, separator: char, indian: bool) -> String {
    let len = digits.len();
    if len <= 3 {
        return digits.to_owned();
    }
    let mut groups = Vec::new();
    if indian {
        let mut remaining = digits;
        let last = &remaining[remaining.len() - 3..];
        remaining = &remaining[..remaining.len() - 3];
        while remaining.len() > 2 {
            let split = remaining.len() - 2;
            groups.push(&remaining[split..]);
            remaining = &remaining[..split];
        }
        if !remaining.is_empty() {
            groups.push(remaining);
        }
        groups.reverse();
        let mut output = groups.join(&separator.to_string());
        output.push(separator);
        output.push_str(last);
        output
    } else {
        let first = match len % 3 {
            0 => 3,
            remainder => remainder,
        };
        let mut output = digits[..first].to_owned();
        let mut index = first;
        while index < len {
            output.push(separator);
            output.push_str(&digits[index..index + 3]);
            index += 3;
        }
        output
    }
}

impl ErpClient {
    pub fn system_defaults(&self) -> SysDefaults {
        if let Ok(cached) = self.sysdefaults_cache.read() {
            if let Some(defaults) = cached.as_ref() {
                return defaults.clone();
            }
        }
        let fetched = self.fetch_system_defaults();
        if let Ok(mut cached) = self.sysdefaults_cache.write() {
            *cached = Some(fetched.clone());
        }
        fetched
    }

    fn fetch_system_defaults(&self) -> SysDefaults {
        let mut defaults = SysDefaults::default();
        if let Ok(settings) = self.post_method(
            "frappe.client.get_value",
            &json!({
                "doctype": "System Settings",
                "filters": "System Settings",
                "fieldname": ["number_format", "date_format", "currency_precision", "float_precision", "currency"],
            }),
        ) {
            if let Some(value) = json_string(&settings, "number_format") {
                defaults.number_format = value;
            }
            if let Some(value) = json_string(&settings, "date_format") {
                defaults.date_format = value;
            }
            if let Some(value) = json_precision(&settings, "currency_precision") {
                defaults.currency_precision = value;
            }
            if let Some(value) = json_precision(&settings, "float_precision") {
                defaults.float_precision = value;
            }
            if let Some(value) = json_string(&settings, "currency") {
                defaults.default_currency = value;
            }
        }

        let company = self.user_default_company().or_else(|| self.first_company());
        if let Some((_, currency)) = company {
            if !currency.trim().is_empty() {
                defaults.default_currency = currency;
            }
        }
        let currency = defaults.default_currency.clone();
        if currency.trim().is_empty() {
            return defaults;
        }
        defaults.currency_symbol = currency.clone();
        if let Ok(doc) = self.post_method(
            "frappe.client.get_value",
            &json!({
                "doctype": "Currency",
                "filters": currency,
                "fieldname": ["symbol", "number_format", "symbol_on_right", "smallest_currency_fraction_value"],
            }),
        ) {
            if let Some(symbol) = json_nullable_string(&doc, "symbol") {
                defaults.currency_symbol = if symbol.trim().is_empty() {
                    defaults.default_currency.clone()
                } else {
                    symbol
                };
            }
            if let Some(number_format) = json_nullable_string(&doc, "number_format") {
                if !number_format.trim().is_empty() {
                    defaults.currency_number_format = number_format;
                }
            }
            if let Some(symbol_on_right) = json_boolish(&doc, "symbol_on_right") {
                defaults.currency_symbol_on_right = symbol_on_right;
            }
            defaults.smallest_currency_fraction_value = doc
                .get("smallest_currency_fraction_value")
                .and_then(Value::as_f64)
                .filter(|value| *value > 0.0);
        }
        defaults
    }

    fn user_default_company(&self) -> Option<(String, String)> {
        let company = self
            .post_met
