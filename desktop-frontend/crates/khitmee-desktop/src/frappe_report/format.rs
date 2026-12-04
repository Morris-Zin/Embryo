use crate::format::{format_currency as format_site_currency, format_date, format_number, site_sysdefaults};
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
                format_site_currency(
                    num,
                    Some(&static_currency_or_default(&column.options, default_currency)),
                    &site_sysdefaults(),
                )
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Float" => {
            if let Some(num) = value_as_f64(value) {
                format_number(num, 2, &site_sysdefaults())
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Int" => {
            if let Some(num) = value_as_i64(value) {
                format_number(num as f64, 0, &site_sysdefaults())
            } else if let Some(num) = value_as_f64(value) {
                format_number(num.round(), 0, &site_sysdefaults())
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Percent" => {
            if let Some(num) = value_as_f64(value) {
                format!("{}%", format_number(num, 2, &site_sysdefaults()))
            } else {
                strip_html_tags(&value_to_text(value))
            }
        }
        "Date" => format_date(&value_to_text(value), &site_sysdefaults()),
        "Link" if value.as_str().is_some_and(|text| text.starts_with('\'') && text.ends_with('\'')) => {
            value_to_text(value).trim_matches('\'').to_owned()
        }
        "Check" => {
            let checked = match value {
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_i64().map(|v| v != 0).unwrap_or(false),
                Value::String(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
                _ => false,
            };
            if checked { "\u{2713}".to_owned() } else { String::new() }
        }
        _ => strip_html_tags(&value_to_text(value)),
    }
}


fn parenthesized_currency_code(label: &str) -> Option<String> {
    let inner = label.trim().strip_suffix(')')?.rsplit_once('(')?.1.trim();
    if (2..=5).contains(&inner.len()) && inner.chars().all(|ch| ch.is_ascii_uppercase()) {
        Some(inner.to_owned())
    } else {
        None
    }
}

fn static_currency_or_default(options: &str, default_currency: &str) -> String {
    let options = options.trim();
    if options.is_empty() || options.eq_ignore_ascii_case("currency") || options.chars().any(|ch| ch.is_ascii_lowercase()) {
        default_currency.to_owned()
    } else {
        options.to_owned()
    }
}

/// Formats a cell while resolving dynamic Frappe currency references such as
/// `options: "presentation_currency"` against the column values in the same row.
pub fn format_row_cell_value(
    value: &Value,
    column: &ReportColumn,
    row_values: &[Value],
    columns: &[ReportColumn],
    default_currency: &str,
) -> String {
    if column.fieldtype != "Currency" {
        return format_cell_value(value, column, default_currency);
    }
    let Some(num) = value_as_f64(value) else {
        return if value.is_null() { String::new() } else { strip_html_tags(&value_to_text(value)) };
    };
    let options = column.options.trim();
    let mut currency = static_currency_or_default(options, default_currency);
    if !options.is_empty() && !options.eq_ignore_ascii_case("currency") {
        if let Some(currency_idx) = columns.iter().position(|col| col.fieldname == options) {
            if let Some(row_currency) = row_values.get(currency_idx).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()) {
                currency = row_currency.to_owned();
            }
        }
        if currency == default_currency {
            if let Some(label_currency) = parenthesized_currency_code(&column.label) {
                currency = label_currency;
            }
        }
    }
    format_site_currency(num, Some(&currency), &site_sysdefaults())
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
                format_site_currency(num, Some(code), &site_sysdefaults())
            } else {
                strip_html_tags(&item.formatted_value)
            }
        }
        "Float" => {
            if let Some(num) = value_as_f64(&item.value) {
                format_number(num, 2, &site_sysdefaults())
            } else {
                strip_html_tags(&item.formatted_value)
            }
        }
        "Int" => {
            if let Some(num) = value_as_i64(&item.value) {
                format_number(num as f64, 0, &site_sysdefaults())
            } else {
                strip_html_tags(&item.formatted_value)
            }
        }
        "Percent" => {
            if let Some(num) = value_as_f64(&item.value) {
                format!("{}%", format_number(num, 2, &site_sysdefaults()))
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
    fn resolves_dynamic_row_currency_instead_of_printing_fieldname() {
        let cols = vec![
            ReportColumn {
                fieldname: "debit".to_owned(),
                label: "Debit".to_owned(),
                fieldtype: "Currency".to_owned(),
                options: "presentation_currency".to_owned(),
                width: 120.0,
                hidden: false,
            },
            ReportColumn {
                fieldname: "presentation_currency".to_owned(),
                label: "Currency".to_owned(),
                fieldtype: "Data".to_owned(),
                options: String::new(),
                width: 80.0,
                hidden: true,
            },
        ];
        let row = vec![json!(200.0), json!("USD")];
        assert_eq!(format_row_cell_value(&row[0], &cols[0], &row, &cols, "MMK"), "USD 200.00");
        let unresolvable = vec![json!(200.0)];
        let mut labelled = cols[0].clone();
        labelled.label = "Debit (USD)".to_owned();
        assert_eq!(format_row_cell_value(&unresolvable[0], &labelled, &unresolvable, &cols[..1], "MMK"), "USD 200.00");
        assert_eq!(format_cell_value(&row[0], &cols[0], "MMK"), "MMK 200.00");
    }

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
        assert_eq!(format_cell_value(&json!(1250000.5), &cur_col, "MMK"), "MMK 1,250,000.50");
        assert_eq!(format_cell_value(&json!(-42.5), &cur_col, "USD"), "USD -42.50");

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
