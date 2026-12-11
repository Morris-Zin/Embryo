use super::*;
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_write::{child_table::add_child_row, state::{DialogFieldSpec, QuickEntryState, json_value_to_display_string}};
use khitmee_erp::write_path::{build_new_doc, extract_doctype_meta};
use serde_json::{json, Value};

pub(crate) const ALTERNATE: &str = "Alternate Item";
pub(crate) const MATERIAL_REQUEST: &str = "Material Request";
pub(crate) const RETENTION: &str = "Sample Retention Stock Entry";
const SELECT_ALTERNATE: &str = "Select Alternate Item";
const STOCK_QTY: &str = "erpnext.stock.utils.get_latest_stock_qty";
const MOVE_SAMPLE: &str = "erpnext.stock.doctype.stock_entry.stock_entry.move_sample_to_retention_warehouse";

fn rows(doc: &Value) -> impl Iterator<Item = &Value> {
    doc["items"].as_array().into_iter().flatten()
}

pub(crate) fn visible(doc: &Value, action: &str) -> bool {
    doc["doctype"] == "Stock Entry" && match action {
        MATERIAL_REQUEST => doc["docstatus"] == 0 && !truthy(&doc["subcontracting_inward_order"]),
        ALTERNATE => doc["docstatus"] == 0 && rows(doc).any(|row| row["allow_alternative_item"] == 1),
        RETENTION => doc["docstatus"] == 1 && matches!(doc["purpose"].as_str(), Some("Material Receipt" | "Manufacture"))
            && rows(doc).map(|row| number(&row["sample_quantity"])).sum::<f64>() != 0.0,
        _ => false,
    }
}

pub(super) fn invoke(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str) -> bool {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| visible(doc, action)) else { return false };
    if app.get_frappe_form_busy() || desk.write.state.quick_entry.open { return true; }
    match action {
        MATERIAL_REQUEST => {
            let Some(client) = state.erp_client.clone() else { return true };
            let selected = page_head::selected_children(app, doc);
            let selected = selected["items"].as_array().filter(|rows| !rows.is_empty());
            let boot = state.frappe_boot.clone().unwrap_or_default();
            let zone = [&boot["time_zone"]["user"], &boot["time_zone"]["system"], &boot["sysdefaults"]["time_zone"]]
                .into_iter().find_map(|zone| zone.as_str()?.parse::<chrono_tz::Tz>().ok()).unwrap_or(chrono_tz::UTC);
            let date = transaction_defaults::new_document_clock().with_timezone(&zone).date_naive().to_string();
            let source_rows: Vec<_> = rows(doc).filter(|row| selected.is_none_or(|names| names.contains(&row["name"])))
                .cloned().collect();
            let work_order = doc["work_order"].clone();
            let metadata = state.frappe_metadata.get(MATERIAL_REQUEST).cloned();
            spawn_form_operation(app, desk, move || -> Result<_, String> {
                let metadata = match metadata {
                    Some(metadata) => metadata,
                    None => client.get_method("frappe.desk.form.load.getdoctype", &[("doctype",MATERIAL_REQUEST),("with_parent","1")])
                        .map_err(|error| friendly_message(error.as_ref()))?,
                };
                let parent = extract_doctype_meta(&metadata, MATERIAL_REQUEST).ok_or("Material Request metadata is missing.")?;
                let child = extract_doctype_meta(&metadata, "Material Request Item");
                let mut request = build_new_doc(MATERIAL_REQUEST, &parent, None);
                transaction_defaults::initialize_fields(&parent, &boot, None, &mut request);
                request["work_order"] = work_order;
                for row in source_rows {
                    let i = add_child_row(&mut request, "items", "Material Request Item", child.as_ref());
                    let item = &mut request["items"][i];
                    for field in ["item_code", "item_name", "uom", "stock_uom", "conversion_factor",
                        "item_group", "description", "image", "qty"]
                    {
                        if let Some(value) = row.get(field) { item[field] = value.clone(); }
                    }
                    item["warehouse"] = row["s_warehouse"].clone();
                    item["required_date"] = json!(date);
                }
                Ok((request, metadata))
            }, |app, state, desk, result| match result {
                Ok((request, metadata)) => {
                    state.frappe_metadata.insert(MATERIAL_REQUEST.into(), metadata);
                    desk_writes::open_new_form(app, state, desk, MATERIAL_REQUEST.into(), Some(request));
                }
                Err(error) => show_frappe_form_error(app, MATERIAL_REQUEST, &error),
            });
        }
        RETENTION => {
            let Some(client) = state.erp_client.clone() else { return true };
            let args = json!({"company":doc["company"],"items":doc["items"]});
            spawn_form_operation(app, desk, move || client.post_method(MOVE_SAMPLE, &args)
                .map_err(|error| friendly_message(error.as_ref())), |app, state, desk, result| match result {
                Ok(mut draft) if draft["doctype"] == "Stock Entry" => {
                    draft["__islocal"] = json!(1);
                    page_head::show_mapped_response(app, state, desk, page_head::DraftDestination::Created("Stock Entry".into()),
                        Ok(page_head::DraftOutcome::Mapped(draft, Vec::new())));
                }
                Ok(_) => {}
                Err(error) => show_frappe_form_error(app, RETENTION, &error),
            });
        }
        ALTERNATE => {
            let mut fields = Vec::new();
            let mut draft = json!({});
            for (index, row) in rows(doc).enumerate().filter(|(_, row)| {
                truthy(&row["s_warehouse"]) && truthy(&row["allow_alternative_item"])
            }) {
                for (key, label, options, value) in [
                    ("item_code", "Item Code", "", &row["item_code"]),
                    ("alternate_item", ALTERNATE, "Item", &Value::Null),
                    ("warehouse", "Warehouse", "Warehouse", &row["s_warehouse"]),
                    ("actual_qty", "Available Qty", "", &row["actual_qty"]),
                ] {
                    let key = format!("{key}:{index}");
                    draft[&key] = value.clone();
                    fields.push(DialogFieldSpec {
                        key, label: label.into(), options: options.into(), read_only: options.is_empty(),
                        fieldtype: if options.is_empty() { "Data" } else { "Link" }.into(),
                        value: json_value_to_display_string(Some(value)),
                        required: false, checked: false, description: String::new(),
                    });
                }
            }
            desk.write.state.quick_entry = QuickEntryState {
                open: true, doctype: SELECT_ALTERNATE.into(), title: SELECT_ALTERNATE.into(),
                primary_action: "Update".into(), fields, draft_doc: draft, ..Default::default()
            };
            sync_write_dialogs_to_ui(app, desk);
        }
        _ => unreachable!(),
    }
    true
}

pub(super) fn link_request(state: &PilotState, prompt: &QuickEntryState, key: &str, query: &str) -> Option<Value> {
    let (field, index) = key.split_once(':')?;
    if !prompt.open || prompt.doctype != SELECT_ALTERNATE || prompt.busy { return None; }
    if !matches!(field, "warehouse" | "alternate_item") || !prompt.draft_doc[format!("item_code:{index}")].is_string() {
        return None;
    }
    let mut request = json!({
        "doctype": if field == "warehouse" { "Warehouse" } else { "Item" }, "txt":query,
        "page_length":state.frappe_boot.as_ref().map(|boot| number(&boot["sysdefaults"]["link_field_results_limit"]))
            .filter(|limit| *limit > 0.0).unwrap_or(10.0) as u32,
        "reference_doctype":"", "link_fieldname":field,
    });
    if field == "alternate_item" {
        request["query"] = json!("erpnext.stock.doctype.item_alternative.item_alternative.get_alternative_items");
        request["filters"] = json!({"item_code":prompt.draft_doc[format!("item_code:{index}")]});
    }
    Some(request)
}

pub(super) fn link_selected(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, key: &str, chosen: &str) -> bool {
    let prompt = &desk.write.state.quick_entry;
    if prompt.doctype != SELECT_ALTERNATE { return false; }
    let Some((field, index)) = key.split_once(':') else { return true };
    let Some(request) = link_request(state, prompt, key, chosen).filter(|_| !chosen.is_empty()) else { return true };
    let Some(client) = state.erp_client.clone() else { return true };
    let item = if field == "warehouse" { prompt.draft_doc[format!("item_code:{index}")].clone() } else { json!(chosen) };
    let warehouse = &prompt.draft_doc[format!("warehouse:{index}")];
    let args = json!({"item_code":item,"warehouse":warehouse});
    let qty_key = format!("actual_qty:{index}");
    let key = key.to_owned();
    if spawn_form_operation(app, desk, move || {
        let link = client.validate_form_link(&request, &[]).map_err(|error| friendly_message(error.as_ref()))?;
        if !truthy(&link["name"]) {
            return Err(format!("{} did not match any results.", request["txt"].as_str().unwrap_or_default()));
        }
        if truthy(&args["item_code"]) && truthy(&args["warehouse"]) {
            client.post_method(STOCK_QTY, &args).map(Some).map_err(|error| friendly_message(error.as_ref()))
        } else {
            Ok(None)
        }
    }, move |app, _, desk, result| {
        let prompt = &mut desk.write.state.quick_entry;
        if !prompt.open || prompt.doctype != SELECT_ALTERNATE { return; }
        prompt.busy = false;
        match result {
            Ok(Some(qty)) => prompt.update_field(&qty_key, &number(&qty).to_string()),
            Ok(None) => {}
            Err(error) => {
                prompt.update_field(&key, "");
                prompt.error_message = error;
            }
        }
        sync_write_dialogs_to_ui(app, desk);
    }) {
        desk.write.state.quick_entry.busy = true;
    }
    true
}

pub(super) fn can_clear(prompt: &QuickEntryState, key: &str) -> bool {
    prompt.open && prompt.doctype == SELECT_ALTERNATE && truthy(&prompt.draft_doc[key])
}

pub(super) fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) -> bool {
    let prompt = &desk.write.state.quick_entry;
    if !prompt.open || prompt.doctype != SELECT_ALTERNATE { return false; }
    if prompt.busy || app.get_frappe_form_busy() { return true; }
    let (Some(mut doc), Some(client)) = (state.frappe_current_document_payload.clone(), state.erp_client.clone()) else { return true };
    let updates: Vec<_> = rows(&doc).enumerate().filter_map(|(index, row)| {
        let item = prompt.draft_doc[format!("alternate_item:{index}")].as_str()?;
        let original = &prompt.draft_doc[format!("item_code:{index}")];
        (!item.is_empty() && original != item && original == &row["item_code"])
            .then(|| (index, item.to_owned(), original.clone()))
    }).collect();
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Stock Entry").cloned();
    desk.write.state.quick_entry.close();
    sync_write_dialogs_to_ui(app, desk);
    if updates.is_empty() { return true; }
    spawn_form_operation(app, desk, move || {
        let precision = crate::frappe_core::transaction_totals::TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        }.precision(&doc);
        let mut tracked = None;
        for (index, item, original) in updates {
            doc["items"][index]["item_code"] = json!(item);
            doc["items"][index]["original_item"] = original;
            stock_entry::edit_row(&client, &mut doc, index, "item_code", &precision)?;
            let row = &doc["items"][index];
            if tracked.is_none() && (truthy(&row["has_serial_no"]) || truthy(&row["has_batch_no"])) {
                tracked = Some(index);
            }
        }
        Ok::<_, String>((doc, tracked))
    }, |app, state, desk, result| match result {
        Ok((doc, tracked)) => {
            state.frappe_current_document_payload = Some(doc);
            state.frappe_form_dirty = true;
            repaint_frappe_form(app, state);
            if let Some(index) = tracked {
                stock_selector::open(app, state, desk, index, false);
            }
        }
        Err(error) => show_frappe_form_error(app, ALTERNATE, &error),
    });
    true
}
