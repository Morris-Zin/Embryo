use super::*;
use super::super::form::{refresh_frappe_form_with_document, set_form_feedback};
use crate::frappe_report::format::value_as_f64;
use crate::frappe_write::child_table::add_child_row;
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
    let payload = client.call_document_method(doc, method, &Value::Null)
        .map_err(|error| friendly_message(error.as_ref()))?;
    payload["docs"].as_array().and_then(|docs| docs.first()).cloned()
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

const CREDIT_ACTION: &str = "Set Credit Limit";
const DIRTY_CUSTOMER: &str = "Save or discard your other changes to this customer first.";

fn credit_row(doc: &Value, company: &str) -> Option<usize> {
    doc["credit_limits"].as_array()?.iter().position(|row| row["company"] == company)
}

fn credit_value(doc: &Value, company: &str) -> SharedString {
    let value = credit_row(doc, company)
        .and_then(|index| value_as_f64(&doc["credit_limits"][index]["credit_limit"]))
        .unwrap_or(0.0);
    value.to_string().into()
}

pub(super) fn open_credit_prompt(app: &AppWindow, state: &PilotState) {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| doc["doctype"] == "Customer") else { return; };
    if app.get_frappe_form_busy() || state.frappe_current_document.is_empty() {
        return;
    }
    if state.frappe_form_dirty {
        show_frappe_form_error(app, CREDIT_ACTION, DIRTY_CUSTOMER);
        return;
    }
    let Some(companies) = state.desk_loads.form_extras.as_ref()
        .and_then(|extras| extras.customer_companies.as_ref())
        .and_then(Value::as_array)
    else { return; };
    let companies = companies.iter().filter_map(|row| nonempty(row).or_else(|| nonempty(&row["company"])))
        .map(SharedString::from).collect::<Vec<_>>();
    let selected_company = state.desk_loads.form_extras.as_ref()
        .and_then(|extras| extras.party_overview.as_ref())
        .map(|overview| overview.company.as_str());
    let index = companies.iter().position(|company| Some(company.as_str()) == selected_company).unwrap_or(0);
    let Some(company) = companies.get(index).cloned() else { return; };
    app.set_customer_credit_fields(slint_model(vec![
        FrappeDialogField { key: "company".into(), label: "Company".into(), fieldtype: "Select".into(),
            select_options: slint_model(companies), select_index: index as i32, value: company.clone(), ..Default::default() },
        FrappeDialogField { key: "credit_limit".into(), label: "Credit Limit".into(), fieldtype: "Currency".into(),
            value: credit_value(doc, &company), ..Default::default() },
    ]));
    app.set_customer_credit_error("".into());
    app.set_customer_credit_open(true);
}

pub(super) fn bind_credit_prompt(
    app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>,
) {
    let weak = app.as_weak();
    let edit_state = state.clone();
    app.on_customer_credit_edited(move |key, value| {
        let app = weak.unwrap();
        let fields = app.get_customer_credit_fields();
        let (Some(mut company), Some(mut amount)) = (fields.row_data(0), fields.row_data(1)) else { return; };
        app.set_customer_credit_error("".into());
        if key == "company" {
            let Some(index) = company.select_options.iter().position(|entry| entry == value) else { return; };
            let state = edit_state.borrow();
            let Some(doc) = state.frappe_current_document_payload.as_ref() else { return; };
            company.select_index = index as i32;
            company.value = value;
            amount.value = credit_value(doc, &company.value);
            fields.set_row_data(0, company);
        } else if key == "credit_limit" {
            amount.value = value;
        }
        fields.set_row_data(1, amount);
    });
    let weak = app.as_weak();
    let state = state.clone();
    let desk = desk.clone();
    app.on_customer_credit_save(move || {
        save_credit_limit(&weak.unwrap(), &state.borrow(), &desk.borrow());
    });
}

fn save_credit_limit(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    if !app.get_customer_credit_open() || app.get_frappe_form_busy() {
        return;
    }
    if state.frappe_form_dirty {
        app.set_customer_credit_open(false);
        show_frappe_form_error(app, CREDIT_ACTION, DIRTY_CUSTOMER);
        return;
    }
    let name = state.frappe_current_document.clone();
    let Some(mut doc) = state.frappe_current_document_payload.as_ref()
        .filter(|doc| doc["doctype"] == "Customer" && doc["name"] == name).cloned()
    else { return; };
    let fields = app.get_customer_credit_fields();
    let (Some(company), Some(amount)) = (fields.row_data(0), fields.row_data(1)) else { return; };
    let entered = amount.value.trim();
    let limit = if entered.is_empty() { Some(0.0) } else {
        value_as_f64(&Value::String(entered.to_owned())).filter(|value| value.is_finite())
    };
    let Some(limit) = limit else {
        app.set_customer_credit_error("Enter a valid credit limit.".into());
        return;
    };
    let Some(client) = state.erp_client.clone() else { return; };
    app.set_customer_credit_open(false);
    let index = credit_row(&doc, &company.value)
        .unwrap_or_else(|| add_child_row(&mut doc, "credit_limits", "Customer Credit Limit", None));
    doc["credit_limits"][index]["company"] = company.value.as_str().into();
    doc["credit_limits"][index]["credit_limit"] = limit.into();
    doc["__unsaved"] = 1.into();
    spawn_form_write(app, desk, move || {
        let saved = khitmee_erp::views::retry_when_busy(|| client.savedocs(&doc, "Save"))
            .map_err(|error| friendly_message(error.as_ref()))?;
        if saved["doctype"] != "Customer" || saved["name"] != name {
            return Err("The server did not return the saved customer.".into());
        }
        Ok((("Customer".into(), name), saved))
    }, |app, state, _, result| match result {
        Ok(doc) => {
            let name = state.frappe_current_document.clone();
            state.frappe_current_document_payload = Some(doc.clone());
            refresh_frappe_form_with_document(app, state, &name, Some(doc));
            set_form_feedback(app, state, "Credit limit updated");
            show_alert("Credit limit updated", "green");
        }
        Err(message) => show_frappe_form_error(app, CREDIT_ACTION, &message),
    });
}
