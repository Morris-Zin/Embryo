use super::*;
use crate::frappe_core::transaction_totals::TransactionSettings;
use crate::frappe_write::{child_table::add_child_row, state::QuickEntryState};
use serde_json::{Value, json};

pub(in crate::frappe_core) const LABEL: &str = "Bill of Materials";
pub(super) const TITLE: &str = "Get Items from BOM";
const METHOD: &str = "erpnext.manufacturing.doctype.bom.bom.get_bom_items";

pub(in crate::frappe_core) fn visible(doc: &Value) -> bool {
    doc["doctype"] == "Stock Entry" && doc["docstatus"] == 0
        && matches!(doc["purpose"].as_str(), Some("Material Issue" | "Material Receipt" | "Material Transfer" | "Send to Subcontractor"))
        && !crate::frappe_core::form::frappe_truthy(doc.get("subcontracting_inward_order"))
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| visible(doc)) else { return };
    if desk.write.state.quick_entry.open || app.get_frappe_form_busy() { return; }
    let mut fields = vec![field("bom", "BOM", "Link", "BOM", true)];
    if doc["purpose"] != "Material Receipt" {
        fields.push(field("source_warehouse", "Source Warehouse", "Link", "Warehouse", false));
    }
    if doc["purpose"] != "Material Issue" {
        fields.push(field("target_warehouse", "Target Warehouse", "Link", "Warehouse", false));
    }
    fields.push(field("qty", "Quantity", "Float", "", true));
    fields.push(field("fetch_exploded", "Fetch exploded BOM (including sub-assemblies)", "Check", "", false));
    let mut prompt = QuickEntryState { open: true, doctype: TITLE.into(), fields, draft_doc: json!({}), ..Default::default() };
    prompt.update_field("qty", "1");
    prompt.update_field("fetch_exploded", "1");
    desk.write.state.quick_entry = prompt;
    sync_write_dialogs_to_ui(app, desk);
}

fn field(key: &str, label: &str, fieldtype: &str, options: &str, required: bool) -> DialogFieldSpec {
    DialogFieldSpec {
        key: key.into(), label: label.into(), fieldtype: fieldtype.into(), options: options.into(), required,
        value: String::new(), checked: false, read_only: false, description: String::new(),
    }
}

pub(super) fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) {
    let (Some(client), Some(mut draft)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone().filter(visible)) else { return };
    let prompt = &mut desk.write.state.quick_entry;
    if !prompt.open || prompt.busy { return; }
    let mut args = json!({});
    for field in &prompt.fields {
        let value = &prompt.draft_doc[&field.key];
        if !value.is_null() && !value.as_str().is_some_and(|s| s.trim().is_empty()) {
            args[&field.key] = value.clone();
        }
    }
    let error = if args["bom"].is_null() {
        "BOM is required."
    } else if args["qty"].as_f64().is_none() {
        "Enter a valid quantity."
    } else if !crate::frappe_core::form::frappe_truthy(draft.get("company")) {
        "Company field is required."
    } else {
        ""
    };
    if !error.is_empty() {
        prompt.error_message = error.into();
        sync_write_dialogs_to_ui(app, desk);
        return;
    }
    args["company"] = draft["company"].clone();
    let original = draft.clone();
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Stock Entry").cloned();
    let child = desk_writes::grid_fields(state, "items").map(|(_, child)| child);
    if spawn_form_operation(app, desk, move || {
        let items = client.post_method(METHOD, &args).map_err(|error| friendly_message(error.as_ref()))?;
        let items = items.as_array().ok_or_else(|| "BOM does not contain any stock item".to_owned())?;
        if let Some(rows) = draft["items"].as_array_mut() {
            if rows.first().is_some_and(|row| !crate::frappe_core::form::frappe_truthy(row.get("item_code"))) {
                rows.remove(0);
            }
        }
        let settings = TransactionSettings { defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref() };
        let precision = settings.precision(&draft);
        for item in items {
            let index = add_child_row(&mut draft, "items", "Stock Entry Detail", child.as_ref());
            let row = &mut draft["items"][index];
            for key in ["item_code", "item_name", "item_group", "stock_uom", "qty", "expense_account", "project"] {
                row[key] = item[key].clone();
            }
            row["uom"] = item["stock_uom"].clone();
            row["s_warehouse"] = args["source_warehouse"].clone();
            row["t_warehouse"] = args["target_warehouse"].clone();
            row["conversion_factor"] = if crate::frappe_core::form::frappe_truthy(item.get("conversion_factor")) {
                item["conversion_factor"].clone()
            } else {
                json!(1)
            };
            super::stock_entry::edit_row(&client, &mut draft, index, "conversion_factor", &precision)?;
        }
        Ok(draft)
    }, move |app, state, desk, result: Result<Value, String>| {
        let prompt = &mut desk.write.state.quick_entry;
        prompt.busy = false;
        match result {
            Ok(draft) if state.frappe_current_document_payload.as_ref() == Some(&original) => {
                prompt.close();
                state.frappe_current_document_payload = Some(draft);
                state.frappe_form_dirty = true;
                crate::frappe_core::form::repaint_frappe_form(app, state);
            }
            Ok(_) => prompt.error_message = "The form changed. Fetch BOM items again.".into(),
            Err(error) => prompt.error_message = error,
        }
        sync_write_dialogs_to_ui(app, desk);
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, run_ui};

    #[test]
    fn stock_entry_bom_appends_valued_components_to_the_current_draft() {
        const FETCH: &str = "POST /api/method/erpnext.manufacturing.doctype.bom.bom.get_bom_items";
        const RATE: &str = "POST /api/method/erpnext.stock.utils.get_incoming_rate";
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                FETCH => DeskReply::json(json!({"message": [{
                    "item_code": "PART", "item_name": "Part", "item_group": "Parts", "stock_uom": "Nos",
                    "qty": 6, "expense_account": "Expense", "project": "P1"
                }]})),
                RATE => DeskReply::json(json!({"message": 12.25})),
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Stock Entry".into() });
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Stock Entry".into()];
                state.frappe_current_document = "new-stock-entry-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Stock Entry", "name": "new-stock-entry-1", "__islocal": 1,
                    "docstatus": 0, "company": "Co", "purpose": "Material Issue",
                    "posting_date": "2026-12-09", "posting_time": "09:30:00",
                    "items": [{"qty": 1}, {"item_code": "KEEP", "qty": 2}]
                }));
            }
            app.invoke_frappe_action_selected("Bill of Materials".into());
            assert!(app.get_quick_entry_open());
            assert!(app.get_quick_entry_fields().iter().all(|field| field.key != "target_warehouse"));
            for (key, value) in [("bom", "BOM-1"), ("qty", "3"), ("source_warehouse", "Stores")] {
                app.invoke_quick_entry_field_edited(key.into(), value.into());
            }
            app.invoke_quick_entry_save_clicked();
            events.until("BOM components", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            let rows = doc["items"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["item_code"], "KEEP");
            assert_eq!(rows[1]["item_code"], "PART");
            assert_eq!(rows[1]["transfer_qty"].as_f64(), Some(6.0));
            assert_eq!(rows[1]["basic_amount"], 73.5);
            assert!(state.frappe_form_dirty);
            let requests = server.requests.lock().unwrap();
            let request = requests.iter().find(|request| request.route == FETCH).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                "bom": "BOM-1", "company": "Co", "qty": 3.0, "fetch_exploded": 1, "source_warehouse": "Stores"
            }));
            let rate = requests.iter().find(|request| request.route == RATE).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&rate.body).unwrap(), json!({"args": {
                "item_code": "PART", "company": "Co", "posting_date": "2026-12-09", "posting_time": "09:30:00",
                "warehouse": "Stores", "qty": -6.0, "voucher_type": "Stock Entry",
                "voucher_no": rows[1]["name"], "allow_zero_valuation": 1
            }}));
        });
    }
}
