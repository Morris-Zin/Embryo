// Khitmee Desktop native Frappe rendering engine.
#![allow(unused_imports, dead_code)]
use crate::*;
use super::state::replace_model_if_changed;
use crate::frappe_write::ConfirmActionKind;
use crate::runtime::services::alerts::show_alert;
#[cfg(feature = "encrypted-catalog")]
use khitmee_catalog::{hex_key, load_or_create_key, EncryptedStore};
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::{ErpClient, SaleItem};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::rc::Rc;

/// Version rows store old/new values as raw JSON: numbers and booleans must render too.
fn frappe_version_value_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 1e15 => format!("{}", float as i64),
            _ => number.to_string(),
        },
        other => other.to_string(),
    }
}

fn load_timeline(client: Option<&ErpClient>, doctype: &str, document: &serde_json::Value, tz_offset: i64, boot: Option<&serde_json::Value>) -> Vec<(String, String)> {
    let mut raw = Vec::<(String, String, String)>::new(); // Text, creation timestamp, removable Comment ID.
    let user = boot.and_then(|boot| boot.get("user"));
    let username = user.and_then(|user| user.get("name")).and_then(serde_json::Value::as_str);
    let system_manager = user.and_then(|user| user.get("roles"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|roles| roles.iter().any(|role| role.as_str() == Some("System Manager")));
    let can_delete_comments = frappe_boot_user_can(boot, "can_delete", "Comment");
    let document_name = document.get("name").and_then(|value| value.as_str()).unwrap_or_default();
    if let Some(client) = client.filter(|_| !document_name.is_empty() && !frappe_truthy(document.get("__islocal"))) {
        let filters = serde_json::json!([["Version", "ref_doctype", "=", doctype], ["Version", "docname", "=", document_name]]);
        let fieldnames = vec!["data".to_owned(), "owner".to_owned(), "creation".to_owned()];
        if let Ok(result) = client.document_list_raw(
            "Version",
            &fieldnames,
            filters,
            0,
            5,
            "creation desc",
        ) {
            let keys = result.get("keys").and_then(|value| value.as_array()).cloned().unwrap_or_default();
            let key_pos = |wanted: &str| keys.iter().position(|key| key.as_str().map(|text| text.trim_start_matches(|c: char| !char::is_alphanumeric(c)).replace('`', "").split('.').last().unwrap_or("") == wanted || key.as_str() == Some(wanted)).unwrap_or(false));
            let data_pos = key_pos("data");
            let creation_pos = key_pos("creation");
            let versions = result.get("values").and_then(|value| value.as_array()).cloned().unwrap_or_default();
            for version in &versions {
                let row = version.as_array().cloned().unwrap_or_default();
                let cell = |pos: Option<usize>| pos.and_then(|index| row.get(index)).cloned().unwrap_or(serde_json::Value::Null);
                let data_text = cell(data_pos).as_str().unwrap_or_default().to_owned();
                let parsed: serde_json::Value = serde_json::from_str(&data_text).unwrap_or_default();
                let creation_value = cell(creation_pos);
                let creation = creation_value.as_str().unwrap_or_default().to_owned();
                let reltime = frappe_relative_time(Some(&creation_value), tz_offset);
                if let Some(changed) = parsed.get("changed").and_then(|value| value.as_array()) {
                    for change in changed.iter().take(2) {
                        let row = change.as_array().cloned().unwrap_or_default();
                        if row.len() < 3 { continue; }
                        let fieldname = row[0].as_str().unwrap_or_default();
                        let label = fieldname.replace('_', " ");
                        let mut label_chars = label.chars();
                        let label = match label_chars.next() {
                            Some(first) => first.to_uppercase().collect::<String>() + label_chars.as_str(),
                            None => label,
                        };
                        let old_v = frappe_version_value_text(&row[1]);
                        let new_v = frappe_version_value_text(&row[2]);
                        let mut text = format!("You changed the value of {} from {} to {}", label, old_v, new_v);
                        if text.chars().count() > 110 {
                            text = text.chars().take(108).collect::<String>() + "...";
                        }
                        text.push_str(&format!(" · {}", reltime));
                        raw.push((text, creation.to_owned(), String::new()));
                    }
                }
            }
        }
    }
    if let Some(client) = client.filter(|_| !document_name.is_empty() && !frappe_truthy(document.get("__islocal"))) {
        if let Ok(items) = client.post_method(
            "frappe.client.get_list",
            &serde_json::json!({
                "doctype": "Comment",
                "fields": ["name", "content", "owner", "creation"],
                "filters": {
                    "reference_doctype": doctype,
                    "reference_name": document_name,
                    "comment_type": "Comment",
                },
                "order_by": "creation desc",
                "limit_page_length": 8,
            }),
        ) {
            for item in items.as_array().cloned().unwrap_or_default() {
                let content = frappe_html_description_text(
                    item.get("content").and_then(|value| value.as_str()).unwrap_or_default(),
                );
                if content.trim().is_empty() {
                    continue;
                }
                let owner = item.get("owner").and_then(|value| value.as_str()).unwrap_or("Someone");
                let creation_value = item.get("creation").cloned().unwrap_or(serde_json::Value::Null);
                let creation = creation_value.as_str().unwrap_or_default().to_owned();
                let reltime = frappe_relative_time(Some(&creation_value), tz_offset);
                let mut text = format!("{owner}: {} - {}", content.trim(), reltime);
                if text.len() > 140 {
                    let boundary = text.char_indices().map(|(index, _)| index).take(137).last().unwrap_or(0);
                    text.truncate(boundary);
                    text.push_str("...");
                }
                let removable_comment = if can_delete_comments && (username == Some(owner) || system_manager) {
                    item.get("name").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned()
                } else {
                    String::new()
                };
                raw.push((text, creation, removable_comment));
            }
        }
    }
    let modified_rel = frappe_relative_time(document.get("modified"), tz_offset);
    let created_rel = frappe_relative_time(document.get("creation"), tz_offset);
    let creation_iso = document.get("creation").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
    let modified_iso = document.get("modified").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
    // oracle insertion order (form_timeline.js prepare_timeline_contents): creation first,
    // then modified — the descending stable sort keeps created-before-edited on tied timestamps.
    raw.push((format!("You created this · {}", created_rel), creation_iso, String::new()));
    if !modified_iso.is_empty() {
        raw.push((format!("You last edited this · {}", modified_rel), modified_iso.clone(), String::new()));
    }
    raw.sort_by(|a, b| b.1.cmp(&a.1));
    raw.into_iter().take(6).map(|(text, _, comment)| (text, comment)).collect()
}

fn timeline_entries(raw: &[(String, String)], activity_y: f32) -> Vec<FrappeTimelineEntry> {
    let mut entries = Vec::with_capacity(raw.len());
    let mut y = activity_y + 148.0;
    for (text, removable_comment) in raw {
        let chars_per_line = 80.0f32;
        let lines = (text.chars().count() as f32 / chars_per_line).ceil().max(1.0);
        let height = (lines * 20.0 + 24.0).max(41.0);
        entries.push(FrappeTimelineEntry {
            text: text.as_str().into(),
            time_text: "".into(),
            removable_comment: removable_comment.as_str().into(),
            y,
            height,
        });
        y += height;
    }
    entries
}


pub(crate) fn frappe_truthy(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::Number(number)) => number.as_f64().unwrap_or(0.0) != 0.0,
        Some(serde_json::Value::String(text)) => !text.trim().is_empty() && text.trim() != "0",
        Some(serde_json::Value::Null) | None => false,
        Some(_) => true,
    }
}

pub(crate) fn frappe_compare_text(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::Bool(flag)) => flag.to_string(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        Some(serde_json::Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

pub(crate) fn frappe_split_top_level<'a>(expression: &'a str, operator: &str) -> Vec<&'a str> {
    let chars = expression.char_indices().collect::<Vec<_>>();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote = None;
    let mut start = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let (byte, ch) = chars[index];
        if let Some(active_quote) = quote {
            if ch == '\\' {
                index += 2;
                continue;
            }
            if ch == active_quote {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ if depth == 0 && expression[byte..].starts_with(operator) => {
                parts.push(expression[start..byte].trim());
                start = byte + operator.len();
                index += operator.chars().count();
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    parts.push(expression[start..].trim());
    parts
}

pub(crate) fn frappe_strip_outer_parens(mut expression: &str) -> &str {
    loop {
        let trimmed = expression.trim();
        if !(trimmed.starts_with('(') && trimmed.ends_with(')')) {
            return trimmed;
        }
        let mut depth = 0i32;
        let mut quote = None;
        let mut balanced_outer = true;
        for (index, ch) in trimmed.char_indices() {
            if let Some(active_quote) = quote {
                if ch == active_quote {
                    quote = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' => quote = Some(ch),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && index != trimmed.len() - 1 {
                        balanced_outer = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !balanced_outer || depth != 0 {
            return trimmed;
        }
        expression = trimmed[1..trimmed.len() - 1].trim();
    }
}

pub(crate) fn frappe_matching_bracket_end(expression: &str, open: char, close: char) -> Option<usize> {
    if !expression.starts_with(open) {
        return None;
    }
    let mut depth = 0i32;
    let mut quote = None;
    for (index, ch) in expression.char_indices() {
        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn frappe_array_values_with_parent(
    expression: &str,
    doc: &serde_json::Value,
    parent: &serde_json::Value,
) -> Option<Vec<serde_json::Value>> {
    let end = frappe_matching_bracket_end(expression, '[', ']')?;
    if end != expression.len() - 1 {
        return None;
    }
    let inner = &expression[1..end];
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    Some(frappe_split_top_level(inner, ",")
        .into_iter()
        .map(|part| frappe_condition_value_with_parent(part, doc, parent))
        .collect())
}

pub(crate) fn frappe_array_values(expression: &str, doc: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    frappe_array_values_with_parent(expression, doc, doc)
}

fn frappe_array_member_search_with_parent(
    expression: &str,
    doc: &serde_json::Value,
    parent: &serde_json::Value,
) -> Option<serde_json::Value> {
    let end = frappe_matching_bracket_end(expression, '[', ']')?;
    let inner = &expression[1..end];
    let values = if inner.trim().is_empty() {
        Vec::new()
    } else {
        frappe_split_top_level(inner, ",")
            .into_iter()
            .map(|part| frappe_condition_value_with_parent(part, doc, parent))
            .collect::<Vec<_>>()
    };
    let suffix = &expression[end + 1..];
    for (method, returns_index) in [(".includes(", false), (".indexOf(", true)] {
        if let Some(argument) = suffix.strip_prefix(method).and_then(|value| value.strip_suffix(')')) {
            let needle = frappe_condition_value_with_parent(argument, doc, parent);
            let position = values.iter().position(|value| frappe_condition_equal(value, &needle, false));
            return Some(if returns_index {
                serde_json::json!(position.map(|index| index as i64).unwrap_or(-1))
            } else {
                serde_json::Value::Bool(position.is_some())
            });
        }
    }
    None
}

pub(crate) fn frappe_array_member_search(expression: &str, doc: &serde_json::Value) -> Option<serde_json::Value> {
    frappe_array_member_search_with_parent(expression, doc, doc)
}

fn frappe_condition_value_with_parent(
    expression: &str,
    doc: &serde_json::Value,
    parent: &serde_json::Value,
) -> serde_json::Value {
    let expression = frappe_strip_outer_parens(expression).trim().trim_end_matches(';').trim();
    if let Some(text) = expression.strip_prefix('\'').and_then(|value| value.strip_suffix('\''))
        .or_else(|| expression.strip_prefix('"').and_then(|value| value.strip_suffix('"')))
    {
        return serde_json::Value::String(text.to_owned());
    }
    if expression == "true" {
        return serde_json::Value::Bool(true);
    }
    if expression == "false" {
        return serde_json::Value::Bool(false);
    }
    if expression == "null" || expression == "undefined" || expression.is_empty() {
        return serde_json::Value::Null;
    }
    if let Ok(number) = expression.parse::<f64>() {
        return serde_json::json!(number);
    }
    if expression.starts_with('[') {
        if let Some(result) = frappe_array_member_search_with_parent(expression, doc, parent) {
            return result;
        }
        if let Some(values) = frappe_array_values_with_parent(expression, doc, parent) {
            return serde_json::Value::Array(values);
        }
        return serde_json::Value::Null;
    }
    if expression == "doc" {
        return doc.clone();
    }
    if expression == "parent" {
        return parent.clone();
    }
    let (path, root) = if let Some(path) = expression.strip_prefix("parent.") {
        (path, parent)
    } else if let Some(path) = expression.strip_prefix("parent?.") {
        (path, parent)
    } else if let Some(path) = expression.strip_prefix("doc.") {
        (path, doc)
    } else if let Some(path) = expression.strip_prefix("doc?.") {
        (path, doc)
    } else {
        (expression, doc)
    };
    if path.contains('(') || path.contains(')') || path.contains('[') || path.contains(']') {
        return serde_json::Value::Null;
    }
    let mut value = std::borrow::Cow::Borrowed(root);
    for part in path.replace("?.", ".").split('.') {
        value = if part == "length" {
            let length = match value.as_ref() {
                serde_json::Value::Array(items) => items.len(),
                serde_json::Value::String(text) => text.chars().count(),
                _ => 0,
            };
            std::borrow::Cow::Owned(serde_json::json!(length))
        } else {
            match value {
                std::borrow::Cow::Borrowed(current) => current.get(part)
                    .map_or(std::borrow::Cow::Owned(serde_json::Value::Null), std::borrow::Cow::Borrowed),
                std::borrow::Cow::Owned(current) => std::borrow::Cow::Owned(
                    current.get(part).cloned().unwrap_or(serde_json::Value::Null)),
            }
        };
    }
    value.into_owned()
}

pub(crate) fn frappe_condition_value(expression: &str, doc: &serde_json::Value) -> serde_json::Value {
    frappe_condition_value_with_parent(expression, doc, doc)
}

pub(crate) fn frappe_condition_equal(left: &serde_json::Value, right: &serde_json::Value, strict: bool) -> bool {
    if strict && std::mem::discriminant(left) != std::mem::discriminant(right) {
        return false;
    }
    let numeric = |value: &serde_json::Value| match value {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        serde_json::Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    if let (Some(left), Some(right)) = (numeric(left), numeric(right)) {
        return (left - right).abs() < f64::EPSILON;
    }
    frappe_compare_text(Some(left)) == frappe_compare_text(Some(right))
}

fn frappe_eval_in_list_with_parent(
    expression: &str,
    doc: &serde_json::Value,
    parent: &serde_json::Value,
) -> Option<bool> {
    let inner = expression.strip_prefix("in_list(")?.strip_suffix(')')?;
    let parts = frappe_split_top_level(inner, ",");
    if parts.len() != 2 {
        return None;
    }
    let list_text = parts[0].trim().strip_prefix('[')?.strip_suffix(']')?;
    let values = frappe_split_top_level(list_text, ",")
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .map(|part| frappe_condition_value_with_parent(part, doc, parent))
        .collect::<Vec<_>>();
    let needle = frappe_condition_value_with_parent(parts[1], doc, parent);
    Some(values.iter().any(|value| frappe_condition_equal(value, &needle, false)))
}

pub(crate) fn frappe_eval_in_list(expression: &str, doc: &serde_json::Value) -> Option<bool> {
    frappe_eval_in_list_with_parent(expression, doc, doc)
}

pub(crate) fn frappe_eval_condition_expression_with_parent(
    expression: &str,
    doc: &serde_json::Value,
    parent: &serde_json::Value,
) -> bool {
    let mut evaluation_locals = std::collections::HashMap::new();
    if expression.contains("includes") {
        evaluation_locals.insert("parent".to_owned(), parent.clone());
    }
    let normalized_source = frappe_normalize_js_idioms(expression, doc, &evaluation_locals);
    let expression = frappe_strip_outer_parens(&normalized_source).trim().trim_end_matches(';').trim();
    if expression.is_empty() {
        return false;
    }
    if expression == "erpnext.stock.is_subcontracting_or_return_transfer(doc)" {
        return doc["purpose"] == "Send to Subcontractor"
            || doc["purpose"] == "Material Transfer" && frappe_js_truthy(&doc["is_return"]);
    }
    let alternatives = frappe_split_top_level(expression, "||");
    if alternatives.len() > 1 {
        return alternatives.iter().any(|part| frappe_eval_condition_expression_with_parent(part, doc, parent));
    }
    let requirements = frappe_split_top_level(expression, "&&");
    if requirements.len() > 1 {
        return requirements.iter().all(|part| frappe_eval_condition_expression_with_parent(part, doc, parent));
    }
    if let Some(inner) = expression.strip_prefix('!') {
        if !inner.trim_start().starts_with('=') {
            return !frappe_eval_condition_expression_with_parent(inner, doc, parent);
        }
    }
    if expression.starts_with("in_list(") && expression.ends_with(')') {
        return frappe_eval_in_list_with_parent(expression, doc, parent).unwrap_or(false);
    }
    if expression.contains(".every(") {
        static CHILD_FIELD_EVERY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^doc\.(\w+)\.every\(\s*\(?\s*(\w+)\s*\)?\s*=>\s*(!?)\s*(\w+)\.(\w+)\s*\)$").unwrap()
        });
        if let Some(parts) = CHILD_FIELD_EVERY.captures(expression).filter(|parts| parts[2] == parts[4]) {
            return doc[&parts[1]].as_array().is_some_and(|rows| {
                let negated = &parts[3] == "!";
                rows.iter().all(|row| frappe_js_truthy(&row[&parts[5]]) != negated)
            });
        }
    }
    for operator in ["===", "!==", "==", "!=", ">=", "<=", ">", "<"] {
        let parts = frappe_split_top_level(expression, operator);
        if parts.len() == 2 {
            let left = frappe_condition_value_with_parent(parts[0], doc, parent);
            let right = frappe_condition_value_with_parent(parts[1], doc, parent);
            let equal = frappe_condition_equal(&left, &right, matches!(operator, "===" | "!=="));
            return match operator {
                "==" | "===" => equal,
                "!=" | "!==" => !equal,
                _ => {
                    let numeric = |value: &serde_json::Value| match value {
                        serde_json::Value::Number(number) => number.as_f64(),
                        serde_json::Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
                        serde_json::Value::String(text) => text.trim().parse::<f64>().ok(),
                        _ => None,
                    };
                    let (Some(left), Some(right)) = (numeric(&left), numeric(&right)) else {
                        return false;
                    };
                    match operator {
                        ">" => left > right,
                        "<" => left < right,
                        ">=" => left >= right,
                        _ => left <= right,
                    }
                }
            };
        }
    }
    frappe_js_truthy(&frappe_condition_value_with_parent(expression, doc, parent))
}

pub(crate) fn frappe_eval_condition_expression(expression: &str, doc: &serde_json::Value) -> bool {
    frappe_eval_condition_expression_with_parent(expression, doc, doc)
}

fn frappe_js_direct_truthy(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::Number(number)) => number.as_f64().unwrap_or(0.0) != 0.0,
        Some(serde_json::Value::String(text)) => !text.is_empty(),
        Some(serde_json::Value::Array(rows)) => !rows.is_empty(),
        Some(serde_json::Value::Object(_)) => true,
        Some(serde_json::Value::Null) | None => false,
    }
}

pub(crate) fn frappe_mandatory_depends_on(
    expression: &str,
    doc: &serde_json::Value,
    parent: &serde_json::Value,
) -> bool {
    let expression = expression.trim().trim_end_matches(';').trim();
    if expression.is_empty() {
        return false;
    }
    if let Some(eval_expression) = expression.strip_prefix("eval:") {
        return frappe_eval_condition_expression_with_parent(eval_expression.trim(), doc, parent);
    }
    frappe_js_direct_truthy(doc.get(expression))
}

pub(crate) fn frappe_field_required(field: &serde_json::Value, doc: &serde_json::Value) -> bool {
    if field["fieldname"] == "customer" && doc["doctype"] == "Material Request" {
        return super::integration::material_request::customer_required(doc);
    }
    if field["fieldname"] == "represents_company" {
        match doc["doctype"].as_str() {
            Some("Customer") => return frappe_boolish(doc.get("is_internal_customer")),
            Some("Supplier") => return frappe_boolish(doc.get("is_internal_supplier")),
            _ => {}
        }
    }
    if doc["doctype"] == "Item" && field["fieldname"] == "asset_naming_series" {
        return frappe_truthy(doc.get("is_fixed_asset")) && frappe_truthy(doc.get("auto_create_assets"));
    }
    // oracle semantics: mandatory_depends_on eval-expressions make the asterisk conditional
    // on live document state (e.g. Onboarding Step module_onboarding when action == "Complete Onboarding").
    if let Some(expression) = field
        .get("mandatory_depends_on")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
    {
        return frappe_mandatory_depends_on(expression, doc, doc);
    }
    frappe_boolish(field.get("reqd"))
}

fn frappe_field_has_mandatory_value(field: &serde_json::Value, doc: &serde_json::Value) -> bool {
    let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else {
        return true;
    };
    let fieldtype = field.get("fieldtype").and_then(|value| value.as_str()).unwrap_or_default();
    let value = doc.get(fieldname);
    if matches!(fieldtype, "Table" | "Table MultiSelect") {
        return value.and_then(serde_json::Value::as_array).is_some_and(|rows| !rows.is_empty());
    }
    match value {
        Some(serde_json::Value::Null) | None => false,
        Some(serde_json::Value::String(text)) => !text.trim().is_empty(),
        Some(_) => true,
    }
}

fn frappe_docfield_label(field: &serde_json::Value) -> String {
    let fieldname = field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default();
    field
        .get("label")
        .and_then(|value| value.as_str())
        .filter(|label| !label.trim().is_empty())
        .unwrap_or_else(|| fieldname)
        .replace('_', " ")
}

fn frappe_row_ranges(mut rows: Vec<i64>) -> Vec<String> {
    rows.sort_unstable();
    rows.dedup();
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        let start = rows[index];
        let mut end = start;
        while index + 1 < rows.len() && rows[index + 1] == end + 1 {
            index += 1;
            end = rows[index];
        }
        ranges.push(if start == end { start.to_string() } else { format!("{start}-{end}") });
        index += 1;
    }
    ranges
}

fn frappe_comma_and(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        _ => format!("{} and {}", parts[..parts.len() - 1].join(", "), parts[parts.len() - 1]),
    }
}

const SERVER_FILLED_MANDATORY: &[(&str, &str)] = &[
    ("Payment Entry", "source_exchange_rate"),
    ("Payment Entry", "target_exchange_rate"),
];

fn frappe_payment_received_amount_follows_paid(document: &serde_json::Value) -> bool {
    let text = |key: &str| document.get(key).and_then(|value| value.as_str()).unwrap_or_default();
    text("payment_type") != "Internal Transfer"
        && text("paid_from_account_currency") == text("paid_to_account_currency")
}

fn frappe_mandatory_left_to_server(doctype: &str, field: &serde_json::Value, document: &serde_json::Value) -> bool {
    let fieldname = field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default();
    frappe_boolish(field.get("read_only"))
        || SERVER_FILLED_MANDATORY.contains(&(doctype, fieldname))
        || (doctype == "Payment Entry"
            && fieldname == "received_amount"
            && frappe_payment_received_amount_follows_paid(document))
}

pub(crate) fn frappe_missing_mandatory_lines(
    metadata_payload: &serde_json::Value,
    doctype: &str,
    document: &serde_json::Value,
) -> Vec<String> {
    if document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 2 {
        return Vec::new();
    }
    let Some(meta) = frappe_root_meta(metadata_payload, doctype) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    let mut parent_missing = Vec::new();
    for field in frappe_fields(&meta) {
        if field.get("fieldtype").and_then(|value| value.as_str()) == Some("Fold")
            || frappe_mandatory_left_to_server(doctype, field, document)
        {
            continue;
        }
        if frappe_field_required(field, document) && !frappe_field_has_mandatory_value(field, document) {
            parent_missing.push(format!("{} is required.", frappe_docfield_label(field)));
        }
    }
    if frappe_truthy(document.get("__islocal"))
        && meta.get("autoname").and_then(|value| value.as_str()) == Some("Prompt")
        && document.get("__newname").and_then(|value| value.as_str()).unwrap_or_default().is_empty()
    {
        parent_missing.insert(0, "Name is required.".to_owned());
    }
    lines.extend(parent_missing);

    for table in frappe_fields(&meta).iter().filter(|field| {
        matches!(field.get("fieldtype").and_then(|value| value.as_str()), Some("Table" | "Table MultiSelect"))
    }) {
        let Some(table_fieldname) = table.get("fieldname").and_then(|value| value.as_str()) else { continue };
        let Some(child_doctype) = table.get("options").and_then(|value| value.as_str()) else { continue };
        let Some(child_meta) = frappe_root_meta(metadata_payload, child_doctype) else { continue };
        let rows = document.get(table_fieldname).and_then(|value| value.as_array()).cloned().unwrap_or_default();
        if rows.is_empty() {
            continue;
        }
        let mut grouped: Vec<(String, Vec<i64>)> = Vec::new();
        for (row_index, row) in rows.iter().enumerate() {
            let row_number = row.get("idx").and_then(|value| value.as_i64()).unwrap_or(row_index as i64 + 1);
            for field in frappe_fields(&child_meta) {
                if field.get("fieldtype").and_then(|value| value.as_str()) == Some("Fold")
                    || frappe_mandatory_left_to_server(child_doctype, field, row)
                {
                    continue;
                }
                let depends = field.get("mandatory_depends_on").and_then(|value| value.as_str());
                let required = if let Some(expression) = depends.filter(|expression| !expression.trim().is_empty()) {
                    frappe_mandatory_depends_on(expression, row, document)
                } else {
                    frappe_boolish(field.get("reqd"))
                };
                if required && !frappe_field_has_mandatory_value(field, row) {
                    let label = frappe_docfield_label(field);
                    if let Some((_, row_numbers)) = grouped.iter_mut().find(|(existing, _)| existing == &label) {
                        row_numbers.push(row_number);
                    } else {
                        grouped.push((label, vec![row_number]));
                    }
                }
            }
        }
        let table_label = frappe_docfield_label(table);
        for (field_label, row_numbers) in grouped {
            let row_count = row_numbers.len();
            if row_count == rows.len() {
                lines.push(format!("In {table_label}, {field_label} is required in every row."));
            } else if row_count == 1 {
                lines.push(format!("In {table_label}, {field_label} is required in row {}.", row_numbers[0]));
            } else {
                let ranges = frappe_row_ranges(row_numbers);
                if ranges.len() <= 10 {
                    lines.push(format!(
                        "In {table_label}, {field_label} is required in rows {}.",
                        frappe_comma_and(&ranges)
                    ));
                } else {
                    lines.push(format!(
                        "In {table_label}, {field_label} is required in {} rows.",
                        row_count
                    ));
                }
            }
        }
    }
    lines
}

pub(crate) fn show_missing_fields_dialog(app: &AppWindow, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    app.set_frappe_form_save_failed(true);
    app.set_frappe_message_title("Missing Fields".into());
    app.set_frappe_message_text(format!(
        "Please fill the following mandatory fields before saving:\n\n{}",
        lines.iter().map(|line| format!("• {line}")).collect::<Vec<_>>().join("\n")
    ).into());
    app.set_frappe_message_open(true);
}

pub(crate) fn missing_mandatory_lines_for_open_form(
    state: &PilotState,
    doctype: &str,
    document: &serde_json::Value,
) -> Vec<String> {
    state
        .frappe_metadata
        .get(doctype)
        .map(|metadata| frappe_missing_mandatory_lines(metadata, doctype, document))
        .unwrap_or_default()
}

// oracle form control rule: Link values display the target document's title_field
// value when the target doctype opts in via show_title_field_in_link (same rule as
// list columns) — otherwise the raw docname renders.
fn link_title_target(boot: Option<&serde_json::Value>, meta: &serde_json::Value, fieldname: &str, raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let target = frappe_fields(meta)
        .iter()
        .find(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname))
        .and_then(|field| field.get("options").and_then(|value| value.as_str()))?
        .to_owned();
    if let Some(targets) = boot.and_then(|boot| boot.get("link_title_doctypes")).and_then(|value| value.as_array()) {
        if !targets.iter().any(|value| value.as_str() == Some(&target)) {
            return None;
        }
    }
    Some(target)
}

fn load_link_title(client: &ErpClient, target: &str, target_meta: Option<&serde_json::Value>, raw: &str) -> Option<String> {
    let target_meta = target_meta?;
    if !frappe_boolish(target_meta.get("show_title_field_in_link")) {
        return None;
    }
    let title_field = target_meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty() && *value != "name")?;
    let filters = serde_json::json!([[target, "name", "=", raw]]);
    let payload = client
        .document_list_raw(target, &[title_field.to_owned()], filters, 0, 1, "name asc")
        .ok()?;
    let keys = payload.get("keys").and_then(|value| value.as_array()).cloned().unwrap_or_default();
    let title_pos = keys.iter().position(|key| key.as_str() == Some(title_field))?;
    payload
        .get("values")
        .and_then(|value| value.as_array())
        .and_then(|rows| rows.first())
        .and_then(|row| row.as_array())
        .and_then(|cells| cells.get(title_pos))
        .and_then(|value| value.as_str())
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

const FORM_EXTRAS_CONCURRENCY: usize = 6;

fn concurrent_map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let work = &work;
    items.chunks(FORM_EXTRAS_CONCURRENCY).flat_map(|chunk| std::thread::scope(|scope| {
        let handles = chunk.iter().map(|item| scope.spawn(move || work(item))).collect::<Vec<_>>();
        handles.into_iter().map(|handle| handle.join().expect("Desk form extras request")).collect::<Vec<_>>()
    })).collect()
}

pub(crate) fn frappe_depends_visible(field: &serde_json::Value, doc: &serde_json::Value) -> bool {
    if doc["doctype"] == super::integration::payment_reconciliation::DOCTYPE {
        let has_rows = |key: &str| doc[key].as_array().is_some_and(|rows| !rows.is_empty());
        match field["fieldname"].as_str() {
            Some("sec_break1") => return has_rows("invoices") || has_rows("payments"),
            Some("sec_break2") => return has_rows("allocation"),
            _ => {}
        }
    }
    let Some(expression) = field
        .get("depends_on")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
    else {
        return true;
    };
    let expression = expression.trim().trim_start_matches("eval:").trim();
    let visible = frappe_eval_condition_expression(expression, doc);
    if std::env::var("KHITMEE_DEBUG_DEPENDS").is_ok() {
        eprintln!(
            "depends {} | {} -> {}",
            field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default(),
            expression,
            visible
        );
    }
    visible
}

fn form_field_hidden(field: &serde_json::Value, doc: &serde_json::Value) -> bool {
    if doc["doctype"] == "Item" && field["fieldname"] == "attributes" {
        return doc["variant_based_on"] != "Item Attribute"
            || !(frappe_truthy(doc.get("variant_of")) || frappe_truthy(doc.get("has_variants")));
    }
    frappe_boolish(field.get("hidden"))
}

pub(super) fn item_variant_attributes_locked(doc: &serde_json::Value, table: &str) -> bool {
    table == "attributes" && doc["doctype"] == "Item" && frappe_truthy(doc.get("variant_of"))
}

pub(crate) fn frappe_field_supported(fieldtype: &str) -> bool {
    matches!(
        fieldtype,
        "Data"
            | "HTML"
            | "Button"
            | "Icon"
            | "Signature"
            | "Geolocation"
            | "Vue Component"
            | "Heading"
            | "Small Text"
            | "Text"
            | "Long Text"
            | "Text Editor"
            | "Markdown Editor"
            | "HTML Editor"
            | "Code"
            | "JSON"
            | "Autocomplete"
            | "Password"
            | "Color"
            | "Barcode"
            | "Link"
            | "Dynamic Link"
            | "Select"
            | "Date"
            | "Datetime"
            | "Time"
            | "Check"
            | "Currency"
            | "Float"
            | "Int"
            | "Long Int"
            | "Duration"
            | "Percent"
            | "Read Only"
            | "Attach"
            | "Attach Image"
            | "Table MultiSelect"
    )
}

fn parse_form_time(text: &str) -> Option<chrono::NaiveTime> {
    let text = text.trim().to_ascii_uppercase();
    ["%H:%M:%S%.f", "%H:%M", "%I:%M:%S %p", "%I:%M %p"]
        .iter()
        .find_map(|format| chrono::NaiveTime::parse_from_str(&text, format).ok())
}

fn frappe_format_form_temporal_value(text: String, fieldtype: &str, time_format: &str) -> String {
    if text.is_empty() {
        return text;
    }
    let defaults = crate::format::site_sysdefaults();
    if fieldtype == "Date" {
        return crate::format::format_date(&text, &defaults);
    }
    let format_time = |time: &str| {
        let format = match time_format {
            "HH:mm" => "%H:%M",
            "hh:mm A" => "%I:%M %p",
            "hh:mm a" => "%I:%M %P",
            "hh:mm:ss A" => "%I:%M:%S %p",
            "hh:mm:ss a" => "%I:%M:%S %P",
            _ => "%H:%M:%S",
        };
        parse_form_time(time).map_or_else(|| time.to_owned(), |time| time.format(format).to_string())
    };
    if fieldtype == "Time" {
        return format_time(&text);
    }
    if let Some((date, time)) = text.split_once([' ', 'T']) {
        return format!("{} {}", crate::format::format_date(date, &defaults), format_time(time));
    }
    crate::format::format_date(&text, &defaults)
}

pub(crate) fn frappe_user_date_text_to_iso(text: &str, date_format: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return trimmed.to_owned();
    }
    if chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_ok() {
        return trimmed.to_owned();
    }
    let separator = if trimmed.contains('/') { '/' } else if trimmed.contains('-') { '-' } else if trimmed.contains('.') { '.' } else { return trimmed.to_owned() };
    let value_parts = trimmed.split(separator).collect::<Vec<_>>();
    let format_parts = date_format.split(separator).collect::<Vec<_>>();
    if value_parts.len() != 3 || format_parts.len() != 3 {
        return trimmed.to_owned();
    }
    let mut year = "";
    let mut month = "";
    let mut day = "";
    for (format_part, value_part) in format_parts.iter().zip(value_parts.iter()) {
        if format_part.contains("yyyy") {
            year = value_part;
        } else if format_part.contains("mm") {
            month = value_part;
        } else if format_part.contains("dd") {
            day = value_part;
        }
    }
    let iso = format!("{year}-{month}-{day}");
    if chrono::NaiveDate::parse_from_str(&iso, "%Y-%m-%d").is_ok() {
        iso
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn frappe_input_json_value(fieldtype: &str, text: &str) -> serde_json::Value {

    match fieldtype {
        "Check" => serde_json::json!(if text == "1" || text.eq_ignore_ascii_case("true") { 1 } else { 0 }),
        "Int" | "Long Int" => text
            .trim()
            .parse::<i64>()
            .map(serde_json::Value::from)
            .unwrap_or_else(|_| serde_json::Value::String(text.to_owned())),
        "Float" | "Currency" | "Percent" | "Duration" => text
            .trim()
            .replace(',', "")
            .parse::<f64>()
            .map(serde_json::Value::from)
            .unwrap_or_else(|_| serde_json::Value::String(text.to_owned())),
        "Date" => serde_json::Value::String(frappe_user_date_text_to_iso(text, &crate::format::site_sysdefaults().date_format)),
        "Time" => serde_json::Value::String(parse_form_time(text)
            .map_or_else(|| text.trim().to_owned(), |time| time.format("%H:%M:%S").to_string())),
        "Datetime" => {
            let trimmed = text.trim();
            if let Some((date, time)) = trimmed.split_once([' ', 'T']) {
                let date = frappe_user_date_text_to_iso(date, &crate::format::site_sysdefaults().date_format);
                let time = parse_form_time(time)
                    .map_or_else(|| time.to_owned(), |time| time.format("%H:%M:%S").to_string());
                serde_json::Value::String(format!("{date} {time}"))
            } else {
                serde_json::Value::String(trimmed.to_owned())
            }
        }
        _ => serde_json::Value::String(text.to_owned()),
    }
}

pub(crate) fn frappe_document_indicator(meta: &serde_json::Value, document: &serde_json::Value) -> String {
    let docstatus = document
        .get("docstatus")
        .and_then(|value| value.as_i64().or_else(|| value.as_f64().map(|number| number as i64)))
        .unwrap_or(0);
    let submittable = frappe_boolish(meta.get("is_submittable"));
    if submittable && docstatus == 0 {
        return "Draft".to_owned();
    }
    if submittable && docstatus == 2 {
        return "Cancelled".to_owned();
    }
    let status = frappe_scalar_text(document.get("status"), false);
    if !status.is_empty() {
        return status;
    }
    if submittable && docstatus == 1 {
        return "Submitted".to_owned();
    }
    let has_field = |fieldname: &str| {
        frappe_fields(meta)
            .iter()
            .any(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname))
    };
    if has_field("enabled") {
        return if frappe_truthy(document.get("enabled")) { "Enabled" } else { "Disabled" }.to_owned();
    }
    if has_field("disabled") {
        return if frappe_truthy(document.get("disabled")) { "Disabled" } else { "Enabled" }.to_owned();
    }
    String::new()
}

pub(crate) fn frappe_indicator_theme(text: &str) -> &'static str {
    if matches!(text, "Draft" | "Cancelled") {
        return "red";
    }
    if matches!(text, "Submitted" | "Enabled") {
        return "blue";
    }
    if text == "Disabled" {
        return "gray";
    }
    if ["Pending", "Review", "Medium", "Not Approved"].iter().any(|word| text.contains(word)) {
        "amber"
    } else if ["Open", "Urgent", "High", "Failed", "Rejected", "Error"].iter().any(|word| text.contains(word)) {
        "red"
    } else if ["Closed", "Finished", "Converted", "Completed", "Complete", "Confirmed", "Approved", "Yes", "Active", "Available", "Paid", "Success"].iter().any(|word| text.contains(word)) {
        "green"
    } else if text.contains("Submitted") {
        "blue"
    } else {
        "gray"
    }
}


pub(crate) fn frappe_field_js_hidden(field: &serde_json::Value, hidden_fields: Option<&std::collections::HashSet<String>>) -> bool {
    hidden_fields.is_some_and(|hidden| {
        field
            .get("fieldname")
            .and_then(|value| value.as_str())
            .is_some_and(|fieldname| hidden.contains(fieldname))
    })
}

pub(crate) fn frappe_tab_has_visible_content(fields: &[serde_json::Value], tab_index: usize, document: &serde_json::Value, hidden_fields: Option<&std::collections::HashSet<String>>) -> bool {
    let mut section_hidden = false;
    for field in fields.iter().skip(tab_index + 1) {
        let fieldtype = field.get("fieldtype").and_then(|value| value.as_str()).unwrap_or_default();
        if fieldtype == "Tab Break" {
            return false;
        }
        if fieldtype == "Section Break" {
            section_hidden = frappe_boolish(field.get("hidden")) || !frappe_depends_visible(field, document);
            continue;
        }
        if matches!(fieldtype, "Column Break" | "Fold" | "Page Break") {
            continue;
        }
        if section_hidden || form_field_hidden(field, document) || frappe_field_js_hidden(field, hidden_fields) || !frappe_depends_visible(field, document) {
            continue;
        }
        if matches!(fieldtype, "Table" | "Table MultiSelect") || frappe_field_supported(fieldtype) {
            return true;
        }
    }
    false
}


pub(crate) fn frappe_field_is_read_only(
    field: &serde_json::Value,
    fieldtype: &str,
    document: &serde_json::Value,
    form_read_only: bool,
    js_read_only_fields: &std::collections::HashSet<String>,
) -> bool {
    let fieldname = field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default();
    form_read_only
        || super::integration::stock_manufacturing::field_read_only(document, fieldname)
        || super::integration::journal_actions::reversal_field_locked(document, fieldname)
        || frappe_boolish(field.get("read_only"))
        || field
            .get("read_only_depends_on")
            .and_then(|dependency| dependency.as_str())
            .map(|expression| expression.trim().trim_start_matches("eval:").trim())
            .is_some_and(|expression| !expression.is_empty() && frappe_eval_condition_expression(expression, document))
        || js_read_only_fields.contains(fieldname)
        || fieldtype == "Read Only"
}

pub(crate) fn frappe_form_js_expression(expression: &str, boot: Option<&serde_json::Value>) -> String {
    let developer_mode = boot
        .and_then(|boot| boot.get("developer_mode"))
        .is_some_and(|value| frappe_truthy(Some(value)));
    expression
        .replace("frappe.boot.developer_mode", if developer_mode { "true" } else { "false" })
        .replace("frm.doc.", "doc.")
}

pub(crate) fn frappe_js_call_arguments(text: &str, call: &str) -> Vec<(String, String)> {
    let mut calls = Vec::new();
    let mut search_from = 0;
    while let Some(relative) = text[search_from..].find(call) {
        let call_start = search_from + relative;
        let open = call_start + call.len();
        if text.as_bytes().get(open).copied() != Some(b'(') {
            search_from = call_start + call.len();
            continue;
        }
        if let Some((args, end)) = frappe_js_balanced_block(text, open, '(', ')') {
            calls.push((args, text[end..].to_owned()));
            search_from = end;
        } else {
            break;
        }
    }
    calls
}

pub(crate) fn frappe_js_split_top_level_commas(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    let mut quote = '\0';
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != '\0' {
            escaped = true;
            continue;
        }
        if quote != '\0' {
            if ch == quote { quote = '\0'; }
            continue;
        }
        match ch {
            '"' | '\'' => quote = ch,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text[start..index].trim().to_owned());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim().to_owned());
    parts
}

fn uses_transaction_controller(meta: &serde_json::Value) -> bool {
    meta["__js"].as_str().is_some_and(|script| {
        ["erpnext.TransactionController", "erpnext.selling.SellingController", "erpnext.buying.BuyingController"]
            .iter().any(|controller| script.contains(controller))
    })
}

pub(crate) fn frappe_form_js_hidden_fields(
    meta: &serde_json::Value,
    boot: Option<&serde_json::Value>,
    document: &serde_json::Value,
    company_currency: Option<&str>,
) -> std::collections::HashSet<String> {
    let mut hidden = std::collections::HashSet::new();
    if document["doctype"] == "Stock Entry" && document["purpose"] == "Material Issue" {
        hidden.extend(["additional_costs", "total_additional_costs", "additional_costs_section"].map(str::to_owned));
    }
    let mut locals = std::collections::HashMap::new();
    let one_company = boot.and_then(|boot| boot["docs"].as_array()).is_some_and(|docs| {
        docs.iter().filter(|doc| doc["doctype"] == ":Company").take(2).count() == 1
    });
    if uses_transaction_controller(meta) && document["currency"].as_str().is_some() {
        let same_currency = company_currency == document["currency"].as_str();
        let discounted = document["discount_amount"].as_f64().is_some_and(|amount| amount.trunc() != 0.0);
        let tax_included = document["taxes"].as_array().is_some_and(|taxes| {
            taxes.iter().any(|tax| frappe_truthy(tax.get("included_in_print_rate")))
        });
        if !discounted && !tax_included {
            hidden.extend(["net_total".to_owned(), "base_net_total".to_owned()]);
        }
        if same_currency {
            hidden.extend([
                "conversion_rate", "base_total", "base_net_total", "base_tax_withholding_net_total",
                "base_total_taxes_and_charges", "base_taxes_and_charges_added", "base_taxes_and_charges_deducted",
                "base_grand_total", "base_rounded_total", "base_in_words", "base_discount_amount",
                "base_paid_amount", "base_write_off_amount", "base_operating_cost", "base_raw_material_cost",
                "base_total_cost", "base_secondary_items_cost", "base_rounding_adjustment",
            ].into_iter().map(str::to_owned));
        }
        if document["docstatus"].as_i64() == Some(1) {
            for name in [
                "total_taxes_and_charges", "taxes_and_charges_deducted", "taxes_and_charges_added",
                "base_total_taxes_and_charges", "base_taxes_and_charges_deducted", "base_taxes_and_charges_added",
            ] {
                if document[name].as_f64() == Some(0.0) {
                    hidden.insert(name.to_owned());
                }
            }
        }
    }
    for key in ["__js", "__custom_js"] {
        let Some(js) = meta.get(key).and_then(|value| value.as_str()) else { continue };
        if one_company && ["erpnext.hide_company(", "erpnext.TransactionController",
            "erpnext.selling.SellingController", "erpnext.buying.BuyingController"]
            .iter().any(|&controller| js.contains(controller))
        {
            hidden.insert("company".to_owned());
        }
        if js.contains("erpnext.PartyItems") {
            let orders = match document["doctype"].as_str() {
                Some("Customer") => "Sales Order",
                Some("Supplier") => "Purchase Order",
                _ => "",
            };
            // The PartyItems controller evaluates visibility in its local permission scope.
            let can_read = |target| frappe_boot_user_can(boot, "can_read", target);
            locals.insert("can.read_orders".to_owned(), serde_json::json!(can_read("Item") && can_read(orders)));
            locals.insert("can.read_rules".to_owned(), serde_json::json!(can_read("Party Specific Item")));
        }
        for call in super::list::frappe_form_script_calls(js, document) {
            let super::list::FrappeFormScriptCall::ToggleDisplay(args) = call else { continue };
            let parts = frappe_js_split_top_level_commas(&args);
            if parts.len() < 2 { continue }
            let expression = frappe_form_js_expression(&parts[1], boot);
            if let Some(visible) = frappe_eval_js_subset(&expression, document, &locals) {
                let targets = parts[0].trim().trim_start_matches('[').trim_end_matches(']');
                for target in frappe_js_split_top_level_commas(targets) {
                    let fieldname = target.trim().trim_matches('"').trim_matches('\'');
                    if fieldname.is_empty() { continue }
                    if frappe_js_truthy(&visible) {
                        hidden.remove(fieldname);
                    } else {
                        hidden.insert(fieldname.to_owned());
                    }
                }
            }
        }
    }
    hidden
}

pub(crate) fn frappe_child_grid_in_list_view_overrides(
    meta: &serde_json::Value,
    boot: Option<&serde_json::Value>,
    document: &serde_json::Value,
) -> std::collections::HashMap<String, std::collections::HashMap<String, bool>> {
    let mut overrides: std::collections::HashMap<String, std::collections::HashMap<String, bool>> = std::collections::HashMap::new();
    let locals = std::collections::HashMap::new();
    for key in ["__js", "__custom_js"] {
        let Some(js) = meta.get(key).and_then(|value| value.as_str()) else { continue };
        for call in super::list::frappe_form_script_calls(js, document) {
            let super::list::FrappeFormScriptCall::GridDocfieldProperty { table, arguments } = call else { continue };
            let parts = frappe_js_split_top_level_commas(&arguments);
            if parts.len() < 3 { continue }
            let fieldname = parts[0].trim().trim_matches('"').trim_matches('\'');
            let property = parts[1].trim().trim_matches('"').trim_matches('\'');
            if fieldname.is_empty() || property != "in_list_view" { continue }
            let expression = frappe_form_js_expression(&parts[2], boot);
            if let Some(visible) = frappe_eval_js_subset(&expression, document, &locals) {
                overrides.entry(table).or_default().insert(fieldname.to_owned(), frappe_js_truthy(&visible));
            }
        }
    }
    if document["doctype"] == "Stock Entry" {
        let visible = super::boot::frappe_perpetual_inventory_enabled(boot, document).unwrap_or(true);
        for fieldname in ["cost_center", "expense_account"] {
            overrides.entry("items".to_owned()).or_default().insert(fieldname.to_owned(), visible);
        }
    }
    overrides
}

pub(crate) fn frappe_form_js_read_only_fields(meta: &serde_json::Value, boot: Option<&serde_json::Value>, document: &serde_json::Value) -> std::collections::HashSet<String> {
    let mut read_only = std::collections::HashSet::new();
    let locals = std::collections::HashMap::new();
    for key in ["__js", "__custom_js"] {
        let Some(js) = meta.get(key).and_then(|value| value.as_str()) else { continue };
        for (args, _) in frappe_js_call_arguments(js, "frm.toggle_enable") {
            let parts = frappe_js_split_top_level_commas(&args);
            if parts.len() < 2 { continue }
            let expression = frappe_form_js_expression(&parts[1], boot);
            let Some(enabled) = frappe_eval_js_subset(&expression, document, &locals) else { continue };
            if frappe_js_truthy(&enabled) { continue }
            let target = parts[0].trim();
            if target.starts_with('[') {
                if let Ok(field_re) = regex::Regex::new(r#"["']([^"']+)["']"#) {
                    for capture in field_re.captures_iter(target) {
                        read_only.insert(capture[1].to_owned());
                    }
                }
            } else {
                let fieldname = target.trim_matches('"').trim_matches('\'');
                if !fieldname.is_empty() {
                    read_only.insert(fieldname.to_owned());
                }
            }
        }
    }
    if !frappe_truthy(document.get("set_posting_time")) && meta["__js"].as_str()
        .is_some_and(|script| script.contains("setup_posting_date_time_check()"))
    {
        read_only.extend(["posting_date".to_owned(), "posting_time".to_owned()]);
    }
    read_only
}

pub(crate) fn frappe_form_js_disables_form(meta: &serde_json::Value, boot: Option<&serde_json::Value>, document: &serde_json::Value) -> bool {
    let locals = std::collections::HashMap::new();
    for key in ["__js", "__custom_js"] {
        let Some(js) = meta.get(key).and_then(|value| value.as_str()) else { continue };
        let pattern = regex::Regex::new(r"(?s)if\s*\((.*?)\)\s*\{\s*frm\.disable_form\(\)").expect("valid regex");
        for capture in pattern.captures_iter(js) {
            let Some(expression) = capture.get(1).map(|value| value.as_str()) else { continue };
            let expression = frappe_form_js_expression(expression, boot);
            if frappe_eval_js_subset(&expression, document, &locals).is_some_and(|value| frappe_js_truthy(&value)) {
                return true;
            }
        }
        if js.contains("frm.disable_form()") && !pattern.is_match(js) {
            // Unguarded disable_form calls are rare but declaratively meaningful in the bounded subset.
            return js.lines().any(|line| line.trim() == "frm.disable_form();" || line.trim() == "frm.disable_form()");
        }
    }
    false
}


pub(crate) fn frappe_html_description_height(raw: &str, width: f32) -> f32 {
    let mut height = 0.0f32;
    let mut previous_margin = 0.0f32;
    for (index, part) in frappe_html_description_parts(raw).iter().enumerate() {
        let (line_height, margin_after, average_char_width) = frappe_html_part_metrics(&part.kind);
        if index > 0 {
            height += previous_margin;
        }
        let chars_per_line = (width / average_char_width).max(12.0) as usize;
        height += frappe_text_line_count(&part.text, chars_per_line) * line_height;
        previous_margin = margin_after;
    }
    height
}

pub(crate) fn frappe_child_table_multiple_add(
    metadata: &serde_json::Value,
    table: &serde_json::Value,
) -> Option<(String, String)> {
    let meta = frappe_meta_docs(metadata).first()?;
    let key = table["fieldname"].as_str()?;
    let child = child_table_meta(metadata, table)?;
    let child_fields = frappe_fields(child);
    let valid = |field: &str, qty: &str| {
        child_fields.iter().any(|df| df["fieldname"] == field && df["fieldtype"] == "Link")
            && child_fields.iter().any(|df| df["fieldname"] == qty)
    };
    for script in [meta["__js"].as_str(), meta["__custom_js"].as_str()].into_iter().flatten() {
        for quote in ['"', '\''] {
            let call = format!("get_field({quote}{key}{quote}).grid.set_multiple_add");
            for (args, _) in frappe_js_call_arguments(script, &call) {
                let args = frappe_js_split_top_level_commas(&args);
                if let [field, qty, ..] = args.as_slice() {
                    let field = field.trim().trim_matches(['"', '\'']);
                    let qty = qty.trim().trim_matches(['"', '\'']);
                    if valid(field, qty) {
                        return Some((field.to_owned(), qty.to_owned()));
                    }
                }
            }
        }
    }
    // ERPNext's shared TransactionController installs the item selector.
    (key == "items" && uses_transaction_controller(meta) && valid("item_code", "qty"))
        .then(|| ("item_code".to_owned(), "qty".to_owned()))
}

fn child_grid_link_text(item: &serde_json::Value, fieldname: &str, target: &str, value: String) -> String {
    let title_key = match target {
        "Item" => "item_name",
        "Employee" => "employee_name",
        "Project" => "project_name",
        _ => return value,
    };
    let title = item[title_key].as_str().unwrap_or_default();
    if !value.is_empty() && !title.is_empty() && title != value && item[fieldname] == value.as_str() {
        return format!("{value}: {title}");
    }
    value
}

fn child_table_meta<'a>(
    metadata: &'a serde_json::Value,
    table: &serde_json::Value,
) -> Option<&'a serde_json::Value> {
    let child_doctype = table["options"].as_str()?;
    frappe_meta_docs(metadata).iter().find(|doc| doc["name"] == child_doctype)
}

pub(crate) fn append_frappe_child_table(
    table: &serde_json::Value,
    table_y: f32,
    child_x: f32,
    child_width: f32,
    metadata_payload: &serde_json::Value,
    document: &serde_json::Value,
    child_tables: &mut Vec<FrappeChildTable>,
    child_columns: &mut Vec<FrappeChildColumn>,
    child_cells: &mut Vec<FrappeChildCell>,
    child_rows: &mut Vec<FrappeChildRow>,
    grid_in_list_view: &std::collections::HashMap<String, std::collections::HashMap<String, bool>>,
    defaults: &crate::SysDefaults,
    currency: impl Fn(&serde_json::Value, &str) -> (String, String),
    form_read_only: bool,
) -> f32 {
    let table_fieldname = table
        .get("fieldname")
        .and_then(|value| value.as_str())
        .unwrap_or("items");
    let table_read_only = form_read_only || frappe_boolish(table.get("read_only"))
        || item_variant_attributes_locked(document, table_fieldname)
        || super::integration::journal_actions::reversal_field_locked(document, table_fieldname);
    let table_title = table.get("label").and_then(|value| value.as_str()).unwrap_or(table_fieldname);
    let child_title = table["label"].as_str().unwrap_or_default();
    let fixed_rows = super::integration::payment_reconciliation::fixed_table(document, table_fieldname);
    let allow_add = !fixed_rows && !table_read_only && !frappe_boolish(table.get("cannot_add_rows"))
        && !super::integration::stock_warehouses::restrict_row_add(document, table_fieldname);
    let selectable = !table_read_only;
    let allow_bulk_edit = frappe_boolish(table.get("allow_bulk_edit"));
    let mut row_count = 0usize;
    if let Some(child_meta) = child_table_meta(metadata_payload, table) {
        let journal_meta = (document["doctype"] == "Journal Entry" && table_fieldname == "accounts").then(|| {
            let mut child = child_meta.clone();
            super::integration::journal_entry::account_fields(document, table_fieldname, &mut child);
            child
        });
        let child_meta = journal_meta.as_ref().unwrap_or(child_meta);
        let in_list = frappe_fields(child_meta)
            .iter()
            .filter(|field| {
                if document["doctype"] == "Item" && table_fieldname == "attributes" && field["fieldname"] == "attribute_value" {
                    return item_variant_attributes_locked(document, table_fieldname);
                }
                !frappe_boolish(field.get("hidden"))
                    && field
                        .get("fieldname")
                        .and_then(|value| value.as_str())
                        .is_some_and(|fieldname| {
                            grid_in_list_view
                                .get(table_fieldname)
                                .and_then(|fields| fields.get(fieldname))
                                .copied()
                                .unwrap_or_else(|| frappe_boolish(field.get("in_list_view")))
                        })
            })
            .filter_map(|field| {
                let fieldname = field
                    .get("fieldname")
                    .and_then(|value| value.as_str())?
                    .to_owned();
                let label = field
                    .get("label")
                    .and_then(|value| value.as_str())
                    .unwrap_or(&fieldname)
                    .to_owned();
                let label = if document["doctype"] == "Material Request" && table_fieldname == "items" && fieldname == "warehouse" {
                    super::integration::material_request::warehouse_label(document).to_owned()
                } else {
                    label
                };
                let fieldtype = field
                    .get("fieldtype")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                let precision = field
                    .get("precision")
                    .and_then(|value| value.as_str().and_then(|text| text.parse::<usize>().ok()).or_else(|| value.as_u64().map(|n| n as usize)))
                    .map(|precision| precision.min(20));
                let bold = frappe_boolish(field.get("bold"));
                // oracle grid.js get_column_width precedence: df.width px >
                // LEGACY_COLSIZE_TO_PX[df.columns] > DEFAULT_COLUMN_WIDTHS[fieldtype] > 140,
                // clamped 60..600.
                let legacy_px = |columns: u64| match columns {
                    1 => 60.0,
                    2 => 100.0,
                    3 => 140.0,
                    4 => 200.0,
                    5 => 250.0,
                    6 => 300.0,
                    7 => 350.0,
                    8 => 400.0,
                    9 => 450.0,
                    10 => 500.0,
                    11 => 550.0,
                    12 => 600.0,
                    _ => 0.0,
                };
                let columns_value = field
                    .get("columns")
                    .and_then(|value| value.as_str().and_then(|text| text.parse::<u64>().ok()).or_else(|| value.as_u64()))
                    .unwrap_or(0);
                let type_default = match fieldtype {
                    "Text" | "Small Text" | "Long Text" => 200.0,
                    "Check" => 60.0,
                    "Int" | "Float" | "Currency" | "Percent" => 100.0,
                    _ => 0.0,
                };
                let width_meta = frappe_metadata_width(field);
                let column_width = if width_meta > 0.0 {
                    width_meta
                } else if columns_value > 0 {
                    legacy_px(columns_value)
                } else if type_default > 0.0 {
                    type_default
                } else {
                    140.0
                }
                .clamp(60.0, 600.0);
                Some((
                    fieldname,
                    label,
                    matches!(fieldtype, "Currency" | "Float" | "Int" | "Percent"),
                    fieldtype.to_owned(),
                    precision,
                    column_width,
                    frappe_boolish(field.get("reqd")),
                    !table_read_only && !frappe_boolish(field.get("read_only"))
                        && !matches!(fieldtype, "Read Only" | "HTML" | "Button" | "Check"),
                    field["options"].as_str().unwrap_or_default(),
                    bold,
                ))
            })
            .collect::<Vec<_>>();
        let selector_width = 31.0;
        let number_width = 40.0;
        let width_sum: f32 = in_list.iter().map(|entry| entry.5).sum();
        let available = (child_width - selector_width - number_width - 30.0).max(60.0);
        let extra = (available - width_sum).max(0.0) / in_list.len().max(1) as f32;
        let in_list: Vec<_> = in_list
            .into_iter()
            .map(|(fieldname, label, numeric, fieldtype, precision, width, reqd, editable, options, bold)| {
                (fieldname, label, numeric, fieldtype, precision, width + extra, reqd, editable, options, bold)
            })
            .collect();
        let grid_x = child_x + selector_width + number_width;
        child_columns.push(FrappeChildColumn {
            label: "No.".into(),
            x: child_x + selector_width,
            y: table_y,
            width: number_width,
            numeric: false,
            reqd: false,
        });
        let mut column_x = grid_x;
        let grid_end = child_x + child_width - 30.0;
        for (_, label, numeric, fieldtype, _, column_width, reqd, _, options, _) in &in_list {
            let label = if journal_meta.is_none() && fieldtype == "Currency" && !options.is_empty() {
                let (code, _) = currency(document, options);
                if code.is_empty() { label.clone() } else { format!("{label} ({code})") }
            } else {
                label.clone()
            };
            child_columns.push(FrappeChildColumn {
                label: label.into(),
                x: column_x,
                y: table_y,
                width: column_width.min((grid_end - column_x).max(0.0)),
                numeric: *numeric,
                reqd: *reqd,
            });
            column_x += *column_width;
        }
        if let Some(items) = document
            .get(table_fieldname)
            .and_then(|value| value.as_array())
        {
            for (row_index, item) in items.iter().enumerate() {
                row_count += 1;
                let y = table_y + 32.0 + row_index as f32 * 44.0;
                child_rows.push(FrappeChildRow {
                    table_key: table_fieldname.into(),
                    table_title: table_title.into(),
                    row_index: row_index as i32,
                    x: child_x,
                    y,
                    width: child_width,
                    reorderable: !table_read_only && items.len() > 1,
                    selectable,
                    selected: fixed_rows && selectable && frappe_truthy(item.get("__checked")),
                });
                child_cells.push(FrappeChildCell {
                    row_index: row_index as i32,
                    x: child_x + selector_width,
                    y,
                    width: number_width,
                    text: (row_index + 1).to_string().into(),
                    numeric: false,
                    ..Default::default()
                });
                let mut cell_x = grid_x;
                for (fieldname, label, numeric, fieldtype, precision, column_width, _, editable, options, bold) in &in_list {
                    // oracle grid rows render Check fields as checkbox glyphs,
                    // never the raw 0/1 value; unchecked cells are empty.
                    let cell_text = if fieldtype == "Check" {
                        let checked = item.get(fieldname).and_then(|value| value.as_i64()).unwrap_or(0) != 0
                            || item.get(fieldname).and_then(|value| value.as_bool()).unwrap_or(false);
                        if checked { "\u{2611}" } else { "\u{2610}" }.to_owned()
                    } else {
                        // Web shows 0 in the numeric cells of a freshly added row; saved rows
                        // with no value stay blank, as Frappe's formatters render null as "".
                        let zero = serde_json::json!(0);
                        let unsaved_row = frappe_boolish(item.get("__islocal"));
                        let value = item.get(fieldname).filter(|value| !value.is_null())
                            .or_else(|| (*numeric && unsaved_row).then_some(&zero));
                        let text = frappe_grid_cell_text(
                            value, fieldtype, *precision, options, defaults, || currency(item, options),
                        );
                        if fieldtype == "Link" {
                            child_grid_link_text(item, fieldname, options, text)
                        } else if matches!(fieldtype.as_str(), "Time" | "Date" | "Datetime") {
                            frappe_format_form_temporal_value(text, fieldtype, "HH:mm:ss")
                        } else {
                            text
                        }
                    };
                    child_cells.push(FrappeChildCell {
                        table_key: table_fieldname.into(),
                        field_key: fieldname.clone().into(),
                        label: label.clone().into(),
                        value: crate::frappe_write::state::json_value_to_display_string(item.get(fieldname)).into(),
                        editable: *editable && cell_x + 24.0 <= grid_end
                            && crate::frappe_write::child_table::tax_value_editable(item, fieldname) != Some(false)
                            && (document["doctype"] != "Stock Entry" || table_fieldname != "items" || fieldname != "basic_rate"
                                || document["purpose"] == "Material Receipt"
                                || frappe_truthy(item.get("set_basic_rate_manually"))),
                        link: fieldtype == "Link" && !options.is_empty(),
                        row_index: row_index as i32,
                        x: cell_x,
                        y,
                        width: column_width.min((grid_end - cell_x).max(0.0)),
                        text: cell_text.into(),
                        numeric: *numeric,
                        bold: !*numeric && (*bold || (fieldtype == "Link" && options == &"Item")),
                        indicator: super::grid_indicators::grid_indicator_color(document, table_fieldname, item, fieldname)
                            .unwrap_or_default().into(),
                    });
                    cell_x += *column_width;
                }
            }
        }
    }
    // oracle grid: empty tables still render a one-row-tall "No rows"
    // placeholder band inside the bordered container.
    let height = 33.0 + row_count.max(1) as f32 * 44.0;
    let description = table.get("description").and_then(|value| value.as_str()).unwrap_or_default();
    let desc_height = frappe_html_description_height(description, child_width);
    let show_add_multiple = allow_add && frappe_child_table_multiple_add(metadata_payload, table).is_some();
    let show_upload = !table_read_only && allow_bulk_edit;
    let show_download = table_read_only && allow_bulk_edit;
    child_tables.push(FrappeChildTable {
        key: table_fieldname.into(),
        label: table_title.into(),
        title: child_title.into(),
        description: frappe_html_description_text(description).into(),
        desc_height,
        show_add_row: allow_add,
        show_add_multiple,
        show_upload,
        show_download,
        selectable_count: if selectable { row_count as i32 } else { 0 },
        can_delete: !fixed_rows && selectable && !frappe_boolish(table.get("cannot_delete_rows")),
        x: child_x,
        y: table_y,
        width: child_width,
        height,
        empty: row_count == 0,
        selected_count: child_rows.iter().filter(|row| row.table_key == table_fieldname && row.selected).count() as i32,
    });
    table_y + height + if allow_add || show_upload || show_download { 49.0 } else { 12.0 }
}

fn frappe_grid_cell_text(
    value: Option<&serde_json::Value>,
    fieldtype: &str,
    precision: Option<usize>,
    options: &str,
    defaults: &crate::SysDefaults,
    currency: impl FnOnce() -> (String, String),
) -> String {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return String::new();
    };
    if !matches!(fieldtype, "Float" | "Int" | "Currency") {
        return frappe_scalar_text_with_type(Some(value), fieldtype, precision.unwrap_or(2), "");
    }
    let number = value.as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        .or_else(|| value.as_bool().map(|flag| if flag { 1.0 } else { 0.0 }))
        .filter(|number| number.is_finite())
        .unwrap_or(0.0);
    match fieldtype {
        "Int" => format!("{:.0}", if number.abs() < 1.0 { 0.0 } else { number.trunc() }),
        "Float" if options.trim().is_empty() => {
            let decimals = if value.as_str() != Some("") && number.fract() == 0.0 {
                0
            } else {
                precision.filter(|digits| *digits > 0).unwrap_or(defaults.float_precision)
            };
            crate::format::format_number(number, decimals, defaults)
        }
        _ => {
            let (code, symbol) = currency();
            let mut format = defaults.clone();
            if code != defaults.default_currency {
                format.currency_number_format.clear();
                format.currency_symbol_on_right = false;
            }
            // Display the recorded value at field precision. Cash denomination
            // rounding applies to payments, not grid rates and amounts.
            format.smallest_currency_fraction_value = None;
            format.default_currency = code;
            format.currency_symbol = symbol;
            format.currency_precision = precision.unwrap_or(defaults.currency_precision);
            crate::format::format_currency(number, None, &format)
        }
    }
}

pub(crate) type FrappeLayoutSectionModel = (
    Option<serde_json::Value>,
    Vec<Vec<serde_json::Value>>,
    Vec<serde_json::Value>,
);

pub(crate) fn frappe_build_tab_layouts(
    meta: &serde_json::Value,
    document: &serde_json::Value,
    tab_labels: &[String],
    form_read_only: bool,
    hide_empty_read_only_fields: bool,
    form_js_hidden_fields: &std::collections::HashSet<String>,
    form_js_read_only_fields: &std::collections::HashSet<String>,
) -> Vec<Vec<FrappeLayoutSectionModel>> {
    // Mirror Frappe's Layout pipeline declaratively: fields are first grouped into
    // Tab -> Section -> Column structures, and only then measured/rendered. The
    // number of columns is therefore metadata-driven per section rather than a
    // renderer-wide constant.
    let mut layout_sections: Vec<(Option<serde_json::Value>, Vec<Vec<serde_json::Value>>, Vec<serde_json::Value>)> = Vec::new();
    let mut tab_layouts: Vec<Vec<(Option<serde_json::Value>, Vec<Vec<serde_json::Value>>, Vec<serde_json::Value>)>> = vec![Vec::new(); tab_labels.len().max(1)];
    let mut current_tab_index = Some(0usize);
    let mut current_section: Option<serde_json::Value> = None;
    let mut current_columns: Vec<Vec<serde_json::Value>> = Vec::new();
    let mut current_table: Vec<serde_json::Value> = Vec::new();

    fn finish_frappe_layout_section(
        layout_sections: &mut Vec<(Option<serde_json::Value>, Vec<Vec<serde_json::Value>>, Vec<serde_json::Value>)>,
        current_section: &mut Option<serde_json::Value>,
        current_columns: &mut Vec<Vec<serde_json::Value>>,
        current_table: &mut Vec<serde_json::Value>,
    ) {
        let has_content = current_columns.iter().any(|column| !column.is_empty()) || !current_table.is_empty();
        if has_content {
            layout_sections.push((current_section.take(), std::mem::take(current_columns), std::mem::take(current_table)));
        } else {
            *current_section = None;
            current_columns.clear();
            current_table.clear();
        }
    }

    for field in frappe_fields(&meta) {
        let fieldtype = field
            .get("fieldtype")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if fieldtype == "Tab Break" {
            finish_frappe_layout_section(
                &mut layout_sections,
                &mut current_section,
                &mut current_columns,
                &mut current_table,
            );
            if let Some(index) = current_tab_index {
                tab_layouts[index].append(&mut layout_sections);
            }
            let label = field.get("label").and_then(|value| value.as_str()).unwrap_or("Details");
            current_tab_index = tab_labels.iter().position(|tab_label| tab_label == label);
            continue;
        }
        if current_tab_index.is_none() { continue; }
        if fieldtype == "Section Break" {
            finish_frappe_layout_section(
                &mut layout_sections,
                &mut current_section,
                &mut current_columns,
                &mut current_table,
            );
            current_section = Some(field.clone());
            continue;
        }
        if fieldtype == "Column Break" {
            current_columns.push(Vec::new());
            continue;
        }
        // Desk opens an implicit column only when a field precedes the first
        // explicit Column Break. Keep real columns even if their fields hide.
        if current_columns.is_empty() {
            current_columns.push(Vec::new());
        }
        // oracle architecture: Table renders as a child grid below the column
        // flow, but Table MultiSelect is a compact in-column token control
        // (multiselect.js) showing comma-joined link values.
        if fieldtype == "Table" {
            let empty_read_only_table = hide_empty_read_only_fields
                && frappe_field_is_read_only(field, fieldtype, document, form_read_only, form_js_read_only_fields)
                && field["fieldname"].as_str().is_some_and(|name| {
                    document[name].is_null() || document[name].as_array().is_some_and(Vec::is_empty)
                });
            let table_section_hidden = current_section
                .as_ref()
                .is_some_and(|section| frappe_boolish(section.get("hidden")) || !frappe_depends_visible(section, &document));
            if !empty_read_only_table && !table_section_hidden && !form_field_hidden(&field, document) && !frappe_field_js_hidden(&field, Some(&form_js_hidden_fields)) && frappe_depends_visible(&field, &document) {
                current_table.push(field.clone());
            }
            continue;
        }
        let section_hidden = current_section
            .as_ref()
            .is_some_and(|section| frappe_boolish(section.get("hidden")) || !frappe_depends_visible(section, &document));
        let autoname_target = meta
            .get("autoname")
            .and_then(|value| value.as_str())
            .and_then(|value| value.strip_prefix("field:"))
            .unwrap_or_default();
        let is_saved_autoname_target = !frappe_truthy(document.get("__islocal"))
            && !autoname_target.is_empty()
            && field.get("fieldname").and_then(|value| value.as_str()) == Some(autoname_target)
            && document
                .get(autoname_target)
                .is_some_and(|value| !frappe_scalar_text(Some(value), false).is_empty());
        let fieldname_for_cleanup = field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default();
        let hidden_by_frappe_cleanup = (fieldname_for_cleanup == "amended_from"
            && frappe_scalar_text(document.get("amended_from"), false).is_empty())
            || (fieldname_for_cleanup == "naming_series"
                && (meta["autoname"].as_str() == Some("naming_series:")
                    || meta["naming_rule"].as_str() == Some(r#"By "Naming Series" field"#))
                && !frappe_truthy(document.get("__islocal")));
        let field_read_only = frappe_field_is_read_only(field, fieldtype, &document, form_read_only, &form_js_read_only_fields);
        let empty_read_only_hidden = hide_empty_read_only_fields
            && field_read_only
            && !matches!(fieldtype, "HTML" | "Image" | "Button" | "Geolocation" | "Vue Component" | "Check")
            && field
                .get("fieldname")
                .and_then(|value| value.as_str())
                .is_some_and(|fieldname| frappe_scalar_text(document.get(fieldname), false).is_empty());
        if section_hidden
            || frappe_boolish(field.get("hidden"))
            || frappe_field_js_hidden(&field, Some(&form_js_hidden_fields))
            || is_saved_autoname_target
            || hidden_by_frappe_cleanup
            || empty_read_only_hidden
            || !frappe_depends_visible(&field, &document)
            || !frappe_field_supported(fieldtype)
            || (fieldtype == "HTML"
                && frappe_html_description_text(
                    field.get("options").and_then(|value| value.as_str()).unwrap_or_default(),
                )
                .trim()
                .is_empty())
            || (fieldtype == "Heading"
                && field
                    .get("options")
                    .and_then(|value| value.as_str())
                    .unwrap_or_else(|| field.get("label").and_then(|value| value.as_str()).unwrap_or_default())
                    .trim()
                    .is_empty())
        {
            continue;
        }
        if field.get("fieldname").and_then(|value| value.as_str()).is_none() {
            continue;
        }
        let column_index = current_columns.len() - 1;
        current_columns[column_index].push(field.clone());
    }
    finish_frappe_layout_section(
        &mut layout_sections,
        &mut current_section,
        &mut current_columns,
        &mut current_table,
    );
    if !layout_sections.is_empty() {
        if let Some(index) = current_tab_index {
        tab_layouts[index].append(&mut layout_sections);
    }
    }
    tab_layouts
}

fn form_document_matches(doc: &serde_json::Value, doctype: &str, name: &str) -> bool {
    doc.get("doctype").and_then(serde_json::Value::as_str) == Some(doctype)
        && if name.is_empty() {
            frappe_truthy(doc.get("__islocal"))
                || doc.get("name").and_then(serde_json::Value::as_str).unwrap_or_default().is_empty()
        } else {
            doc.get("name").and_then(serde_json::Value::as_str) == Some(name)
        }
}

pub(super) fn set_edited_field(
    doc: &mut serde_json::Value,
    key: &str,
    fieldtype: &str,
    text: &str,
) -> bool {
    let Some(fields) = doc.as_object_mut() else {
        return false;
    };
    let value = frappe_input_json_value(fieldtype, text);
    let changed = match fields.get(key) {
        None | Some(serde_json::Value::Null) => {
            !text.is_empty() && (fieldtype != "Check" || value.as_i64() != Some(0))
        }
        Some(previous) => {
            let same_number = (previous.is_f64() || value.is_f64())
                && previous.as_f64() == value.as_f64();
            let same_check = fieldtype == "Check"
                && previous.as_bool().map(i64::from) == value.as_i64();
            previous != &value && !same_number && !same_check
        }
    };
    if changed {
        fields.insert(key.to_owned(), value);
    }
    changed
}

pub(crate) fn edit_frappe_form_field(
    app: &AppWindow,
    state: &mut PilotState,
    key: &str,
    fieldtype: &str,
    text: &str,
) -> bool {
    let Some(doc) = state.frappe_current_document_payload.as_mut() else {
        show_frappe_form_error(app, "Edit", "Open the document before editing.");
        return false;
    };
    let previous_code = doc["item_code"].as_str().unwrap_or_default().to_owned();
    if !set_edited_field(doc, key, fieldtype, text) {
        return false;
    }
    match (doc["doctype"].as_str(), key) {
        (Some("Supplier"), "is_internal_supplier") if !frappe_boolish(doc.get(key)) => {
            doc["represents_company"] = serde_json::json!("");
            doc["companies"] = serde_json::json!([]);
        }
        (Some("Customer"), "loyalty_program") if frappe_truthy(doc.get(key)) => {
            doc["loyalty_program_tier"] = serde_json::Value::Null;
        }
        (Some("Item Attribute"), "numeric_values") if frappe_truthy(doc.get(key)) => {
            doc["item_attribute_values"] = serde_json::json!([]);
        }
        _ => {}
    }
    if doc["doctype"] == "Item" {
        let item_name = doc["item_name"].as_str().unwrap_or_default();
        match key {
            "item_code" if item_name.is_empty() || item_name == previous_code => {
                doc["item_name"] = doc["item_code"].clone();
            }
            "is_stock_item" if !frappe_truthy(doc.get("is_stock_item")) => clear_item_tracking(doc),
            "stock_uom" => {
                doc["uoms"] = serde_json::json!([]);
            }
            _ => {}
        }
    }
    doc["__unsaved"] = serde_json::json!(1);
    state.frappe_form_dirty = true;
    app.set_frappe_form_dirty(doc["doctype"] != super::integration::payment_reconciliation::DOCTYPE);
    if app.get_frappe_primary_action_text() == "Submit" {
        app.set_frappe_primary_action_text("Save".into());
    }
    true
}

pub(super) fn clear_item_tracking(doc: &mut serde_json::Value) {
    for field in ["has_serial_no", "has_batch_no", "create_new_batch"] {
        doc[field] = serde_json::json!(0);
    }
}

pub(crate) fn show_frappe_form_error(app: &AppWindow, action: &str, message: &str) {
    app.set_frappe_banner_text(format!("{action} failed: {message}").into());
}

pub(crate) fn clear_form_feedback(state: &mut PilotState) {
    state.desk_loads.form_feedback = None;
}

pub(super) fn set_form_feedback(app: &AppWindow, state: &mut PilotState, message: &str) {
    state.desk_loads.form_feedback = Some(message.to_owned());
    app.set_frappe_banner_text(message.into());
}

fn form_document_for_save(
    current: Option<&serde_json::Value>,
    dirty: bool,
    doctype: &str,
    name: &str,
    load: impl FnOnce() -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    match current {
        Some(doc) if form_document_matches(doc, doctype, name) => Ok(doc.clone()),
        _ if dirty || name.is_empty() => Err("Reload the document before saving.".to_owned()),
        _ => {
            let doc = load()?;
            if form_document_matches(&doc, doctype, name) {
                Ok(doc)
            } else {
                Err("The server returned a different document.".to_owned())
            }
        }
    }
}

pub(crate) fn save_frappe_form(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
) {
    if app.get_frappe_form_busy() || desk.write.state.confirm_dialog.open {
        return;
    }
    if active_frappe_doctype(state) == super::integration::payment_reconciliation::DOCTYPE {
        return;
    }
    if super::integration::payment_outstanding::save_pending_amount(app, state, desk) {
        return;
    }
    let doctype = active_frappe_doctype(state).to_owned();
    let name = state.frappe_current_document.clone();
    let action = app.get_frappe_primary_action_text();
    if let Some(message) = state.frappe_current_document_payload.as_ref()
        .filter(|doc| form_document_matches(doc, &doctype, &name))
        .and_then(super::integration::before_save_validation_error)
    {
        app.set_frappe_form_save_failed(true);
        app.set_frappe_message_title("Message".into());
        app.set_frappe_message_text(message.into());
        app.set_frappe_message_open(true);
        return;
    }
    let (action, confirmation) = match action.as_str() {
        "Submit" => {
            desk.write.request_confirm(ConfirmActionKind::Submit, &doctype, &name);
            crate::frappe_core::integration::sync_write_dialogs_to_ui(app, desk);
            return;
        }
        "Amend" => {
            crate::frappe_core::integration::desk_writes::amend_form(app, state, desk);
            return;
        }
        "Cancel" => {
            desk.write.request_confirm(ConfirmActionKind::Cancel, &doctype, &name);
            crate::frappe_core::integration::sync_write_dialogs_to_ui(app, desk);
            return;
        }
        _ => ("Save", "Saved"),
    };
    let dirty = state.frappe_form_dirty;
    if action == "Save" && !dirty && !name.is_empty() {
        set_form_feedback(app, state, "No changes in document");
        return;
    }
    if let Some(document) = state.frappe_current_document_payload.as_ref().filter(|doc| form_document_matches(doc, &doctype, &name)) {
        let missing = missing_mandatory_lines_for_open_form(state, &doctype, document);
        if !missing.is_empty() {
            show_missing_fields_dialog(app, &missing);
            return;
        }
    }
    let Some(client) = state.erp_client.clone() else {
        show_frappe_form_error(app, action, "ERP login failed.");
        show_alert("Sign in to save the document", "red");
        return;
    };
    let current = state.frappe_current_document_payload.clone();
    let new_document = name.is_empty();
    let save_defaults = state.sysdefaults.clone();
    let save_boot = state.frappe_boot.clone();
    let save_metadata = state.frappe_metadata.get(&doctype).cloned();
    crate::frappe_core::integration::spawn_form_write(
        app,
        desk,
        move || {
            let mut doc = form_document_for_save(current.as_ref(), dirty, &doctype, &name, || {
                khitmee_erp::views::retry_when_busy(|| client.get_document(&doctype, &name))
                    .map_err(|err| khitmee_erp::friendly_message(err.as_ref()))
            })?;
            if doctype == "Exchange Rate Revaluation" {
                let settings = super::transaction_totals::TransactionSettings {
                    defaults: &save_defaults,
                    boot: save_boot.as_ref(),
                    metadata: save_metadata.as_ref(),
                };
                super::integration::exchange_rate_revaluation::apply_server_totals(&mut doc, &settings)?;
            }
            if dirty {
                if let Some(fields) = doc.as_object_mut() {
                    fields.insert("__unsaved".to_owned(), serde_json::json!(1));
                }
            }
            let (saved, feedback) = khitmee_erp::views::retry_when_busy(|| {
                if doctype == "Stock Entry" && frappe_truthy(doc.get("apply_putaway_rule")) {
                    if new_document {
                        doc["docstatus"] = serde_json::json!(0);
                        doc["__islocal"] = serde_json::json!(1);
                    }
                    client.savedocs_with_feedback(&doc, action)
                } else if new_document {
                    client.save_new_doc(&doc).map(|doc| (doc, serde_json::Value::Null))
                } else {
                    client.savedocs(&doc, action).map(|doc| (doc, serde_json::Value::Null))
                }
            }).map_err(|err| khitmee_erp::friendly_message(err.as_ref()))?;
            let saved_name = saved.get("name").and_then(serde_json::Value::as_str)
                .filter(|name| !name.is_empty()).unwrap_or(&name).to_owned();
            Ok(((doctype.clone(), saved_name.clone()), (doctype, saved_name, saved, feedback)))
        },
        move |app, state, desk, result| match result {
            Ok((doctype, name, saved, feedback)) => {
                if name.is_empty() {
                    app.set_frappe_form_save_failed(true);
                    let message = "The server did not return the saved document.";
                    set_form_feedback(app, state, &format!("{action} failed: {message}"));
                    show_alert(message, "red");
                    return;
                }
                state.frappe_form_dirty = false;
                state.frappe_current_document_payload = None;
                app.set_frappe_form_dirty(false);
                app.set_frappe_form_save_failed(false);
                if new_document {
                    navigate_route(app, state, desk, Route::Form {
                        doctype: doctype.clone(),
                        name: name.clone(),
                    });
                }
                let saved = form_document_matches(&saved, &doctype, &name).then_some(saved);
                refresh_frappe_form_with_document(app, state, &name, saved);
                app.invoke_focus_desk_shortcuts();
                set_form_feedback(app, state, confirmation);
                show_alert(confirmation, "green");
                super::integration::stock_warehouses::show_putaway_feedback(app, &feedback);
            }
            Err(message) => {
                app.set_frappe_form_save_failed(true);
                set_form_feedback(app, state, &format!("{action} failed: {message}"));
                show_alert(message, "red");
            }
        },
    );
}

pub(crate) fn frappe_form_tags(doc: Option<&serde_json::Value>) -> Vec<SharedString> {
    doc.and_then(|doc| doc.get("_user_tags"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .split(',')
        .filter(|tag| !tag.is_empty())
        .map(SharedString::from)
        .collect()
}

pub(crate) fn change_frappe_form_tag(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    tag: &str,
    add: bool,
) -> bool {
    let action = if add { "Add tag" } else { "Remove tag" };
    let tag = tag.trim();
    if tag.is_empty() || tag.contains(',') {
        show_frappe_form_error(app, action, "Enter a single tag.");
        return false;
    }
    let doctype = active_frappe_doctype(state).to_owned();
    let name = state.frappe_current_document.clone();
    if name.is_empty() || !state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| form_document_matches(doc, &doctype, &name))
    {
        show_frappe_form_error(app, action, "Open a saved document first.");
        return false;
    }
    let Some(client) = state.erp_client.clone() else {
        show_frappe_form_error(app, action, "ERP login failed.");
        return false;
    };
    let tag = tag.to_owned();
    let request_tag = tag.clone();
    crate::frappe_core::integration::spawn_form_write(
        app,
        desk,
        move || khitmee_erp::views::retry_when_busy(|| {
            if add {
                client.add_tag(&doctype, &name, &request_tag)
            } else {
                client.remove_tag(&doctype, &name, &request_tag)
            }
        }).map(|_| ((doctype, name), ()))
            .map_err(|err| khitmee_erp::friendly_message(err.as_ref())),
        move |app, state, _, result| {
            if let Err(message) = result {
                show_frappe_form_error(app, action, &message);
                return;
            }
            let mut tags = frappe_form_tags(state.frappe_current_document_payload.as_ref());
            if add {
                if !tags.iter().any(|existing| existing.as_str() == tag) {
                    tags.push(tag.into());
                }
            } else {
                tags.retain(|existing| existing.as_str() != tag);
            }
            let stored = tags.iter().map(|value| value.as_str()).collect::<Vec<_>>().join(",");
            if let Some(doc) = state.frappe_current_document_payload.as_mut().and_then(serde_json::Value::as_object_mut) {
                doc.insert("_user_tags".into(), stored.into());
            }
            app.set_frappe_form_tags(slint_model(tags));
            set_form_feedback(app, state, if add { "Tag added" } else { "Tag removed" });
        },
    )
}

pub(crate) fn delete_frappe_form_comment(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    comment_name: &str,
) {
    let action = "Delete comment";
    let doctype = active_frappe_doctype(state).to_owned();
    let name = state.frappe_current_document.clone();
    let Some(client) = state.erp_client.clone() else {
        show_frappe_form_error(app, action, "ERP login failed.");
        return;
    };
    if name.is_empty() {
        show_frappe_form_error(app, action, "Open a saved document first.");
        return;
    }
    let comment_name = comment_name.to_owned();
    crate::frappe_core::integration::spawn_form_write(
        app,
        desk,
        move || {
            let comment = khitmee_erp::views::retry_when_busy(|| {
                client.get_document("Comment", &comment_name)
            }).map_err(|err| khitmee_erp::friendly_message(err.as_ref()))?;
            if comment.get("reference_doctype").and_then(serde_json::Value::as_str) != Some(doctype.as_str())
                || comment.get("reference_name").and_then(serde_json::Value::as_str) != Some(name.as_str())
            {
                return Err("The comment belongs to a different document.".to_owned());
            }
            khitmee_erp::views::retry_when_busy(|| client.delete_comment(&comment_name))
                .map_err(|err| khitmee_erp::friendly_message(err.as_ref()))?;
            Ok(((doctype, name), ()))
        },
        |app, state, _, result| match result {
            Ok(()) => {
                let name = state.frappe_current_document.clone();
                refresh_frappe_form(app, state, &name);
                set_form_feedback(app, state, "Comment deleted");
            }
            Err(message) => show_frappe_form_error(app, action, &message),
        },
    );
}

const CURRENCY_SECTION_DEPENDENCY: &str = "eval:doc.currency && doc.currency != erpnext.get_currency(doc.company)";

#[derive(Clone, Default, PartialEq)]
pub(super) struct FormExtras {
    hide_empty_read_only_fields: bool,
    company_currency: Option<(String, String)>,
    connection_counts: HashMap<(String, String), i64>,
    pub(super) connection_activity: Option<serde_json::Value>,
    link_titles: HashMap<String, (String, String)>,
    timeline: Vec<(String, String)>,
    avatar_bytes: Vec<u8>,
    pub(super) party_overview_request: Option<u64>,
    pub(super) customer_companies: Option<serde_json::Value>,
    pub(super) party_overview: Option<super::integration::party_overview::Overview>,
    pub(super) item_prices: Option<serde_json::Value>,
    pub(super) item_price_filters: Option<(String, serde_json::Value)>,
    pub(super) item_stock_rows: Vec<serde_json::Value>,
    pub(super) item_stock_loaded: bool,
    pub(super) item_stock_more: bool,
    frequently_ordered_items: Option<serde_json::Value>,
    pub(super) party_specific_items: Option<serde_json::Value>,
    pub(super) party_rule_list: super::integration::party_items::RuleList,
    pub(super) item_asset_naming_series: Option<String>,
    pub(super) variant_settings_item_meta: Option<serde_json::Value>,
    pub(super) received_sales_order_items: Option<serde_json::Value>,
    pub(super) revaluation_action: Option<super::integration::exchange_rate_revaluation::JournalAction>,
    pub(super) stock_entry_transfer_qty_editable: bool,
    can_unreconcile: bool,
    pub(super) dimensions: Option<super::integration::accounting_dimensions::Dimensions>,
    /// `__onload` from Desk's form-load endpoint (addr_list, contact_list); the REST
    /// document read used for the form does not carry it.
    pub(super) onload: Option<serde_json::Value>,
}

struct LoadedForm {
    name: String,
    metadata: serde_json::Value,
    document: serde_json::Value,
    boot: Option<serde_json::Value>,
    stale_metadata: bool,
    round_row_wise_tax: Option<bool>,
    journal_refresh: (bool, Option<String>),
    price_list_defaulted: bool,
    extras: FormExtras,
}

pub(super) fn fetch_round_row_wise_tax(client: &ErpClient) -> Option<bool> {
    let settings = client.post_method(
        "erpnext.controllers.taxes_and_totals.get_rounding_tax_settings",
        &serde_json::json!({}),
    ).ok()?;
    (!settings.is_null()).then(|| frappe_boolish(Some(&settings)))
}

pub(super) fn form_is_fresh(state: &PilotState, doctype: &str, name: &str) -> bool {
    !name.is_empty()
        && state.frappe_current_document_payload.as_ref().is_some_and(|doc| form_document_matches(doc, doctype, name))
        && state.desk_loads.form_loaded.as_ref().is_some_and(|(dt, doc, loaded)| {
            dt == doctype && doc == name && loaded.elapsed() < std::time::Duration::from_secs(10)
        })
}

pub(crate) fn refresh_frappe_form(app: &AppWindow, state: &mut PilotState, document_name: &str) {
    refresh_frappe_form_with_document(app, state, document_name, None);
}

struct FormLoadRequest {
    target: String,
    name: String,
    pending: Option<serde_json::Value>,
    loaded: Option<serde_json::Value>,
    metadata: Option<serde_json::Value>,
    boot: Option<serde_json::Value>,
    dimensions: Option<super::integration::accounting_dimensions::Dimensions>,
    dirty: bool,
    refresh_journal: bool,
    hide_empty: Option<bool>,
    defaults: khitmee_erp::sysdefaults::SysDefaults,
}

fn load_form(client: &ErpClient, request: FormLoadRequest) -> Result<Option<LoadedForm>, String> {
    use super::integration::{exchange_rate_revaluation, journal_entry, material_request, payment_reconciliation};
    let FormLoadRequest { target, name, pending, loaded, metadata, boot, dimensions, dirty, refresh_journal, hide_empty, defaults } = request;
    let name = if name.is_empty() && pending.is_none() {
        let Some(name) = super::integration::form_document_fallback(client, &target) else {
            return Ok(None);
        };
        name
    } else {
        name
    };
    let fetch_document = loaded.is_none() && !name.is_empty() && !(dirty && pending.is_some());
    let (target_ref, name_ref) = (target.as_str(), name.as_str());
    std::thread::scope(|scope| {
        let boot_request = scope.spawn(move || super::boot::route_boot(client, boot));
        let dimensions_request = scope.spawn(move || dimensions.or_else(|| {
            super::integration::accounting_dimensions::load(client, target_ref)
        }));
        let document_request = fetch_document.then(|| scope.spawn(move || khitmee_erp::views::retry_when_busy(|| {
            if target_ref == payment_reconciliation::DOCTYPE {
                client.load_single_doc(target_ref).map(|bundle| bundle.doc)
            } else if matches!(target_ref, "Sales Order" | "Item Variant Settings") {
                client.load_doc_with_info(target_ref, name_ref).map(|bundle| bundle.doc)
            } else {
                client.get_document(target_ref, name_ref)
            }
        })));
        let metadata_result = if name.is_empty() && metadata.is_none() {
            khitmee_erp::views::retry_when_busy(|| client.post_method(
                "frappe.desk.form.load.getdoctype",
                &serde_json::json!({"doctype": target, "with_parent": 1}),
            )).map(|metadata| (metadata, false))
                .or_else(|_| super::route_cache::load_metadata(client, &target, None))
        } else {
            super::route_cache::load_metadata(client, &target, metadata)
        };
        let (metadata, stale_metadata) = metadata_result
            .map_err(|error| format!("Could not load {target} metadata: {error}"))?;
        let meta = frappe_root_meta(&metadata, &target)
            .ok_or_else(|| format!("Could not load {target} metadata."))?;
        let boot = boot_request.join().expect("Desk boot request");
        let round_row_wise_tax_request = {
            let needed = uses_transaction_controller(&meta)
                && boot.as_ref().and_then(|boot| boot["sysdefaults"].get("round_row_wise_tax")).is_none();
            scope.spawn(move || if needed { fetch_round_row_wise_tax(client) } else { None })
        };
        let mut document = if let Some(document) = loaded {
            document
        } else if name.is_empty() {
            match pending {
                Some(doc) if doc.get("name").and_then(serde_json::Value::as_str).is_some_and(|name| !name.is_empty()) => doc,
                seed => {
                    let transaction = super::transaction_defaults::supported(&target);
                    let overrides = if transaction { None } else { seed.as_ref() };
                    let mut doc = khitmee_erp::write_path::build_new_doc(&target, &meta, overrides);
                    if target == "Journal Entry" && doc["naming_series"].is_null() {
                        if let Some(series) = frappe_fields(&meta).iter().find(|field| {
                            field["fieldname"] == "naming_series" && field["fieldtype"] == "Select"
                                && !frappe_boolish(field.get("no_default"))
                        }).and_then(|field| field["options"].as_str())
                            .filter(|options| !matches!(*options, "" | "[Select]" | "Loading..."))
                        {
                            doc["naming_series"] = series.split('\n').next().unwrap_or_default().into();
                        }
                    }
                    if matches!(target.as_str(), "Customer" | "Supplier") {
                        doc["represents_company"] = "".into();
                    }
                    if transaction {
                        super::transaction_defaults::initialize(
                            client, &meta, boot.as_ref().unwrap_or(&serde_json::Value::Null),
                            seed.as_ref(), &mut doc,
                        )?;
                    }
                    for table in frappe_fields(&meta).iter().filter(|field| {
                        field["fieldtype"] == "Table" && frappe_boolish(field.get("reqd"))
                    }) {
                        let key = table["fieldname"].as_str().unwrap_or_default();
                        if !key.is_empty() && crate::frappe_write::child_row_count(&doc, key) == 0 {
                            if let Some(child) = child_table_meta(&metadata, table) {
                                crate::frappe_write::add_child_row(
                                    &mut doc, key, table["options"].as_str().unwrap_or_default(), Some(child),
                                );
                            }
                        }
                    }
                    if target == "Stock Entry" && super::integration::stock_entry::legacy_tracking_preferred(boot.as_ref()) {
                        for row in doc["items"].as_array_mut().into_iter().flatten() {
                            super::integration::stock_entry::inherit_tracking_preference(row, true);
                        }
                    }
                    doc
                }
            }
        } else if dirty && pending.is_some() {
            pending.unwrap_or_default()
        } else {
            let mut document = document_request.expect("saved document request").join().expect("Desk document request")
                .or_else(|error| pending.ok_or(error))
                .map_err(|error| khitmee_erp::friendly_message(error.as_ref()))?;
            if !form_document_matches(&document, &target, &name) {
                return Err("Desk returned a different document.".into());
            }
            if target == payment_reconciliation::DOCTYPE {
                payment_reconciliation::onload(&mut document, boot.as_ref());
            }
            if uses_transaction_controller(&meta) && document.get("__last_sync_on").is_none() {
                document["__last_sync_on"] = serde_json::json!(
                    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                );
            }
            document
        };
        let price_list_defaulted = material_request::apply_default_buying_price_list(client, boot.as_ref(), &mut document);
        let journal_refresh = if refresh_journal {
            journal_entry::refresh_draft(client, &mut document, &super::transaction_totals::TransactionSettings {
                defaults: &defaults, boot: boot.as_ref(), metadata: Some(&metadata),
            })
        } else { (false, None) };
        let needs_company_currency = uses_transaction_controller(&meta) || frappe_fields(&meta).iter().any(|field| {
            field["collapsible_depends_on"].as_str().map(str::trim)
                == Some(CURRENCY_SECTION_DEPENDENCY)
        });
        let (company_currency, revaluation_action) = std::thread::scope(|inner| {
            let revaluation = inner.spawn(|| exchange_rate_revaluation::action_on_refresh(client, &document));
            let company_currency = if needs_company_currency {
                document["company"].as_str().filter(|company| !company.is_empty()).and_then(|company| {
                    super::boot::frappe_company_currency(boot.as_ref(), &document).map(str::to_owned)
                        .or_else(|| client.company_currency(company))
                        .map(|currency| (company.to_owned(), currency))
                })
            } else {
                None
            };
            (company_currency, revaluation.join().expect("Desk revaluation status request"))
        });
        let extras = FormExtras {
            dimensions: dimensions_request.join().expect("Desk accounting dimensions request"),
            hide_empty_read_only_fields: hide_empty.unwrap_or(true),
            company_currency,
            revaluation_action,
            timeline: load_timeline(None, &target, &document, frappe_boot_tz_offset(boot.as_ref()), boot.as_ref()),
            ..FormExtras::default()
        };
        let round_row_wise_tax = round_row_wise_tax_request.join().expect("Desk rounding settings request");
        Ok(Some(LoadedForm { name: name.clone(), metadata, document, boot, stale_metadata, round_row_wise_tax, journal_refresh, price_list_defaulted, extras }))
    })
}

pub(crate) fn refresh_frappe_form_with_document(
    app: &AppWindow,
    state: &mut PilotState,
    document_name: &str,
    loaded: Option<serde_json::Value>,
) {
    let doctype = active_frappe_doctype(state).to_owned();
    let name = document_name.to_owned();
    let matching = state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| form_document_matches(doc, &doctype, &name));
    if !matching {
        show_form_pick_document_empty_state(app, state, &doctype);
        app.set_frappe_document_title(if name.is_empty() { doctype.as_str().into() } else { name.as_str().into() });
        app.set_frappe_banner_text("Loading document…".into());
    }
    let generation = &state.desk_loads.form;
    let Some(client) = state.erp_client.clone() else {
        generation.bump();
        show_frappe_form_error(app, "Open document", "ERP login failed.");
        return;
    };
    let pending = state.frappe_current_document_payload.clone().filter(|_| matching);
    let refresh_journal = doctype == "Journal Entry" && (!matching || !state.frappe_form_dirty);
    let draft_before_load = (loaded.is_some() || refresh_journal).then(|| state.frappe_current_document_payload.clone());
    let dimensions = state.desk_loads.form_extras.as_ref().filter(|_| matching)
        .and_then(|extras| extras.dimensions.clone());
    let hide_empty = state.desk_loads.hide_empty_read_only_fields;
    let dirty = state.frappe_form_dirty;
    let metadata = state.frappe_metadata.get(&doctype).cloned();
    let boot = state.frappe_boot.clone();
    let defaults = state.sysdefaults.clone();
    let known_sprites = state.frappe_icon_sprites.keys().cloned().collect::<Vec<_>>();
    let known_currencies = state.frappe_currency_symbols.keys().cloned().collect::<Vec<_>>();
    let target = doctype.clone();
    let write_revision = state.desk_loads.write_revision;
    use super::integration::payment_reconciliation;
    super::integration::spawn_desk_load(
        app,
        generation,
        move || load_form(&client, FormLoadRequest {
            target, name, pending, loaded, metadata, boot, dimensions, dirty, refresh_journal, hide_empty, defaults,
        }),
        move |app, state, desk, result| match result {
            Ok(Some(loaded)) => {
                let LoadedForm { name, metadata, mut document, boot, stale_metadata, round_row_wise_tax, journal_refresh, price_list_defaulted, mut extras } = loaded;
                // An explicit preview already includes the edits that requested it.
                // Only keep the dirty payload if it changed during that load.
                if state.frappe_form_dirty && draft_before_load.as_ref()
                    .is_none_or(|draft| draft != &state.frappe_current_document_payload)
                {
                    if let Some(edited) = state.frappe_current_document_payload.as_ref().filter(|doc| {
                        form_document_matches(doc, &doctype, &name)
                            && (!name.is_empty() || doc.get("__islocal").is_some())
                    }) {
                        document = edited.clone();
                    }
                } else if journal_refresh.0 {
                    state.frappe_form_dirty = true;
                }
                if let Some(dimensions) = extras.dimensions.as_mut() {
                    dimensions.update(&mut document, &metadata);
                }
                if stale_metadata {
                    super::route_cache::revalidate_metadata(app, state, doctype.clone(), metadata.clone());
                }
                state.frappe_metadata.insert(doctype.clone(), metadata);
                if state.frappe_boot.is_none() {
                    state.frappe_boot = boot;
                }
                if let (Some(boot), Some(round_row_wise_tax)) = (state.frappe_boot.as_mut(), round_row_wise_tax) {
                    boot["sysdefaults"]["round_row_wise_tax"] = serde_json::json!(round_row_wise_tax);
                }
                if matches!(desk.router.current(), Route::Form { name: current, .. } if current.is_empty()) && !name.is_empty() {
                    desk.router.replace_current(Route::Form { doctype: doctype.clone(), name: name.clone() });
                    apply_router_route(app, desk.router.current(), desk.router.can_go_back(), desk.router.can_go_forward());
                }
                desk.active_document = name.clone();
                if dirty && matching {
                    extras.item_prices = state.desk_loads.form_extras.as_ref().and_then(|current| current.item_prices.clone());
                    if let Some(current) = state.desk_loads.form_extras.as_ref() {
                        extras.item_stock_loaded = current.item_stock_loaded;
                        extras.item_stock_rows.clone_from(&current.item_stock_rows);
                        extras.item_stock_more = current.item_stock_more;
                    }
                    if doctype == "Item" {
                        extras.onload = state.desk_loads.form_extras.as_ref().and_then(|current| current.onload.clone());
                    }
                }
                state.desk_loads.form_loaded = (state.desk_loads.write_revision == write_revision)
                    .then(|| (doctype.clone(), name.clone(), std::time::Instant::now()));
                state.frappe_current_document = name;
                if price_list_defaulted {
                    state.frappe_form_dirty = true;
                }
                state.frappe_current_document_payload = Some(document.clone());
                extras.party_overview = state.desk_loads.form_extras.as_ref().filter(|_| matching)
                    .and_then(|current| current.party_overview.clone());
                state.desk_loads.form_extras = Some(extras.clone());
                state.desk_loads.form_enriched = false;
                repaint_frappe_form(app, state);
                if let Some(error) = journal_refresh.1 {
                    show_alert(error, "red");
                }
                crate::runtime::perf_trace::data_applied(app.window());
                if doctype == payment_reconciliation::DOCTYPE {
                    payment_reconciliation::refresh(app, state);
                    return;
                }
                load_deferred_form_data(app, state, doctype, document, extras, known_sprites, known_currencies);
                show_party_overview(app, state);
                if let Some(tab) = app.get_frappe_form_tabs().row_data(state.frappe_active_tab) {
                    load_item_stock_panel(app, state, desk, &tab.label);
                    load_item_price_panel(app, state, desk, &tab.label);
                }
            }
            Ok(None) => show_form_pick_document_empty_state(app, state, &doctype),
            Err(message) => show_frappe_form_error(app, "Open document", &message),
        },
    );
}

pub(super) fn complete_cached_form(app: &AppWindow, state: &mut PilotState, doctype: &str, name: &str) {
    // A route change can drop a previous enrichment completion. Keep the
    // document on screen and resume just the ancillary reads in that case.
    if state.desk_loads.form_rendered_tab != Some(state.frappe_active_tab)
        || app.get_frappe_document_name().as_str() != name
    {
        repaint_frappe_form(app, state);
    }
    crate::runtime::perf_trace::data_applied(app.window());
    if !state.desk_loads.form_enriched {
        if let (Some(document), Some(extras)) = (state.frappe_current_document_payload.clone(), state.desk_loads.form_extras.clone()) {
            load_deferred_form_data(
                app, state, doctype.to_owned(), document, extras,
                state.frappe_icon_sprites.keys().cloned().collect(),
                state.frappe_currency_symbols.keys().cloned().collect(),
            );
        }
    }
    show_party_overview(app, state);
}

pub(crate) fn show_party_overview(app: &AppWindow, state: &mut PilotState) {
    super::integration::party_overview::show(app, state);
}

fn load_deferred_form_data(
    app: &AppWindow,
    state: &PilotState,
    doctype: String,
    document: serde_json::Value,
    extras: FormExtras,
    known_sprites: Vec<String>,
    known_currencies: Vec<String>,
) {
    let Some(client) = state.erp_client.clone() else { return };
    let Some(metadata) = state.frappe_metadata.get(&doctype).cloned() else { return };
    let Some(meta) = frappe_root_meta(&metadata, &doctype) else { return };
    let boot = state.frappe_boot.clone();
    let hide_empty = state.desk_loads.hide_empty_read_only_fields;
    let settings_item_meta = (doctype == "Item Variant Settings").then(||
        state.frappe_metadata.get("Item").and_then(|payload| frappe_root_meta(payload, "Item"))
    ).flatten();
    super::integration::spawn_desk_background(app, &state.desk_loads.form, move || {
        let mut extras = extras;
        if doctype == "Item Variant Settings" {
            extras.variant_settings_item_meta = settings_item_meta.or_else(|| {
                frappe_root_meta(&client.doctype_metadata("Item").ok()?, "Item")
            });
        }
        let hide_empty = hide_empty.or_else(|| {
            let settings = client.get_document("System Settings", "System Settings").ok()?;
            settings.get("hide_empty_read_only_fields").map(|value| frappe_boolish(Some(value)))
        }).unwrap_or(true);
        extras.hide_empty_read_only_fields = hide_empty;
        extras.timeline = load_timeline(Some(&client), &doctype, &document, frappe_boot_tz_offset(boot.as_ref()), boot.as_ref());
        let sprites = super::boot::load_route_sprites(&client, boot.as_ref(), &meta, &doctype, &known_sprites);
        let (extras, currencies) = load_form_extras(&client, &doctype, &metadata, &meta, &document, boot.as_ref(), &known_currencies, extras);
        (extras, sprites, currencies)
    }, |app, state, _, (mut extras, sprites, currencies)| {
        if let Some(current) = &state.desk_loads.form_extras {
            extras.item_asset_naming_series = current.item_asset_naming_series.clone()
                .or(extras.item_asset_naming_series);
        }
        state.desk_loads.form_enriched = true;
        state.desk_loads.hide_empty_read_only_fields = Some(extras.hide_empty_read_only_fields);
        if let Some(current) = state.desk_loads.form_extras.as_ref() {
            extras.item_prices = current.item_prices.clone();
            extras.party_overview_request = current.party_overview_request;
            extras.customer_companies.clone_from(&current.customer_companies);
            extras.party_overview.clone_from(&current.party_overview);
            extras.frequently_ordered_items.clone_from(&current.frequently_ordered_items);
            extras.party_specific_items.clone_from(&current.party_specific_items);
            extras.party_rule_list.clone_from(&current.party_rule_list);
            if current.item_stock_loaded {
                extras.item_stock_loaded = true;
                extras.item_stock_rows.clone_from(&current.item_stock_rows);
                extras.item_stock_more = current.item_stock_more;
            }
        }
        if state.desk_loads.form_extras.as_ref() != Some(&extras) || !sprites.is_empty() || !currencies.is_empty() {
            state.frappe_icon_cache.clear();
            state.frappe_icon_sprites.extend(sprites);
            state.frappe_currency_symbols.extend(currencies);
            state.desk_loads.form_extras = Some(extras);
            render_frappe_form(app, state, true);
        }
    });
}

fn form_image_field(meta: &serde_json::Value) -> Option<&str> {
    meta["image_field"].as_str().filter(|value| !value.trim().is_empty())
        .or_else(|| frappe_fields(meta).iter()
            .find(|field| field["fieldtype"] == "Attach Image")
            .and_then(|field| field["fieldname"].as_str()))
}

fn build_form_panels(
    fields: &[&str],
    doctype: &str,
    doc: &serde_json::Value,
    meta: &serde_json::Value,
    extras: &FormExtras,
    boot: Option<&serde_json::Value>,
    can_write: bool,
    mut y: f32,
) -> (Vec<FrappeFormPanel>, f32) {
    if frappe_truthy(doc.get("__islocal")) {
        return (Vec::new(), y);
    }
    let action = |label: &str, target: &str, field: &str, name: &str| FrappeFormPanelAction {
        label: label.into(), target: target.into(), field: field.into(), document: name.into(),
        menu: Default::default(),
    };
    let mut panels = Vec::new();
    let mut push = |kind: &str, title: &str, description: &str, actions, panel_y: f32, height: f32| {
        panels.push(FrappeFormPanel {
            kind: kind.into(), title: title.into(), description: description.into(),
            actions: slint_model(actions), y: panel_y, height, ..Default::default()
        });
    };
    let mut overview_details = None;
    if fields.contains(&"overview_html") && matches!(doctype, "Customer" | "Supplier") {
        let empty = if doctype == "Customer" {
            "Quotations, orders, invoices and payments for this customer will show up here."
        } else {
            "Quotations, orders, bills and payments for this supplier will show up here."
        };
        if let Some(overview) = &extras.party_overview {
            let name = doc["name"].as_str().unwrap_or_default();
            let details = overview.project(doctype, name, extras.customer_companies.as_ref(), boot, can_write);
            let chart_height: f32 = details.charts.iter().map(|chart| {
                chart.body_height + 38.0 + if chart.subtitle.is_empty() { 0.0 } else { 22.0 }
                    + if chart.note.is_empty() { 0.0 } else { 26.0 }
            }).sum();
            let height = 282.0 + if details.position.row_count() > 0 { 80.0 } else { 0.0 }
                + if details.pipeline_note.is_empty() { 0.0 } else { 26.0 }
                + chart_height + 34.0 * details.recent.row_count() as f32;
            push("party-overview", "Overview", "", Vec::new(), y, height);
            overview_details = Some(details);
            y += height;
        } else if extras.customer_companies.as_ref().and_then(serde_json::Value::as_array).is_some_and(Vec::is_empty) {
            let actions = super::integration::party_overview::empty_actions(doctype, boot)
                .map(|target| action(&format!("New {target}"), target, "party_overview_create", "")).collect();
            push("overview", "No activity yet", empty, actions, y, 194.0);
            y += 194.0;
        } else {
            let title = if extras.customer_companies.is_none() { "Loading overview…" } else { "Could not load overview" };
            push("overview", title, "", Vec::new(), y, 160.0);
            y += 160.0;
        }
    }
    let mut address_height = 0.0f32;
    for (field, list, kind, target, empty) in [
        ("address_html", "addr_list", "address", "Address", "No addresses added yet"),
        ("contact_html", "contact_list", "contact", "Contact", "No contacts added yet"),
    ] {
        if fields.contains(&field) {
            let rows = doc["__onload"][list].as_array()
                .or_else(|| extras.onload.as_ref().and_then(|onload| onload[list].as_array()))
                .map(Vec::as_slice).unwrap_or_default();
            let primary = super::integration::party_cards::primary_name(doc, rows, meta, target);
            let mut names = rows.iter().filter_map(|row| row["name"].as_str()).collect::<Vec<_>>();
            names.sort_by_key(|&name| Some(name) != primary);
            let mut actions = names.into_iter().map(|name| {
                let mut action = action(name, target, "", name);
                let primary_label = if Some(name) == primary { "Unset as Primary" } else { "Set as Primary" };
                action.menu = slint_model(vec!["Edit".into(), primary_label.into(), format!("Unlink {target}").into()]);
                action
            }).collect::<Vec<_>>();
            actions.push(action(&format!("New {target}"), target, "links", ""));
            let height = (65.0 + actions.len() as f32 * 33.0).max(162.0);
            push(kind, "", if rows.is_empty() { empty } else { target }, actions, y, height);
            address_height = address_height.max(height);
        }
    }
    y += address_height;
    if fields.contains(&"frequently_bought_html") {
        let rows = extras.frequently_ordered_items.as_ref().and_then(|value| value.as_array()).map(Vec::as_slice).unwrap_or_default();
        let names = rows.iter().filter_map(|row| row["item_code"].as_str().or_else(|| row["item_name"].as_str())).collect::<Vec<_>>();
        let description = if names.is_empty() {
            format!("The items this {} orders most often.

No sales orders from this {} yet.", doctype.to_lowercase(), doctype.to_lowercase())
        } else {
            format!("The items this {} orders most often.

{}", doctype.to_lowercase(), names.join(", "))
        };
        let orders = if doctype == "Supplier" { "Purchase Order" } else { "Sales Order" };
        let actions = rows.iter().filter_map(|row| {
            let name = row["item_code"].as_str().or_else(|| row["name"].as_str())?;
            let label = row["item_name"].as_str().unwrap_or(name);
            Some([action(label, "Item", "", name),
                action(&format!("Orders for {label}"), orders, &format!("orders:{name}"), "")])
        }).flatten().collect::<Vec<_>>();
        let height = (114.0 + actions.len() as f32 * 32.0).max(218.0);
        push("items", "Frequently Bought", &description, actions, y, height);
        y += height;
    }
    if fields.contains(&"party_specific_items_html") {
        let rows = extras.party_specific_items.as_ref().and_then(|value| value.as_array()).map(Vec::as_slice).unwrap_or_default();
        let searchable = extras.party_rule_list.search_visible(rows.len());
        let (visible, total) = extras.party_rule_list.page(rows);
        let context = if doctype == "Customer" {
            "When selling to this customer, only these items can be selected."
        } else {
            "When buying from this supplier, only these items can be selected."
        };
        let status = if rows.is_empty() {
            if doctype == "Customer" {
                "No limits set. Every item can be sold to this customer.".into()
            } else {
                "No limits set. Every item can be bought from this supplier.".into()
            }
        } else if total == 0 {
            "No matching restrictions.".into()
        } else if visible.len() < total {
            format!("Showing {} of {total}", visible.len())
        } else {
            String::new()
        };
        let mut names = Vec::new();
        let mut actions = Vec::new();
        let can = |permission| frappe_boot_user_can(boot, permission, "Party Specific Item");
        if can("can_create") {
            actions.push(action("Add", "Party Specific Item", "party", ""));
        }
        let more = visible.len() < total;
        for row in visible {
            let Some(value) = row["based_on_value"].as_str() else { continue };
            let kind = row["restrict_based_on"].as_str().unwrap_or("Item");
            let label = row["item_name"].as_str().filter(|name| !name.is_empty()).unwrap_or(value);
            if !searchable {
                names.push(format!("{kind}: {label}"));
            }
            actions.push(action(label, kind, "", value));
            if let Some(name) = row["name"].as_str() {
                if kind != "Item" && frappe_truthy(row.get("item_count")) {
                    actions.push(action(&format!("View items in {label}"), "Party Specific Item", &format!("show:{name}"), ""));
                }
                if can("can_delete") && !frappe_truthy(row.get("party")) {
                    actions.push(action(&format!("Remove {label}"), "Party Specific Item", &format!("remove:{name}"), ""));
                }
            }
        }
        if more {
            actions.push(action("Load More", "Party Specific Item", "more", ""));
        }
        let description = if !names.is_empty() {
            format!("{context}\n\n{}", names.join(", "))
        } else if status.is_empty() {
            context.into()
        } else {
            format!("{context}\n{status}")
        };
        let offset = if searchable { 146.0 } else { 114.0 };
        let height = (offset + actions.len() as f32 * 32.0).max(250.0);
        let kind = if searchable { "party-item-rules-search" } else { "items" };
        push(kind, &format!("{doctype} Specific Items"), &description, actions, y, height);
        y += height;
    }
    if doctype == "Item" && fields.contains(&"prices_html") {
        if let Some(prices) = extras.item_prices.as_ref() {
            let (price_panels, end) = super::integration::item_prices::panels(doc, prices,
                frappe_boot_user_can(boot, "can_create", "Item Price"), y);
            panels.extend(price_panels);
            y = end;
        }
    } else if doctype == "Item Price" && fields.contains(&"bulk_import_help") {
        push("item-price-import", "", "", vec![action("Import in Bulk", "Data Import", "bulk_import_help", "")], y, 42.0);
        y += 42.0;
    }
    if doctype == "Item" && fields.contains(&"stock_levels_html") && extras.item_stock_loaded {
        let (stock_panels, end) = super::integration::item_stock::panels(&extras.item_stock_rows,
            extras.item_stock_more, frappe_boot_user_can(boot, "can_write", "Stock Entry"), y);
        panels.extend(stock_panels);
        y = end;
    }
    if let Some(details) = overview_details {
        if let Some(panel) = panels.iter_mut().find(|panel| panel.kind == "party-overview") {
            panel.party_overview = details;
        }
    }
    (panels, y)
}

fn load_form_extras(
    client: &ErpClient,
    doctype: &str,
    metadata: &serde_json::Value,
    meta: &serde_json::Value,
    document: &serde_json::Value,
    boot: Option<&serde_json::Value>,
    known_currencies: &[String],
    mut extras: FormExtras,
) -> (FormExtras, HashMap<String, String>) {
    let name = document.get("name").and_then(|value| value.as_str()).unwrap_or_default();
    let saved = !name.is_empty() && !frappe_truthy(document.get("__islocal"));
    let mut heatmap_targets = Vec::new();
    let mut counts = Vec::new();
    let dashboard = meta.get("__dashboard").filter(|_| saved);
    if let Some(dashboard) = dashboard {
        for group in dashboard.get("transactions").and_then(|value| value.as_array()).into_iter().flatten() {
            for target in group.get("items").and_then(|value| value.as_array()).into_iter().flatten().filter_map(|item| item.as_str()) {
                if !frappe_boot_user_can(boot, "can_read", target) {
                    continue;
                }
                heatmap_targets.push(target);
                let field = group.get("fieldnames").and_then(|fields| fields.get(target))
                    .or_else(|| group.get("fieldname"))
                    .or_else(|| dashboard.get("fieldname"))
                    .and_then(|value| value.as_str()).unwrap_or_default();
                let key = (target.to_owned(), field.to_owned());
                if !field.is_empty() && !extras.connection_counts.contains_key(&key) && !counts.contains(&key) {
                    counts.push(key);
                }
            }
        }
    }
    let defaults = crate::format::site_sysdefaults();
    let fallback_currency = extras.company_currency.as_ref()
        .filter(|(company, _)| document["company"].as_str() == Some(company.as_str()))
        .map(|(_, code)| code.as_str())
        .unwrap_or(&defaults.default_currency)
        .to_owned();
    let mut currency_codes = Vec::<String>::new();
    let mut link_fields = Vec::new();
    {
        let mut want_currency = |row: &serde_json::Value, field: &serde_json::Value| {
            if super::boot::journal_currency_fallback(boot, document).is_some() {
                return;
            }
            let options = field["options"].as_str().unwrap_or_default();
            let code = super::boot::frappe_currency_code(boot, row, document, options, &fallback_currency);
            if !known_currencies.iter().any(|known| known == code)
                && super::boot::frappe_boot_currency_symbol(boot, code).is_none()
                && !(code == defaults.default_currency && !defaults.currency_symbol.is_empty())
                && !currency_codes.iter().any(|known| known == code)
            {
                currency_codes.push(code.to_owned());
            }
        };
        for field in frappe_fields(meta) {
            let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else { continue };
            match field.get("fieldtype").and_then(|value| value.as_str()) {
                Some("Link") => {
                    let raw = document.get(fieldname).and_then(|value| value.as_str()).unwrap_or_default();
                    if let Some(target) = link_title_target(boot, meta, fieldname, raw) {
                        link_fields.push((fieldname, raw, target));
                    }
                }
                Some("Currency") => want_currency(document, field),
                Some("Table") => {
                    if let (Some(child_meta), Some(rows)) = (child_table_meta(metadata, field), document[fieldname].as_array()) {
                        for child_field in frappe_fields(child_meta).iter().filter(|child| child["fieldtype"] == "Currency") {
                            for row in rows {
                                want_currency(row, child_field);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut targets = link_fields.iter().map(|(_, _, target)| target.clone()).collect::<Vec<_>>();
    targets.sort();
    targets.dedup();
    let has_field = |field_name: &str| frappe_fields(meta).iter().any(|field| field["fieldname"] == field_name);
    let avatar_path = form_image_field(meta).and_then(|key| document[key].as_str())
        .filter(|path| path.starts_with("/files/") || path.starts_with("/private/files/"));
    let preload_item = saved && doctype == "Item" && extras.onload.is_none();
    let address_onload = saved && (has_field("address_html") || has_field("contact_html")) && document.get("__onload").is_none();
    let heatmap = dashboard.is_some_and(|dashboard| !heatmap_targets.is_empty() && frappe_truthy(dashboard.get("heatmap")));
    let (singles, count_values, currency_symbols, link_titles) = std::thread::scope(|scope| {
        let item_price_filters = (doctype == "Item Price").then(|| document["item_code"].as_str().filter(|item| !item.is_empty()))
            .flatten()
            .map(|item| scope.spawn(move || super::integration::item_prices::price_list_filters(client, item)
                .ok().map(|filters| (item.to_owned(), filters))));
        let asset_series = (doctype == "Item" && frappe_truthy(document.get("is_fixed_asset")))
            .then(|| scope.spawn(|| super::integration::desk_writes::item_asset_series(client).ok().flatten()));
        let item_onload = preload_item.then(|| scope.spawn(|| super::integration::item_opening::preload_onload(client, document, boot)));
        let received = saved.then(|| scope.spawn(|| super::integration::procurement::received_items(client, document, boot)));
        let unreconcile = saved.then(|| scope.spawn(|| super::integration::unreconcile::has_references(client, document)));
        let avatar = avatar_path.filter(|_| saved).map(|path| scope.spawn(move || {
            client.get_bytes(path).ok().filter(|bytes| bytes.len() <= 8 * 1024 * 1024).unwrap_or_default()
        }));
        let address = address_onload.then(|| scope.spawn(|| client.load_doc_with_info(doctype, name).ok()
            .and_then(|bundle| bundle.doc.get("__onload").cloned())));
        let activity = heatmap.then(|| scope.spawn(|| client.post_method("frappe.desk.notifications.get_open_count",
            &serde_json::json!({"doctype": doctype, "name": name, "items": heatmap_targets})).ok()));
        let stock_uom_editing = (doctype == "Stock Entry").then(|| scope.spawn(|| {
            client.post_method(
                "erpnext.stock.doctype.stock_settings.stock_settings.get_enable_stock_uom_editing",
                &serde_json::json!({}),
            ).ok().is_some_and(|settings| {
                frappe_truthy(settings.get("allow_to_edit_stock_uom_qty_for_stock_entry"))
            })
        }));
        let link_titles = scope.spawn(|| {
            let target_meta = concurrent_map(&targets, |target| {
                client.doctype_metadata(target).ok().and_then(|payload| frappe_root_meta(&payload, target))
            });
            let target_meta = targets.iter().zip(target_meta).collect::<HashMap<_, _>>();
            concurrent_map(&link_fields, |(fieldname, raw, target)| {
                load_link_title(client, target, target_meta.get(target).and_then(Option::as_ref), raw)
                    .map(|title| (fieldname.to_string(), (raw.to_string(), title)))
            })
        });
        let currency_symbols = scope.spawn(|| concurrent_map(&currency_codes, |code| {
            (code.clone(), super::boot::load_currency_symbol(client, code))
        }));
        let count_values = concurrent_map(&counts, |(target, field)| {
            client.document_count_raw(target, serde_json::json!([[target, field, "=", name]])).unwrap_or(0)
        });
        let singles = (
            item_price_filters.map(|handle| handle.join().expect("Desk item price request")),
            asset_series.map(|handle| handle.join().expect("Desk asset series request")),
            item_onload.map(|handle| handle.join().expect("Desk item onload request")),
            received.map(|handle| handle.join().expect("Desk received items request")),
            unreconcile.map(|handle| handle.join().expect("Desk unreconcile request")),
            avatar.map(|handle| handle.join().expect("Desk avatar request")),
            address.map(|handle| handle.join().expect("Desk address onload request")),
            activity.map(|handle| handle.join().expect("Desk open count request")),
            stock_uom_editing.map(|handle| handle.join().expect("Desk stock UOM settings request")),
        );
        (singles, count_values, currency_symbols.join().expect("Desk currency request"), link_titles.join().expect("Desk link title request"))
    });
    let (item_price_filters, asset_series, item_onload, received, unreconcile, avatar, address, activity,
        stock_uom_editing) = singles;
    if let Some(filters) = item_price_filters {
        extras.item_price_filters = filters;
    }
    if let Some(series) = asset_series {
        extras.item_asset_naming_series = series;
    }
    if let Some(onload) = item_onload {
        extras.onload = onload;
    }
    if let Some(received) = received {
        extras.received_sales_order_items = received;
    }
    if let Some(unreconcile) = unreconcile {
        extras.can_unreconcile = unreconcile;
    }
    if let Some(avatar) = avatar {
        extras.avatar_bytes = avatar;
    }
    if let Some(onload) = address {
        extras.onload = onload;
    }
    extras.connection_counts.extend(counts.into_iter().zip(count_values));
    if let Some(activity) = activity {
        extras.connection_activity = activity;
    }
    if let Some(editable) = stock_uom_editing {
        extras.stock_entry_transfer_qty_editable = editable;
    }
    extras.link_titles.extend(link_titles.into_iter().flatten());
    (extras, currency_symbols.into_iter().collect())
}


const FREQUENTLY_ORDERED_METHOD: &str =
    "erpnext.selling.doctype.party_specific_item.party_specific_item.get_frequently_ordered_items";
const PARTY_SPECIFIC_METHOD: &str =
    "erpnext.selling.doctype.party_specific_item.party_specific_item.get_party_specific_items";

/// Desk renders the party panels (Frequently Bought, Customer Specific Items) only when their
/// tab is opened, so their lookups are not part of the form load. Called on tab selection.
pub(crate) fn load_item_stock_panel(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, tab: &str) {
    if tab == "Inventory" {
        super::integration::item_stock::load_panel(app, state, desk, 0);
    }
}

pub(super) fn tab_contains(state: &PilotState, tab_label: &str, key: &str) -> bool {
    let doctype = active_frappe_doctype(state);
    let Some(meta) = state.frappe_metadata.get(doctype)
        .and_then(|metadata| super::boot::frappe_root_meta(metadata, doctype)) else { return false; };
    let mut tab = "Details";
    for field in frappe_fields(&meta) {
        if field["fieldtype"] == "Tab Break" {
            tab = field["label"].as_str().unwrap_or_default();
        } else if tab == tab_label && field["fieldname"] == key {
            return true;
        }
    }
    false
}

pub(crate) fn load_item_price_panel(app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers, tab: &str) {
    super::integration::item_prices::load_panel(app, state, desk, tab);
}

pub(crate) fn load_party_item_panels(app: &AppWindow, state: &mut PilotState, tab_label: &str) {
    let doctype = active_frappe_doctype(state).to_owned();
    let Some(meta) = state.frappe_metadata.get(&doctype)
        .and_then(|metadata| super::boot::frappe_root_meta(metadata, &doctype)) else { return };
    let mut current_tab = String::new();
    let (mut frequent, mut specific) = (false, false);
    for field in frappe_fields(&meta) {
        if field["fieldtype"] == "Tab Break" {
            current_tab = field["label"].as_str().unwrap_or_default().to_owned();
        } else if current_tab == tab_label {
            match field["fieldname"].as_str() {
                Some("frequently_bought_html") => frequent = true,
                Some("party_specific_items_html") => specific = true,
                _ => {}
            }
        }
    }
    let name = state.frappe_current_document.clone();
    let Some(client) = state.erp_client.clone() else { return };
    let Some(extras) = state.desk_loads.form_extras.as_mut() else { return };
    // Null marks a request in flight so switching tabs doesn't repeat it.
    frequent &= extras.frequently_ordered_items.is_none();
    specific &= extras.party_specific_items.is_none();
    if name.is_empty() || (!frequent && !specific) {
        return;
    }
    if frequent { extras.frequently_ordered_items = Some(serde_json::Value::Null); }
    if specific { extras.party_specific_items = Some(serde_json::Value::Null); }
    let party = serde_json::json!({"party_type": doctype, "party": name});
    crate::runtime::spawn_erp_background(app.as_weak(), move || {
        let fetch = |method: &str| client.post_method(method, &party).unwrap_or(serde_json::Value::Null);
        (frequent.then(|| fetch(FREQUENTLY_ORDERED_METHOD)), specific.then(|| fetch(PARTY_SPECIFIC_METHOD)))
    }, move |app, (frequent_rows, specific_rows)| {
        crate::PILOT_STATE.with(|slot| {
            let slot = slot.borrow();
            let Some(state) = slot.as_ref() else { return };
            let mut state = state.borrow_mut();
            if state.frappe_current_document != name {
                return;
            }
            let Some(extras) = state.desk_loads.form_extras.as_mut() else { return };
            if frequent_rows.is_some() { extras.frequently_ordered_items = frequent_rows; }
            if specific_rows.is_some() { extras.party_specific_items = specific_rows; }
            repaint_frappe_form(&app, &mut state);
        });
    });
}
pub(super) fn reveal_form_field(app: &AppWindow, state: &mut PilotState, target: &str) {
    let doctype = active_frappe_doctype(state).to_owned();
    let Some(meta) = state.frappe_metadata.get(&doctype)
        .and_then(|payload| frappe_root_meta(payload, &doctype)) else { return };
    let mut tab = "Details";
    let mut section = None;
    for field in frappe_fields(&meta) {
        match field["fieldtype"].as_str() {
            Some("Tab Break") => {
                tab = field["label"].as_str().unwrap_or("Details");
                section = None;
            }
            Some("Section Break") => section = field["fieldname"].as_str(),
            _ if field["fieldname"] == target => {
                if let Some(index) = app.get_frappe_form_tabs().iter().position(|item| item.label == tab) {
                    state.frappe_active_tab = index;
                }
                if let Some(section) = section {
                    state.frappe_section_overrides.insert((doctype, section.to_owned()), false);
                }
                repaint_frappe_form(app, state);
                app.set_frappe_focus_field(target.into());
                return;
            }
            _ => {}
        }
    }
}

pub(crate) fn repaint_frappe_form(app: &AppWindow, state: &mut PilotState) {
    render_frappe_form(app, state, false);
}

pub(crate) fn render_frappe_form(app: &AppWindow, state: &mut PilotState, preserve_editors: bool) {
    let doctype = active_frappe_doctype(state).to_owned();
    let Some(metadata_payload) = state.frappe_metadata.get(&doctype).cloned() else { return };
    let Some(meta) = frappe_root_meta(&metadata_payload, &doctype) else { return };
    let Some(document) = state.frappe_current_document_payload.clone() else { return };
    let document_name = state.frappe_current_document.clone();
    let boot = state.frappe_boot.clone();
    let Some(extras) = state.desk_loads.form_extras.take() else { return };
    apply_frappe_form(app, state, &doctype, &document_name, &metadata_payload, &meta, &document, boot, &extras, preserve_editors);
    state.desk_loads.form_extras = Some(extras);
    state.desk_loads.form_rendered_tab = Some(state.frappe_active_tab);
}

// Asynchronous enrichment and checkbox edits can run while a field has focus.
// Keep controls for unchanged field keys when updating conditional fields.
fn update_form_fields(app: &AppWindow, fields: Vec<FrappeField>) {
    let model = app.get_frappe_form_fields();
    let Some(current) = model.as_any().downcast_ref::<VecModel<FrappeField>>() else {
        app.set_frappe_form_fields(slint_model(fields));
        return;
    };
    let keys: std::collections::HashSet<_> = fields.iter().map(|field| field.key.clone()).collect();
    for index in (0..current.row_count()).rev() {
        if current.row_data(index).is_some_and(|field| !keys.contains(&field.key)) {
            current.remove(index);
        }
    }
    for (index, mut field) in fields.into_iter().enumerate() {
        match current.row_data(index) {
            Some(existing) if existing.key == field.key => {
                if existing.select_options.iter().eq(field.select_options.iter()) {
                    field.select_options = existing.select_options.clone();
                }
                if existing != field {
                    current.set_row_data(index, field);
                }
            }
            _ => {
                if let Some(previous) = (index + 1..current.row_count())
                    .find(|position| current.row_data(*position).is_some_and(|row| row.key == field.key))
                {
                    current.remove(previous);
                }
                current.insert(index, field);
            }
        }
    }
}

fn empty_transaction_totals(
    meta: &serde_json::Value,
    document: &serde_json::Value,
) -> Option<serde_json::Value> {
    if !frappe_truthy(document.get("__islocal"))
        || !uses_transaction_controller(meta)
        || document["items"].as_array().is_some_and(|rows| rows.iter().any(|row| {
            row["item_code"].as_str().is_some_and(|code| !code.is_empty())
        }))
    {
        return None;
    }
    // The web transaction controller's initial calculation supplies zero for
    // these totals even when DocField metadata supplies no default.
    let mut projected = None;
    for (name, kind) in [("total_qty", "Float"), ("total", "Currency")] {
        if document[name].is_null() && frappe_fields(meta).iter().any(|field| {
            field["fieldname"] == name && field["fieldtype"] == kind
                && frappe_boolish(field.get("read_only"))
        }) {
            projected.get_or_insert_with(|| document.clone())[name] = serde_json::json!(0);
        }
    }
    projected
}

fn apply_frappe_form(
    app: &AppWindow,
    state: &mut PilotState,
    doctype: &str,
    document_name: &str,
    metadata_payload: &serde_json::Value,
    meta: &serde_json::Value,
    document: &serde_json::Value,
    boot: Option<serde_json::Value>,
    extras: &FormExtras,
    preserve_editors: bool,
) {
    app.set_frappe_focus_field("".into());
    let is_unsaved_new = document_name.is_empty();
    let projected_totals = empty_transaction_totals(meta, document);
    let document = projected_totals.as_ref().unwrap_or(document);
    app.set_frappe_form_tags(slint_model(frappe_form_tags(Some(document))));
    let company_currency = extras.company_currency.as_ref()
        .filter(|(company, _)| document["company"].as_str() == Some(company.as_str()))
        .map(|(_, currency)| currency.as_str())
        .or_else(|| super::boot::frappe_company_currency(boot.as_ref(), document));
    let fallback_currency = company_currency.unwrap_or(&state.sysdefaults.default_currency).to_owned();
    let mut form_js_hidden_fields = frappe_form_js_hidden_fields(&meta, boot.as_ref(), document, company_currency);
    if super::integration::stock_manufacturing::hide_get_items(document) {
        form_js_hidden_fields.insert("get_items".into());
    }
    let mut form_js_read_only_fields = frappe_form_js_read_only_fields(&meta, boot.as_ref(), &document);
    let item_onload = document.get("__onload").or(extras.onload.as_ref());
    if doctype == "Item" {
        let defaults = boot.as_ref().map(|boot| &boot["user"]["defaults"]);
        let item_default = |key: &str| defaults.and_then(|defaults| defaults.get(key))
            .map(|value| value.as_array().and_then(|values| values.first()).unwrap_or(value));
        if !khitmee_erp::write_path::value_is_truthy(item_default("enable_serial_and_batch_no_for_item")) {
            form_js_hidden_fields.extend(["serial_no_series", "batch_number_series", "create_new_batch",
                "has_expiry_date", "retain_sample"].map(str::to_owned));
            form_js_read_only_fields.extend(["has_serial_no", "has_batch_no"].map(str::to_owned));
        }
        if frappe_truthy(document.get("is_fixed_asset")) {
            form_js_read_only_fields.extend(["has_serial_no", "serial_no_series"].map(str::to_owned));
        }
        if !frappe_truthy(document.get("auto_create_assets")) {
            form_js_hidden_fields.insert("asset_naming_series".to_owned());
        }
        if is_unsaved_new {
            form_js_hidden_fields.insert("disabled".to_owned());
        } else if let Some(onload) = item_onload {
            if frappe_truthy(onload.get("stock_exists")) {
                form_js_read_only_fields.extend(["is_stock_item", "is_customer_provided_item",
                    "has_serial_no", "has_batch_no", "has_variants"].map(str::to_owned));
            }
            if frappe_truthy(onload.get("asset_exists")) {
                form_js_read_only_fields.insert("is_fixed_asset".to_owned());
            }
        }
        if item_default("item_naming_by").and_then(serde_json::Value::as_str) != Some("Naming Series")
            || frappe_truthy(document.get("variant_of"))
            || (!is_unsaved_new && meta["naming_rule"] == "By \"Naming Series\" field")
        {
            form_js_hidden_fields.insert("naming_series".to_owned());
        }
        if !frappe_boot_user_can(boot.as_ref(), "can_create", "Item Price") {
            form_js_hidden_fields.insert("standard_rate".to_owned());
        }
    }
    let form_js_disabled = frappe_form_js_disables_form(&meta, boot.as_ref(), &document);
    let can = |permission| frappe_boot_user_can(boot.as_ref(), permission, &doctype);
    let has_form_permission = |permission: &str| boot.as_ref().is_some_and(|boot| {
        let user = &boot["user"];
        user["name"].as_str() == Some("Administrator")
            || meta["permissions"].as_array().is_some_and(|permissions| {
                permissions.iter().any(|perm| {
                    frappe_boolish(perm.get(permission))
                        && perm["permlevel"].as_i64().unwrap_or(0) == 0
                        && (!frappe_boolish(perm.get("if_owner")) || document["owner"] == user["name"])
                        && user["roles"].as_array().is_some_and(|roles| roles.contains(&perm["role"]))
                })
            })
    });
    let form_can_write = if is_unsaved_new {
        can("can_create") || has_form_permission("create")
    } else {
        can("can_write") || has_form_permission("write")
    };
    let form_read_only = !form_can_write
        || form_js_disabled
        || frappe_form_js_global_read_only(&meta, &document)
        || document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) != 0;
    let hide_empty_read_only_fields = extras.hide_empty_read_only_fields;
    let time_zone = boot.as_ref().map(|boot| &boot["time_zone"]);
    let system_time_zone = time_zone.and_then(|zone| zone["system"].as_str()).unwrap_or_default();
    let user_time_zone = time_zone.and_then(|zone| zone["user"].as_str()).unwrap_or(system_time_zone);
    let time_format = boot.as_ref().and_then(|boot| boot["sysdefaults"]["time_format"].as_str()).unwrap_or("HH:mm:ss");
    let single_column_form = frappe_boolish(meta.get("hide_toolbar"));
    let show_submit_banner = frappe_boolish(meta.get("is_submittable"))
        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 0;
    app.set_frappe_show_submit_banner(show_submit_banner && !is_unsaved_new);
    let intro_text = frappe_form_intro_text(&meta, &document).unwrap_or_default();
    app.set_frappe_banner_text(state.desk_loads.form_feedback.as_deref().unwrap_or(&intro_text).into());
    let show_cancel_action = frappe_boolish(meta.get("is_submittable"))
        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 1;
    let docstatus = document["docstatus"].as_i64().unwrap_or(0);
    let mut actions: Vec<SharedString> = Vec::new();
    if !is_unsaved_new {
        if can("can_print") {
            actions.push("Print".into());
        }
        if docstatus < 2 && can("can_email") {
            actions.push("Email".into());
        }
        actions.push("Reload".into());
    }
    if !is_unsaved_new && can("can_create") {
        actions.push("Duplicate".into());
    }
    use super::integration::page_head::{ActionGroup, visible_mapped_actions};
    use super::integration::payment_reconciliation;
    use super::integration::stock_production;
    use super::integration::stock_entry_actions;
    use super::integration::journal_actions;
    let (view_actions, create_actions, grouped_actions): (&[_], &[_], &[_]) =
        match (doctype, is_unsaved_new, docstatus) {
            ("Sales Invoice", false, 1) => (
                if frappe_boolish(document.get("update_stock")) { &["Accounting Ledger", "Stock Ledger"] } else { &["Accounting Ledger"] },
                &["Payment", "Payment Request", "Invoice Discounting", "Dunning", "Maintenance Schedule"],
                &[],
            ),
            ("Quotation", false, 1) => (&[], &["Sales Order"], &[]),
            ("Sales Order", false, 1) => (&[], &["Delivery Note", "Sales Invoice"], &[]),
            ("Delivery Note", false, 1) if super::integration::page_head::delivery_note_can_invoice(document) =>
                (&[], &["Sales Invoice"], &[]),
            ("Purchase Order", false, 1) => (&[], &["Purchase Receipt", "Purchase Invoice"], &[]),
            ("Purchase Receipt", false, 1) => (&[], &["Landed Cost Voucher"], &[]),
            ("Purchase Invoice", false, 1) => (&[], &["Payment", "Payment Request", "Landed Cost Voucher"], &[]),
            ("Stock Entry", false, 1) => (&["Stock Ledger", "Accounting Ledger"], &[], &[]),
            ("Journal Entry", false, 1 | 2) => (&["Ledger"], &[], &[]),
            ("Item", false, _) if
                super::integration::page_head::stock_balance_filters(doctype, document_name, document, boot.as_ref()).is_some() =>
                (&["Stock Balance", "Stock Ledger", "Stock Projected Qty"], &[], &[]),
            ("Warehouse", false, _) if
                super::integration::page_head::stock_balance_filters(doctype, document_name, document, boot.as_ref()).is_some() =>
                (&["Stock Balance"], &[], &[]),
            ("Customer", false, _) => (
                &["Accounts Receivable", "Accounting Ledger"],
                &["Quotation", "Sales Order", "Opportunity", "Payment Entry", "Pricing Rule", "Bank Account"],
                &[],
            ),
            ("Supplier", false, _) => (&["Accounting Ledger", "Accounts Payable"], &[], &[]),
            _ => (&[], &[], &[]),
        };
    let mapped = |group| {
        visible_mapped_actions(
            doctype,
            group,
            document,
            extras.onload.as_ref().unwrap_or(&document["__onload"]),
            boot.as_ref(),
            has_form_permission("create"),
        ).filter(|_| !is_unsaved_new).map(SharedString::from)
    };
    let create_actions = if doctype == "Supplier" && !is_unsaved_new {
        &["Purchase Order", "Purchase Invoice", "Request for Quotation", "Supplier Quotation", "Bank Account", "Pricing Rule"]
    } else {
        create_actions
    };
    let visible_create = create_actions.iter().filter_map(|&label| {
        if label == "Landed Cost Voucher" {
            return super::integration::page_head::can_create_landed_cost_voucher(document, boot.as_ref())
                .then(|| SharedString::from(label));
        }
        if label == "Payment Request" {
            return super::integration::page_head::can_request_invoice_payment(document, boot.as_ref())
                .then(|| SharedString::from(label));
        }
        let target = match label {
            "Payment" => "Payment Entry",
            other => other,
        };
        frappe_boot_user_can(boot.as_ref(), "can_create", target)
            .then(|| SharedString::from(label))
    }).chain(mapped(ActionGroup::Create))
        .chain([stock_entry_actions::MATERIAL_REQUEST, stock_entry_actions::RETENTION]
            .into_iter().filter(|label| stock_entry_actions::visible(document, label)).map(SharedString::from))
        .chain(stock_production::inspection_available(document).then(|| stock_production::INSPECTIONS.into()))
        .chain(super::integration::stock_manufacturing::disassemble_available(document)
            .then(|| super::integration::stock_manufacturing::DISASSEMBLE.into()))
        .chain(journal_actions::intercompany_available(document).then(|| journal_actions::INTERCOMPANY.into()))
        .chain(extras.revaluation_action.map(|action| action.label().into()))
        .chain(super::integration::procurement::label(document, boot.as_ref(), extras.received_sales_order_items.as_ref(),
            state.sysdefaults.float_precision).filter(|_| !is_unsaved_new).map(SharedString::from))
        .chain(
        (doctype == "Item" && !is_unsaved_new).then(|| super::integration::item_variants::create_labels(document))
            .into_iter().flatten().copied().map(SharedString::from),
    ).collect();

    let variant_views = (doctype == "Item" && !is_unsaved_new
        && !super::integration::item_variants::create_labels(document).is_empty())
        .then_some(super::integration::item_variants::VIEW_LABELS).into_iter().flatten();
    // ERPNext's item.js adds its own top-level "Duplicate" button; other doctypes keep
    // Duplicate in the "..." menu only.
    let custom_buttons: &[&str] = if doctype == "Item" && !is_unsaved_new && can("can_create") {
        &["Duplicate"]
    } else {
        &[]
    };
    let update_items = super::integration::update_items::visible(
        document, extras.onload.as_ref().or_else(|| document.get("__onload")), boot.as_ref(), form_can_write,
    );
    app.set_frappe_form_custom_buttons(slint_model(
        custom_buttons.iter().copied().map(SharedString::from)
            .chain(mapped(ActionGroup::Standalone))
            .chain(journal_actions::quick_available(document).then(|| journal_actions::QUICK.into()))
            .chain(update_items.then(|| super::integration::update_items::LABEL.into()))
            .chain(payment_reconciliation::buttons(document).into_iter().map(SharedString::from))
            .collect(),
    ));
    app.set_frappe_form_view_actions(slint_model(view_actions.iter().chain(variant_views).copied()
        .chain(super::integration::page_head::can_view_received_stock_entries(document)
            .then_some(super::integration::page_head::RECEIVED_STOCK_ENTRIES))
        .map(SharedString::from).collect()));
    app.set_frappe_form_create_actions(slint_model(visible_create));
    let party_link = (!is_unsaved_new).then(|| {
        super::integration::party_configuration::link_action(doctype, boot.as_ref())
    }).flatten();
    let onload = document.get("__onload").filter(|onload| onload.is_object())
        .or(extras.onload.as_ref()).unwrap_or(&serde_json::Value::Null);
    let opening = !is_unsaved_new && onload.get("stock_exists").is_some()
        && super::integration::item_opening::can_open(document, boot.as_ref(), onload);
    let group_details = (!is_unsaved_new).then(|| super::integration::party_groups::action_label(document)).flatten();
    app.set_frappe_form_grouped_actions(slint_model(grouped_actions.iter().copied()
        .chain(stock_entry_actions::visible(document, stock_entry_actions::ALTERNATE)
            .then_some(stock_entry_actions::ALTERNATE))
        .chain(stock_production::mapping_available(document).then_some(stock_production::MAPPING))
        .chain(journal_actions::reverse_available(document).then_some(journal_actions::REVERSE))
        .chain((extras.can_unreconcile && super::integration::unreconcile::eligible(document))
            .then_some(super::integration::unreconcile::LABEL))
        .chain(opening.then_some(super::integration::item_opening::OPENING))
        .chain(group_details)
        .chain(party_link)
        .map(SharedString::from).collect()));
    app.set_frappe_form_status_actions(slint_model(if !is_unsaved_new && has_form_permission("submit") {
        match doctype {
            "Sales Order" => super::integration::page_head::sales_order_status_labels(document)
                .map(SharedString::from).collect(),
            "Material Request" => super::integration::page_head::material_request_status_labels(document, boot.as_ref())
                .map(SharedString::from).collect(),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    }));
    app.set_frappe_form_source_actions(slint_model(if docstatus == 0 {
        super::integration::page_head::item_sources(doctype)
            .iter()
            .filter(|(source, _)| super::integration::page_head::item_source_visible(source, document, boot.as_ref()))
            .map(|(source, _)| SharedString::from(*source))
            .collect()
    } else {
        Vec::new()
    }));
    app.set_frappe_form_create_primary(
        (doctype == "Sales Invoice" && docstatus == 1)
            || stock_production::inspection_available(document)
            || (doctype == "Material Request" && app.get_frappe_form_create_actions().row_count() > 0)
            || (doctype == "Delivery Note" && mapped(ActionGroup::Create).any(|label| label == "Credit Note"))
            || (doctype == "Purchase Receipt" && mapped(ActionGroup::Create).any(|label| matches!(label.as_str(), "Purchase Return" | "Debit Note"))),
    );
    app.set_frappe_form_new(is_unsaved_new);
    app.set_frappe_form_single(khitmee_erp::write_path::is_single_doctype(meta));
    actions.push("Copy to Clipboard".into());
    if !is_unsaved_new && docstatus != 1 && !frappe_boolish(meta.get("issingle")) && can("can_delete") {
        actions.push("Delete".into());
    }
    app.set_frappe_form_actions(slint_model(actions));
    app.set_frappe_primary_action_text(
        if docstatus == 2 {
            "Amend"
        } else if show_cancel_action {
            "Cancel"
        } else if is_unsaved_new || state.frappe_form_dirty {
            "Save"
        } else if show_submit_banner && can("can_submit") {
            "Submit"
        } else {
            "Save"
        }
        .into(),
    );
    let form_js_save_disabled = doctype == payment_reconciliation::DOCTYPE || frappe_form_js_save_disabled(&meta, &document);
    app.set_frappe_show_primary_action(match docstatus {
        2 => has_form_permission("amend"),
        1 => show_cancel_action && can("can_cancel"),
        _ => form_can_write && !form_js_disabled && !form_js_save_disabled,
    });
    app.set_frappe_show_form_sidebar(!single_column_form && !is_unsaved_new);
    let mut tabs: Vec<FrappeFormTab> = Vec::new();
    let is_visible = |field: &serde_json::Value| {
        !form_field_hidden(field, document)
            && !frappe_field_js_hidden(field, Some(&form_js_hidden_fields))
            && frappe_depends_visible(field, &document)
    };
    let is_tab = |field: &serde_json::Value| field["fieldtype"] == "Tab Break";
    let layout_meta = (is_unsaved_new
        && frappe_truthy(document.get("__islocal"))
        && meta["autoname"].as_str().is_some_and(|rule| {
            rule.eq_ignore_ascii_case("prompt") || rule.eq_ignore_ascii_case("name")
        }))
    .then(|| {
        let mut fields = frappe_fields(meta).to_vec();
        let index = fields
            .iter()
            .position(is_visible)
            .filter(|&index| is_tab(&fields[index]))
            .map_or(0, |index| index + 1);
        fields.insert(index, serde_json::json!({
            "fieldname": "__newname",
            "fieldtype": "Data",
            "label": "Name",
            "reqd": 1
        }));
        let mut layout_meta = meta.clone();
        layout_meta["fields"] = serde_json::Value::Array(fields);
        layout_meta
    });
    let layout_meta = layout_meta.as_ref().unwrap_or(meta);
    let all_form_fields = frappe_fields(layout_meta);
    let has_tabbed_layout = all_form_fields.iter().any(|field| is_tab(field) && is_visible(field));
    let first_visible_is_tab = all_form_fields.iter().find(|field| is_visible(field)).is_some_and(is_tab);
    let push_tab = |tabs: &mut Vec<FrappeFormTab>, label: &str| {
        if !tabs.iter().any(|tab| tab.label.as_str() == label) {
            let previous = tabs.last().map(|tab| tab.x + tab.width + 28.0).unwrap_or(296.0);
            tabs.push(FrappeFormTab {
                width: (label.chars().count() as f32 * 7.0 + 14.0).max(30.0),
                x: previous,
                active: tabs.is_empty(),
                label: label.into(),
            });
        }
    };
    if has_tabbed_layout && !first_visible_is_tab {
        push_tab(&mut tabs, "Details");
    }
    let mut html_by_tab = HashMap::<String, Vec<&str>>::new();
    let mut dashboard_tabs = std::collections::HashSet::new();
    let mut label = "Details";
    let mut section_visible = true;
    for (field_index, field) in all_form_fields.iter().enumerate() {
        let visible = is_visible(field);
        if is_tab(field) {
            label = field["label"].as_str().unwrap_or("Details");
            section_visible = visible;
            if visible {
                if frappe_boolish(field.get("show_dashboard")) {
                    dashboard_tabs.insert(label);
                }
                if dashboard_tabs.contains(label)
                    || frappe_tab_has_visible_content(all_form_fields, field_index, &document, Some(&form_js_hidden_fields))
                {
                    push_tab(&mut tabs, label);
                }
            }
        } else if field["fieldtype"] == "Section Break" {
            section_visible = visible;
        } else if section_visible && visible && matches!(field["fieldtype"].as_str(), Some("HTML" | "Vue Component")) {
            if let Some(name) = field["fieldname"].as_str() {
                html_by_tab.entry(label.to_owned()).or_default().push(name);
            }
        }
    }

    // The polished form renderer owns outer chrome and docking; layout coordinates
    // are therefore content-local rather than legacy absolute screen pixels.
    let base_x = 0.0;
    let content_width = 720.0;
    // Desk form columns have a 15px gutter on each side.
    let column_gap = 30.0;

    let tab_labels = tabs.iter().map(|tab| tab.label.to_string()).collect::<Vec<_>>();
    let mut tab_layouts = frappe_build_tab_layouts(
        layout_meta,
        &document,
        &tab_labels,
        form_read_only,
        hide_empty_read_only_fields,
        &form_js_hidden_fields,
        &form_js_read_only_fields,
    );

    if !tabs.is_empty() {
        let mut visible_tabs = Vec::new();
        let mut visible_layouts = Vec::new();
        for (tab, layout) in tabs.into_iter().zip(tab_layouts.into_iter()) {
            if !layout.is_empty() || dashboard_tabs.contains(tab.label.as_str())
                || html_by_tab.contains_key(tab.label.as_str()) {
                visible_tabs.push(tab);
                visible_layouts.push(layout);
            }
        }
        tabs = visible_tabs;
        tab_layouts = visible_layouts;
        if tabs.is_empty() {
            tabs.push(FrappeFormTab { width: 58.0, x: 296.0, active: true, label: "Details".into() });
            tab_layouts.push(Vec::new());
        }
    }
    let active_tab = state.frappe_active_tab.min(tabs.len().saturating_sub(1));
    for (index, tab) in tabs.iter_mut().enumerate() {
        tab.active = index == active_tab;
    }
    let layout_sections = std::mem::take(&mut tab_layouts[active_tab]);

    let mut section_breaks = Vec::new();
    let mut sections = Vec::new();
    let mut fields = Vec::new();
    let mut description_blocks = Vec::new();
    let mut cursor_y = if tabs.is_empty() { 48.0 } else { 90.0 };
    let mut dashboard_groups: Vec<FrappeDashboardGroup> = Vec::new();
    let mut dashboard_links: Vec<FrappeDashboardLink> = Vec::new();
    let mut dashboard_indicators: Vec<FrappeDashboardIndicator> = Vec::new();
    let mut heatmap_cells: Vec<FrappeHeatmapCell> = Vec::new();
    let mut heatmap_months: Vec<FrappeHeatmapMonth> = Vec::new();
    let mut heatmap_message = String::new();
    let mut heatmap_message_y = 0.0f32;
    let mut dashboard_border_y = 0.0f32;
    let active_tab_label = tabs.get(active_tab).map(|tab| tab.label.to_string());
    let active_tab_has_dashboard = tabs.is_empty()
        || active_tab_label.as_deref().is_some_and(|label| dashboard_tabs.contains(label));
    let (panels, panel_end) = build_form_panels(
        html_by_tab.get(active_tab_label.as_deref().unwrap_or("Details")).map(Vec::as_slice).unwrap_or_default(),
        &doctype,
        &document,
        meta,
        &extras,
        boot.as_ref(),
        form_can_write,
        cursor_y,
    );
    cursor_y = panel_end;
    let has_panels = !panels.is_empty();
    let rule_panel = panels.iter().find(|panel| panel.kind == "party-item-rules-search");
    app.set_frappe_party_item_rule_search_y(rule_panel.map_or(-1.0, |panel| panel.y + 91.0));
    app.set_frappe_party_item_rule_query(extras.party_rule_list.query.as_str().into());
    app.set_frappe_form_panels(slint_model(panels));
    let dashboard_enabled = boot
        .as_ref()
        .and_then(|boot| boot.get("desk_settings"))
        .and_then(|settings| settings.get("dashboard"))
        .map(|value| frappe_truthy(Some(value)))
        .unwrap_or(true);
    let document_is_local = frappe_truthy(document.get("__islocal"));
    if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
        eprintln!("dashboard gate: tab_has={} enabled={} local={} has_meta={}", active_tab_has_dashboard, dashboard_enabled, document_is_local, meta.get("__dashboard").is_some());
        let cr = boot.as_ref().and_then(|b| b.get("user")).and_then(|u| u.get("can_read")).and_then(|v| v.as_array());
        eprintln!("boot present={} can_read_len={:?} account={}", boot.is_some(), cr.map(|a| a.len()), cr.map(|a| a.iter().any(|v| v.as_str()==Some("Account"))).unwrap_or(false));
    }
    if active_tab_has_dashboard && dashboard_enabled && !document_is_local {
        if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
            let raw = meta.get("__dashboard");
            eprintln!("dashboard raw: {}", serde_json::to_string(&raw.cloned().unwrap_or_default()).unwrap_or_default().chars().take(300).collect::<String>());
        }
        if let Some(dashboard) = meta.get("__dashboard").and_then(|value| value.as_object()) {
            let mut groups: Vec<(String, Vec<(String, String)>, bool)> = Vec::new();
            if frappe_truthy(dashboard.get("heatmap")) {
                let document_name_value = document.get("name").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                let mut hm_items: Vec<String> = Vec::new();
                if let Some(transactions) = dashboard.get("transactions").and_then(|value| value.as_array()) {
                    for group in transactions {
                        for item in group.get("items").and_then(|value| value.as_array()).cloned().unwrap_or_default() {
                            if let Some(target) = item.as_str() { hm_items.push(target.to_owned()); }
                        }
                    }
                }
                if !hm_items.is_empty() && !document_name.is_empty() {
                    if let Some(message) = &extras.connection_activity {
                        let timeline = message.get("timeline_data").and_then(|value| value.as_object()).cloned().unwrap_or_default();
                        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                        let today = now - now % 86400;
                        let start = today - (52 * 7 - 1) * 86400;
                        let mut counts = std::collections::HashMap::<i64, i64>::new();
                        for (key, value) in &timeline {
                            if let (Ok(ts), Some(count)) = (key.parse::<i64>(), value.as_i64()) {
                                let day = ts - ts % 86400;
                                *counts.entry(day).or_insert(0) += count;
                            }
                        }
                        let max_count = counts.values().copied().max().unwrap_or(0).max(1);
                        dashboard_groups.push(FrappeDashboardGroup {
                            label: "Activity".into(),
                            x: base_x,
                            y: cursor_y,
                            width: content_width,
                        });
                        let columns = 52i64;
                        let island_width = content_width - 30.0;
                        let pitch = (island_width / columns as f32).min(13.0);
                        let head_height = 51.0f32;
                        let island_height = 240.0f32;
                        let grid_x = base_x + 15.0;
                        let grid_y = cursor_y + head_height + 24.0;
                        let month_names = ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"];
                        let mut last_month = -1i64;
                        let mut last_label_x = -1000.0f32;
                        for col in 0..columns {
                            let week_start = start + col * 7 * 86400;
                            let month_index = frappe_month_index(week_start);
                            let label_x = grid_x + col as f32 * pitch;
                            if month_index != last_month && label_x - last_label_x >= 28.0 {
                                heatmap_months.push(FrappeHeatmapMonth {
                                    label: month_names[month_index as usize % 12].into(),
                                    x: label_x,
                                    y: grid_y - 16.0,
                                });
                                last_month = month_index;
                                last_label_x = label_x;
                            }
                            for row in 0..7i64 {
                                let day = week_start + row * 86400;
                                if day > today { continue; }
                                let count = counts.get(&day).copied().unwrap_or(0);
                                let level = if count == 0 { 0 } else {
                                    let ratio = count as f32 / max_count as f32;
                                    if ratio <= 0.25 { 1 } else if ratio <= 0.5 { 2 } else if ratio <= 0.75 { 3 } else { 4 }
                                };
                                heatmap_cells.push(FrappeHeatmapCell {
                                    x: grid_x + col as f32 * pitch,
                                    y: grid_y + row as f32 * pitch,
                                    level,
                                });
                            }
                        }
                        heatmap_message = dashboard.get("heatmap_message").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                        if !heatmap_message.is_empty() {
                            heatmap_message_y = cursor_y + head_height + island_height - 24.0;
                        }
                        cursor_y += head_height + island_height + 20.0;
                    }
                }
            }
            let (indicators, indicator_height) = super::integration::party_overview::dashboard_indicators(
                doctype, document, base_x, cursor_y + 31.0, content_width,
            );
            if !indicators.is_empty() {
                dashboard_groups.push(FrappeDashboardGroup {
                    label: "Stats".into(),
                    x: base_x,
                    y: cursor_y,
                    width: content_width,
                });
                dashboard_indicators.extend(indicators);
                cursor_y += 31.0 + indicator_height + 20.0;
            }
            if let Some(transactions) = dashboard.get("transactions").and_then(|value| value.as_array()) {
                for group in transactions {
                    let label = group.get("label").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                    let mut items = Vec::new();
                    for item in group.get("items").and_then(|value| value.as_array()).cloned().unwrap_or_default() {
                        let Some(target) = item.as_str() else { continue };
                        if !["can_read", "can_write", "can_create"].into_iter()
                            .any(|permission| frappe_boot_user_can(boot.as_ref(), permission, target))
                        {
                            if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
                                eprintln!("dashboard skip {}: no can_read (boot present: {})", target, boot.is_some());
                            }
                            continue;
                        }
                        let fieldname = group.get("fieldnames")
                            .and_then(|value| value.get(target))
                            .and_then(|value| value.as_str())
                            .or_else(|| {
                                dashboard
                                    .get("non_standard_fieldnames")
                                    .and_then(|value| value.get(target))
                                    .and_then(serde_json::Value::as_str)
                            })
                            .or_else(|| group.get("fieldname").and_then(|value| value.as_str()))
                            .or_else(|| dashboard.get("fieldname").and_then(|value| value.as_str()))
                            .unwrap_or_default()
                            .to_owned();
                        items.push((target.to_owned(), fieldname));
                    }
                    if !items.is_empty() {
                        groups.push((label, items, true));
                    }
                }
            }
            if let Some(reports) = dashboard.get("reports").and_then(|value| value.as_array()) {
                for group in reports {
                    let label = group.get("label").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                    let items = group.get("items").and_then(|value| value.as_array()).cloned().unwrap_or_default()
                        .into_iter()
                        .filter_map(|item| item.as_str().map(|report| (report.to_owned(), String::new())))
                        .collect::<Vec<_>>();
                    if !items.is_empty() {
                        groups.push((label, items, false));
                    }
                }
            }
            let column_count = 3.0;
            let column_width = (content_width + 30.0) / column_count;
            let mut row_groups: Vec<(String, Vec<(String, String)>, bool)> = Vec::new();
            if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
                eprintln!("dashboard groups: {:?}", groups.iter().map(|(l,i,_)| (l.clone(), i.len())).collect::<Vec<_>>());
            }
            for (label, items, transactional) in groups {
                row_groups.push((label, items, transactional));
                if row_groups.len() == 3 {
                    let row_start_y = cursor_y;
                    let mut row_height = 0.0f32;
                    for (column_index, (label, items, transactional)) in row_groups.drain(..).enumerate() {
                        let label_empty = label.is_empty();
                        let x = base_x + column_index as f32 * column_width;
                        dashboard_groups.push(FrappeDashboardGroup {
                            label: label.into(),
                            x,
                            y: row_start_y,
                            width: column_width - 18.0,
                        });
                        let card_width = (column_width - 30.0).min(250.0);
                        let mut link_y = row_start_y + if label_empty { 8.0 } else { 31.0 };
                        for (target, fieldname) in items {
                            let count = if transactional && !fieldname.is_empty() && !document_name.is_empty() {
                                *extras.connection_counts.get(&(target.clone(), fieldname.clone())).unwrap_or(&0)
                            } else { 0 };
                            let text = if count > 0 { format!("{target} {count}") } else { target.clone() };
                            let estimated_lines = ((text.chars().count() as f32 * 6.8) / (card_width - if transactional { 54.0 } else { 18.0 })).ceil().max(1.0);
                            let height = 20.0 + estimated_lines * 19.5;
                            dashboard_links.push(FrappeDashboardLink {
                                text: text.into(),
                                target: target.clone().into(),
                                filter_field: fieldname.into(),
                                report: !transactional,
                                x: x + 1.0,
                                y: link_y,
                                width: card_width,
                                height,
                                show_add: transactional && frappe_boot_user_can(boot.as_ref(), "can_create", &target),
                            });
                            link_y += height + 10.0;
                        }
                        row_height = row_height.max(link_y - row_start_y - 10.0);
                    }
                    cursor_y += row_height + 22.0;
                }
            }
            if !row_groups.is_empty() {
                let row_start_y = cursor_y;
                let mut row_height = 0.0f32;
                for (column_index, (label, items, transactional)) in row_groups.drain(..).enumerate() {
                    let label_empty = label.is_empty();
                    let x = base_x + column_index as f32 * column_width;
                    dashboard_groups.push(FrappeDashboardGroup {
                        label: label.into(),
                        x,
                        y: row_start_y,
                        width: column_width - 18.0,
                    });
                    let card_width = (column_width - 30.0).min(250.0);
                    let mut link_y = row_start_y + if label_empty { 8.0 } else { 31.0 };
                    for (target, fieldname) in items {
                        let count = if transactional && !fieldname.is_empty() && !document_name.is_empty() {
                            *extras.connection_counts.get(&(target.clone(), fieldname.clone())).unwrap_or(&0)
                        } else { 0 };
                        let text = if count > 0 { format!("{target} {count}") } else { target.clone() };
                        let estimated_lines = ((text.chars().count() as f32 * 6.8) / (card_width - if transactional { 54.0 } else { 18.0 })).ceil().max(1.0);
                        let height = 20.0 + estimated_lines * 19.5;
                        dashboard_links.push(FrappeDashboardLink {
                            text: text.into(),
                            target: target.clone().into(),
                            filter_field: fieldname.into(),
                            report: !transactional,
                            x: x + 1.0,
                            y: link_y,
                            width: card_width,
                            height,
                            show_add: transactional && frappe_boot_user_can(boot.as_ref(), "can_create", &target),
                        });
                        link_y += height + 10.0;
                    }
                    row_height = row_height.max(link_y - row_start_y - 10.0);
                }
                cursor_y += row_height + 22.0;
            }
        }
    }
    if !dashboard_links.is_empty() {
        dashboard_border_y = cursor_y - 12.0;
    }
    let child_x = base_x;
    let child_width = 870.0;
    let grid_in_list_view = frappe_child_grid_in_list_view_overrides(&meta, boot.as_ref(), document);
    let mut child_tables = Vec::new();
    let mut child_columns = Vec::new();
    let mut child_cells = Vec::new();
    let mut child_rows = Vec::new();
    let mut project_table = |table: &serde_json::Value, cursor_y: f32| {
        let has_label = table["label"].as_str().is_some_and(|label| !label.trim().is_empty());
        let table_description = table["description"].as_str().unwrap_or_default();
        let table_desc_height = frappe_html_description_height(table_description, child_width);
        let table_y = cursor_y + if has_label { 28.0 } else { 0.0 }
            + table_desc_height + if table_desc_height > 0.0 { 10.0 } else { 0.0 };
        append_frappe_child_table(
            table,
            table_y,
            child_x,
            child_width,
            &metadata_payload,
            &document,
            &mut child_tables,
            &mut child_columns,
            &mut child_cells,
            &mut child_rows,
            &grid_in_list_view,
            &state.sysdefaults,
            |row, options| {
                let code = super::boot::frappe_currency_code(boot.as_ref(), row, document, options, &fallback_currency);
                let symbol = frappe_currency_symbol_for_field(state, boot.as_ref(), row, document, options, &fallback_currency);
                (code.to_owned(), symbol)
            },
            form_read_only,
        )
    };
    let mut previous_section_border = None;
    let selling_return = frappe_truthy(document.get("is_return"))
        && meta["__js"].as_str().is_some_and(|script| script.contains("erpnext.selling.SellingController"));
    let transaction = uses_transaction_controller(&meta);
    for (section_meta, columns, tables) in layout_sections {
        let hidden = section_meta
            .as_ref()
            .is_some_and(|section| frappe_boolish(section.get("hidden")) || !frappe_depends_visible(section, &document));
        if hidden {
            continue;
        }
        let section_label = section_meta
            .as_ref()
            .and_then(|section| section.get("label"))
            .and_then(|value| value.as_str())
            .filter(|label| !label.trim().is_empty());
        if let Some(draw_border) = previous_section_border {
            if draw_border {
                section_breaks.push(FrappeSectionBreak {
                    x: base_x - 29.0,
                    y: cursor_y,
                    width: content_width + 60.0,
                });
                cursor_y += 1.0;
            }
        }
        // Frappe's hide_border suppresses the bottom edge of this section.
        previous_section_border = Some(!section_meta.as_ref()
            .is_some_and(|section| frappe_boolish(section.get("hide_border"))));
        let section_key = section_meta
            .as_ref()
            .and_then(|section| section.get("fieldname"))
            .and_then(|value| value.as_str())
            .or(section_label)
            .unwrap_or_default()
            .to_owned();
        let section_collapsible = section_meta
            .as_ref()
            .is_some_and(|section| frappe_boolish(section.get("collapsible")));
        let section_collapsed = section_collapsible && !section_key.is_empty()
            && section_label.is_some()
            && state.frappe_section_overrides.get(&(doctype.to_owned(), section_key.clone())).copied().unwrap_or_else(|| {
                let expands_when = section_meta.as_ref()
                    .and_then(|section| section["collapsible_depends_on"].as_str())
                    .filter(|condition| !condition.trim().is_empty());
                let missing_required_value = columns.iter().flatten().chain(tables.iter()).any(|field| {
                    frappe_field_required(field, &document)
                        && field["fieldname"].as_str().is_some_and(|name| document[name].is_null())
                });
                !missing_required_value && !expands_when.is_some_and(|condition| {
                    let expression = condition.trim().trim_start_matches("eval:").trim();
                    if expression.contains("erpnext.get_currency(doc.company)") {
                        let expression = expression.replace("erpnext.get_currency(doc.company)", &serde_json::json!(company_currency).to_string());
                        return frappe_eval_condition_expression(&expression, &document);
                    }
                    frappe_eval_condition_expression(expression, &document)
                })
            });
        if let Some(label) = section_label {
            let section_description = section_meta
                .as_ref()
                .and_then(|section| section.get("description"))
                .and_then(|value| value.as_str())
                .map(|raw| frappe_html_description_text(raw))
                .unwrap_or_default();
            sections.push(FrappeSection {
                key: section_key.clone().into(),
                label: label.into(),
                description: section_description.clone().into(),
                collapsible: section_collapsible,
                collapsed: section_collapsed,
                x: base_x,
                y: cursor_y + 14.0,
                width: 360.0,
            });
            cursor_y += 51.0;
            if !section_description.is_empty() && !section_collapsed {
                cursor_y += 4.0 + frappe_text_line_count(&section_description, 110) * 16.0;
            }
        }
        if section_collapsed {
            continue;
        }
        cursor_y += if section_label.is_some() { 7.0 } else { 12.0 };
        let column_count = columns.len().max(1);
        let column_width = (content_width - column_gap * (column_count.saturating_sub(1) as f32)) / column_count as f32;
        let mut column_y = vec![cursor_y; column_count];
        for (column_index, column_fields) in columns.iter().enumerate() {
            let x = base_x + column_index as f32 * (column_width + column_gap);
            let mut ordered_fields: Vec<_> = column_fields.iter().collect();
            if column_count == 1 && !tables.is_empty() {
                ordered_fields.extend(tables.iter());
                ordered_fields.sort_by_key(|field| field["idx"].as_i64().unwrap_or(i64::MAX));
            }
            let ends_in_checkbox = ordered_fields.last().is_some_and(|field| field["fieldtype"] == "Check");
            for field in ordered_fields {
                let fieldtype = field
                    .get("fieldtype")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else { continue };
                let y = column_y[column_index];
                if fieldtype == "Table" {
                    column_y[column_index] = project_table(field, y);
                    continue;
                }
                let label = field
                    .get("label")
                    .and_then(|value| value.as_str())
                    .unwrap_or(fieldname);
                let label = match (selling_return, fieldname, field["options"].as_str()) {
                    (true, "set_warehouse", Some("Warehouse")) => "Set Target Warehouse",
                    (true, "set_target_warehouse", Some("Warehouse")) if doctype == "Delivery Note" => "Set Source Warehouse",
                    (true, "set_target_warehouse", Some("Warehouse")) => "Source Warehouse",
                    _ => label,
                };
                let label = if doctype == "Material Request" && fieldname == "set_warehouse" {
                    std::borrow::Cow::Owned(format!("Set {}", super::integration::material_request::warehouse_label(&document)))
                } else {
                    std::borrow::Cow::Borrowed(label)
                };
                let currency_label = if transaction && fieldtype == "Currency" {
                    match field["options"].as_str() {
                        Some("currency") => document["currency"].as_str(),
                        Some("party_account_currency") => document["party_account_currency"].as_str(),
                        Some("Company:company:default_currency") => company_currency,
                        _ if matches!(fieldname, "total" | "net_total" | "grand_total"
                            | "rounding_adjustment" | "rounded_total") => document["currency"].as_str(),
                        _ => None,
                    }.filter(|currency| !currency.is_empty())
                        .map(|currency| format!("{} ({currency})", label.trim()))
                } else {
                    None
                };
                let label = currency_label.as_deref().unwrap_or(label.as_ref());
                let metadata_description = field
                    .get("description")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                let timezone_description = match fieldtype {
                    "Time" if system_time_zone != user_time_zone => system_time_zone,
                    "Datetime" if !frappe_boolish(field.get("hide_timezone")) => user_time_zone,
                    _ => "",
                };
                let description = if timezone_description.is_empty() || metadata_description.contains(timezone_description) {
                    metadata_description.to_owned()
                } else if metadata_description.is_empty() {
                    timezone_description.to_owned()
                } else {
                    format!("{metadata_description}<br>{timezone_description}")
                };
                let description_on_click = frappe_boolish(field.get("show_description_on_click"));
                let checked = frappe_truthy(document.get(fieldname));
                let is_multiline_control = matches!(fieldtype, "Small Text" | "Text" | "Long Text" | "Text Editor" | "Markdown Editor" | "HTML Editor" | "Code" | "JSON");
                let effective_description_width = if column_count == 1 && !is_multiline_control {
                    column_width / 2.0 - 15.0
                } else {
                    column_width
                };
                let input_max_width = column_count == 1 && !is_multiline_control;
                let field_read_only = frappe_field_is_read_only(field, fieldtype, &document, form_read_only, &form_js_read_only_fields)
                    || fieldtype == "HTML"
                    || fieldtype == "Heading";
                let display_value = if fieldtype == "Heading" {
                    field
                        .get("options")
                        .and_then(|value| value.as_str())
                        .unwrap_or_else(|| field.get("label").and_then(|value| value.as_str()).unwrap_or_default())
                        .to_owned()
                } else if fieldtype == "HTML" {
                    frappe_html_description_text(
                        field.get("options").and_then(|value| value.as_str()).unwrap_or_default(),
                    )
                } else if matches!(fieldtype, "Date" | "Time") {
                    frappe_format_form_temporal_value(frappe_scalar_text(document.get(fieldname), false), fieldtype, time_format)
                } else if fieldtype == "Datetime" {
                    let converted = if let Some(converted) = frappe_user_datetime_text(document.get(fieldname), system_time_zone, user_time_zone) {
                        converted
                    } else {
                        frappe_scalar_text(document.get(fieldname), false)
                    };
                    frappe_format_form_temporal_value(converted, fieldtype, time_format)
                } else if fieldtype == "Table MultiSelect" {
                    // oracle multiselect control: comma-joined link values from the
                    // child rows; the display value is the row's first business
                    // string field (the child doctype's link/title field).
                    const META_KEYS: [&str; 11] = ["name", "owner", "creation", "modified", "modified_by", "parent", "parentfield", "parenttype", "idx", "doctype", "docstatus"];
                    document
                        .get(fieldname)
                        .and_then(|value| value.as_array())
                        .map(|rows| {
                            rows.iter()
                                .filter_map(|row| row.as_object())
                                .filter_map(|row| {
                                    row.iter()
                                        .find(|(key, value)| !META_KEYS.contains(&key.as_str()) && value.as_str().is_some_and(|text| !text.is_empty()))
                                        .and_then(|(_, value)| value.as_str().map(str::to_owned))
                                })
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default()
                } else if fieldtype == "Link" {
                    let raw = document.get(fieldname).and_then(|value| value.as_str()).unwrap_or_default();
                    match extras.link_titles.get(fieldname).filter(|(name, _)| name == raw).map(|(_, title)| title.clone()) {
                        Some(title) => title,
                        None => frappe_scalar_text(document.get(fieldname), false),
                    }
                } else if transaction && field_read_only && fieldname == "total_qty"
                    && document[fieldname].as_f64() == Some(0.0)
                {
                    "0".to_owned()
                } else {
                    let precision = field
                        .get("precision")
                        .and_then(|value| value.as_str().and_then(|text| text.parse::<usize>().ok()).or_else(|| value.as_u64().map(|number| number as usize)))
                        .unwrap_or(2);
                    let currency_symbol = if fieldtype == "Currency" {
                        let options = field["options"].as_str().unwrap_or_default();
                        frappe_currency_symbol_for_field(state, boot.as_ref(), document, document, options, &fallback_currency)
                    } else {
                        String::new()
                    };
                    frappe_scalar_text_with_type(document.get(fieldname), fieldtype, precision, &currency_symbol)
                };
                let control_height = if crate::frappe_is_multiline_readonly(field_read_only, is_multiline_control) {
                    let chars_per_line = ((column_width - 18.0) / 6.8).max(12.0) as usize;
                    frappe_text_line_count(&display_value, chars_per_line) * 20.0 + 16.0
                } else {
                    // oracle-verified: plain textareas keep fixed heights even when empty
                    // (Text/Long Text 300px, Small Text 150px — measured in oracle DOM), while
                    // rich-text quill editors are content-driven and collapse when short.
                    let value_empty = display_value.trim().is_empty();
                    let chars_per_line = ((column_width - 18.0) / 6.8).max(12.0) as usize;
                    let content_lines = frappe_text_line_count(&display_value, chars_per_line);
                    match fieldtype {
                        // oracle multiselect.js: the token control grows with content
                        "Table MultiSelect" => (content_lines * 20.0 + 10.0).clamp(28.0, 200.0),
                        "Small Text" => 150.0,
                        "Text" | "Long Text" => 300.0,
                        "Text Editor" | "Markdown Editor" | "HTML Editor" | "HTML" => {
                            (content_lines * 20.0 + 16.0).clamp(36.0, 300.0)
                        }
                        "Code" | "JSON" => if value_empty { 36.0 } else { 300.0 },
                        _ => 28.0,
                    }
                };
                let description_parts = if description_on_click { Vec::new() } else { frappe_html_description_parts(&description) };
                let mut desc_height = 0.0f32;
                let mut description_y = y + if fieldtype == "Check" { 24.5 } else { control_height + 31.0 };
                let mut previous_margin = 0.0f32;
                for (part_index, part) in description_parts.iter().enumerate() {
                    let (line_height, margin_after, average_char_width) = frappe_html_part_metrics(&part.kind);
                    if part_index > 0 {
                        desc_height += previous_margin;
                        description_y += previous_margin;
                    }
                    let description_x = if fieldtype == "Check" { x + 22.0 } else { x };
                    let description_width = if fieldtype == "Check" { effective_description_width - 22.0 } else { effective_description_width };
                    let chars_per_line = ((description_width * 1.23) / average_char_width).max(12.0) as usize;
                    let part_height = frappe_text_line_count(&part.text, chars_per_line) * line_height;
                    description_blocks.push(FrappeDescriptionBlock {
                        text: part.text.clone().into(),
                        x: description_x,
                        y: description_y,
                        width: description_width,
                        height: part_height,
                        kind: part.kind.clone().into(),
                    });
                    desc_height += part_height;
                    description_y += part_height;
                    previous_margin = margin_after;
                }
                let options = if doctype == "Item" && fieldname == "asset_naming_series" {
                    item_onload.and_then(|onload| onload["asset_naming_series"].as_str())
                        .filter(|series| !series.is_empty())
                        .or(extras.item_asset_naming_series.as_deref())
                        .or_else(|| field["options"].as_str())
                } else {
                    field["options"].as_str()
                };
                let select_options: Vec<SharedString> = options
                    .filter(|_| fieldtype == "Select")
                    .map(|options| options.split('\n').map(|option| option.trim().into()).collect())
                    .unwrap_or_default();
                let select_index = select_options.iter().position(|option| option.as_str() == display_value)
                    .map_or(-1, |index| index as i32);
                let required = frappe_field_required(field, &document)
                    || (fieldname == "due_date"
                        && meta["__js"].as_str().is_some_and(|js| js.contains(r#"toggle_reqd("due_date", !this.frm.doc.is_return)"#))
                        && !frappe_truthy(document.get("is_return")));
                fields.push(FrappeField {
                    key: fieldname.into(),
                    label: label.into(),
                    value: display_value.into(),
                    fieldtype: fieldtype.into(),
                    link_doctype: match fieldtype {
                        "Link" => field["options"].as_str().unwrap_or_default(),
                        "Dynamic Link" => field["options"].as_str()
                            .and_then(|key| document[key].as_str()).unwrap_or_default(),
                        _ => "",
                    }.into(),
                    link_value: document[fieldname].as_str().unwrap_or_default().into(),
                    select_options: slint_model(select_options),
                    select_index,
                    x,
                    y,
                    width: column_width,
                    height: control_height,
                    required,
                    bold: required || frappe_boolish(field.get("bold")),
                    checked,
                    read_only: field_read_only,
                    input_max_width,
                    description: if description_on_click { frappe_html_description_text(&description).into() } else { "".into() },
                    desc_height,
                    code_gutter: if matches!(fieldtype, "Code" | "JSON") {
                        let value_text = frappe_scalar_text(document.get(fieldname), false);
                        let lines = crate::frappe_code_line_count(&value_text);
                        (1..=lines).map(|line| line.to_string()).collect::<Vec<_>>().join("\n").into()
                    } else {
                        "".into()
                    },
                    description_monospace: metadata_description.contains("<pre") || metadata_description.contains("<code"),
                });
                let base_height = match fieldtype {
                    "Check" => 40.5,
                    "Button" => control_height + 12.0,
                    _ => control_height + 43.0,
                };
                column_y[column_index] += base_height + desc_height;
            }
            if ends_in_checkbox {
                column_y[column_index] -= 8.0;
            }
        }
        cursor_y = column_y.into_iter().fold(cursor_y, f32::max);
        if column_count > 1 {
            for table in &tables {
                cursor_y = project_table(table, cursor_y);
            }
        }
    }
    let title_field = meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let title = if !title_field.is_empty() {
        frappe_scalar_text(document.get(title_field), false).trim().to_owned()
    } else {
        String::new()
    };
    let title = if frappe_truthy(document.get("__islocal")) || document_name.is_empty() {
        format!("New {doctype}")
    } else {
        let title = if title.is_empty() { document_name } else { &title };
        crate::frappe_report::format::strip_html_tags(title)
    };
    let status = frappe_document_indicator(&meta, &document);
    let metadata_module = meta
        .get("module")
        .and_then(|value| value.as_str())
        .unwrap_or("Desk");
    let module = frappe_shell_for_doctype(boot.as_ref(), &doctype, metadata_module);
    app.set_frappe_module_title(frappe_sidebar_title(boot.as_ref(), &module).into());
    app.set_frappe_doctype_title(doctype.clone().into());
    app.set_frappe_document_doctype(doctype.into());
    app.set_frappe_document_title(title.clone().into());
    app.set_frappe_document_has_title_field(!title_field.is_empty());
    app.set_frappe_document_name(document_name.into());
    app.set_frappe_status_text(status.into());
    let child_end_y = child_tables
        .iter()
        .map(|table| table.y + table.height)
        .fold(cursor_y, f32::max);
    let has_layout_content = has_panels || !fields.is_empty() || !sections.is_empty() || !child_columns.is_empty() || !dashboard_links.is_empty();
    let activity_y = if has_layout_content {
        let content_end_y = if child_columns.is_empty() { cursor_y } else { cursor_y.max(child_end_y) };
        content_end_y + 24.0
    } else {
        if tabs.is_empty() { 72.0 } else { 112.0 }
    };
    app.set_frappe_activity_y(activity_y);
    // generic form-footer activity timeline: version-change entries (newest first),
    // then last-edited, then created — mirroring frappe's form timeline composition.
    let timeline_entries = timeline_entries(&extras.timeline, activity_y);
    let timeline_height = timeline_entries.last().map(|entry| entry.y + entry.height).unwrap_or(0.0) - activity_y + 8.0;
    app.set_frappe_timeline_entries(slint_model(timeline_entries));
    let content_top = if tabs.is_empty() { 48.0 } else { 90.0 };
    app.set_frappe_content_height((activity_y + 160.0 + timeline_height - content_top).max(640.0));
    app.set_frappe_assign_icon(frappe_icon_image(state, "frappe", Some("user-plus")));
    app.set_frappe_attachment_icon(frappe_icon_image(state, "frappe", Some("paperclip")));
    app.set_frappe_tag_icon(frappe_icon_image(state, "frappe", Some("tag")));
    app.set_frappe_share_icon(frappe_icon_image(state, "frappe", Some("share-2")));
    app.set_frappe_edit_icon(frappe_icon_image(state, "frappe", Some("pencil")));
    app.set_frappe_print_icon(frappe_icon_image(state, "frappe", Some("printer")));
    app.set_frappe_like_icon(frappe_icon_image(state, "frappe", Some("heart")));
    app.set_frappe_modified_text(frappe_relative_time(document.get("modified"), frappe_boot_tz_offset(boot.as_ref())).into());
    app.set_frappe_created_text(frappe_relative_time(document.get("creation"), frappe_boot_tz_offset(boot.as_ref())).into());
    let username = boot.as_ref().and_then(|boot| boot["user"]["name"].as_str()).unwrap_or("");
    let author = |key: &str| -> SharedString {
        let name = document[key].as_str().unwrap_or_default();
        if !name.is_empty() && name == username { "You".into() } else { name.into() }
    };
    app.set_frappe_form_modified_by(author("modified_by"));
    app.set_frappe_form_created_by(author("owner"));
    let show_avatar = form_image_field(&meta).is_some();
    app.set_frappe_show_avatar(show_avatar);
    let avatar = (|| {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(&extras.avatar_bytes))
            .with_guessed_format().ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        reader.limits(limits);
        reader.decode().ok()
    })().map(|image| {
        let pixels = image.thumbnail(160, 160).into_rgba8();
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            pixels.as_raw(), pixels.width(), pixels.height(),
        );
        slint::Image::from_rgba8(buffer)
    });
    app.set_frappe_form_has_avatar_image(avatar.is_some());
    app.set_frappe_form_avatar_image(avatar.unwrap_or_default());
    let words = title.split_whitespace().filter_map(|word| word.chars().next()).take(2).collect::<Vec<_>>();
    let initials = if words.len() > 1 { words.into_iter().collect::<String>().to_uppercase() }
        else { words.into_iter().collect::<String>() };
    app.set_frappe_avatar_text(initials.into());
    app.set_frappe_user_initial(username.chars().next().unwrap_or('A').to_uppercase().collect::<String>().into());
    let sidebar_items = {
        let app_name = frappe_app_for_shell(boot.as_ref(), &module);
        frappe_sidebar_nav_items(boot.as_ref(), &module, &doctype, |icon_name| {
            frappe_icon_image(state, &app_name, icon_name)
        })
    };
    app.set_frappe_dock_items(slint_model(frappe_dock_items(
        boot.as_ref(),
        &module,
        state,
    )));
    let nav_rows = if sidebar_items.is_empty() {
        state
            .frappe_doctypes
            .iter()
            .enumerate()
            .map(|(index, label)| {
                (
                    FrappeNavItem {
                        label: label.clone().into(),
                        active: index == state.frappe_active_doctype,
                        level: 0,
                        section: false,
                        icon: slint::Image::default(),
                    },
                    Some(label.clone()),
                )
            })
            .collect::<Vec<_>>()
    } else {
        sidebar_items
    };
    state.frappe_nav_targets = nav_rows.iter().map(|(_, target)| target.clone()).collect();
    app.set_frappe_nav_items(slint_model(
        nav_rows.into_iter().map(|(item, _)| item).collect(),
    ));
    replace_model_if_changed(app.get_frappe_form_tabs(), tabs, |model| app.set_frappe_form_tabs(model));
    app.set_frappe_dashboard_groups(slint_model(dashboard_groups));
    replace_model_if_changed(app.get_frappe_dashboard_links(), dashboard_links, |model| {
        app.set_frappe_dashboard_links(model);
    });
    replace_model_if_changed(app.get_frappe_dashboard_indicators(), dashboard_indicators, |model| {
        app.set_frappe_dashboard_indicators(model);
    });
    app.set_frappe_heatmap_cells(slint_model(heatmap_cells));
    app.set_frappe_heatmap_months(slint_model(heatmap_months));
    app.set_frappe_heatmap_message(heatmap_message.into());
    app.set_frappe_heatmap_message_y(heatmap_message_y);
    app.set_frappe_dashboard_border_y(dashboard_border_y);
    let labels = if doctype == payment_reconciliation::DOCTYPE { Vec::new() } else { frappe_custom_action_labels(&meta, &document) };
    let widths = labels.iter().map(|label| frappe_custom_action_width(label)).collect::<Vec<_>>();
    let total_width = widths.iter().sum::<f32>() + widths.len().saturating_sub(1) as f32 * 10.0;
    let navigation_start = crate::frappe_custom_action_navigation_start(form_can_write && !form_js_disabled && !form_js_save_disabled);
    let mut custom_action_x = navigation_start - 10.0 - total_width;
    let custom_actions: Vec<FrappeCustomAction> = labels
        .into_iter()
        .zip(widths)
        .map(|(label, width)| {
            let action = FrappeCustomAction { label: label.into(), x: custom_action_x, width };
            custom_action_x += width + 10.0;
            action
        })
        .collect();
    app.set_frappe_custom_actions(slint_model(custom_actions));
    app.set_frappe_section_breaks(slint_model(section_breaks));
    app.set_frappe_form_sections(slint_model(sections));
    app.set_frappe_form_dirty((is_unsaved_new || state.frappe_form_dirty) && doctype != payment_reconciliation::DOCTYPE);
    if preserve_editors {
        update_form_fields(app, fields);
    } else {
        app.set_frappe_form_fields(slint_model(fields));
    }
    app.set_frappe_description_blocks(slint_model(description_blocks));
    replace_model_if_changed(app.get_frappe_child_tables(), child_tables, |model| app.set_frappe_child_tables(model));
    app.set_frappe_child_columns(slint_model(child_columns));
    replace_model_if_changed(app.get_frappe_child_cells(), child_cells, |model| app.set_frappe_child_cells(model));
    replace_model_if_changed(app.get_frappe_child_rows(), child_rows, |model| app.set_frappe_child_rows(model));
}


pub(crate) fn show_form_pick_document_empty_state(
    app: &AppWindow,
    state: &mut PilotState,
    doctype: &str,
) {
    state.frappe_current_document.clear();
    state.frappe_current_document_payload = None;
    state.frappe_form_dirty = false;
    app.set_frappe_form_tags(slint_model(Vec::<SharedString>::new()));
    app.set_frappe_doctype_title(doctype.into());
    app.set_frappe_document_title(format!("Pick a {doctype}").into());
    app.set_frappe_document_name("".into());
    app.set_frappe_document_doctype("".into());
    app.set_frappe_status_text("".into());
    app.set_frappe_form_custom_buttons(Default::default());
    app.set_frappe_form_view_actions(Default::default());
    app.set_frappe_form_create_actions(Default::default());
    app.set_frappe_form_grouped_actions(Default::default());
    app.set_frappe_form_status_actions(Default::default());
    app.set_frappe_form_source_actions(Default::default());
    app.set_frappe_form_new(false);
    app.set_frappe_form_single(false);
    app.set_frappe_form_save_failed(false);
    app.set_frappe_form_actions(slint_model(Vec::<SharedString>::new()));
    app.set_frappe_banner_text("Open a document from the list, or create a new one.".into());
    app.set_frappe_show_submit_banner(false);
    app.set_frappe_show_primary_action(false);
    app.set_frappe_show_primary_action(false);
    app.set_frappe_form_dirty(false);
    app.set_frappe_show_form_sidebar(false);
    app.set_frappe_modified_text("".into());
    app.set_frappe_created_text("".into());
    app.set_frappe_content_height(640.0);
    app.set_frappe_activity_y(140.0);
    app.set_status_text(format!("Choose a {doctype} document").into());
    app.set_frappe_form_tabs(slint_model(Vec::<FrappeFormTab>::new()));
    app.set_frappe_party_item_rule_search_y(-1.0);
    app.set_frappe_party_item_rule_query("".into());
    app.set_frappe_form_panels(slint_model(Vec::<FrappeFormPanel>::new()));
    app.set_frappe_form_has_avatar_image(false);
    app.set_frappe_form_avatar_image(slint::Image::default());
    app.set_frappe_dashboard_groups(slint_model(Vec::<FrappeDashboardGroup>::new()));
    app.set_frappe_dashboard_links(slint_model(Vec::<FrappeDashboardLink>::new()));
    app.set_frappe_dashboard_indicators(slint_model(Vec::<FrappeDashboardIndicator>::new()));
    app.set_frappe_heatmap_cells(slint_model(Vec::<FrappeHeatmapCell>::new()));
    app.set_frappe_heatmap_months(slint_model(Vec::<FrappeHeatmapMonth>::new()));
    app.set_frappe_heatmap_message("".into());
    app.set_frappe_custom_actions(slint_model(Vec::<FrappeCustomAction>::new()));
    app.set_frappe_section_breaks(slint_model(Vec::<FrappeSectionBreak>::new()));
    app.set_frappe_form_sections(slint_model(Vec::<FrappeSection>::new()));
    app.set_frappe_form_fields(slint_model(Vec::<FrappeField>::new()));
    app.set_frappe_description_blocks(slint_model(Vec::<FrappeDescriptionBlock>::new()));
    app.set_frappe_child_tables(slint_model(Vec::<FrappeChildTable>::new()));
    app.set_frappe_child_columns(slint_model(Vec::<FrappeChildColumn>::new()));
    app.set_frappe_child_cells(slint_model(Vec::<FrappeChildCell>::new()));
    app.set_frappe_child_rows(slint_model(Vec::<FrappeChildRow>::new()));
    app.set_frappe_timeline_entries(slint_model(Vec::<FrappeTimelineEntry>::new()));
}

#[cfg(test)]
#[path = "form_extras_load_tests.rs"]
mod form_extras_load_tests;

#[cfg(test)]
mod form_write_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn child_grid_displays_row_and_parent_currency_without_changing_edit_values() {
        let parent = json!({
            "company": "Branch Company", "currency": "USD",
            "items": [
                {"rate": 38.09, "amount": -38.09, "base_amount": -152.36, "unconfigured": 2},
                {"currency": "EUR", "rate": 5, "amount": 10},
                {"currency": " ", "rate": 7}
            ]
        });
        let boot = json!({"docs": [
            {"doctype": ":Company", "name": "Branch Company", "default_currency": "GBP"},
            {"doctype": ":Currency", "name": "USD", "symbol": "$"},
            {"doctype": ":Currency", "name": "EUR", "symbol": "€"},
            {"doctype": ":Currency", "name": "GBP", "symbol": "£"}
        ]});
        let meta = json!({"docs": [{"name": "Sales Invoice Item", "fields": [
            {"fieldname": "rate", "fieldtype": "Currency", "options": "currency", "in_list_view": 1},
            {"fieldname": "amount", "fieldtype": "Currency", "options": "currency", "in_list_view": 1},
            {"fieldname": "base_amount", "fieldtype": "Currency", "options": "Company:company:default_currency", "in_list_view": 1},
            {"fieldname": "unconfigured", "fieldtype": "Currency", "in_list_view": 1}
        ]}]});
        let defaults = crate::SysDefaults {
            default_currency: "INR".into(),
            currency_symbol: "₹".into(),
            ..Default::default()
        };
        let mut cells = Vec::new();
        let mut state = PilotState::default();
        state.sysdefaults = defaults;
        append_frappe_child_table(
            &json!({"fieldname": "items", "options": "Sales Invoice Item"}),
            0.0, 0.0, 700.0, &meta, &parent,
            &mut Vec::new(), &mut Vec::new(), &mut cells, &mut Vec::new(),
            &std::collections::HashMap::new(),
            &state.sysdefaults,
            |row, options| (
                super::super::boot::frappe_currency_code(Some(&boot), row, &parent, options, &state.sysdefaults.default_currency).to_owned(),
                frappe_currency_symbol_for_field(&state, Some(&boot), row, &parent, options, &state.sysdefaults.default_currency),
            ),
            true,
        );
        let cell = |row, key| cells.iter().find(|cell| cell.row_index == row && cell.field_key.as_str() == key).unwrap();
        assert_eq!(cell(0, "rate").text.as_str(), "$ 38.09");
        assert_eq!(cell(0, "amount").text.as_str(), "$ -38.09");
        assert_eq!(cell(0, "amount").value.as_str(), "-38.09");
        assert_eq!(cell(0, "base_amount").text.as_str(), "£ -152.36");
        assert_eq!(cell(0, "unconfigured").text.as_str(), "£ 2.00");
        assert_eq!(cell(1, "rate").text.as_str(), "€ 5.00");
        assert_eq!(cell(1, "amount").text.as_str(), "€ 10.00");
        assert_eq!(cell(2, "rate").text.as_str(), "$ 7.00");
        assert!(cell(2, "amount").text.is_empty());
    }

    #[test]
    fn child_grid_script_in_list_view_overrides_replace_metadata_defaults() {
        let meta = json!({
            "__js": r#"
frappe.ui.form.on("Test Doc", {
    refresh: function(frm) {
        frm.fields_dict["items"].grid.update_docfield_property("revealed_column", "in_list_view", true);
        frm.fields_dict["items"].grid.update_docfield_property("hidden_by_script", "in_list_view", false);
        frm.fields_dict["items"].grid.update_docfield_property("hidden_field", "in_list_view", true);
    },
});
"#,
            "docs": [{"name": "Test Child", "fields": [
                {"fieldname": "revealed_column", "label": "Revealed Column", "fieldtype": "Data"},
                {"fieldname": "hidden_by_script", "label": "Hidden By Script", "fieldtype": "Data", "in_list_view": 1},
                {"fieldname": "metadata_column", "label": "Metadata Column", "fieldtype": "Data", "in_list_view": 1},
                {"fieldname": "omitted_column", "label": "Omitted Column", "fieldtype": "Data"},
                {"fieldname": "hidden_field", "label": "Hidden Field", "fieldtype": "Data", "in_list_view": 1, "hidden": 1}
            ]}]
        });
        let document = json!({"items": [{"revealed_column": "shown"}]});
        let overrides = frappe_child_grid_in_list_view_overrides(&meta, None, &document);
        let mut columns = Vec::new();
        append_frappe_child_table(
            &json!({"fieldname": "items", "options": "Test Child"}),
            0.0, 0.0, 700.0, &meta, &document,
            &mut Vec::new(), &mut columns, &mut Vec::new(), &mut Vec::new(),
            &overrides,
            &crate::SysDefaults::default(),
            |_, _| ("USD".into(), "$".into()),
            true,
        );
        let labels = columns.iter().map(|column| column.label.to_string()).collect::<Vec<_>>();

        assert!(labels.iter().any(|label| label == "Revealed Column"));
        assert!(!labels.iter().any(|label| label == "Hidden By Script"));
        assert!(labels.iter().any(|label| label == "Metadata Column"));
        assert!(!labels.iter().any(|label| label == "Omitted Column"));
        assert!(!labels.iter().any(|label| label == "Hidden Field"));
    }

    #[test]
    fn child_grid_item_cells_carry_row_indicator_colors() {
        let meta = json!({"docs": [{"name": "Stock Entry Detail", "fields": [
            {"fieldname": "item_code", "fieldtype": "Link", "options": "Item", "in_list_view": 1},
            {"fieldname": "qty", "fieldtype": "Float", "in_list_view": 1}
        ]}]});
        let document = json!({
            "doctype": "Stock Entry",
            "items": [
                {"item_code": "BLUE", "qty": 1},
                {"item_code": "GREEN", "qty": 2, "actual_qty": 2, "s_warehouse": "Stores"},
                {"item_code": "ORANGE", "qty": 3, "actual_qty": 2, "s_warehouse": "Stores"},
                {"qty": 1}
            ]
        });
        let mut cells = Vec::new();
        append_frappe_child_table(
            &json!({"fieldname": "items", "options": "Stock Entry Detail"}),
            0.0, 0.0, 700.0, &meta, &document,
            &mut Vec::new(), &mut Vec::new(), &mut cells, &mut Vec::new(),
            &std::collections::HashMap::new(),
            &crate::SysDefaults::default(),
            |_, _| ("USD".into(), "$".into()),
            true,
        );
        let cell = |row, key| cells.iter().find(|cell| cell.row_index == row && cell.field_key.as_str() == key).unwrap();
        assert_eq!(cell(0, "item_code").indicator.as_str(), "blue");
        assert_eq!(cell(1, "item_code").indicator.as_str(), "green");
        assert_eq!(cell(2, "item_code").indicator.as_str(), "orange");
        assert!(cell(3, "item_code").indicator.is_empty());
        assert!(cell(0, "qty").indicator.is_empty());
    }

    #[test]
    fn stock_entry_grid_follows_desk_warehouse_visibility_script() {
        let meta = json!({
            "__js": r#"
frappe.ui.form.on("Stock Entry", {
    refresh: function(frm) {
        frm.trigger("get_items_from_transit_entry");
        frm.trigger("toggle_warehouse_fields");
    },
    get_items_from_transit_entry: function(frm) {},
    toggle_warehouse_fields(frm) {
        frm.fields_dict["items"].grid.update_docfield_property(
            "s_warehouse",
            "in_list_view",
            !["Material Receipt", "Receive from Customer"].includes(frm.doc.purpose)
        );
        frm.fields_dict["items"].grid.update_docfield_property(
            "t_warehouse",
            "in_list_view",
            !["Material Issue"].includes(frm.doc.purpose)
        );
    },
});

class StockEntryController {
    refresh() {
        erpnext.toggle_naming_series();
    }
}
"#,
            "docs": [{"name": "Stock Entry Detail", "fields": [
                {"fieldname": "s_warehouse", "label": "Source Warehouse", "fieldtype": "Link", "options": "Warehouse", "in_list_view": 1},
                {"fieldname": "t_warehouse", "label": "Target Warehouse", "fieldtype": "Link", "options": "Warehouse", "in_list_view": 1},
                {"fieldname": "item_code", "label": "Item Code", "fieldtype": "Link", "options": "Item", "in_list_view": 1, "reqd": 1},
                {"fieldname": "qty", "label": "Qty", "fieldtype": "Float", "in_list_view": 1, "reqd": 1},
                {"fieldname": "basic_rate", "label": "Basic Rate", "fieldtype": "Currency", "in_list_view": 1}
            ]}]
        });
        let table = json!({"fieldname": "items", "options": "Stock Entry Detail"});
        let grid_shape = |purpose: &str| {
            let document = json!({
                "purpose": purpose,
                "docstatus": 1,
                "items": [{"item_code": "ITEM-LONG-CODE", "qty": 2, "t_warehouse": "Stores", "basic_rate": 20}]
            });
            let overrides = frappe_child_grid_in_list_view_overrides(&meta, None, &document);
            let mut columns = Vec::new();
            let mut cells = Vec::new();
            append_frappe_child_table(
                &table, 0.0, 0.0, 870.0, &meta, &document,
                &mut Vec::new(), &mut columns, &mut cells, &mut Vec::new(),
                &overrides,
                &crate::SysDefaults::default(),
                |_, _| ("USD".into(), "$".into()),
                true,
            );
            (
                columns.iter().map(|column| column.label.to_string()).collect::<Vec<_>>(),
                cells.iter().map(|cell| cell.label.to_string()).collect::<Vec<_>>(),
                columns.iter().find(|column| column.label == "Item Code").map(|column| column.width).unwrap_or_default(),
            )
        };

        let (receipt_columns, receipt_cells, receipt_item_width) = grid_shape("Material Receipt");
        assert!(!receipt_columns.iter().any(|label| label == "Source Warehouse"));
        assert!(!receipt_cells.iter().any(|label| label == "Source Warehouse"));
        assert!(receipt_columns.iter().any(|label| label == "Target Warehouse"));
        assert!(receipt_columns.iter().any(|label| label == "Item Code"));

        let (receive_columns, _, _) = grid_shape("Receive from Customer");
        assert!(!receive_columns.iter().any(|label| label == "Source Warehouse"));
        assert!(receive_columns.iter().any(|label| label == "Target Warehouse"));

        let (issue_columns, _, _) = grid_shape("Material Issue");
        assert!(issue_columns.iter().any(|label| label == "Source Warehouse"));
        assert!(!issue_columns.iter().any(|label| label == "Target Warehouse"));

        let (transfer_columns, _, transfer_item_width) = grid_shape("Material Transfer");
        assert!(transfer_columns.iter().any(|label| label == "Source Warehouse"));
        assert!(transfer_columns.iter().any(|label| label == "Target Warehouse"));
        assert!(receipt_item_width > transfer_item_width);
    }

    #[test]
    fn form_edits_only_change_values_that_differ() {
        let mut doc = json!({"description":"Before","qty":2,"disabled":false});
        assert!(!set_edited_field(&mut doc, "description", "Text Editor", "Before"));
        assert!(!set_edited_field(&mut doc, "qty", "Float", "2.000"));
        assert!(!set_edited_field(&mut doc, "disabled", "Check", "0"));
        assert!(!set_edited_field(&mut doc, "note", "Data", ""));
        assert!(set_edited_field(&mut doc, "description", "Text Editor", "After"));
        assert_eq!(doc["description"], "After");
        assert!(!set_edited_field(&mut doc, "description", "Text Editor", "After"));
    }

    #[test]
    fn save_recovers_a_missing_clean_payload_and_protects_dirty_edits() {
        let server_doc = json!({"doctype":"Item","name":"PROBE","modified":"2026-12-02"});
        let fetched = form_document_for_save(None, false, "Item", "PROBE", || Ok(server_doc.clone()));
        assert_eq!(fetched.unwrap(), server_doc);
        let edited = json!({"doctype":"Item","name":"PROBE","description":"Pending"});
        let pending = form_document_for_save(Some(&edited), true, "Item", "PROBE",
            || panic!("A save must retain the edited document"));
        assert_eq!(pending.unwrap(), edited);
        assert!(form_document_for_save(None, true, "Item", "PROBE",
            || panic!("A readback cannot recover unrecorded edits")).is_err());
    }

    #[test]
    fn a_draft_or_another_doctype_cannot_replace_the_current_document() {
        let draft = json!({"doctype":"Item","name":"new-item-1","__islocal":1});
        assert!(form_document_matches(&draft, "Item", ""));
        assert!(!form_document_matches(&draft, "Item", "PROBE"));
        let another_doc = json!({"doctype":"ToDo","name":"PROBE"});
        assert!(!form_document_matches(&another_doc, "Item", "PROBE"));
        assert!(form_document_for_save(Some(&another_doc), true, "Item", "PROBE",
            || panic!("A different document must not be saved")).is_err());
        assert!(form_document_for_save(None, false, "Item", "PROBE",
            || Ok(another_doc)).is_err());
    }

    #[test]
    fn tags_read_the_same_csv_shape_as_desk() {
        let doc = json!({"_user_tags":",Retail,Sample"});
        let tags = frappe_form_tags(Some(&doc));
        assert_eq!(tags, [SharedString::from("Retail"), SharedString::from("Sample")]);
        assert!(frappe_form_tags(None).is_empty());
    }
}

#[cfg(test)]
mod version_value_tests {
    use super::frappe_version_value_text;
    use serde_json::json;

    #[test]
    fn version_changes_render_numbers_booleans_and_nulls() {
        assert_eq!(frappe_version_value_text(&json!(0)), "0");
        assert_eq!(frappe_version_value_text(&json!(5.0)), "5");
        assert_eq!(frappe_version_value_text(&json!(12.5)), "12.5");
        assert_eq!(frappe_version_value_text(&json!(true)), "true");
        assert_eq!(frappe_version_value_text(&json!("Draft")), "Draft");
        assert_eq!(frappe_version_value_text(&json!(null)), "");
    }
}

#[cfg(test)]
mod form_layout_tests {
    use super::frappe_build_tab_layouts;
    use serde_json::json;
    use std::collections::HashSet;

    #[test]
    fn mandatory_prompt_name_follows_local_document_state() {
        let metadata = json!({"docs": [{
            "name": "Prompted",
            "doctype": "DocType",
            "autoname": "Prompt",
            "fields": []
        }]});
        let draft = json!({"doctype": "Prompted", "name": "new-prompted-1", "__islocal": 1});
        let lines = super::frappe_missing_mandatory_lines(&metadata, "Prompted", &draft);
        assert_eq!(lines, ["Name is required."]);

        let named = json!({"doctype": "Prompted", "name": "new-prompted-1", "__islocal": 1, "__newname": "e2e-parity-prompt"});
        assert!(super::frappe_missing_mandatory_lines(&metadata, "Prompted", &named).is_empty());

        let saved = json!({"doctype": "Prompted", "name": "PROMPT-0001"});
        assert!(super::frappe_missing_mandatory_lines(&metadata, "Prompted", &saved).is_empty());
    }

    #[test]
    fn same_currency_payment_received_amount_is_left_to_server_set_received_amount() {
        let metadata = json!({"docs": [
            {"name": "Payment Entry", "doctype": "DocType", "fields": [
                {"fieldtype": "Currency", "fieldname": "received_amount", "label": "Received Amount", "reqd": 1}
            ]}
        ]});
        let same = json!({"doctype": "Payment Entry", "__islocal": 1, "payment_type": "Receive",
            "paid_from_account_currency": "USD", "paid_to_account_currency": "USD"});
        assert!(super::frappe_missing_mandatory_lines(&metadata, "Payment Entry", &same).is_empty());
        let mut cross = same.clone();
        cross["paid_to_account_currency"] = json!("EUR");
        assert_eq!(super::frappe_missing_mandatory_lines(&metadata, "Payment Entry", &cross),
            vec!["Received Amount is required.".to_owned()]);
        let mut transfer = same.clone();
        transfer["payment_type"] = json!("Internal Transfer");
        assert_eq!(super::frappe_missing_mandatory_lines(&metadata, "Payment Entry", &transfer).len(), 1);
    }

    #[test]
    fn payment_entry_exchange_rates_are_left_to_server_set_exchange_rate() {
        let metadata = json!({"docs": [
            {"name": "Payment Entry", "doctype": "DocType", "fields": [
                {"fieldtype": "Float", "fieldname": "source_exchange_rate", "label": "Exchange Rate", "reqd": 1},
                {"fieldtype": "Float", "fieldname": "target_exchange_rate", "label": "Exchange Rate", "reqd": 1}
            ]}
        ]});
        let receive = json!({"doctype": "Payment Entry", "__islocal": 1, "source_exchange_rate": 1});
        assert!(super::frappe_missing_mandatory_lines(&metadata, "Payment Entry", &receive).is_empty());
    }

    #[test]
    fn read_only_required_amounts_are_left_to_server_validation() {
        let metadata = json!({"docs": [
            {"name": "Payment Entry", "doctype": "DocType", "fields": [
                {"fieldtype": "Currency", "fieldname": "paid_amount", "label": "Paid Amount", "reqd": 1},
                {"fieldtype": "Currency", "fieldname": "base_paid_amount", "label": "Paid Amount (Company Currency)", "reqd": 1, "read_only": 1},
                {"fieldtype": "Currency", "fieldname": "base_received_amount", "label": "Received Amount (Company Currency)", "reqd": 1, "read_only": 1}
            ]}
        ]});
        let filled = json!({"doctype": "Payment Entry", "__islocal": 1, "paid_amount": 10});
        assert!(super::frappe_missing_mandatory_lines(&metadata, "Payment Entry", &filled).is_empty());
        let empty = json!({"doctype": "Payment Entry", "__islocal": 1});
        assert_eq!(super::frappe_missing_mandatory_lines(&metadata, "Payment Entry", &empty),
            vec!["Paid Amount is required.".to_owned()]);
    }

    #[test]
    fn new_sales_invoice_required_totals_do_not_block_filled_document() {
        let metadata = json!({"docs": [
            {"name": "Sales Invoice", "doctype": "DocType", "fields": [
                {"fieldtype": "Link", "fieldname": "customer", "label": "Customer", "reqd": 1},
                {"fieldtype": "Table", "fieldname": "items", "label": "Items", "options": "Sales Invoice Item", "reqd": 1},
                {"fieldtype": "Currency", "fieldname": "base_net_total", "label": "Net Total (Company Currency)", "reqd": 1, "read_only": 1},
                {"fieldtype": "Currency", "fieldname": "grand_total", "label": "Grand Total", "reqd": 1, "read_only": 1},
                {"fieldtype": "Currency", "fieldname": "base_grand_total", "label": "Grand Total (Company Currency)", "reqd": 1, "read_only": 1}
            ]},
            {"name": "Sales Invoice Item", "doctype": "DocType", "istable": 1, "fields": []}
        ]});
        let meta = super::frappe_root_meta(&metadata, "Sales Invoice").unwrap();
        let client = khitmee_erp::ErpClient::from_session_sid("http://127.0.0.1:9", "fixture").unwrap();
        let boot = json!({"user": {"defaults": {}}, "docs": []});
        let mut doc = khitmee_erp::write_path::build_new_doc("Sales Invoice", &meta, None);

        super::super::transaction_defaults::initialize(&client, &meta, &boot, None, &mut doc).unwrap();
        doc["customer"] = json!("e2e-parity-customer");
        doc["items"] = json!([{"doctype": "Sales Invoice Item", "idx": 1}]);

        assert!(super::frappe_missing_mandatory_lines(&metadata, "Sales Invoice", &doc).is_empty());
    }

    #[test]
    fn mandatory_depends_on_evaluates_parent_scope_and_js_truthiness() {
        let row = json!({"doctype": "Child", "flag": " "});
        let parent = json!({"doctype": "ToDo", "track_batch": 1});
        assert!(super::frappe_mandatory_depends_on(
            "eval:['ToDo'].includes(parent.doctype) && parent.track_batch==1",
            &row,
            &parent,
        ));
        assert!(super::frappe_mandatory_depends_on(
            "eval:in_list(['ToDo'], parent.doctype)",
            &row,
            &parent,
        ));
        assert!(super::frappe_mandatory_depends_on("flag", &row, &parent));

        let inactive_parent = json!({"doctype": "ToDo", "track_batch": 0});
        assert!(!super::frappe_mandatory_depends_on(
            "eval:['ToDo'].includes(parent.doctype) && parent.track_batch==1",
            &row,
            &inactive_parent,
        ));
    }

    #[test]
    fn mandatory_child_rows_group_consecutive_row_numbers_like_web() {
        let metadata = json!({"docs": [
            {"name": "Parented", "doctype": "DocType", "fields": [
                {"fieldtype": "Table", "fieldname": "items", "label": "Items", "options": "Parented Item"}
            ]},
            {"name": "Parented Item", "doctype": "DocType", "istable": 1, "fields": [
                {"fieldtype": "Data", "fieldname": "item_name", "label": "Item Name", "reqd": 1}
            ]}
        ]});
        let document = json!({"doctype": "Parented", "items": [
            {"doctype": "Parented Item", "idx": 1, "item_name": ""},
            {"doctype": "Parented Item", "idx": 2, "item_name": ""},
            {"doctype": "Parented Item", "idx": 3, "item_name": ""},
            {"doctype": "Parented Item", "idx": 4, "item_name": "Filled"},
            {"doctype": "Parented Item", "idx": 5, "item_name": ""}
        ]});
        assert_eq!(
            super::frappe_missing_mandatory_lines(&metadata, "Parented", &document),
            ["In Items, Item Name is required in rows 1-3 and 5."],
        );
    }

    #[test]
    fn customer_specific_items_describe_configured_rules() {
        let extras = super::FormExtras {
            party_specific_items: Some(json!([
                {"restrict_based_on": "Item", "based_on_value": "ITEM-1", "item_name": "Item One"},
                {"restrict_based_on": "Item Group", "based_on_value": "Retail"},
            ])),
            ..Default::default()
        };
        let (panels, _) = super::build_form_panels(
            &["party_specific_items_html"], "Customer", &json!({}), &json!({}), &extras, None, false, 0.0,
        );

        assert_eq!(panels.len(), 1);
        assert!(panels[0].description.contains("Item: Item One"));
        assert!(panels[0].description.contains("Item Group: Retail"));
    }

    #[test]
    fn party_items_visibility_uses_desk_read_permissions() {
        let meta = json!({
            "__js": r#"erpnext.PartyItems = class PartyItems {
                refresh() {
                    frm.toggle_display("items_tab", can.read_orders || can.read_rules);
                    frm.toggle_display("frequently_bought_html", can.read_orders);
                }
            };"#
        });
        let doc = json!({"doctype": "Customer"});
        let hidden = |can_read: &[&str]| {
            let boot = json!({"user": {"can_read": can_read}});
            super::frappe_form_js_hidden_fields(&meta, Some(&boot), &doc, None)
        };

        assert!(hidden(&["Item"]).contains("items_tab"));
        assert!(!hidden(&["Item", "Sales Order"]).contains("items_tab"));
        let rules_only = hidden(&["Party Specific Item"]);
        assert!(!rules_only.contains("items_tab"));
        assert!(rules_only.contains("frequently_bought_html"));
    }

    fn fixture_meta() -> serde_json::Value {
        json!({
            "fields": [
                {"fieldtype": "Tab Break", "fieldname": "details_tab", "label": "Details"},
                {"fieldtype": "Section Break", "fieldname": "main_section", "label": "Main"},
                {"fieldtype": "Data", "fieldname": "first", "label": "First"},
                {"fieldtype": "Column Break", "fieldname": "main_column"},
                {"fieldtype": "Int", "fieldname": "second", "label": "Second", "reqd": 1},
                {"fieldtype": "Data", "fieldname": "hidden_field", "label": "Hidden", "hidden": 1},
                {"fieldtype": "Tab Break", "fieldname": "more_tab", "label": "More"},
                {"fieldtype": "Section Break", "fieldname": "more_section", "label": "More section"},
                {"fieldtype": "Data", "fieldname": "conditional", "label": "Conditional", "depends_on": "eval:doc.show_extra==1"}
            ]
        })
    }

    #[test]
    fn layout_builder_groups_tabs_sections_and_columns_in_metadata_order() {
        let empty = HashSet::new();
        let document = json!({"show_extra": 1});
        let labels = vec!["Details".to_owned(), "More".to_owned()];
        let layouts = frappe_build_tab_layouts(
            &fixture_meta(),
            &document,
            &labels,
            false,
            false,
            &empty,
            &empty,
        );

        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].len(), 1);
        let (_, columns, tables) = &layouts[0][0];
        assert!(tables.is_empty());
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0][0].get("fieldname").and_then(|v| v.as_str()), Some("first"));
        assert_eq!(columns[1][0].get("fieldname").and_then(|v| v.as_str()), Some("second"));
        assert!(!columns.iter().flatten().any(|field| field.get("fieldname").and_then(|v| v.as_str()) == Some("hidden_field")));
        assert_eq!(layouts[1].len(), 1);
        let (_, more_columns, _) = &layouts[1][0];
        assert_eq!(more_columns[0][0].get("fieldname").and_then(|v| v.as_str()), Some("conditional"));
    }

    #[test]
    fn layout_builder_filters_false_depends_on_and_empty_sections() {
        let empty = HashSet::new();
        let document = json!({"show_extra": 0});
        let labels = vec!["Details".to_owned(), "More".to_owned()];
        let layouts = frappe_build_tab_layouts(
            &fixture_meta(),
            &document,
            &labels,
            false,
            false,
            &empty,
            &empty,
        );

        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].len(), 1);
        assert!(layouts[1].is_empty(), "dependent field is hidden, so its otherwise empty section is not built");
    }

    #[test]
    fn layout_opens_first_explicit_column_and_preserves_hidden_middle_column() {
        let meta = json!({"fields": [
            {"fieldtype":"Section Break", "fieldname":"main"},
            {"fieldtype":"Column Break", "fieldname":"left"},
            {"fieldtype":"Data", "fieldname":"customer"},
            {"fieldtype":"Column Break", "fieldname":"middle"},
            {"fieldtype":"Data", "fieldname":"company", "hidden":1},
            {"fieldtype":"Column Break", "fieldname":"right"},
            {"fieldtype":"Data", "fieldname":"date"}
        ]});
        let empty = HashSet::new();
        let layouts = frappe_build_tab_layouts(&meta, &json!({}), &[], false, true, &empty, &empty);
        let (_, columns, _) = &layouts[0][0];
        assert_eq!(columns.len(), 3);
        assert_eq!(columns[0][0]["fieldname"], "customer");
        assert!(columns[1].is_empty());
        assert_eq!(columns[2][0]["fieldname"], "date");
    }

    #[test]
    fn new_empty_transaction_projects_totals_through_read_only_visibility() {
        let meta = json!({
            "__js":"erpnext.selling.SellingController",
            "fields":[
                {"fieldtype":"Float", "fieldname":"total_qty", "read_only":1},
                {"fieldtype":"Currency", "fieldname":"total", "read_only":1},
                {"fieldtype":"Data", "fieldname":"customer_name", "read_only":1}
            ]
        });
        let draft = json!({"__islocal":1,"items":[{"qty":0}]});
        let projected = super::empty_transaction_totals(&meta, &draft).unwrap();
        assert_eq!(projected["total_qty"], 0);
        assert_eq!(projected["total"], 0);
        assert!(draft["total"].is_null());
        let empty = HashSet::new();
        let layout = frappe_build_tab_layouts(&meta, &projected, &[], false, true, &empty, &empty);
        let (_, columns, _) = &layout[0][0];
        assert_eq!(columns[0].len(), 2);
        assert!(super::empty_transaction_totals(&meta, &json!({})).is_none());
        assert!(super::empty_transaction_totals(&meta, &json!({
            "__islocal":1,"items":[{"item_code":"TEST","qty":2}]
        })).is_none());
    }

    #[test]
    fn grid_numbers_use_type_specific_precision_and_site_separators() {
        let defaults = crate::SysDefaults {
            default_currency: "EUR".into(),
            currency_symbol: "€".into(),
            number_format: "#.###,##".into(),
            currency_number_format: "#.###,##".into(),
            currency_symbol_on_right: true,
            ..Default::default()
        };
        let display = |value: &serde_json::Value, kind: &str, precision| {
            super::frappe_grid_cell_text(Some(value), kind, precision, "", &defaults,
                || ("EUR".into(), "€".into()))
        };
        assert_eq!(display(&json!(0.0), "Float", Some(3)), "0");
        assert_eq!(display(&json!(1200.0), "Float", None), "1.200");
        assert_eq!(display(&json!(1.25), "Float", None), "1,250");
        assert_eq!(display(&json!("1200.75"), "Int", None), "1200");
        assert_eq!(display(&json!(0), "Currency", None), "0,00 €");
        assert_eq!(display(&json!(1.37), "Currency", Some(1)), "1,4 €");
        assert_eq!(display(&json!(null), "Currency", None), "");
    }
}

#[cfg(test)]
#[path = "form_load_tests.rs"]
mod form_load_tests;
