use super::*;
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

pub(super) fn child_edited(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, table: &str, index: usize, field: &str,
) -> bool {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| handles_child(doc, table, field)) else { return false; };
    let Some(row) = doc[table].get(index) else { return false; };
    if table == "reorder_levels" && field == "warehouse_group" {
        if row[field].as_str().is_none_or(str::is_empty) {
            show_frappe_form_error(app, "Warehouse Group", "Please select the Warehouse first");
        }
        return true;
    }
    let (target, name, fields): (&str, &str, &[&str]) = match (table, field) {
        ("customer_items", "customer_name" | "customer_group") => ("Customer", "customer_name", &["customer_group"]),
        ("attributes", "attribute") => ("Item Attribute", "attribute", &["numeric_values", "from_range", "to_range", "increment"]),
        ("taxes", "tax_type") => ("Account", "tax_type", &["tax_rate"]),
        _ => return false,
    };
    let Some(value) = row[name].as_str().filter(|value| !value.is_empty()).map(str::to_owned) else { return true; };
    let Some(client) = state.erp_client.clone() else { return true; };
    let table = table.to_owned();
    let warn = field == "customer_group";
    let reference = row["doctype"].as_str().unwrap_or_default().to_owned();
    spawn_form_operation(app, desk, move || {
        let result = if target == "Customer" {
            client.get_method("frappe.desk.form.load.getdoc", &[("doctype", target), ("name", &value)])
                .map(|payload| payload["docs"][0].clone())
        } else {
            client.validate_link_and_fetch(target, &value, &reference, fields)
        }.map_err(|error| friendly_message(error.as_ref()))?;
        if result["name"] != value {
            return Err(format!("Could not find {target}: {value}"));
        }
        Ok((result, value))
    }, move |app, state, desk, result: Result<(Value, String), String>| match result {
        Ok((values, selected)) => {
            let Some(row) = state.frappe_current_document_payload.as_mut()
                .and_then(|doc| doc[&table].get_mut(index)).filter(|row| row[name] == selected) else { return; };
            for field in fields {
                row[*field] = values[*field].clone();
            }
            repaint_frappe_form(app, state);
            let modal = &desk.write.state.child_row_modal;
            if modal.open && modal.table_fieldname == table && modal.row_index == index {
                let meta = desk_writes::grid_fields(state, &table).map(|(_, child)| child);
                if let Some(doc) = state.frappe_current_document_payload.as_ref() {
                    desk.write.navigate_child_row_in_modal(doc, index, meta.as_ref());
                    sync_write_dialogs_to_ui(app, desk);
                }
            }
            if warn {
                show_frappe_form_error(app, "Customer Group", "Changing Customer Group for the selected Customer is not allowed.");
            }
        }
        Err(message) => show_frappe_form_error(app, "Update Item defaults", &message),
    });
    true
}

pub(super) fn apply_company_restriction(doc: &mut Value) {
    if !value_is_truthy(doc.get("restrict_to_companies")) {
        doc["allowed_companies"] = json!([]);
    }
}
