use crate::frappe_write::state::{
    coerce_field_json_value, json_value_to_display_string, DialogFieldSpec,
};
use khitmee_erp::write_path::{
    collect_no_copy_fields, default_value_for_field, extract_doctype_meta, value_is_truthy,
};
use serde_json::{json, Map, Value};
use std::cell::Cell;

thread_local! {
    static CHILD_ROWS_REVISION: Cell<u64> = const { Cell::new(0) };
}

pub fn child_rows_revision() -> u64 {
    CHILD_ROWS_REVISION.with(Cell::get)
}

const CHILD_SERVER_FIELDS: &[&str] = &[
    "name",
    "creation",
    "modified",
    "modified_by",
    "owner",
];

fn ensure_table_array<'a>(doc: &'a mut Value, table_fieldname: &str) -> Option<&'a mut Vec<Value>> {
    let obj = doc.as_object_mut()?;
    let entry = obj
        .entry(table_fieldname.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !entry.is_array() {
        *entry = Value::Array(Vec::new());
    }
    entry.as_array_mut()
}

fn renumber_child_rows(rows: &mut [Value]) {
    CHILD_ROWS_REVISION.with(|revision| revision.set(revision.get().wrapping_add(1)));
    for (index, row) in rows.iter_mut().enumerate() {
        if let Some(obj) = row.as_object_mut() {
            obj.insert("idx".to_owned(), json!(index + 1));
        }
    }
}

pub fn child_rows(doc: &Value, table_fieldname: &str) -> Vec<Value> {
    doc.get(table_fieldname)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub fn child_row_count(doc: &Value, table_fieldname: &str) -> usize {
    doc.get(table_fieldname)
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0)
}

pub fn add_child_row(
    doc: &mut Value,
    table_fieldname: &str,
    child_doctype: &str,
    child_meta: Option<&Value>,
) -> usize {
    let parent_doctype = doc
        .get("doctype")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let parent_name = doc
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let mut row = Map::new();
    row.insert("doctype".to_owned(), Value::String(child_doctype.to_owned()));
    row.insert(
        "parentfield".to_owned(),
        Value::String(table_fieldname.to_owned()),
    );
    if !parent_doctype.is_empty() {
        row.insert("parenttype".to_owned(), Value::String(parent_doctype));
    }
    if !parent_name.is_empty() {
        row.insert("parent".to_owned(), Value::String(parent_name));
    }
    row.insert("docstatus".to_owned(), json!(0));
    row.insert("__islocal".to_owned(), json!(1));
    row.insert("__unsaved".to_owned(), json!(1));

    if let Some(meta) = child_meta {
        let resolved = extract_doctype_meta(meta, child_doctype).unwrap_or_else(|| meta.clone());
        if let Some(fields) = resolved.get("fields").and_then(Value::as_array) {
            for field in fields {
                let Some(fieldname) = field.get("fieldname").and_then(Value::as_str) else {
                    continue;
                };
                if fieldname.is_empty() || row.contains_key(fieldname) {
                    continue;
                }
                if let Some(default_val) = default_value_for_field(field) {
                    row.insert(fieldname.to_owned(), default_val);
                } else if matches!(
                    field.get("fieldtype").and_then(Value::as_str),
                    Some("Int" | "Float" | "Currency" | "Percent" | "Duration")
                ) {
                    row.insert(fieldname.to_owned(), json!(0));
                }
            }
        }
    }

    let Some(rows) = ensure_table_array(doc, table_fieldname) else {
        return 0;
    };
    rows.push(Value::Object(row));
    renumber_child_rows(rows);
    rows.len() - 1
}

pub fn update_child_row_field(
    doc: &mut Value,
    table_fieldname: &str,
    row_index: usize,
    fieldname: &str,
    raw_value: &str,
    fieldtype: &str,
) -> bool {
    let Some(rows) = ensure_table_array(doc, table_fieldname) else {
        return false;
    };
    let Some(row) = rows.get_mut(row_index).and_then(Value::as_object_mut) else {
        return false;
    };
    row.insert(
        fieldname.to_owned(),
        coerce_field_json_value(fieldtype, raw_value),
    );
    true
}

pub fn delete_child_row(doc: &mut Value, table_fieldname: &str, row_index: usize) -> bool {
    let Some(rows) = ensure_table_array(doc, table_fieldname) else {
        return false;
    };
    if row_index >= rows.len() {
        return false;
    }
    rows.remove(row_index);
    renumber_child_rows(rows);
    true
}

pub fn duplicate_child_row(
    doc: &mut Value,
    table_fieldname: &str,
    row_index: usize,
    child_meta: Option<&Value>,
) -> Option<usize> {
    let no_copy = child_meta.map(collect_no_copy_fields).unwrap_or_default();
    let rows = ensure_table_array(doc, table_fieldname)?;
    let source = rows.get(row_index)?.clone();
    let mut cloned = source.as_object().cloned()?;
    for field in CHILD_SERVER_FIELDS {
        cloned.remove(*field);
    }
    for field in &no_copy {
        cloned.remove(field);
    }
    cloned.insert("__islocal".to_owned(), json!(1));
    cloned.insert("__unsaved".to_owned(), json!(1));
    cloned.insert("docstatus".to_owned(), json!(0));
    let insert_at = row_index + 1;
    rows.insert(insert_at, Value::Object(cloned));
    renumber_child_rows(rows);
    Some(insert_at)
}

pub fn reorder_child_row(
    doc: &mut Value,
    table_fieldname: &str,
    from_index: usize,
    to_index: usize,
) -> bool {
    let Some(rows) = ensure_table_array(doc, table_fieldname) else {
        return false;
    };
    if from_index >= rows.len() || to_index >= rows.len() {
        return false;
    }
    if from_index == to_index {
        return true;
    }
    let item = rows.remove(from_index);
    rows.insert(to_index, item);
    renumber_child_rows(rows);
    true
}

pub fn tax_value_editable(row: &Value, field: &str) -> Option<bool> {
    if !matches!(
        row["doctype"].as_str(),
        Some("Sales Taxes and Charges" | "Purchase Taxes and Charges")
    ) {
        return None;
    }
    match field {
        "rate" => Some(row["charge_type"] != "Actual"),
        "tax_amount" => Some(row["charge_type"] == "Actual"),
        _ => None,
    }
}

fn stock_entry_depends_visible(
    expression: &str,
    row: &Value,
    doc: &Value,
    perpetual_inventory: Option<bool>,
) -> bool {
    let expression = expression.trim();
    if expression.is_empty() {
        return true;
    }
    let expression = expression.strip_prefix("eval:").unwrap_or(expression);
    const PERPETUAL: &str = "erpnext.is_perpetual_inventory_enabled(parent.company)";
    if expression.contains("erpnext.") {
        if !expression.contains(PERPETUAL) {
            return true;
        }
        let Some(enabled) = perpetual_inventory else { return true };
        let literal = if enabled { "true" } else { "false" };
        let expression = expression
            .replace(&format!("cint({PERPETUAL})"), literal)
            .replace(PERPETUAL, literal);
        return crate::frappe_core::form::frappe_eval_condition_expression_with_parent(&expression, row, doc);
    }
    crate::frappe_core::form::frappe_eval_condition_expression_with_parent(expression, row, doc)
}

pub fn extract_child_row_fields(
    doc: &Value,
    row: &Value,
    child_meta: Option<&Value>,
    perpetual_inventory: Option<bool>,
) -> Vec<DialogFieldSpec> {
    if let Some(meta) = child_meta {
        let resolved = extract_doctype_meta(meta, "").unwrap_or_else(|| meta.clone());
        if let Some(fields) = resolved.get("fields").and_then(Value::as_array) {
            return fields
                .iter()
                .filter_map(|field| {
                    let fieldtype = field.get("fieldtype").and_then(Value::as_str).unwrap_or("");
                    if matches!(
                        fieldtype,
                        "Section Break"
                            | "Column Break"
                            | "Tab Break"
                            | "HTML"
                            | "Heading"
                    ) {
                        return None;
                    }
                    if value_is_truthy(field.get("hidden")) {
                        return None;
                    }
                    let key = field.get("fieldname").and_then(Value::as_str)?.to_owned();
                    let stock_entry_row = doc["doctype"] == "Stock Entry" && row["doctype"] == "Stock Entry Detail";
                    if stock_entry_row && field["depends_on"].as_str().is_some_and(|expression| {
                        !stock_entry_depends_visible(expression, row, doc, perpetual_inventory)
                    }) {
                        return None;
                    }
                    let locked_manual_rate = stock_entry_row && key == "basic_rate"
                        && doc["purpose"] != "Material Receipt"
                        && !value_is_truthy(row.get("set_basic_rate_manually"));
                    if key == "exchange_rate" && resolved.get("__stock_company_currency")
                        .is_some_and(|currency| row["account_currency"] == *currency)
                    {
                        return None;
                    }
                    if key.is_empty()
                        || fieldtype == "Button" && !(crate::frappe_core::integration::stock_selector::row_button(&key, &row["doctype"])
                            && (doc["doctype"] != "Sales Invoice" && doc["doctype"] != "Purchase Invoice" || value_is_truthy(doc.get("update_stock")))
                            && field["depends_on"].as_str().is_none_or(|expr| {
                                crate::frappe_core::form::frappe_eval_condition_expression_with_parent(
                                    expr.trim_start_matches("eval:"), row, doc,
                                )
                            }))
                    {
                        return None;
                    }
                    let label = field
                        .get("label")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&key)
                        .to_owned();
                    let val = row.get(&key);
                    let tax_editable = tax_value_editable(row, &key);
                    let mut options = field["options"].as_str().unwrap_or_default().to_owned();
                    if resolved["name"] == "Variant Field" && key == "field_name" && fieldtype == "Select" {
                        if let Some(current) = val.and_then(Value::as_str).filter(|value| !value.is_empty()) {
                            options.push('\n');
                            options.push_str(current);
                        }
                    }
                    Some(DialogFieldSpec {
                        key,
                        label,
                        value: json_value_to_display_string(val),
                        fieldtype: fieldtype.to_owned(),
                        options,
                        required: tax_editable.unwrap_or_else(|| value_is_truthy(field.get("reqd"))),
                        checked: value_is_truthy(val),
                        read_only: value_is_truthy(field.get("read_only")) || tax_editable == Some(false)
                            || locked_manual_rate
                            || stock_entry_row && field["read_only_depends_on"].as_str().is_some_and(|expression| {
                                let expression = expression.trim();
                                !expression.is_empty() && crate::frappe_core::form::frappe_eval_condition_expression_with_parent(
                                    expression.strip_prefix("eval:").unwrap_or(expression), row, doc,
                                )
                            }),
                        description: field
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                })
                .collect();
        }
    }

    // Fallback when child metadata is not preloaded: expose editable scalar keys from the row.
    let Some(obj) = row.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "name"
                    | "doctype"
                    | "parent"
                    | "parentfield"
                    | "parenttype"
                    | "idx"
                    | "docstatus"
                    | "creation"
                    | "modified"
                    | "modified_by"
                    | "owner"
                    | "__islocal"
                    | "__unsaved"
            )
        })
        .map(|(key, val)| DialogFieldSpec {
            key: key.clone(),
            label: key.replace('_', " "),
            value: json_value_to_display_string(Some(val)),
            fieldtype: "Data".to_owned(),
            options: String::new(),
            required: false,
            checked: value_is_truthy(Some(val)),
            read_only: false,
            description: String::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_table_crud_add_edit_duplicate_reorder_delete() {
        let child_meta = json!({
            "name": "Voucher Line",
            "fields": [
                {"fieldname": "item_code", "label": "Item", "fieldtype": "Link", "options": "Item", "reqd": 1},
                {"fieldname": "qty", "label": "Qty", "fieldtype": "Float", "default": "1"},
                {"fieldname": "rate", "label": "Rate", "fieldtype": "Currency", "default": "0"},
                {"fieldname": "no_default_qty", "label": "No Default Qty", "fieldtype": "Float"},
                {"fieldname": "batch_no", "label": "Batch", "fieldtype": "Data", "no_copy": 1}
            ]
        });
        let mut doc = json!({
            "doctype": "Voucher",
            "name": "VCH-001",
            "items": []
        });

        let idx0 = add_child_row(&mut doc, "items", "Voucher Line", Some(&child_meta));
        assert_eq!(idx0, 0);
        assert_eq!(doc["items"][0]["idx"], 1);
        assert_eq!(doc["items"][0]["qty"], 1.0);
        assert_eq!(doc["items"][0]["rate"], 0.0);
        assert_eq!(doc["items"][0]["no_default_qty"], 0.0);

        assert!(update_child_row_field(
            &mut doc,
            "items",
            0,
            "item_code",
            "ITEM-A",
            "Link"
        ));
        assert!(update_child_row_field(
            &mut doc,
            "items",
            0,
            "batch_no",
            "BATCH-9",
            "Data"
        ));

        let dup_idx = duplicate_child_row(&mut doc, "items", 0, Some(&child_meta)).expect("duplicate");
        assert_eq!(dup_idx, 1);
        assert_eq!(doc["items"].as_array().unwrap().len(), 2);
        assert_eq!(doc["items"][1]["item_code"], "ITEM-A");
        assert!(doc["items"][1].get("batch_no").is_none());
        assert_eq!(doc["items"][1]["idx"], 2);

        assert!(update_child_row_field(
            &mut doc,
            "items",
            1,
            "item_code",
            "ITEM-B",
            "Link"
        ));
        assert!(reorder_child_row(&mut doc, "items", 1, 0));
        assert_eq!(doc["items"][0]["item_code"], "ITEM-B");
        assert_eq!(doc["items"][0]["idx"], 1);
        assert_eq!(doc["items"][1]["item_code"], "ITEM-A");
        assert_eq!(doc["items"][1]["idx"], 2);

        assert!(delete_child_row(&mut doc, "items", 0));
        assert_eq!(child_row_count(&doc, "items"), 1);
        assert_eq!(doc["items"][0]["item_code"], "ITEM-A");
        assert_eq!(doc["items"][0]["idx"], 1);

        let fields = extract_child_row_fields(&doc, &doc["items"][0], Some(&child_meta), None);
        assert_eq!(fields.len(), 5);
        assert_eq!(fields[0].key, "item_code");
        assert_eq!(fields[0].value, "ITEM-A");
        assert!(fields[0].required);
    }

    #[test]
    fn editing_a_saved_child_row_does_not_mark_the_row_unsaved() {
        let mut doc = json!({
            "doctype": "Voucher",
            "name": "VCH-001",
            "items": [{"doctype": "Voucher Line", "name": "line-1", "qty": 1}]
        });
        assert!(update_child_row_field(&mut doc, "items", 0, "qty", "3", "Float"));
        assert_eq!(doc["items"][0]["qty"], 3.0);
        assert!(doc["items"][0].get("__unsaved").is_none());
    }
}
