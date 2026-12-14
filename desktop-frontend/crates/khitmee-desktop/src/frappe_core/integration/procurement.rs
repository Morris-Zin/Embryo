use super::*;
use super::page_head::{DraftDestination, DraftOutcome};
use crate::frappe_core::form::frappe_truthy;
use serde_json::{Value, json};

const SUPPLIER_DEFAULTS: &str = "erpnext.stock.doctype.material_request.material_request.get_item_default_suppliers";
const REQUEST_ORDER: &str = "erpnext.stock.doctype.material_request.material_request.make_purchase_order";
const REQUEST_SPLIT: &str = "erpnext.stock.doctype.material_request.material_request.make_purchase_orders_by_supplier";
const SALES_ORDER: &str = "erpnext.selling.doctype.sales_order.sales_order.make_purchase_order";
const INTERNAL_ORDER: &str = "erpnext.selling.doctype.sales_order.sales_order.make_inter_company_purchase_order";
const RECEIVED: &str = "erpnext.accounts.doctype.sales_invoice.sales_invoice.get_received_items";

pub(super) struct PurchaseOrderDialog {
    split: bool,
    lines: Vec<Value>,
    supplier: String,
}

fn number(value: &Value) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.parse().ok()).filter(|value| value.is_finite()).unwrap_or_default()
}

fn sales_order_open(doc: &Value, boot: Option<&Value>) -> bool {
    doc["doctype"] == "Sales Order" && doc["docstatus"] == 1 && !matches!(doc["status"].as_str(), Some("Closed" | "On Hold"))
        && frappe_boot_user_can(boot, "can_create", "Purchase Order")
}

pub(in crate::frappe_core) fn received_items(client: &ErpClient, doc: &Value, boot: Option<&Value>) -> Option<Value> {
    if !sales_order_open(doc, boot) || !frappe_truthy(doc.get("is_internal_customer")) { return None; }
    client.post_method(RECEIVED, &json!({"reference_name": doc["name"], "doctype": "Purchase Order",
        "reference_fieldname": "sales_order_item"})).ok()
}

pub(in crate::frappe_core) fn label(doc: &Value, boot: Option<&Value>, received: Option<&Value>, precision: usize) -> Option<&'static str> {
    if doc["doctype"] == "Material Request" && doc["docstatus"] == 1 && page_head::request_can_create(doc, boot) {
        return match doc["material_request_type"].as_str() {
            Some("Purchase") => Some("Purchase Order"),
            Some("Subcontracting") => Some("Subcontracted Purchase Order"),
            _ => None,
        };
    }
    if !sales_order_open(doc, boot) { return None; }
    if !frappe_truthy(doc.get("is_internal_customer")) {
        return (!frappe_truthy(doc.get("is_subcontracted"))).then_some("Purchase Order");
    }
    let received = received?.as_object()?;
    if received.is_empty() && frappe_truthy(doc.get("inter_company_order_reference")) { return None; }
    let factor = 10_f64.powi(precision.min(15) as i32);
    let pending = doc["items"].as_array().into_iter().flatten().any(|row| {
        let Some(name) = row["name"].as_str() else { return false };
        let conversion = number(&row["conversion_factor"]);
        let delivered = received.get(name).map_or(0.0, number);
        !frappe_truthy(row.get("closed")) && conversion > 0.0
            && ((number(&row["stock_qty"]) - delivered) / conversion * factor).round() > 0.0
    });
    pending.then_some(if doc["company"] == doc["represents_company"] { "Internal Purchase Order" } else { "Inter Company Purchase Order" })
}

fn sales_lines(doc: &Value) -> Vec<Value> {
    doc["items"].as_array().into_iter().flatten().filter_map(|row| {
        let stock = number(&row["stock_qty"]);
        let packed = doc["packed_items"].as_array().into_iter().flatten()
            .filter(|item| item["parent_detail_docname"] == row["name"]).collect::<Vec<_>>();
        let ordered = if packed.is_empty() { number(&row["ordered_qty"]) }
            else if packed.iter().all(|item| number(&item["ordered_qty"]) >= number(&item["qty"])) { stock }
            else { 0.0 };
        let conversion = number(&row["conversion_factor"]);
        if stock <= ordered || conversion <= 0.0 { return None; }
        Some(json!({"name": row["name"], "item_code": row["item_code"], "item_name": row["item_name"],
            "pending_qty": (stock - ordered) / conversion, "uom": row["uom"], "supplier": row["supplier"], "__checked": 1}))
    }).collect()
}

pub(super) fn open(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str) -> bool {
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return false };
    let received = state.desk_loads.form_extras.as_ref().and_then(|extras| extras.received_sales_order_items.as_ref());
    if label(doc, state.frappe_boot.as_ref(), received, state.sysdefaults.float_precision) != Some(action) { return false; }
    let name = state.frappe_current_document.clone();
    if name.is_empty() { return true; }
    let selected = page_head::selected_children(app, doc);
    if doc["doctype"] == "Sales Order" {
        if action == "Purchase Order" {
            let lines = sales_lines(doc);
            if lines.is_empty() { show_alert("Purchase Order already created for all Sales Order items", "orange"); }
            else { show(app, desk, false, lines); }
        } else if state.frappe_form_dirty {
            show_alert("You have unsaved changes in this form. Please save before you continue.", "orange");
        } else {
            page_head::fetch_draft(app, state, desk, "Purchase Order", page_head::MAPPED_DOC,
                page_head::mapped_doc_args(INTERNAL_ORDER, &name, &selected));
        }
        return true;
    }
    let Some(client) = state.erp_client.clone() else { return true };
    let args = json!({"source_name": name, "filtered_children": selected["items"].as_array().cloned().unwrap_or_default()});
    spawn_form_operation(app, desk, move || client.post_method(SUPPLIER_DEFAULTS, &args)
        .map_err(|error| friendly_message(error.as_ref())), move |app, state, desk, result| {
        let mut lines = match result {
            Ok(value) => value.as_array().cloned().unwrap_or_default(),
            Err(error) => return show_alert(error, "red"),
        };
        let supplier = lines.first().map_or(Value::Null, |line| line["supplier"].clone());
        if lines.iter().any(|line| line["supplier"].as_str().unwrap_or_default() != supplier.as_str().unwrap_or_default()) {
            for row in &mut lines {
                row["qty"] = row["pending_qty"].clone();
                row["__checked"] = json!(1);
            }
            return show(app, desk, true, lines);
        }
        if state.frappe_form_dirty { return show_alert("You have unsaved changes in this form. Please save before you continue.", "orange"); }
        let mut args = page_head::mapped_doc_args(REQUEST_ORDER, &name, &selected);
        args["args"] = json!(json!({"supplier": supplier}).to_string());
        page_head::fetch_draft(app, state, desk, "Purchase Order", page_head::MAPPED_DOC, args);
    });
    true
}

fn show(app: &AppWindow, desk: &mut FullDeskControllers, split: bool, mut lines: Vec<Value>) {
    for (index, line) in lines.iter_mut().enumerate() { line["idx"] = json!(index + 1); }
    let dialog = PurchaseOrderDialog { split, lines, supplier: String::new() };
    dialog.paint(app);
    app.set_procurement_dialog_open(true);
    desk.procurement_dialog = Some(dialog);
}

pub(super) fn close(app: &AppWindow, desk: &mut FullDeskControllers) {
    if desk.procurement_dialog.take().is_some() && desk.write.state.link_popup.open {
        desk.write.dismiss_link_popup();
        sync_write_dialogs_to_ui(app, desk);
    }
    app.set_procurement_dialog_open(false);
    app.set_procurement_dialog_busy(false);
}

impl PurchaseOrderDialog {
    fn paint(&self, app: &AppWindow) {
        let field = |key: String, label: String, kind: &str, value: &str, checked| FrappeDialogField {
            key: key.into(), label: label.into(), fieldtype: kind.into(), value: value.into(), checked,
            options: if kind == "Link" { "Supplier".into() } else { "".into() }, ..Default::default()
        };
        let mut fields = vec![field("bulk".into(), "Set Supplier".into(), "Link", &self.supplier, false)];
        for (index, line) in self.lines.iter().enumerate() {
            let item = line["item_code"].as_str().unwrap_or_default();
            let name = line["item_name"].as_str().unwrap_or_default();
            let uom = line["uom"].as_str().unwrap_or_default();
            fields.push(field(format!("check:{index}"), format!("{item} {name} · {} {uom}", number(&line["pending_qty"])),
                "Check", "", line["__checked"] == 1));
            if self.split {
                fields.push(field(format!("qty:{index}"), format!("Quantity for {item}"), "Float",
                    &display_number(&line["qty"]), false));
            }
            fields.push(field(format!("supplier:{index}"), format!("Supplier for {item}"), "Link", line["supplier"].as_str().unwrap_or_default(), false));
        }
        app.set_procurement_dialog_title(if self.split { "Select Supplier for Items" } else { "Select Items" }.into());
        app.set_procurement_dialog_fields(slint_model(fields));
    }

    pub(super) fn lookup(&self, key: &str) -> Option<Value> {
        (key == "bulk" || key.starts_with("supplier:")).then(|| if self.split {
            json!({"filters": {"disabled": 0, "prevent_pos": 0}})
        } else { json!({}) })
    }

    fn edit(&mut self, key: &str, value: &str) -> bool {
        if key == "bulk" {
            self.supplier = value.into();
            for row in self.lines.iter_mut().filter(|row| row["__checked"] == 1) { row["supplier"] = json!(value); }
            return true;
        }
        let Some((part, index)) = key.split_once(':') else { return false };
        let Some(row) = index.parse::<usize>().ok().and_then(|index| self.lines.get_mut(index)) else { return false };
        match part {
            "check" => { row["__checked"] = json!(u8::from(value == "1")); true }
            "supplier" => { row["supplier"] = json!(value); false }
            "qty" if self.split => { row["qty"] = json!(value); false }
            _ => false,
        }
    }
}

fn display_number(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| number(value).to_string())
}

pub(super) fn event(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str, key: &str, value: &str) {
    let Some(dialog) = desk.procurement_dialog.as_mut() else { return };
    match action {
        "close" => close(app, desk),
        "edit" | "choose" => {
            let repaint = dialog.edit(key, value);
            if action == "choose" || repaint {
                let fields = app.get_procurement_dialog_fields();
                if key == "bulk" && action == "edit" {
                    for (i, mut field) in fields.iter().enumerate().skip(1).filter(|(_, field)| field.key.starts_with("supplier:")) {
                        if let Some(row) = field.key.strip_prefix("supplier:").and_then(|index| index.parse::<usize>().ok()).and_then(|i| dialog.lines.get(i)) {
                            field.value = row["supplier"].as_str().unwrap_or_default().into();
                            fields.set_row_data(i, field);
                        }
                    }
                } else {
                    dialog.paint(app);
                }
            }
        }
        "lookup" => {
            let (Some(client), Some(_)) = (state.erp_client.clone(), dialog.lookup(key)) else { return };
            let current = if key == "bulk" { &dialog.supplier } else {
                key.strip_prefix("supplier:").and_then(|index| index.parse::<usize>().ok())
                    .and_then(|index| dialog.lines.get(index)).and_then(|line| line["supplier"].as_str()).unwrap_or_default()
            }.to_owned();
            desk_writes::start_link_search(app, desk, client, key, "Supplier", "Supplier", &current, state, None);
        }
        "submit" => submit(app, state, desk),
        _ => {}
    }
}

fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) {
    let (Some(dialog), Some(client)) = (&desk.procurement_dialog, state.erp_client.clone()) else { return };
    let split = dialog.split;
    let mut rows = dialog.lines.iter().filter(|line| line["__checked"] == 1).cloned().collect::<Vec<_>>();
    if rows.is_empty() { return show_alert("Please select Items from the Table", "orange"); }
    for row in &mut rows {
        if row["supplier"].as_str().is_none_or(|supplier| supplier.trim().is_empty()) {
            return show_alert("Supplier is required for all selected Items", "orange");
        }
        if split {
            let qty = number(&row["qty"]);
            if qty <= 0.0 || qty > number(&row["pending_qty"]) {
                return show_alert(format!("Quantity for {} must be greater than zero and cannot exceed {}",
                    row["item_code"].as_str().unwrap_or_default(), number(&row["pending_qty"])), "orange");
            }
            row["qty"] = json!(qty);
        }
    }
    let name = state.frappe_current_document.clone();
    let (endpoint, args) = if split { (REQUEST_SPLIT, json!({"source_name": name, "item_suppliers": rows})) }
        else { (SALES_ORDER, json!({"source_name": name, "selected_items": rows})) };
    if spawn_form_write(app, desk, move || {
        let orders = client.post_method(endpoint, &args).map_err(|error| friendly_message(error.as_ref()))?;
        Ok((("Purchase Order".into(), String::new()), orders))
    },
        move |app, state, desk, result| {
            app.set_procurement_dialog_busy(false);
            let rows = match result {
                Ok(response) => response.as_array().cloned().unwrap_or_default(),
                Err(error) => return show_alert(error, "red"),
            };
            close(app, desk);
            if let [order] = rows.as_slice() {
                if split {
                    if let Some(name) = order.as_str() { navigate_and_load(app, state, desk, Route::Form { doctype: "Purchase Order".into(), name: name.into() }); }
                } else {
                    page_head::show_mapped_response(
                        app, state, desk,
                        DraftDestination::Created("Purchase Order".into()),
                        Ok(DraftOutcome::Mapped(order.clone(), Vec::new())),
                    );
                }
            } else if split {
                page_head::show_created_orders(app, "Purchase Order", &rows);
            } else if !rows.is_empty() {
                open_filtered_list(app, state, desk, "Purchase Order", vec![json!(["Purchase Order", "sales_order", "=", name])]);
            }
        }) {
        app.set_procurement_dialog_busy(true);
    }
}
