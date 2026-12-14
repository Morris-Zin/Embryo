use super::*;
use crate::frappe_core::{transaction_defaults, transaction_triggers};
use crate::frappe_core::transaction_totals::TransactionSettings;
use khitmee_erp::write_path::{build_new_doc, extract_doctype_meta, local_doc_name, value_is_truthy};
use serde_json::{json, Value};

pub(super) fn create(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, target: &str,
) -> bool {
    if active_frappe_doctype(state) != "Item" {
        return false;
    }
    let preferred_uom = match target {
        "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice" => "sales_uom",
        "Purchase Order" | "Purchase Receipt" | "Purchase Invoice" => "purchase_uom",
        "Material Request" | "Stock Entry" => "stock_uom",
        _ => return false,
    };
    let Some(item) = state.frappe_current_document_payload.clone() else { return true };
    let Some(client) = state.erp_client.clone() else { return true };
    if state.frappe_current_document.is_empty() {
        return true;
    }
    let target = target.to_owned();
    let metadata = state.frappe_metadata.get(&target).cloned();
    let boot = state.frappe_boot.clone().unwrap_or_default();
    let defaults = state.sysdefaults.clone();
    spawn_form_operation(app, desk, move || -> Result<_, String> {
        let (metadata, _) = super::super::route_cache::load_metadata(&client, &target, metadata)
            .map_err(|error| friendly_message(error.as_ref()))?;
        let meta = frappe_root_meta(&metadata, &target)
            .ok_or_else(|| format!("Could not load {target} metadata."))?;
        let child = if target == "Stock Entry" { "Stock Entry Detail".to_owned() } else { format!("{target} Item") };
        let mut doc = build_new_doc(&target, &meta, None);
        transaction_defaults::initialize(&client, &meta, &boot, None, &mut doc)?;
        let child_meta = extract_doctype_meta(&metadata, &child);
        let row_index = crate::frappe_write::child_table::add_child_row(&mut doc, "items", &child, child_meta.as_ref());
        if target == "Stock Entry" {
            super::stock_warehouses::inherit_row_defaults(&mut doc, row_index);
            super::stock_entry::inherit_tracking_preference(&mut doc["items"][row_index],
                super::stock_entry::legacy_tracking_preferred(Some(&boot)));
        }
        let row = &mut doc["items"][row_index];
        row["name"] = json!(local_doc_name(&child, row_index + 1));
        for (field, source) in [("item_code", "name"), ("item_name", "item_name"), ("description", "description")] {
            if let Some(value) = item.get(source) {
                row[field] = value.clone();
            }
        }
        row["uom"] = if value_is_truthy(item.get(preferred_uom))
            || item[preferred_uom].as_str().is_some_and(|uom| !uom.is_empty())
        {
            item[preferred_uom].clone()
        } else {
            item["stock_uom"].clone()
        };
        if row["qty"].as_f64().is_none_or(|qty| qty == 0.0) {
            row["qty"] = json!(1);
        }

        let settings = TransactionSettings { defaults: &defaults, boot: Some(&boot), metadata: Some(&metadata) };
        let mut updated = doc.clone();
        let trigger = match target.as_str() {
            "Material Request" => material_request_item(&client, &boot, &mut updated, row_index),
            "Stock Entry" => {
                let precision = settings.precision(&updated);
                super::stock_entry::edit_row(&client, &mut updated, row_index, "item_code", &precision)
            }
            _ => {
                let legacy = value_is_truthy(boot["sysdefaults"].get("use_legacy_js_reactivity"));
                transaction_triggers::select_item(&client, doc.clone(), "items", row_index, legacy, &settings)
                    .map(|preview| {
                        if let Some(mut preview) = preview {
                            preview["__islocal"] = doc["__islocal"].clone();
                            preview["__unsaved"] = doc["__unsaved"].clone();
                            updated = preview;
                        }
                    })
            }
        };
        let (draft, warning) = match trigger {
            Ok(()) => (updated, None),
            Err(error) => (doc, Some(error)),
        };
        Ok((target, metadata, draft, warning))
    }, |app, state, desk, result| match result {
        Ok((target, metadata, draft, warning)) => {
            state.frappe_metadata.insert(target.clone(), metadata);
            super::desk_writes::open_new_form(app, state, desk, target, Some(draft));
            if let Some(warning) = warning {
                show_alert(warning, "red");
            }
        }
        Err(error) => show_alert(error, "red"),
    });
    true
}

fn material_request_item(
    client: &ErpClient, boot: &Value, doc: &mut Value, row_index: usize,
) -> Result<(), String> {
    let schedule_date = doc["schedule_date"].clone();
    let row = &mut doc["items"][row_index];
    row["rate"] = json!(0);
    row["uom"] = json!("");
    if !schedule_date.is_null() {
        row["schedule_date"] = schedule_date;
    }
    let mut ctx = json!({"conversion_rate":1, "plc_conversion_rate":1});
    for field in ["doctype", "buying_price_list", "name", "company", "material_request_type"] {
        if let Some(value) = doc.get(field) {
            ctx[field] = value.clone();
        }
    }
    if let Some(currency) = boot["user"]["defaults"].get("currency") {
        ctx["currency"] = currency.as_array().and_then(|values| values.first()).unwrap_or(currency).clone();
    }
    let row = &doc["items"][row_index];
    for field in ["item_code", "from_warehouse", "warehouse", "qty", "stock_qty", "rate",
        "uom", "conversion_factor", "project"]
    {
        if let Some(value) = row.get(field) {
            ctx[field] = value.clone();
        }
    }
    let reply = client.post_method("erpnext.stock.get_item_details.get_item_details",
        &json!({"ctx":ctx, "overwrite_warehouse":true})).map_err(|error| friendly_message(error.as_ref()))?;
    let row = &mut doc["items"][row_index];
    let always = ["actual_qty", "projected_qty", "min_order_qty", "item_name", "stock_uom", "uom",
        "conversion_factor", "stock_qty", "description", "manufacturer", "manufacturer_part_no"];
    if let Some(fields) = reply.as_object() {
        for (key, value) in fields {
            if !super::super::form::frappe_truthy(row.get(key)) || always.contains(&key.as_str()) {
                row[key] = value.clone();
            }
        }
    }
    if row["price_list_rate"] != reply["price_list_rate"] {
        row["price_list_rate"] = reply["price_list_rate"].clone();
    }
    if let Some(rate) = row["price_list_rate"].as_f64() {
        row["rate"] = json!(rate);
        row["amount"] = json!(row["qty"].as_f64().unwrap_or_default() * rate);
    }
    Ok(())
}
