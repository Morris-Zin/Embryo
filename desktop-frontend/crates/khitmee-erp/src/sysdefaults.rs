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

pub fn number_format_precision(number_format: &str) -> usize {
    let format = number_format.trim();
    if matches!(format, "#.###" | "#,###") {
        return 0;
    }
    let decimal_separator = match format {
        "#.###,##" | "# ###,##" => ",",
        _ => ".",
    };
    format.split(decimal_separator).nth(1).map_or(0, str::len)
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
        "#.###,##" => (".", ",", false),
        "# ###.##" => (" ", ".", false),
        "# ###,##" => (" ", ",", false),
        "#'###.##" => ("'", ".", false),
        "#, ###.##" => (", ", ".", false),
        "#,##,###.##" => (",", ".", true),
        "#.###" => (".", "", false),
        "#,###" => (",", "", false),
        _ => (",", ".", false),
    };
    let grouped = group_digits(integer, group_separator, indian_grouping);
    let mut output = String::new();
    if negative {
        output.push('-');
    }
    output.push_str(&grouped);
    if let Some(fraction) = fraction.filter(|fraction| {
        !fraction.is_empty() && !decimal_separator.is_empty()
    }) {
        output.push_str(decimal_separator);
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

fn group_digits(digits: &str, separator: &str, indian: bool) -> String {
    let len = digits.len();
    if len <= 3 {
        return digits.to_owned();
    }
    let mut groups = Vec::new();
    if indian {
        let split = len - 3;
        let last = &digits[split..];
        let mut end = split;
        while end > 0 {
            let start = end.saturating_sub(2);
            groups.push(&digits[start..end]);
            end = start;
        }
        groups.reverse();
        let mut output = groups.join(separator);
        output.push_str(separator);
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
            output.push_str(separator);
            output.push_str(&digits[index..index + 3]);
            index += 3;
        }
        output
    }
}

impl ErpClient {
    pub fn system_defaults(&self) -> SysDefaults {
        self.try_system_defaults().unwrap_or_default()
    }

    pub fn try_system_defaults(&self) -> crate::ErpResult<SysDefaults> {
        if let Ok(cached) = self.sysdefaults_cache.read() {
            if let Some(defaults) = cached.as_ref() {
                return Ok(defaults.clone());
            }
        }
        let fetched = self.fetch_system_defaults()?;
        if let Ok(mut cached) = self.sysdefaults_cache.write() {
            *cached = Some(fetched.clone());
        }
        Ok(fetched)
    }

    fn fetch_system_defaults(&self) -> crate::ErpResult<SysDefaults> {
        let mut defaults = SysDefaults::default();
        let mut site_currency = None;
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
            site_currency = json_string(&settings, "currency");
        }

        let company_currency = |(_, currency): (String, String)| (!currency.trim().is_empty()).then_some(currency);
        let currency = self.user_default_company().and_then(company_currency)
            .or_else(|| self.first_company().and_then(company_currency))
            .or(site_currency)
            .ok_or_else(|| crate::ErpError("Unable to determine the ERPNext site currency".into()))?;
        defaults.default_currency = currency.clone();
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
        Ok(defaults)
    }

    fn user_default_company(&self) -> Option<(String, String)> {
        let company = self
            .post_method(
                "frappe.defaults.get_user_default",
                &json!({ "key": "Company" }),
            )
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| !value.trim().is_empty())?;
        self.company_currency(&company)
            .map(|currency| (company.clone(), currency))
            .or(Some((company, String::new())))
    }

    fn first_company(&self) -> Option<(String, String)> {
        let rows = self
            .post_method(
                "frappe.client.get_list",
                &json!({
                    "doctype": "Company",
                    "fields": ["name", "default_currency"],
                    "limit_page_length": 1,
                    "order_by": "name asc",
                }),
            )
            .ok()?;
        let row = rows.as_array()?.first()?;
        let name = row.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
        if name.is_empty() {
            return None;
        }
        let currency = row
            .get("default_currency")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Some((name, currency))
    }

    pub fn company_currency(&self, company: &str) -> Option<String> {
        self.post_method(
            "frappe.client.get_value",
            &json!({
                "doctype": "Company",
                "filters": company,
                "fieldname": "default_currency",
            }),
        )
        .ok()
        .and_then(|value| json_string(&value, "default_currency").or_else(|| value.as_str().map(str::to_owned)))
        .filter(|value| !value.trim().is_empty())
    }
}

fn json_string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

fn json_nullable_string(value: &Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Value::String(text)) => Some(text.trim().to_owned()),
        Some(Value::Null) | None => None,
        Some(other) => other.as_str().map(|text| text.trim().to_owned()),
    }
}

fn json_precision(value: &Value, key: &str) -> Option<usize> {
    match value.get(key) {
        Some(Value::Number(number)) => number.as_u64().map(|v| v as usize),
        Some(Value::String(text)) => text.trim().parse::<usize>().ok(),
        _ => None,
    }
}

fn json_boolish(value: &Value, key: &str) -> Option<bool> {
    match value.get(key) {
        Some(Value::Bool(flag)) => Some(*flag),
        Some(Value::Number(number)) => number.as_i64().map(|v| v != 0),
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => Some(true),
            "0" | "false" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_sysdefaults_are_mmk_safe_fallbacks() {
        let defaults = SysDefaults::default();
        assert_eq!(defaults.number_format, "#,###.##");
        assert_eq!(defaults.date_format, "yyyy-mm-dd");
        assert_eq!(defaults.currency_precision, 2);
        assert_eq!(defaults.float_precision, 3);
        assert_eq!(defaults.default_currency, "MMK");
        assert_eq!(defaults.currency_symbol, "MMK");
        assert!(!defaults.currency_symbol_on_right);
    }

    #[test]
    fn number_format_covers_frappe_styles_and_inferred_precision() {
        assert_eq!(format_number_with_format(1_234_567.5, 2, "#,###.##"), "1,234,567.50");
        assert_eq!(format_number_with_format(1_234_567.5, 2, "#.###,##"), "1.234.567,50");
        assert_eq!(format_number_with_format(1_234_567.5, 2, "# ###.##"), "1 234 567.50");
        assert_eq!(format_number_with_format(1_234_567.5, 2, "# ###,##"), "1 234 567,50");
        assert_eq!(format_number_with_format(1_234_567.5, 2, "#'###.##"), "1'234'567.50");
        assert_eq!(format_number_with_format(1_234_567.5, 2, "#, ###.##"), "1, 234, 567.50");
        assert_eq!(format_number_with_format(12_345_678.0, 0, "#,##,###.##"), "1,23,45,678");
        assert_eq!(format_number_with_format(1_234.56, 2, "#,###"), "1,234");
        assert_eq!(number_format_precision("#,###.###"), 3);
        assert_eq!(number_format_precision("#,###"), 0);
    }

    #[test]
    fn json_helpers_parse_boolish_and_precision_values() {
        let value = json!({"enabled": "1", "precision": "2", "number": 3});
        assert_eq!(json_boolish(&value, "enabled"), Some(true));
        assert_eq!(json_precision(&value, "precision"), Some(2));
        assert_eq!(json_precision(&value, "number"), Some(3));
        assert_eq!(json_boolish(&value, "missing"), None);
    }
}
