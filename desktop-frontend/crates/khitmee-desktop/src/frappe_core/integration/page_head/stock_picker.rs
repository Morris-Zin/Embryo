use super::*;

const PURPOSES: [&str; 3] = ["Material Transfer", "Material Issue", "Customer Provided"];

fn field(key: &str, label: &str, kind: &str, value: &str, options: &str) -> FrappeDialogField {
    dialog_field_to_slint(&DialogFieldSpec {
        key: key.into(), label: label.into(), fieldtype: kind.into(), value: value.into(),
        options: options.into(), required: false, checked: false, read_only: false, description: String::new(),
    })
}

pub(in crate::frappe_core::integration) fn open(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, source: &str,
) {
    let Some(doc) = state.frappe_current_document_payload.as_ref()
        .filter(|doc| stock_item_source_visible(doc, source)) else { return };
    if app.get_frappe_form_busy() { return; }
    let mut fields = vec![field("search_term", "ID", "Data", "", "")];
    match source {
        "Purchase Invoice" => fields.push(field("supplier", "Supplier", "Data", doc["supplier"].as_str().unwrap_or_default(), "")),
        "Material Request" => fields.push(field("material_request_type", "Purpose", "Select", PURPOSES[0], &PURPOSES.join("\n"))),
        "Transit Entry" => {
            for (key, label, value) in [("stock_entry_type", "Stock Entry Type", PURPOSES[0]), ("purpose", "Purpose", PURPOSES[0]), ("add_to_transit", "Add to Transit", "1")] {
                let mut setter = field(key, label, "Data", value, "");
                setter.read_only = true;
                fields.push(setter);
            }
        }
        _ => return,
    }
    let (date, label) = if source == "Material Request" { ("schedule_date", "Required Date") } else { ("posting_date", "Posting Date") };
    fields.push(field(date, label, "Date", "", ""));
    app.set_stock_source_type(source.into());
    app.set_stock_source_fields(slint_model(fields));
    search(app, state, desk);
}

pub(in crate::frappe_core::integration) fn close(app: &AppWindow) {
    app.set_stock_source_type("".into());
    app.set_stock_source_error("".into());
    app.set_stock_source_searching(false);
}

pub(in crate::frappe_core::integration) fn event(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, key: &str, value: &str,
) {
    let source = app.get_stock_source_type();
    if source.is_empty() { return; }
    let model = app.get_stock_source_fields();
    match (key, value) {
        ("", "close") => close(app),
        ("", "search") => search(app, state, desk),
        ("", "submit") if !app.get_stock_source_searching() => {
            if model.iter().any(|row| row.required && row.value.trim().is_empty()) {
                app.set_stock_source_error("Customer is required.".into());
                return;
            }
            let names = model.iter().filter(|row| row.fieldtype == "Check" && row.checked)
                .map(|row| row.value.to_string()).collect::<Vec<_>>();
            if names.is_empty() {
                app.set_stock_source_error(format!("Please select {source}.").into());
                return;
            }
            close(app);
            stock_item_source(app, state, desk, source.as_str(), &names.join("\n"));
        }
        ("", _) => {}
        _ => {
            let Some((index, mut row)) = model.iter().enumerate().find(|(_, row)| row.key == key && !row.read_only) else { return };
            if row.fieldtype == "Check" {
                row.checked = value == "1";
            } else {
                row.value = value.into();
                row.select_index = row.select_options.iter().position(|option| option == value).map_or(-1, |i| i as i32);
            }
            model.set_row_data(index, row);
            if key == "material_request_type" {
                let mut fields: Vec<_> = model.iter().collect();
                fields.retain(|row| row.key != "customer");
                if value == PURPOSES[2] {
                    let mut customer = field("customer", "Customer", "Data", "", "");
                    customer.required = true;
                    fields.insert(2, customer);
                }
                app.set_stock_source_fields(slint_model(fields));
            }
        }
    }
}

fn search(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some(client) = state.erp_client.clone() else { return };
    let source = app.get_stock_source_type();
    let doctype = if source == "Transit Entry" { "Stock Entry" } else { source.as_str() };
    let mut filters = vec![json!([doctype, "docstatus", "=", 1])];
    match source.as_str() {
        "Material Request" => filters.extend([
            json!([doctype, "material_request_type", "in", PURPOSES]),
            json!([doctype, "status", "not in", ["Transferred", "Issued", "Cancelled", "Stopped"]]),
        ]),
        "Transit Entry" => filters.extend([
            json!([doctype, "purpose", "=", PURPOSES[0]]), json!([doctype, "add_to_transit", "=", 1]),
            json!([doctype, "per_transferred", "<", 100]),
        ]),
        _ => {}
    }
    let model = app.get_stock_source_fields();
    let mut setters = Vec::new();
    let mut text = SharedString::default();
    for row in model.iter().filter(|row| row.fieldtype != "Check") {
        match row.key.as_str() {
            "search_term" => { text = row.value; continue; }
            "schedule_date" | "posting_date" => {}
            "material_request_type" => setters.extend([row.key.clone(), "customer".into()]),
            "customer" => {}
            _ => setters.push(row.key.clone()),
        }
        if !row.value.is_empty() {
            let value = if row.key == "add_to_transit" { json!(1) } else { json!(row.value.as_str()) };
            filters.push(json!([doctype, row.key.as_str(), "=", value]));
        }
    }
    let (doctype, text, filters, setters) = (doctype.to_owned(), text.to_string(), json!(filters).to_string(),
        json!(setters.iter().map(SharedString::as_str).collect::<Vec<_>>()).to_string());
    let source = source.to_string();
    if spawn_form_operation(app, desk, move || client.get_method("frappe.desk.search.search_widget", &[
        ("doctype", &doctype), ("txt", &text), ("filters", &filters), ("filter_fields", &setters),
        ("page_length", "25"), ("query", ""), ("query_filters_as_dict", "true"), ("as_dict", "1"),
    ]), move |app, _, _, result| {
        if app.get_stock_source_type() != source.as_str() { return; }
        app.set_stock_source_searching(false);
        match result {
            Ok(rows) => {
                let mut fields: Vec<_> = app.get_stock_source_fields().iter()
                    .filter(|row| row.fieldtype != "Check" || row.checked).collect();
                for name in rows.as_array().into_iter().flatten().filter_map(|row| row["name"].as_str()) {
                    let key = format!("result:{name}");
                    if !fields.iter().any(|row| row.key == key.as_str()) {
                        fields.push(field(&key, name, "Check", name, ""));
                    }
                }
                app.set_stock_source_fields(slint_model(fields));
            }
            Err(error) => app.set_stock_source_error(friendly_message(error.as_ref()).into()),
        }
    }) {
        app.set_stock_source_error("".into());
        app.set_stock_source_searching(true);
    }
}
