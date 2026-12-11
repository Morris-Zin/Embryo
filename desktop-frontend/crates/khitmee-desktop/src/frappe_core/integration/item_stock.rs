use super::*;
use crate::frappe_report::format::{strip_html_tags, value_as_f64};
use khitmee_erp::write_path::value_is_truthy;
use serde_json::{json, Value};

const PAGE: usize = 20;
const ENTRY: &str = "erpnext.stock.dashboard.item_dashboard.make_stock_entry";
pub(super) const TARGET: &str = "target";

pub(in crate::frappe_core) fn load_panel(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, start: usize) {
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return; };
    let name = state.frappe_current_document.clone();
    if name.is_empty() || doc["doctype"] != "Item" || value_is_truthy(doc.get("is_fixed_asset"))
        || !value_is_truthy(doc.get("is_stock_item"))
        || state.desk_loads.form_extras.as_ref().is_none_or(|extras| start == 0 && extras.item_stock_loaded)
    {
        return;
    }
    let Some(client) = state.erp_client.clone() else { return; };
    if start == 0 && desk.form_draft.pending.get() {
        desk.form_draft.pending_item_stock.set(true);
        return;
    }
    spawn_form_operation(app, desk, move || {
        client.post_method("erpnext.stock.dashboard.item_dashboard.get_data",
            &json!({"item_code": name, "start": start, "sort_by": "projected_qty", "sort_order": "asc"}))
            .map_err(|error| friendly_message(error.as_ref()))
    }, move |app, state, _, result| match result {
        Ok(data) => {
            let Some(extras) = state.desk_loads.form_extras.as_mut() else { return; };
            let rows = data.as_array().map(Vec::as_slice).unwrap_or_default();
            extras.item_stock_loaded = true;
            extras.item_stock_more = rows.len() > PAGE;
            extras.item_stock_rows.truncate(start);
            extras.item_stock_rows.extend(rows.iter().take(PAGE).cloned());
            repaint_frappe_form(app, state);
        }
        Err(message) => show_frappe_form_error(app, "Stock Levels", &message),
    });
}

fn action(label: &str, field: &str, warehouse: &str) -> FrappeFormPanelAction {
    FrappeFormPanelAction {
        label: label.into(), field: field.into(), document: warehouse.into(),
        target: if warehouse.is_empty() { "Stock Entry" } else { "Warehouse" }.into(),
        menu: Default::default(),
    }
}

fn number(row: &Value, field: &str) -> f64 {
    value_as_f64(&row[field]).filter(|value| value.is_finite()).unwrap_or_default()
}

fn warehouse(row: &Value) -> String {
    strip_html_tags(row["warehouse"].as_str().unwrap_or_default())
}

pub(in crate::frappe_core) fn panels(
    rows: &[Value], more: bool, writable: bool, mut y: f32,
) -> (Vec<FrappeFormPanel>, f32) {
    let mut panels = Vec::new();
    let mut push = |title: &str, description: &str, actions| {
        panels.push(FrappeFormPanel { kind: "stock-levels".into(), title: title.into(),
            description: description.into(), actions: slint_model(actions), y, height: 100.0, ..Default::default() });
        y += 100.0;
    };
    if rows.is_empty() {
        push("Stock Levels", "No Stock Available Currently", Vec::new());
    }
    for row in rows {
        let warehouse = warehouse(row);
        let actual = number(row, "actual_qty");
        let reserved = number(row, "reserved_qty") + number(row, "reserved_qty_for_production")
            + number(row, "reserved_qty_for_sub_contract");
        let projected = number(row, "projected_qty");
        let waiting = (projected + reserved - actual).max(0.0);
        let details = format!("Actual {actual} · Waiting {waiting} · Reserved {reserved} · Reserved Stock {} · Projected {projected}",
            number(row, "reserved_stock"));
        let mut actions = vec![action("Open Warehouse", "", &warehouse)];
        if writable {
            if actual != 0.0 {
                actions.push(action("Move", &format!("item_stock_move:{warehouse}"), ""));
            }
            actions.push(action("Add", &format!("item_stock_add:{warehouse}"), ""));
        }
        push(&warehouse, &details, actions);
    }
    if more {
        push("", "", vec![action("More", "item_stock_more", "")]);
    }
    (panels, y)
}

pub(super) fn invoke(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, field: &str) -> bool {
    if active_frappe_doctype(state) != "Item" || !field.starts_with("item_stock_") {
        return false;
    }
    let Some(extras) = state.desk_loads.form_extras.as_ref() else { return true; };
    if field == "item_stock_more" {
        if extras.item_stock_more {
            load_panel(app, state, desk, extras.item_stock_rows.len());
        }
        return true;
    }
    let Some((mode, name)) = field.split_once(':') else { return true; };
    let moving = mode == "item_stock_move";
    if (!moving && mode != "item_stock_add") || !frappe_boot_user_can(state.frappe_boot.as_ref(), "can_write", "Stock Entry") {
        return true;
    }
    let Some(row) = extras.item_stock_rows.iter().find(|row| warehouse(row) == name) else { return true; };
    let item = state.frappe_current_document.clone();
    let actual = number(row, "actual_qty");
    let source = moving.then_some(name);
    let target = (!moving).then_some(name);
    if value_is_truthy(row.get("disable_quick_entry")) {
        let kind = if moving { "Material Transfer" } else { "Material Receipt" };
        super::page_head::fetch_draft(app, state, desk, "Stock Entry", ENTRY, json!({
            "item_code": item, "source_warehouse": source, "target_warehouse": target, "stock_entry_type": kind
        }));
        return true;
    }
    let field = |key: &str, label: &str, kind: &str, value: &str, read_only: bool| FrappeDialogField {
        key: key.into(), label: label.into(), fieldtype: kind.into(), value: value.into(), read_only, ..Default::default()
    };
    let mut fields = vec![field("item_code", "Item", "Data", &item, true)];
    if let Some(source) = source {
        fields.push(field("source", "Source Warehouse", "Data", source, true));
    }
    fields.push(FrappeDialogField { options: "Warehouse".into(), required: true,
        ..field(TARGET, "Target Warehouse", "Link", target.unwrap_or_default(), target.is_some()) });
    fields.push(FrappeDialogField { required: true, description: format!("Available {actual}").into(),
        ..field("qty", "Quantity", "Float", "", false) });
    if !moving {
        fields.push(field("rate", "Rate", "Currency", &number(row, "valuation_rate").to_string(), false));
    }
    app.set_item_stock_dialog_max(actual.to_string().into());
    app.set_item_stock_selected_target(target.unwrap_or_default().into());
    app.set_item_stock_dialog_fields(slint_model(fields));
    app.set_item_stock_dialog_title(if moving { "Move Item" } else { "Add Item" }.into());
    app.set_item_stock_dialog_error("".into());
    app.set_item_stock_dialog_open(true);
    true
}

pub(super) fn edit(app: &AppWindow, key: &str, value: SharedString) -> bool {
    let fields = app.get_item_stock_dialog_fields();
    if let Some(index) = fields.iter().position(|field| field.key == key && !field.read_only) {
        if let Some(mut field) = fields.row_data(index) {
            field.value = value;
            fields.set_row_data(index, field);
            return true;
        }
    }
    false
}

pub(super) fn select_target(app: &AppWindow, value: SharedString) {
    if edit(app, TARGET, value.clone()) {
        app.set_item_stock_selected_target(value);
    }
}

pub(super) fn bind(app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>) {
    let weak = app.as_weak();
    app.on_item_stock_dialog_edit(move |key, value| {
        edit(&weak.unwrap(), &key, value);
    });
    let weak = app.as_weak();
    let search_state = state.clone();
    let search_desk = desk.clone();
    app.on_item_stock_dialog_search(move |key| {
        let app = weak.unwrap();
        let state = search_state.borrow();
        let Some(client) = state.erp_client.clone() else { return; };
        let Some(field) = app.get_item_stock_dialog_fields().iter()
            .find(|field| field.key == key && field.key == TARGET && !field.read_only) else { return; };
        desk_writes::start_link_search(&app, &mut search_desk.borrow_mut(), client,
            &key, "Target Warehouse", "Warehouse", &field.value, &state, None);
    });
    let weak = app.as_weak();
    let state = state.clone();
    let desk = desk.clone();
    app.on_item_stock_dialog_save(move || save(&weak.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut()));
}

fn save(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    if !app.get_item_stock_dialog_open() || app.get_frappe_form_busy() {
        return;
    }
    let fields = app.get_item_stock_dialog_fields();
    let value = |key| fields.iter().find(|field| field.key == key).map(|field| field.value).unwrap_or_default();
    let (source, target) = (value("source"), value(TARGET));
    let qty = value_as_f64(&json!(value("qty").as_str())).filter(|value| value.is_finite()).unwrap_or_default();
    let rate_text = value("rate");
    let rate = if rate_text.trim().is_empty() { Some(0.0) }
        else { value_as_f64(&json!(rate_text.as_str())).filter(|value| value.is_finite()) };
    let max = app.get_item_stock_dialog_max().parse::<f64>().unwrap_or_default();
    let error = if qty <= 0.0 {
        "Quantity must be greater than zero".to_owned()
    } else if !source.is_empty() && qty > max {
        format!("Quantity must be less than or equal to {max}")
    } else if target.is_empty() || target != app.get_item_stock_selected_target() {
        "Select a Target Warehouse".to_owned()
    } else if source == target {
        "Source and target warehouse must be different".to_owned()
    } else if let Some(rate) = rate {
        super::page_head::fetch_draft(app, state, desk, "Stock Entry", ENTRY, json!({
            "item_code": value("item_code").as_str(), "source_warehouse": source.as_str(), "target_warehouse": target.as_str(),
            "qty": qty, "rate": rate,
        }));
        return;
    } else {
        "Enter a valid rate".to_owned()
    };
    app.set_item_stock_dialog_error(error.into());
}
