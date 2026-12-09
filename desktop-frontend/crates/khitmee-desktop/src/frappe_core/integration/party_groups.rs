use super::*;
use serde_json::Value;

fn group_action(doctype: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match doctype {
        "Customer" => Some(("customer_group", "get_customer_group_details", "Get Customer Group Details")),
        "Supplier" => Some(("supplier_group", "get_supplier_group_details", "Get Supplier Group Details")),
        _ => None,
    }
}

pub(in crate::frappe_core) fn action_label(doc: &Value) -> Option<&'static str> {
    let (field, _, label) = group_action(doc["doctype"].as_str()?)?;
    nonempty(&doc[field]).map(|_| label)
}

pub(super) fn run_result(client: &ErpClient, doc: &Value, method: &str) -> Result<Value, String> {
    client.run_document_method(doc, method)
        .map_err(|error| friendly_message(error.as_ref()))?
        .filter(|result| result["doctype"] == doc["doctype"] && result["name"] == doc["name"])
        .ok_or_else(|| "The server did not return the party document.".into())
}

pub(super) fn supplier_group_edited(doc: &Value, field: &str) -> bool {
    doc["doctype"] == "Supplier" && field == "supplier_group"
}

pub(super) fn set_supplier_defaults(client: &ErpClient, doc: &mut Value) -> Result<(), String> {
    if nonempty(&doc["supplier_group"]).is_some() {
        doc["__unsaved"] = 1.into();
        *doc = run_result(client, doc, "get_supplier_group_details")?;
    }
    Ok(())
}

pub(super) fn invoke(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, action: &str) -> bool {
    let doctype = active_frappe_doctype(state);
    let Some((_, method, label)) = group_action(doctype).filter(|(_, _, label)| *label == action) else {
        return false;
    };
    let Some(mut doc) = state.frappe_current_document_payload.as_ref().filter(|doc| action_label(doc) == Some(label)).cloned() else {
        return true;
    };
    let Some(client) = state.erp_client.clone() else { return true; };
    let name = state.frappe_current_document.clone();
    if name.is_empty() {
        return true;
    }
    if state.frappe_form_dirty {
        doc["__unsaved"] = 1.into();
    }
    let persisted = doctype == "Customer";
    spawn_form_job(app, desk, move || {
        let result = run_result(&client, &doc, method);
        let write_target = (persisted && result.is_ok()).then(|| ("Customer".into(), name));
        (result, write_target)
    }, move |app, state, _, result| match result {
        Ok(doc) => {
            state.frappe_form_dirty = !persisted;
            app.set_frappe_form_dirty(!persisted);
            state.frappe_current_document_payload = Some(doc.clone());
            let name = state.frappe_current_document.clone();
            super::super::form::refresh_frappe_form_with_document(app, state, &name, Some(doc));
        }
        Err(message) => show_frappe_form_error(app, label, &message),
    });
    true
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}
