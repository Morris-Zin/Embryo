use super::*;
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_core::transaction_totals::{rounded_field, TransactionPrecision};
use crate::frappe_write::state::{DialogFieldSpec, QuickEntryState, json_value_to_display_string};
use serde_json::{Value, json};

const DOCTYPE: &str = "Stock Entry";
const WORK_DETAILS: &str = "erpnext.stock.doctype.stock_entry.stock_entry.get_work_order_details";
const DISASSEMBLY_QTY: &str = "erpnext.manufacturing.doctype.work_order.work_order.get_disassembly_available_qty";
const MAKE_STOCK_ENTRY: &str = "erpnext.manufacturing.doctype.work_order.work_order.make_stock_entry";
pub(in crate::frappe_core) const DISASSEMBLE: &str = "Disassemble";

pub(super) fn handles(doc: &Value, field: &str) -> bool {
    doc["doctype"] == DOCTYPE && doc["docstatus"] == 0
        && matches!(field, "work_order" | "source_stock_entry" | "fg_completed_qty"
            | "process_loss_qty" | "process_loss_percentage")
}

pub(in crate::frappe_core) fn field_read_only(doc: &Value, field: &str) -> bool {
    doc["doctype"] == DOCTYPE && match field {
        "bom_no" => truthy(&doc["work_order"]),
        "fg_completed_qty" => if truthy(&doc["job_card"]) { doc["purpose"] == "Manufacture" } else { truthy(&doc["pick_list"]) },
        _ => false,
    }
}

pub(in crate::frappe_core) fn hide_get_items(doc: &Value) -> bool {
    doc["doctype"] == DOCTYPE && (truthy(&doc["pick_list"])
        || (doc["purpose"] == "Manufacture" && truthy(&doc["job_card"])))
}

pub(in crate::frappe_core) fn disassemble_available(doc: &Value) -> bool {
    doc["doctype"] == DOCTYPE && doc["docstatus"] == 1 && doc["purpose"] == "Manufacture"
}

fn get_items(client: &ErpClient, doc: &mut Value) -> Result<(), String> {
    if truthy(&doc["work_order"]) || truthy(&doc["bom_no"])
        || (doc["purpose"] == DISASSEMBLE && truthy(&doc["source_stock_entry"]))
    {
        let response = client.call_document_method(doc, "get_items", &Value::Null)
            .map_err(|error| friendly_message(error.as_ref()))?;
        *doc = response["docs"].as_array().into_iter().flatten()
            .find(|updated| updated["doctype"] == DOCTYPE && updated["name"] == doc["name"])
            .cloned().ok_or_else(|| "Get Items did not return the Stock Entry draft.".to_owned())?;
    }
    Ok(())
}

fn available_quantity(client: &ErpClient, name: &Value) -> Result<Value, String> {
    client.post_method(DISASSEMBLY_QTY, &json!({"stock_entry_name":name}))
        .map_err(|error| friendly_message(error.as_ref()))
}

pub(super) fn edit_header(
    client: &ErpClient,
    doc: &mut Value,
    field: &str,
    precision: &TransactionPrecision<'_>,
) -> Result<(), String> {
    doc["__unsaved"] = json!(1);
    if field == "process_loss_qty" && truthy(&doc["process_loss_qty"]) {
        doc["process_loss_percentage"] = json!(rounded_field(
            number(&doc["process_loss_qty"]) / number(&doc["fg_completed_qty"]) * 100.0,
            "process_loss_qty", doc, precision,
        ));
        return Ok(());
    }
    if field == "process_loss_percentage" && truthy(&doc["process_loss_percentage"]) {
        doc["process_loss_qty"] = json!(rounded_field(
            number(&doc["fg_completed_qty"]) * number(&doc["process_loss_percentage"]) / 100.0,
            "process_loss_qty", doc, precision,
        ));
        return Ok(());
    }
    match field {
        "work_order" if truthy(&doc["work_order"]) && !truthy(&doc["job_card"]) => {
            let details = client.post_method(WORK_DETAILS, &json!({"work_order":doc["work_order"],"company":doc["company"]}))
                .map_err(|error| friendly_message(error.as_ref()))?;
            for key in ["from_bom", "bom_no", "fg_completed_qty", "use_multi_level_bom"] {
                doc[key] = details[key].clone();
            }
            let purpose = doc["purpose"].as_str().unwrap_or_default();
            let (source, target) = match purpose {
                "Material Transfer for Manufacture" => (None, Some("wip_warehouse")),
                "Manufacture" => (Some("wip_warehouse"), Some("fg_warehouse")),
                "Material Consumption for Manufacture" => (Some("wip_warehouse"), None),
                _ => (None, None),
            };
            for (field, key) in [("from_warehouse", source), ("to_warehouse", target)] {
                if let Some(key) = key.filter(|_| !truthy(&doc[field])) {
                    doc[field] = details[key].clone();
                }
            }
        }
        "source_stock_entry" if doc["purpose"] == DISASSEMBLE && truthy(&doc["source_stock_entry"]) => {
            let qty = available_quantity(client, &doc["source_stock_entry"])?;
            if crate::frappe_core::list::frappe_js_equal(&doc["fg_completed_qty"], &qty) {
                return Ok(());
            }
            doc["fg_completed_qty"] = qty;
            if truthy(&doc["job_card"]) || truthy(&doc["pick_list"]) {
                return Ok(());
            }
        }
        "fg_completed_qty" if !truthy(&doc["job_card"]) && !truthy(&doc["pick_list"]) => {}
        _ => return Ok(()),
    }
    get_items(client, doc)
}

pub(super) fn invoke(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str) -> bool {
    let (Some(doc), Some(client)) = (state.frappe_current_document_payload.clone(), state.erp_client.clone()) else { return false };
    match action {
        "get_items" if doc["docstatus"] == 0 && !hide_get_items(&doc) => {
            spawn_form_operation(app, desk, move || {
                let mut updated = doc.clone();
                get_items(&client, &mut updated).map(|()| (doc, updated))
            }, |app, state, _, result| match result {
                Ok((doc, updated)) if doc != updated && state.frappe_current_document_payload.as_ref() == Some(&doc) => {
                    state.frappe_current_document_payload = Some(updated);
                    state.frappe_form_dirty = true;
                    repaint_frappe_form(app, state);
                }
                Ok(_) => {}
                Err(error) => show_alert(error, "red"),
            });
            true
        }
        DISASSEMBLE if disassemble_available(&doc) => {
            if !desk.write.state.quick_entry.open {
                spawn_form_operation(app, desk, move || available_quantity(&client, &doc["name"]),
                    |app, _, desk, result| match result {
                        Ok(qty) => {
                            let value = json_value_to_display_string(Some(&qty));
                            desk.write.state.quick_entry = QuickEntryState {
                                doctype: DISASSEMBLE.into(), title: DISASSEMBLE.into(), open: true,
                                primary_action: DISASSEMBLE.into(), draft_doc: json!({"qty":qty}),
                                fields: vec![DialogFieldSpec {
                                    key: "qty".into(), label: "Qty to Disassemble".into(), fieldtype: "Float".into(),
                                    description: format!("Max: {value}"), value, required: true,
                                    options: String::new(), checked: false, read_only: false,
                                }],
                                ..Default::default()
                            };
                            sync_write_dialogs_to_ui(app, desk);
                        }
                        Err(error) => show_alert(error, "red"),
                    });
            }
            true
        }
        _ => false,
    }
}

pub(super) fn submit(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) -> bool {
    let prompt = &mut desk.write.state.quick_entry;
    if prompt.doctype != DISASSEMBLE { return false; }
    if !prompt.open || prompt.busy || app.get_frappe_form_busy() { return true; }
    let Some(qty) = prompt.draft_doc["qty"].as_f64().filter(|qty| *qty > 0.0) else {
        prompt.error_message = "Enter a positive quantity.".into();
        sync_write_dialogs_to_ui(app, desk);
        return true;
    };
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| disassemble_available(doc)) else { return true };
    prompt.close();
    sync_write_dialogs_to_ui(app, desk);
    if truthy(&doc["work_order"]) {
        let args = json!({"work_order_id":doc["work_order"], "purpose":DISASSEMBLE,
            "qty":qty, "source_stock_entry":doc["name"]});
        page_head::fetch_draft(app, state, desk, DOCTYPE, MAKE_STOCK_ENTRY, args);
    } else if let Some(client) = state.erp_client.clone() {
        let overrides = json!({"company":doc["company"],"source_stock_entry":doc["name"],"from_bom":doc["from_bom"],
            "bom_no":doc["bom_no"],"stock_entry_type":DISASSEMBLE,"purpose":DISASSEMBLE,"fg_completed_qty":qty});
        let meta = state.frappe_metadata.get(DOCTYPE).and_then(|meta| frappe_root_meta(meta, DOCTYPE))
            .unwrap_or_default();
        spawn_form_operation(app, desk, move || {
            let mut draft = khitmee_erp::write_path::build_new_doc(DOCTYPE, &meta, Some(&overrides));
            get_items(&client, &mut draft).map(|()| draft)
        }, |app, state, desk, result| match result {
            Ok(draft) => desk_writes::open_new_form(app, state, desk, DOCTYPE.into(), Some(draft)),
            Err(error) => show_alert(error, "red"),
        });
    }
    true
}
