use super::*;
use crate::frappe_report::format::value_as_f64;
use khitmee_erp::write_path::value_is_truthy;
use serde_json::{json, Value};

pub(in crate::frappe_core) fn price_list_filters(client: &ErpClient, item: &str) -> khitmee_erp::ErpResult<Value> {
    super::link_queries::item_sale_purchase_flags(client, item).map(|data| filters_for_item(&data))
}

pub(super) fn filters_for_item(data: &Value) -> Value {
    let selling = value_is_truthy(data.get("is_sales_item"));
    let buying = value_is_truthy(data.get("is_purchase_item"));
    match (selling, buying) {
        (true, false) => json!({"selling": 1}),
        (false, true) => json!({"buying": 1}),
        _ => json!({}),
    }
}

pub(in crate::frappe_core) fn load_panel(
    app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers, tab: &str,
) {
    let item = state.frappe_current_document.clone();
    if item.is_empty() || active_frappe_doctype(state) != "Item"
        || !frappe_boot_user_can(state.frappe_boot.as_ref(), "can_read", "Item Price")
        || !super::super::form::tab_contains(state, tab, "prices_html")
        || state.desk_loads.form_extras.as_ref().is_none_or(|extras| extras.item_prices.is_some())
    {
        return;
    }
    let Some(client) = state.erp_client.clone() else { return; };
    spawn_form_operation(app, desk, move || {
        client.post_method("erpnext.stock.doctype.item.item.get_item_prices", &json!({"item_code": item}))
            .map_err(|error| friendly_message(error.as_ref()))
    }, |app, state, _, result| match result {
        Ok(prices) => {
            if let Some(extras) = state.desk_loads.form_extras.as_mut() {
                extras.item_prices = Some(prices);
                repaint_frappe_form(app, state);
            }
        }
        Err(message) => show_frappe_form_error(app, "Item Prices", &message),
    });
}

fn action(label: &str, target: &str, field: &str, document: &str) -> FrappeFormPanelAction {
    FrappeFormPanelAction { label: label.into(), target: target.into(), field: field.into(),
        document: document.into(), menu: Default::default() }
}

pub(in crate::frappe_core) fn panels(
    doc: &Value, prices: &Value, can_create: bool, mut y: f32,
) -> (Vec<FrappeFormPanel>, f32) {
    let rows = prices["prices"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut panels = Vec::with_capacity(rows.len() + 1);
    let mut push = |kind: &str, title: &str, description: &str, actions| {
        panels.push(FrappeFormPanel { kind: kind.into(), title: title.into(), description: description.into(),
            actions: slint_model(actions), y, height: 100.0, ..Default::default() });
        y += 100.0;
    };
    let mut actions = Vec::new();
    if can_create {
        actions.push(action("Add Price", "Item Price", "item_code", ""));
    }
    if value_is_truthy(prices.get("has_more")) {
        actions.push(action("View All Prices", "Item Price", "all_item_prices", ""));
    }
    let description = if rows.is_empty() { "No active item prices found." }
        else { "All active prices for this item across buying and selling price lists." };
    push("item-prices", "Item Prices", description, actions);
    for row in rows {
        let buying = value_is_truthy(row.get("buying"));
        let selling = value_is_truthy(row.get("selling"));
        let side = match (buying, selling) {
            (true, true) => "Buy & Sell",
            (true, false) => "Buying",
            _ => "Selling",
        };
        let rate = value_as_f64(&row["price_list_rate"]).unwrap_or_default();
        let currency = nonempty(&row["currency"]);
        let uom = nonempty(&row["uom"]).or_else(|| nonempty(&doc["stock_uom"])).unwrap_or_default();
        let rate = crate::format::format_currency(rate, currency, &crate::format::site_sysdefaults());
        let mut details = format!("{side} · {rate} · {uom}");
        if let Some(valid_until) = nonempty(&row["valid_upto"]) {
            details.push_str(&format!(" · Valid Upto {valid_until}"));
        }
        let Some(name) = nonempty(&row["name"]) else { continue; };
        let mut actions = vec![action("Open Item Price", "Item Price", "", name)];
        for (field, doctype) in [("customer", "Customer"), ("supplier", "Supplier")] {
            if let Some(party) = nonempty(&row[field]) {
                actions.push(action(party, doctype, "", party));
            }
        }
        push("item-price", row["price_list"].as_str().unwrap_or_default(), &details, actions);
    }
    (panels, y)
}

pub(super) fn dashboard_action(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, target: &str, field: &str,
) -> bool {
    let source = active_frappe_doctype(state);
    match (source, target, field) {
        ("Item", "Item Price", "item_code") => {
            let Some(doc) = state.frappe_current_document_payload.as_ref() else { return true; };
            if !state.frappe_current_document.is_empty()
                && frappe_boot_user_can(state.frappe_boot.as_ref(), "can_create", "Item Price")
            {
                let seed = json!({"doctype": "Item Price", "docstatus": 0,
                    "item_code": state.frappe_current_document, "uom": doc["stock_uom"]});
                desk_writes::open_new_form(app, state, desk, target.into(), Some(seed));
            }
        }
        ("Item", "Item Price", "all_item_prices") => {
            let filters = vec![json!(["Item Price", "item_code", "=", state.frappe_current_document])];
            open_filtered_list(app, state, desk, target, filters);
        }
        ("Item Price", "Data Import", "bulk_import_help") => {
            desk_writes::open_new_form(app, state, desk, target.into(), Some(json!({
                "doctype": "Data Import", "reference_doctype": "Item Price", "import_type": "Insert New Records", "docstatus": 0
            })));
        }
        _ => return false,
    }
    true
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}
