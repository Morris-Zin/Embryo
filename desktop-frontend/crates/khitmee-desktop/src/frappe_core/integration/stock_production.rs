use super::*;
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_write::state::{DialogFieldSpec, QuickEntryState};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(in crate::frappe_core) const MAPPING: &str = "Map Raw Materials to Finished Goods";
pub(in crate::frappe_core) const INSPECTIONS: &str = "Quality Inspection(s)";
const INSPECTION_PROMPT: &str = "Select Items for Quality Inspection";
const STOCK_ENTRY: &str = "Stock Entry";
const QUALITY: &str = "Quality Inspection";
const GET_MAPPING: &str = "erpnext.stock.doctype.stock_entry.stock_entry.get_fg_mapping";
const SET_MAPPING: &str = "erpnext.stock.doctype.stock_entry.stock_entry.set_fg_mapping";
const CHECK_ITEMS: &str = "erpnext.controllers.stock_controller.check_item_quality_inspection";
const MAKE_INSPECTIONS: &str = "erpnext.controllers.stock_controller.make_quality_inspections";

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn saved_stock_entry(doc: &Value) -> bool {
    doc["doctype"] == STOCK_ENTRY && !truthy(&doc["__islocal"]) && truthy(&doc["name"])
}

pub(in crate::frappe_core) fn mapping_available(doc: &Value) -> bool {
    saved_stock_entry(doc) && matches!(doc["docstatus"].as_i64(), Some(0 | 1))
        && matches!(doc["purpose"].as_str(), Some("Manufacture" | "Repack"))
}

pub(in crate::frappe_core) fn inspection_available(doc: &Value) -> bool {
    saved_stock_entry(doc) && doc["docstatus"] == 0 && truthy(&doc["inspection_required"])
}

fn incoming(purpose: &str) -> bool {
    matches!(purpose, "Manufacture" | "Material Receipt" | "Repack" | "Receive from Customer" | "Subcontracting Return")
}

fn requires_inspection(purpose: &str, row: &Value) -> bool {
    if matches!(purpose, "Manufacture" | "Repack" | "Disassemble")
        && (truthy(&row["secondary_item_type"]) || truthy(&row["valuation_type"]))
    {
        return false;
    }
    match purpose {
        "Manufacture" => truthy(&row["is_finished_item"]),
        purpose if incoming(purpose) => truthy(&row["t_warehouse"]),
        "Material Issue" | "Material Transfer" | "Material Transfer for Manufacture" |
        "Send to Subcontractor" | "Subcontracting Delivery" | "Disassemble" =>
            truthy(&row["s_warehouse"]) && row["s_warehouse"] != row["t_warehouse"],
        _ => false,
    }
}

pub(crate) fn inspection_field_visible(doc: &Value, row: &Value) -> bool {
    truthy(&doc["inspection_required"]) && requires_inspection(doc["purpose"].as_str().unwrap_or_default(), row)
}

pub(super) fn quality_link_seed(state: &PilotState, desk: &FullDeskControllers) -> Option<Value> {
    let popup = &desk.write.state.link_popup;
    if popup.field_key != "quality_inspection" || popup.target_doctype != QUALITY
        || desk.write.state.quick_entry.open
    {
        return None;
    }
    let doc = state.frappe_current_document_payload.as_ref()
        .filter(|doc| doc["doctype"] == STOCK_ENTRY && doc["docstatus"] == 0)?;
    let modal = &desk.write.state.child_row_modal;
    let row = popup.grid_cell.as_ref().filter(|cell| cell.table == "items").and_then(|cell| cell.row(doc))
        .or_else(|| (modal.open && modal.table_fieldname == "items")
            .then(|| doc["items"].get(modal.row_index)).flatten())?;
    if !inspection_field_visible(doc, row) { return None; }
    if !saved_stock_entry(doc) { return Some(json!({"doctype":QUALITY,"docstatus":0})); }
    Some(json!({
        "doctype":QUALITY,"docstatus":0,
        "inspection_type":if incoming(doc["purpose"].as_str().unwrap_or_default()) {"Incoming"} else {"Outgoing"},
        "reference_type":STOCK_ENTRY,"reference_name":doc["name"],"child_row_reference":row["name"],
        "item_code":row["item_code"],"description":row["description"],"batch_no":row["batch_no"],
        "item_serial_no":row["serial_no"].as_str().filter(|serial| !serial.is_empty()).and_then(|serial| serial.split('\n').next()),
    }))
}

fn inspectable_rows(doc: &Value, candidates: &Value) -> Vec<Value> {
    let purpose = doc["purpose"].as_str().unwrap_or_default();
    rows(candidates).filter(|row| !truthy(&row["quality_inspection"]) && requires_inspection(purpose, row))
        .map(|row| {
            let mut item = json!({"child_row_reference":row["name"]});
            for (source, target) in [("item_code","item_code"), ("item_name","item_name"), ("qty","qty"),
                ("description","description"), ("serial_no","serial_no"), ("batch_no","batch_no"), ("sample_quantity","sample_size")]
            {
                if let Some(value) = row.get(source) { item[target] = value.clone(); }
            }
            item
        }).collect()
}

fn mapping_prompt(mapping: Value, submitted: bool) -> Result<QuickEntryState, &'static str> {
    let names: Vec<_> = rows(&mapping["fg_values"]).filter_map(|row| row["value"].as_str()).collect();
    let mut labels = Vec::new();
    let mut targets = serde_json::Map::new();
    for target in rows(&mapping["fg_values"]) {
        let Some(name) = target["value"].as_str() else { continue };
        let kind = if target["fg_field"] == "fg_serial_no" { "Serial No" } else { "Batch No" };
        let mut label = name.to_owned();
        if names.iter().filter(|other| **other == name).count() > 1 || targets.contains_key(name) {
            label = format!("{name} ({kind})");
            let mut index = 2;
            while targets.contains_key(&label) || names.contains(&label.as_str()) {
                label = format!("{name} ({kind} {index})");
                index += 1;
            }
        }
        labels.push(label.clone());
        targets.insert(label, json!({"fg_field":target["fg_field"],"value":target["value"]}));
    }
    let raw: Vec<_> = rows(&mapping["raw_materials"]).filter(|row|
        !submitted || !(truthy(&row["fg_serial_no"]) || truthy(&row["fg_batch_no"]))).cloned().collect();
    if labels.is_empty() || raw.is_empty() {
        return Err(if submitted && !labels.is_empty() && rows(&mapping["raw_materials"]).next().is_some() {
            "All raw materials are already mapped to finished goods"
        } else if submitted {
            "There are no serial / batch tracked raw materials or finished goods to map"
        } else {
            "Link the Serial and Batch Bundles of the raw materials and finished goods first."
        });
    }
    let mut draft = json!({"items":raw,"targets":targets,"labels":labels});
    let options = format!("\n{}", labels.join("\n"));
    let fields = raw.iter().enumerate().map(|(index, row)| {
        let key = index.to_string();
        let value = labels.iter().find(|label| {
            let target = &draft["targets"][*label];
            target["fg_field"].as_str().is_some_and(|field| row[field] == target["value"])
        }).cloned().unwrap_or_default();
        draft[&key] = json!(value);
        let tracking = row["serial_no"].as_str().filter(|value| !value.is_empty())
            .or_else(|| row["batch_no"].as_str()).unwrap_or_default();
        let label = format!("{} · {} · {}", row["item_code"].as_str().unwrap_or_default(), tracking, number(&row["qty"]).abs());
        selection_field(key, label, "Select", options.clone(), value)
    }).collect();
    Ok(prompt(MAPPING, "Save", draft, fields))
}

fn selection_field(key: String, label: String, fieldtype: &str, options: String, value: String) -> DialogFieldSpec {
    DialogFieldSpec {
        key, label, fieldtype: fieldtype.into(), options, value,
        required: false, checked: false, read_only: false, description: String::new(),
    }
}

fn prompt(title: &str, action: &str, draft_doc: Value, fields: Vec<DialogFieldSpec>) -> QuickEntryState {
    QuickEntryState {
        doctype: title.into(), title: title.into(), primary_action: action.into(),
        open: true, fields, draft_doc, ..Default::default()
    }
}

pub(super) fn open(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str) -> bool {
    let (Some(mut doc), Some(client)) = (state.frappe_current_document_payload.clone(), state.erp_client.clone()) else { return false };
    let mapping = action == MAPPING && mapping_available(&doc);
    if !mapping && !(action == INSPECTIONS && inspection_available(&doc)) { return false; }
    if desk.write.state.quick_entry.open || app.get_frappe_form_busy() { return true; }
    if mapping && doc["docstatus"] == 0 && state.frappe_form_dirty {
        doc["__unsaved"] = json!(1);
        let name = state.frappe_current_document.clone();
        spawn_form_write(app, desk, move || {
            let saved = client.savedocs(&doc, "Save").map_err(|error| friendly_message(error.as_ref()))?;
            if saved["doctype"] != STOCK_ENTRY || saved["name"] != name.as_str() {
                return Err("ERPNext did not return the saved Stock Entry.".into());
            }
            Ok(((STOCK_ENTRY.into(), name), saved))
        }, |app, state, desk, result| match result {
            Ok(saved) => {
                state.frappe_current_document_payload = Some(saved);
                state.frappe_form_dirty = false;
                repaint_frappe_form(app, state);
                open(app, state, desk, MAPPING);
            }
            Err(error) => show_alert(error, "red"),
        });
        return true;
    }
    let (method, args) = if mapping { (GET_MAPPING, json!({"stock_entry":doc["name"]})) }
        else { (CHECK_ITEMS, json!({"doctype":STOCK_ENTRY,"docstatus":doc["docstatus"],"items":doc["items"]})) };
    spawn_form_operation(app, desk, move || {
        client.post_method(method, &args).map(|result| (doc, result)).map_err(|error| friendly_message(error.as_ref()))
    }, move |app, state, desk, result| match result {
        Ok((doc, response)) if state.frappe_current_document_payload.as_ref() == Some(&doc) => {
            let result = if mapping {
                mapping_prompt(response, doc["docstatus"] == 1)
            } else {
                let items = inspectable_rows(&doc, &response);
                if rows(&response).next().is_none() {
                    let message = if incoming(doc["purpose"].as_str().unwrap_or_default()) {
                        "Enable Inspection Required before Purchase on the Item master."
                    } else { "Enable Inspection Required before Delivery on the Item master." };
                    Err(message)
                } else if items.is_empty() {
                    Err("All items in this document already have a linked Quality Inspection.")
                } else {
                    let fields = items.iter().enumerate().map(|(index, row)| selection_field(index.to_string(),
                        format!("{} · {} · {}", row["item_code"].as_str().unwrap_or_default(),
                            row["item_name"].as_str().unwrap_or_default(), number(&row["qty"])),
                        "Check", String::new(), String::new())).collect();
                    Ok(prompt(INSPECTION_PROMPT, "Create", json!({"items":items}), fields))
                }
            };
            match result {
                Ok(prompt) => {
                    desk.write.state.quick_entry = prompt;
                    sync_write_dialogs_to_ui(app, desk);
                }
                Err(message) => show_alert(message, "orange"),
            }
        }
        Ok(_) => {}
        Err(error) => show_alert(error, "red"),
    });
    true
}

pub(super) fn auto_assign(app: &AppWindow, desk: &mut FullDeskControllers) -> bool {
    let prompt = &mut desk.write.state.quick_entry;
    if prompt.doctype != MAPPING { return false; }
    if !prompt.open || prompt.busy { return true; }
    let labels: Vec<_> = rows(&prompt.draft_doc["labels"]).filter_map(Value::as_str).map(str::to_owned).collect();
    let mut by_item = HashMap::<&str, Vec<usize>>::new();
    let items = &prompt.draft_doc["items"];
    for (index, row) in rows(items).enumerate() {
        if labels.len() == 1 || truthy(&row["serial_no"]) {
            by_item.entry(row["item_code"].as_str().unwrap_or_default()).or_default().push(index);
        }
    }
    let mut assignments = Vec::new();
    for indexes in by_item.values().filter(|indexes| !labels.is_empty() && indexes.len() % labels.len() == 0) {
        let per_target = indexes.len() / labels.len();
        assignments.extend(indexes.iter().enumerate().map(|(offset, index)| (*index, offset / per_target)));
    }
    for (index, label_index) in assignments {
        prompt.fields[index].value = labels[label_index].clone();
        prompt.draft_doc[index.to_string()] = json!(labels[label_index]);
    }
    sync_write_dialogs_to_ui(app, desk);
    true
}

pub(super) fn submit(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) -> bool {
    let prompt = &desk.write.state.quick_entry;
    let mapping = prompt.doctype == MAPPING;
    if !mapping && prompt.doctype != INSPECTION_PROMPT { return false; }
    if !prompt.open || prompt.busy || app.get_frappe_form_busy() { return true; }
    let (Some(doc), Some(client)) = (state.frappe_current_document_payload.as_ref(), state.erp_client.clone()) else { return true };
    let draft = &prompt.draft_doc;
    let name = state.frappe_current_document.clone();
    let (method, args) = if mapping {
        let mapping: serde_json::Map<_, _> = rows(&draft["items"]).enumerate().filter_map(|(index, row)| {
            let key = row["name"].as_str()?;
            let target = draft[index.to_string()].as_str().map_or(Value::Null, |label| draft["targets"][label].clone());
            Some((key.to_owned(), target))
        }).collect();
        (SET_MAPPING, json!({"stock_entry":name,"mapping":mapping}))
    } else {
        let items: Vec<_> = rows(&draft["items"]).enumerate().filter(|(index, _)| truthy(&draft[index.to_string()]))
            .map(|(_, row)| { let mut row = row.clone(); row["__checked"] = json!(1); row }).collect();
        let inspection_type = if incoming(doc["purpose"].as_str().unwrap_or_default()) { "Incoming" } else { "Outgoing" };
        (MAKE_INSPECTIONS, json!({"company":doc["company"],"doctype":STOCK_ENTRY,"docname":name,
            "items":items,"inspection_type":inspection_type}))
    };
    let original_name = name.clone();
    if spawn_form_write(app, desk, move || {
        let result = client.post_method(method, &args).map_err(|error| friendly_message(error.as_ref()))?;
        Ok(((STOCK_ENTRY.into(), original_name), result))
    }, move |app, state, desk, result| {
        let prompt = &mut desk.write.state.quick_entry;
        match result {
            Ok(result) => {
                prompt.close();
                sync_write_dialogs_to_ui(app, desk);
                let names: Vec<_> = rows(&result).filter_map(Value::as_str).collect();
                match (mapping, names.as_slice()) {
                    (true, _) => show_alert("Mapping saved", "green"),
                    (_, [name]) => navigate_and_load(app, state, desk, Route::Form { doctype: QUALITY.into(), name: (*name).into() }),
                    (_, []) => {}
                    _ => open_filtered_list(app, state, desk, QUALITY, vec![
                        json!([QUALITY,"reference_type","=",STOCK_ENTRY]), json!([QUALITY,"reference_name","=",name]),
                    ]),
                }
            }
            Err(error) => {
                prompt.busy = false;
                prompt.error_message = error;
                sync_write_dialogs_to_ui(app, desk);
            }
        }
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
    true
}
