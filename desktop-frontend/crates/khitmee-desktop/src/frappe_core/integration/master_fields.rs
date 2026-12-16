use super::*;
use crate::frappe_write::state::{json_value_to_display_string, GridLinkCell};
use khitmee_erp::write_path::value_is_truthy;
use serde_json::{json, Value};

pub(super) fn restrict_to_companies(doc: &Value, field: &str) -> bool {
    field == "restrict_to_companies" && matches!(doc["doctype"].as_str(), Some("Item" | "Customer" | "Supplier"))
}

pub(super) fn initialize_child(doc: &mut Value, table: &str, index: usize) {
    if doc["doctype"] != "Item" {
        return;
    }
    match table {
        "reorder_levels" => {
            let request_type = if doc["default_material_request_type"] == "Material Transfer" {
                json!("Transfer")
            } else {
                doc["default_material_request_type"].clone()
            };
            doc[table][index]["material_request_type"] = request_type;
        }
        "customer_items" => doc[table][index]["customer_group"] = "".into(),
        _ => {}
    }
}

pub(super) fn handles_child(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == "Item" && matches!((table, field),
        ("reorder_levels", "warehouse_group") | ("customer_items", "customer_name" | "customer_group")
        | ("attributes", "attribute") | ("taxes", "tax_type"))
}

pub(super) struct PendingLink {
    cell: GridLinkCell,
    field: String,
}

pub(super) fn flush_pending_links(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    while !desk.form_draft.pending.get() {
        let Some(PendingLink { cell, field }) = desk.form_draft.pending_item_links.borrow_mut().pop_front() else { break; };
        if state.frappe_current_document_payload.as_ref().and_then(|doc| cell.row(doc)).is_some() {
            child_edited(app, state, desk, &cell.table, cell.index, &field);
        }
    }
}

pub(super) fn child_edited(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, table: &str, index: usize, field: &str,
) -> bool {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| handles_child(doc, table, field)) else { return false; };
    let Some(row) = doc[table].get(index).cloned() else { return false; };
    if table == "reorder_levels" && field == "warehouse_group" {
        if row[field].as_str().is_none_or(str::is_empty) {
            show_frappe_form_error(app, "Warehouse Group", "Please select the Warehouse first");
        }
        return true;
    }
    let (target, name, fields): (&str, &str, &[&str]) = match (table, field) {
        ("customer_items", "customer_name" | "customer_group") => ("Customer", "customer_name", &["customer_group"]),
        ("attributes", "attribute") => ("Item Attribute", "attribute",
            &["numeric_values", "from_range", "to_range", "increment", "disabled"]),
        ("taxes", "tax_type") => ("Account", "tax_type", &["tax_rate"]),
        _ => return false,
    };
    let Some(value) = row[name].as_str().filter(|value| !value.is_empty()).map(str::to_owned) else {
        // frappe/form/controls/link.js validate_link_and_fetch
        if let Some(doc) = state.frappe_current_document_payload.as_mut() {
            let row = &mut doc[table][index];
            for field in fields {
                row[*field] = json!("");
            }
        }
        let modal = &mut desk.write.state.child_row_modal;
        if modal.open && modal.table_fieldname == table && modal.row_index == index {
            for field in modal.fields.iter_mut().filter(|field| fields.contains(&field.key.as_str())) {
                field.value = String::new();
                field.checked = false;
            }
            sync_write_dialogs_to_ui(app, desk);
        }
        repaint_frappe_form(app, state);
        return true;
    };
    let Some(client) = state.erp_client.clone() else { return true; };
    let cell = GridLinkCell {
        table: table.to_owned(),
        index,
        name: row["name"].as_str().map(str::to_owned),
        revision: crate::frappe_write::child_table::child_rows_revision(),
    };
    if desk.form_draft.pending.get() {
        let mut pending = desk.form_draft.pending_item_links.borrow_mut();
        pending.retain(|link| link.cell != cell || link.field != field);
        pending.push_back(PendingLink { cell, field: field.to_owned() });
        return true;
    }
    let warn = field == "customer_group";
    let reference = row["doctype"].as_str().unwrap_or_default().to_owned();
    let page_length = state.frappe_boot.as_ref()
        .and_then(|boot| boot["sysdefaults"]["link_field_results_limit"].as_i64())
        .filter(|limit| *limit > 0).unwrap_or(10);
    let selected = value.clone();
    spawn_form_operation(app, desk, move || {
        let result = if target == "Customer" {
            client.get_method("frappe.desk.form.load.getdoc", &[("doctype", target), ("name", &value)])
                .map(|payload| payload["docs"][0].clone())
        } else if target == "Item Attribute" {
            client.validate_form_link(&json!({"doctype":target, "txt":value,
                "reference_doctype":reference, "link_fieldname":"attribute", "page_length":page_length}), fields)
        } else {
            client.validate_link_and_fetch(target, &value, &reference, fields)
        }.map_err(|error| friendly_message(error.as_ref()))?;
        if result["name"] != value {
            return Err(format!("Could not find {target}: {value}"));
        }
        Ok(result)
    }, move |app, state, desk, result: Result<Value, String>| {
        let Some(doc) = state.frappe_current_document_payload.as_mut() else { return; };
        if !cell.row(doc).is_some_and(|row| row[name] == selected) {
            return;
        }
        let values = match result {
            Ok(values) => values,
            Err(message) => {
                show_frappe_form_error(app, "Update Item defaults", &message);
                return;
            }
        };
        let row = &mut doc[&cell.table][index];
        for field in fields {
            row[*field] = values[*field].clone();
        }
        let modal = &mut desk.write.state.child_row_modal;
        if modal.open && modal.table_fieldname == cell.table && modal.row_index == index {
            for field in modal.fields.iter_mut().filter(|field| fields.contains(&field.key.as_str())) {
                field.value = json_value_to_display_string(row.get(&field.key));
                field.checked = value_is_truthy(row.get(&field.key));
            }
            sync_write_dialogs_to_ui(app, desk);
        }
        repaint_frappe_form(app, state);
        if warn {
            show_frappe_form_error(app, "Customer Group", "Changing Customer Group for the selected Customer is not allowed.");
        }
    });
    true
}

pub(super) fn apply_company_restriction(doc: &mut Value) {
    if !value_is_truthy(doc.get("restrict_to_companies")) {
        doc["allowed_companies"] = json!([]);
    }
}
