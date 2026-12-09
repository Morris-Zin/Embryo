use super::*;
use crate::frappe_report::format::value_as_f64;
use khitmee_erp::write_path::value_is_truthy;
use serde_json::{json, Value};

pub(in crate::frappe_core) const OPENING: &str = "Set Opening Stock";

pub(in crate::frappe_core) fn can_open(doc: &Value, boot: Option<&Value>, onload: &Value) -> bool {
    opening_permission(doc, boot) && !value_is_truthy(onload.get("stock_exists"))
}

fn opening_permission(doc: &Value, boot: Option<&Value>) -> bool {
    doc["doctype"] == "Item" && value_is_truthy(doc.get("is_stock_item"))
        && frappe_boot_user_can(boot, "can_create", "Stock Entry")
        && frappe_boot_user_can(boot, "can_write", "Stock Entry")
}

pub(in crate::frappe_core) fn preload_onload(
    client: &ErpClient, doc: &Value, boot: Option<&Value>,
) -> Option<Value> {
    if !opening_permission(doc, boot) || doc["__onload"].is_object() {
        return None;
    }
    let name = doc["name"].as_str()?;
    let reply = client.get_method("frappe.desk.form.load.getdoc", &[("doctype", "Item"), ("name", name)]).ok()?;
    let onload = &reply["docs"][0]["__onload"];
    onload.is_object().then(|| onload.clone())
}

fn cached_onload<'a>(state: &'a PilotState, doc: &'a Value) -> Option<&'a Value> {
    doc.get("__onload").filter(|onload| onload.is_object())
        .or_else(|| state.desk_loads.form_extras.as_ref().and_then(|extras| extras.onload.as_ref()))
}

fn load_onload(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers,
    complete: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, Value) + Send + 'static,
) {
    let name = state.frappe_current_document.clone();
    let Some(client) = state.erp_client.clone() else { return; };
    spawn_form_operation(app, desk, move || {
        client.load_doc_with_info("Item", &name).map(|bundle| bundle.doc["__onload"].clone())
            .map_err(|error| friendly_message(error.as_ref()))
    }, move |app, state, desk, result| match result {
        Ok(onload) if onload.is_object() => complete(app, state, desk, onload),
        Ok(_) => show_frappe_form_error(app, "Item", "The server did not return the item's stock status."),
        Err(message) => show_frappe_form_error(app, "Item", &message),
    });
}

pub(super) fn open(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return; };
    if state.frappe_current_document.is_empty() || !can_open(doc, state.frappe_boot.as_ref(), &doc["__onload"]) {
        return;
    }
    if let Some(onload) = cached_onload(state, doc).cloned() {
        open_loaded(app, state, desk, onload);
    } else {
        load_onload(app, state, desk, open_loaded);
    }
}

fn open_loaded(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, onload: Value) {
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return; };
    doc["__onload"] = onload;
    if !can_open(doc, state.frappe_boot.as_ref(), &doc["__onload"]) {
        repaint_frappe_form(app, state);
        show_frappe_form_error(app, OPENING, "Stock transactions already exist for this item.");
        return;
    }
    if value_is_truthy(doc.get("has_serial_no")) || value_is_truthy(doc.get("has_batch_no")) {
        full_form(app, state, desk);
        return;
    }
    let companies: Vec<SharedString> = doc["item_defaults"].as_array().into_iter().flatten()
        .filter_map(|row| row["company"].as_str().filter(|company| !company.is_empty()))
        .map(SharedString::from).collect();
    let Some(first) = companies.first().cloned() else {
        show_frappe_form_error(app, "No Company Found", "Please add at least one row in Item Defaults with a Company before setting opening stock.");
        return;
    };
    let warehouse = warehouse(doc, &first);
    let qty = value_as_f64(&doc["opening_stock"]).filter(|qty| *qty != 0.0).unwrap_or(1.0);
    let rate = value_as_f64(&doc["valuation_rate"]).unwrap_or_default();
    app.set_item_opening_stock_fields(slint_model(vec![
        FrappeDialogField { key: "company".into(), label: "Company".into(), fieldtype: "Select".into(),
            value: first, select_options: slint_model(companies), required: true, ..Default::default() },
        FrappeDialogField { key: "warehouse".into(), label: "Default Warehouse".into(), fieldtype: "Data".into(),
            value: warehouse.into(), read_only: true, ..Default::default() },
        FrappeDialogField { key: "qty".into(), label: "Opening Stock".into(), fieldtype: "Float".into(),
            value: qty.to_string().into(), required: true, ..Default::default() },
        FrappeDialogField { key: "valuation_rate".into(), label: "Valuation Rate".into(), fieldtype: "Currency".into(),
            value: rate.to_string().into(), description: "Leave as 0 to allow zero valuation rate.".into(), ..Default::default() },
    ]));
    app.set_item_opening_stock_error("".into());
    app.set_item_opening_stock_open(true);
}

fn warehouse<'a>(doc: &'a Value, company: &str) -> &'a str {
    doc["item_defaults"].as_array().into_iter().flatten().find(|row| row["company"] == company)
        .and_then(|row| row["default_warehouse"].as_str()).unwrap_or_default()
}

fn full_form(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return; };
    let boot = state.frappe_boot.as_ref().unwrap_or(&Value::Null);
    let company = super::super::transaction_defaults::user_default(&boot["user"]["defaults"]["company"])
        .or_else(|| boot["sysdefaults"]["company"].as_str()).unwrap_or_default();
    let mut row = json!({"doctype": "Stock Reconciliation Item", "item_code": doc["name"], "idx": 1,
        "parenttype": "Stock Reconciliation", "parentfield": "items", "__islocal": 1, "__unsaved": 1});
    let default_warehouse = warehouse(doc, company);
    if !default_warehouse.is_empty() {
        row["warehouse"] = default_warehouse.into();
    }
    let mut seed = json!({"doctype": "Stock Reconciliation", "docstatus": 0, "purpose": "Opening Stock", "items": [row]});
    if !company.is_empty() {
        seed["company"] = company.into();
    }
    app.set_item_opening_stock_open(false);
    desk_writes::open_new_form(app, state, desk, "Stock Reconciliation".into(), Some(seed));
}

pub(super) fn valuation_edited(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, key: &str, value: &str,
) -> bool {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| {
        doc["doctype"] == "Item" && !state.frappe_current_document.is_empty()
            && key == "valuation_method" && value == "Moving Average" && doc[key] != value
    }) else { return false; };
    if let Some(onload) = cached_onload(state, doc) {
        if valuation_warning(app, onload) {
            return true;
        }
        return false;
    }
    load_onload(app, state, desk, |app, state, _, onload| {
        if let Some(doc) = state.frappe_current_document_payload.as_mut() {
            doc["__onload"] = onload.clone();
        }
        if !valuation_warning(app, &onload) {
            edit_frappe_form_field(app, state, "valuation_method", "Select", "Moving Average");
            repaint_frappe_form(app, state);
        }
    });
    true
}

fn valuation_warning(app: &AppWindow, onload: &Value) -> bool {
    if value_is_truthy(onload.get("stock_exists")) {
        if let Some(original) = onload["current_valuation_method"].as_str().filter(|value| *value != "Moving Average") {
            app.set_item_valuation_cancel_value(original.into());
            return true;
        }
    }
    false
}

pub(super) fn bind(app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>) {
    let weak = app.as_weak();
    let valuation_state = state.clone();
    app.on_item_valuation_decided(move |confirmed| {
        let app = weak.unwrap();
        let original = app.get_item_valuation_cancel_value();
        if original.is_empty() {
            return;
        }
        app.set_item_valuation_cancel_value("".into());
        let value = if confirmed { "Moving Average" } else { original.as_str() };
        let mut state = valuation_state.borrow_mut();
        edit_frappe_form_field(&app, &mut state, "valuation_method", "Select", value);
        repaint_frappe_form(&app, &mut state);
    });
    let weak = app.as_weak();
    let edit_state = state.clone();
    app.on_item_opening_stock_edited(move |key, value| {
        let fields = weak.unwrap().get_item_opening_stock_fields();
        let Some(index) = fields.iter().position(|field| field.key == key && !field.read_only) else { return; };
        let Some(mut field) = fields.row_data(index) else { return; };
        if key == "company" {
            let Some(choice) = field.select_options.iter().position(|company| company == value) else { return; };
            field.select_index = choice as i32;
            if let Some(doc) = edit_state.borrow().frappe_current_document_payload.as_ref() {
                if let Some(mut target) = fields.row_data(1) {
                    target.value = warehouse(doc, &value).into();
                    fields.set_row_data(1, target);
                }
            }
        }
        field.value = value;
        fields.set_row_data(index, field);
    });
    let weak = app.as_weak();
    let full_state = state.clone();
    let full_desk = desk.clone();
    app.on_item_opening_stock_full(move || full_form(&weak.unwrap(), &mut full_state.borrow_mut(), &mut full_desk.borrow_mut()));
    let weak = app.as_weak();
    let state = state.clone();
    let desk = desk.clone();
    app.on_item_opening_stock_save(move || save(&weak.unwrap(), &state.borrow(), &desk.borrow()));
}

fn save(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    if app.get_frappe_form_busy() || !app.get_item_opening_stock_open() {
        return;
    }
    let Some(client) = state.erp_client.clone() else { return; };
    let reload_client = client.clone();
    let item = state.frappe_current_document.clone();
    let fields = app.get_item_opening_stock_fields();
    let value = |index| fields.row_data(index).map(|field| field.value.to_string()).unwrap_or_default();
    let number = |input: &str| value_as_f64(&json!(input)).filter(|number| number.is_finite());
    let (company, warehouse) = (value(0), value(1));
    let Some(qty) = number(&value(2)) else {
        app.set_item_opening_stock_error("Enter a valid opening stock quantity.".into());
        return;
    };
    let rate = value(3);
    let Some(rate) = number(if rate.trim().is_empty() { "0" } else { &rate }) else {
        app.set_item_opening_stock_error("Enter a valid valuation rate.".into());
        return;
    };
    let warehouse = (!warehouse.is_empty()).then_some(warehouse);
    let args = json!({"item_code": item, "company": company, "qty": qty, "valuation_rate": rate, "warehouse": warehouse});
    app.set_item_opening_stock_error("".into());
    spawn_form_write(app, desk, move || {
        let result = client.post_method("erpnext.stock.doctype.item.item.make_opening_stock_entry", &args)
            .map_err(|error| friendly_message(error.as_ref()))?;
        if result.is_null() || result.as_str().is_some_and(str::is_empty) || result == false {
            return Err("The server did not return an Opening Stock entry.".into());
        }
        Ok((("Item".into(), item), ()))
    }, |app, state, desk, result| match result {
        Ok(()) => {
            app.set_item_opening_stock_open(false);
            let item = state.frappe_current_document.clone();
            spawn_form_operation(app, desk, move || reload_client.load_doc_with_info("Item", &item),
                |app, state, _, result| match result {
                    Ok(bundle) if bundle.doc["name"] == state.frappe_current_document => {
                        state.frappe_form_dirty = false;
                        state.frappe_current_document_payload = Some(bundle.doc.clone());
                        let name = state.frappe_current_document.clone();
                        super::super::form::refresh_frappe_form_with_document(app, state, &name, Some(bundle.doc));
                    }
                    Ok(_) => show_frappe_form_error(app, OPENING, "The server did not return the reloaded item."),
                    Err(error) => show_frappe_form_error(app, OPENING, &friendly_message(error.as_ref())),
                });
        }
        Err(message) => app.set_item_opening_stock_error(message.into()),
    });
}
