use khitmee_erp::report::{ReportColumn, ReportSummaryItem};
use serde_json::Value;

/// Formats a report cell value according to its Frappe `ReportColumn` metadata.
pub fn format_cell_value(value: &Value, column: &ReportColumn, default_currency: &str) -> String {
    if value.is_null() {
        return String::new();
    }
    match column.fieldtype.as_str() {
        "Currency" => {
            if let Some(num) = value_as_f64(value) {
                let symbol = currency_symbol(
                    if column.options.is_empty() || column.options.eq_ignore_ascii_case("currency") {
                        default_currency
                    } else {
                        &column.options
                    },
                );
                format_currency(num, symbol)
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Float" => {
            if let Some(num) = value_as_f64(value) {
                format_grouped_decimal(num, 2)
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Int" => {
            if let Some(num) = value_as_i64(value) {
                format_grouped_int(num)
            } else if let Some(num) = value_as_f64(value) {
                format_grouped_int(num.round() as i64)
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Percent" => {
            if let Some(num) = value_as_f64(value) {
                format!("{}%", format_grouped_decimal(num, 2))
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Check" => {
            let checked = match value {
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_i64().map(|v| v != 0).unwrap_or(false),
                Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
                _ => false,
            };
            if checked { "✓".to_owned() } else { String::new() }
        }
        _ => strip_html_tags(&value_to_text(value)),
    }
}

/// Formats a `ReportSummaryItem` value for KPI summary card display.
pub fn format_summary_value(item: &ReportSummaryItem, default_currency: &str) -> String {
    match item.datatype.as_str() {
        "Currency" => {
            if let Some(num) = value_as_f64(&item.value) {
                let code = if item.currency.is_empty() {
                    default_currency
                } else {
                    &item.currency
                };
                format_currency(num, currency_symbol(code))
            } else {
                strip_html_tags(&item.formatted_value)
            }
        }
        "Float" => {
            if let Some(num) = value_as_f64(&item.value) {
                format_grouped_decimal(num, 2)
            } else {
                strip_html_tags(&item.formatted_value)
            }
        }
        "Int" => {
            if let Some(num) = value_as_i64(&item.value) {
                format_grouped_int(num)
            } else {
                strip_html_tags(&item.formatted_value)
            }
        }
        "Percent" => {
            if let Some(num) = value_as_f64(&item.value) {
                format!("{}%", format_grouped_decimal(num, 2))
            } else {
                strip_html_tags(&item.formatted_value)
            }
        }
        _ => strip_html_tags(&item.formatted_value),
    }
}

/// Normalizes a Frappe indicator string (`"Green"`, `"Red"`, `"Blue"`, `"Orange"`, etc.)
/// into the token key used by `ui/frappe_report.slint`.
pub fn normalize_indicator(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "green" | "success" => "green",
        "red" | "danger" => "red",
        "blue" | "info" => "blue",
        "orange" | "yellow" | "amber" | "warning" => "amber",
        _ => "neutral",
    }
}

/// Maps common ERPNext currency codes to compact display symbols.
pub fn currency_symbol(code: &str) -> &str {
    match code.trim().to_ascii_uppercase().as_str() {
        "MMK" => "Ks",
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" | "CNY" => "¥",
        "THB" => "฿",
        "SGD" => "S$",
        "INR" => "₹",
        "" => "",
        _ => code.trim(),
    }
}

/// Formats a currency amount with thousands separators and 2 decimal places.
pub fn format_currency(amount: f64, symbol: &str) -> String {
    let negative = amount < 0.0;
    let formatted = format_grouped_decimal(amount.abs(), 2);
    if symbol.is_empty() {
        if negative {
            format!("-{formatted}")
        } else {
            formatted
        }
    } else if negative {
        format!("-{symbol} {formatted}")
    } else {
        format!("{symbol} {formatted}")
    }
}

/// Formats a floating-point number with thousands separators and fixed decimal precision.
pub fn format_grouped_decimal(value: f64, decimals: usize) -> String {
    let negative = value < 0.0;
    let fixed = format!("{:.*}", decimals, value.abs());
    let (int_part, frac_part) = match fixed.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (fixed.as_str(), None),
    };
    let grouped = insert_thousands_commas(int_part);
    let mut out = if negative {
        format!("-{grouped}")
    } else {
        grouped
    };
    if let Some(frac) = frac_part {
        out.push('.');
        out.push_str(frac);
    }
    out
}

/// Formats an integer with thousands separators.
pub fn format_grouped_int(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let grouped = insert_thousands_commas(&digits);
    if negative {
        format!("-{grouped}")
    } else {
        grouped
    }
}

fn insert_thousands_commas(digits: &str) -> String {
    let bytes = digits.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return digits.to_owned();
    }
    let mut out = String::with_capacity(len + len / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (len - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Strips simple HTML tags (e.g. `<b>Total</b>`, `<a href="...">INV-1</a>`) returned by Frappe reports.
pub fn strip_html_tags(input: &str) -> String {
    if !input.contains('<') && !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .trim()
        .to_owned()
}

pub fn value_as_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|v| v as f64))
        .or_else(|| value.as_u64().map(|v| v as f64))
        .or_else(|| {
            value
                .as_str()
                .and_then(|s| s.trim().replace(',', "").parse::<f64>().ok())
        })
}

pub fn value_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().map(|v| v as i64))
        .or_else(|| {
            value
                .as_str()
                .and_then(|s| s.trim().replace(',', "").parse::<i64>().ok())
        })
}

pub fn value_to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_currency_float_int_percent_and_html() {
        let cur_col = ReportColumn {
            fieldname: "balance".to_owned(),
            label: "Balance".to_owned(),
            fieldtype: "Currency".to_owned(),
            options: String::new(),
            width: 120.0,
            hidden: false,
        };
        assert_eq!(format_cell_value(&json!(1250000.5), &cur_col, "MMK"), "Ks 1,250,000.50");
        assert_eq!(format_cell_value(&json!(-42.5), &cur_col, "USD"), "-$ 42.50");

        let pct_col = ReportColumn {
            fieldname: "margin".to_owned(),
            label: "Margin".to_owned(),
            fieldtype: "Percent".to_owned(),
            options: String::new(),
            width: 90.0,
            hidden: false,
        };
        assert_eq!(format_cell_value(&json!(18.75), &pct_col, "MMK"), "18.75%");

        let int_col = ReportColumn {
            fieldname: "count".to_owned(),
            label: "Count".to_owned(),
            fieldtype: "Int".to_owned(),
            options: String::new(),
            width: 80.0,
            hidden: false,
        };
        assert_eq!(format_cell_value(&json!(10420), &int_col, "MMK"), "10,420");

        let data_col = ReportColumn {
            fieldname: "account".to_owned(),
            label: "Account".to_owned(),
            fieldtype: "Data".to_owned(),
            options: String::new(),
            width: 200.0,
            hidden: false,
        };
        assert_eq!(
            format_cell_value(&json!("<b>Total &amp; Summary</b>"), &data_col, "MMK"),
            "Total & Summary"
        );
    }

    #[test]
    fn normalizes_indicator_colors() {
        assert_eq!(normalize_indicator("Green"), "green");
        assert_eq!(normalize_indicator("RED"), "red");
        assert_eq!(normalize_indicator("Orange"), "amber");
        assert_eq!(normalize_indicator("Blue"), "blue");
        assert_eq!(normalize_indicator("Grey"), "neutral");
    }
}
