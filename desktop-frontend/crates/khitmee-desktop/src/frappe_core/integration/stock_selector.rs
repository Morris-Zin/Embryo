use super::*;
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_write::state::{QuickEntryState, json_value_to_display_string};
use serde_json::{Value, json};

pub(super) const TITLE: &str = "Add Serial / Batch Bundle";
const AUTO: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.get_auto_data";
const LEDGERS: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.get_serial_batch_ledgers";
const ADD: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.add_serial_batch_ledgers";
const EXISTS: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.is_serial_batch_no_exists";
const SERIAL_BATCH: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.get_batch_no_from_serial_no";

#[derive(Clone)]
struct Selection {
    index: usize,
    doc: Value,
    row: Value,
}

impl Selection {
    fn load(state: &PilotState, index: usize) -> Option<Self> {
        let doc = state.frappe_current_document_payload.clone()
            .filter(|doc| doc["doctype"] == "Stock Entry" && doc["docstatus"] == 0)?;
        let row = doc["items"].get(index)?.clone();
        truthy(&row["item_code"]).then_some(Self { index, doc, row })
    }

    fn quantity(&self) -> f64 {
        ["stock_qty", "transfer_qty", "qty"].into_iter().map(|key| number(&self.row[key]))
            .find(|qty| *qty != 0.0).unwrap_or_default().abs()
    }

    fn outward(&self) -> bool { truthy(&self.row["s_warehouse"]) }

    fn warehouse(&self) -> Value {
        let key = if self.outward() { "s_warehouse" } else { "t_warehouse" };
        self.row.get("warehouse").filter(|value| truthy(value)).unwrap_or(&self.row[key]).clone()
    }

    fn auto(&self, client: &ErpClient, warehouse: &Value, qty: f64, based_on: &Value) -> Result<Vec<Value>, String> {
        if !self.outward() || qty == 0.0 { return Ok(Vec::new()); }
        let mut args = json!({
            "item_code": self.row["item_code"], "warehouse": warehouse, "qty": qty, "based_on": based_on,
            "has_serial_no": self.row["has_serial_no"], "has_batch_no": self.row["has_batch_no"],
            "posting_date": self.doc["posting_date"], "posting_time": self.doc["posting_time"],
        });
        if let Some(detail) = self.row.get("scio_detail") { args["scio_detail"] = detail.clone(); }
        rows(client, AUTO, &args)
    }
}

fn rows(client: &ErpClient, method: &str, args: &Value) -> Result<Vec<Value>, String> {
    let result = client.post_method(method, args).map_err(|error| friendly_message(error.as_ref()))?;
    Ok(result.as_array().cloned().unwrap_or_default())
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, index: usize) {
    let (Some(mut selection), Some(client)) = (Selection::load(state, index), state.erp_client.clone()) else { return };
    if desk.write.state.quick_entry.open { return; }
    let based_on = state.frappe_boot.as_ref().and_then(|boot| boot["sysdefaults"]["pick_serial_and_batch_based_on"].as_str())
        .filter(|value| !value.is_empty()).unwrap_or("FIFO").to_owned();
    spawn_form_operation(app, desk, move || {
        let fields = client.get_method("frappe.client.get_value", &[
            ("doctype", "Item"), ("filters", selection.row["item_code"].as_str().unwrap()),
            ("fieldname", r#"["has_batch_no","has_serial_no"]"#),
        ]).map_err(|error| friendly_message(error.as_ref()))?;
        let tracked = ["has_serial_no", "has_batch_no"];
        if tracked.iter().all(|key| !truthy(&fields[*key])) { return Ok(None); }
        for key in tracked { selection.row[key] = fields[key].clone(); }
        selection.row["type_of_transaction"] = json!(if selection.outward() { "Outward" } else { "Inward" });
        let entries = if truthy(&selection.row["serial_and_batch_bundle"]) {
            let voucher_no = if truthy(&selection.doc["__islocal"]) { json!("") } else { selection.row["parent"].clone() };
            let mut entries = rows(&client, LEDGERS, &json!({
                "item_code": selection.row["item_code"], "name": selection.row["serial_and_batch_bundle"],
                "voucher_no": voucher_no, "child_row": ""
            }))?;
            for row in &mut entries {
                row["qty"] = json!(number(&row["qty"]).abs());
                if truthy(&row["child_row"]) { row["name"] = row["child_row"].clone(); }
            }
            entries
        } else if let Some(serials) = selection.row["serial_no"].as_str().filter(|value| !value.is_empty()) {
            serials.lines().filter(|value| !value.is_empty())
                .map(|serial| json!({"serial_no": serial, "batch_no": selection.row["batch_no"]})).collect()
        } else if truthy(&selection.row["batch_no"]) {
            vec![json!({"batch_no": selection.row["batch_no"], "qty": selection.quantity()})]
        } else {
            selection.auto(&client, &selection.warehouse(), selection.quantity(), &json!(based_on))?
        };
        Ok(Some((selection, based_on, entries)))
    }, move |app, state, desk, result: Result<_, String>| match result {
        Ok(Some((selection, based_on, entries))) if state.frappe_current_document_payload.as_ref() == Some(&selection.doc) => {
            desk.write.state.child_row_modal.close();
            desk.write.dismiss_link_popup();
            let mut draft = json!({"warehouse": selection.warehouse(), "qty": selection.quantity(), "based_on": based_on});
            draft["last_fetch"] = fetch_values(&draft);
            let mut prompt = QuickEntryState {
                open: true, doctype: TITLE.into(), link_source: Some(index.to_string()),
                draft_doc: draft, ..Default::default()
            };
            prompt.fields.push(field("warehouse", "Warehouse", "Link", "Warehouse", &prompt.draft_doc["warehouse"]));
            if selection.outward() {
                prompt.fields.push(field("qty", "Qty to Fetch", "Float", "", &prompt.draft_doc["qty"]));
                prompt.fields.push(field("based_on", "Fetch Based On", "Select", "FIFO\nLIFO\nExpiry", &prompt.draft_doc["based_on"]));
            }
            let (scan, label) = if truthy(&selection.row["has_serial_no"]) { ("scan_serial_no", "Scan Serial No") }
                else { ("scan_batch_no", "Scan Batch No") };
            prompt.fields.push(field(scan, label, "Data", "", &Value::Null));
            prompt.draft_doc["tracked"] = selection.row;
            set_entries(&mut prompt, entries);
            desk.write.state.quick_entry = prompt;
            sync_write_dialogs_to_ui(app, desk);
        }
        Err(error) => show_alert(error, "red"),
        _ => {}
    });
}

fn field(key: &str, label: &str, fieldtype: &str, options: &str, value: &Value) -> DialogFieldSpec {
    DialogFieldSpec {
        key: key.into(), label: label.into(), fieldtype: fieldtype.into(), options: options.into(),
        value: json_value_to_display_string(Some(value)), required: false, checked: false, read_only: false,
        description: String::new(),
    }
}

fn set_entries(prompt: &mut QuickEntryState, entries: Vec<Value>) {
    prompt.fields.retain(|field| !field.key.starts_with("entry_"));
    prompt.draft_doc.as_object_mut().unwrap().retain(|key, _| !key.starts_with("entry_"));
    let tracked = prompt.draft_doc["tracked"].clone();
    for (index, entry) in entries.iter().chain(std::iter::once(&Value::Null)).enumerate() {
        for (column, label, kind, options, show) in [
            ("serial_no", "Serial No", "Link", "Serial No", truthy(&tracked["has_serial_no"])),
            ("batch_no", "Batch No", "Link", "Batch", truthy(&tracked["has_batch_no"])),
            ("qty", "Quantity", "Float", "", !truthy(&tracked["has_serial_no"])),
        ] {
            if !show { continue; }
            let key = format!("entry_{index}_{column}");
            prompt.fields.push(field(&key, &format!("{label} {}", index + 1), kind, options, &entry[column]));
            prompt.draft_doc[&key] = entry[column].clone();
        }
    }
    prompt.draft_doc["entries"] = json!(entries);
}

fn entries(prompt: &QuickEntryState) -> Vec<Value> {
    let original = prompt.draft_doc["entries"].as_array().unwrap();
    (0..=original.len()).filter_map(|index| {
        let mut row = original.get(index).cloned().unwrap_or(json!({}));
        for key in ["serial_no", "batch_no", "qty"] {
            if let Some(value) = prompt.draft_doc.get(format!("entry_{index}_{key}")) {
                if truthy(value) { row[key] = value.clone(); }
                else { row.as_object_mut().unwrap().remove(key); }
            }
        }
        (truthy(&row["serial_no"]) || truthy(&row["batch_no"])).then_some(row)
    }).collect()
}

fn selection(state: &PilotState, prompt: &QuickEntryState) -> Option<Selection> {
    let mut selection = Selection::load(state, prompt.link_source.as_ref()?.parse().ok()?)?;
    let tracked = &prompt.draft_doc["tracked"];
    if selection.row["item_code"] != tracked["item_code"] || selection.row["name"] != tracked["name"] { return None; }
    for key in ["has_serial_no", "has_batch_no", "type_of_transaction"] {
        selection.row[key] = tracked[key].clone();
    }
    Some(selection)
}

pub(super) fn link_options(state: &PilotState, prompt: &QuickEntryState, key: &str) -> Option<Value> {
    if !prompt.open || prompt.doctype != TITLE { return None; }
    let selected = selection(state, prompt)?;
    let doc = &selected.doc;
    let row = &selected.row;
    let warehouse = selected.warehouse();
    if key == "warehouse" {
        Some(json!({"query": "erpnext.controllers.queries.warehouse_query", "filters": [
            ["Bin","item_code","=",row["item_code"]], ["Warehouse","is_group","=",0], ["Warehouse","company","=",doc["company"]]
        ]}))
    } else if key.ends_with("_serial_no") {
        Some(json!({"filters": {"item_code": row["item_code"], "warehouse": ["=", warehouse]}}))
    } else if key.ends_with("_batch_no") {
        Some(json!({"query": "erpnext.controllers.queries.get_batch_no", "filters": {
            "item_code": row["item_code"], "warehouse": warehouse, "is_inward": !selected.outward(),
            "posting_date": doc["posting_date"], "posting_time": doc["posting_time"],
            "include_expired_batches": matches!(doc["purpose"].as_str(), Some("Material Receipt" | "Material Transfer" | "Material Issue"))
        }}))
    } else {
        None
    }
}

fn fetch_values(doc: &Value) -> Value {
    json!([doc["warehouse"], doc["qty"], doc["based_on"]])
}

pub(super) fn action(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, key: &str) {
    let fetch = matches!(key, "warehouse" | "qty" | "based_on");
    if !(fetch || matches!(key, "scan_serial_no" | "scan_batch_no")) { return; }
    let prompt = &mut desk.write.state.quick_entry;
    if !prompt.open || prompt.busy { return; }
    let (Some(selection), Some(client)) = (selection(state, prompt), state.erp_client.clone()) else { return };
    if fetch {
        let values = fetch_values(&prompt.draft_doc);
        if !selection.outward() || values == prompt.draft_doc["last_fetch"] { return; }
        prompt.draft_doc["last_fetch"] = values;
    } else if !truthy(&prompt.draft_doc[key]) {
        return;
    }
    let mut entries = entries(prompt);
    let data = prompt.draft_doc.clone();
    if spawn_form_operation(app, desk, move || -> Result<Vec<Value>, String> {
        if fetch {
            return selection.auto(&client, &data["warehouse"], number(&data["qty"]), &data["based_on"]);
        }
        let serial = &data["scan_serial_no"];
        let batch = &data["scan_batch_no"];
        if !truthy(serial) && !truthy(batch) { return Ok(entries); }
        let mut args = json!({"item_code": selection.row["item_code"], "type_of_transaction": selection.row["type_of_transaction"]});
        for (name, value) in [("serial_no", serial), ("batch_no", batch)] {
            if !value.is_null() { args[name] = value.clone(); }
        }
        client.post_method(EXISTS, &args).map_err(|error| friendly_message(error.as_ref()))?;
        if truthy(serial) {
            if entries.iter().any(|entry| entry["serial_no"] == *serial) { return Err("Serial No already exists.".into()); }
            let mut entry = json!({"serial_no": serial});
            if truthy(&selection.row["has_batch_no"]) {
                entry["batch_no"] = client.post_method(SERIAL_BATCH, &json!({"serial_no": serial}))
                    .map_err(|error| friendly_message(error.as_ref()))?;
            }
            entries.push(entry);
        } else if let Some(row) = entries.iter_mut().find(|entry| entry["batch_no"] == *batch) {
            row["qty"] = json!(number(&row["qty"]) + 1.0);
        } else {
            entries.push(json!({"batch_no": batch, "qty": 1}));
        }
        Ok(entries)
    }, |app, _, desk, result| {
        let prompt = &mut desk.write.state.quick_entry;
        prompt.busy = false;
        match result {
            Ok(entries) => {
                set_entries(prompt, entries);
                for key in ["scan_serial_no", "scan_batch_no"] { prompt.update_field(key, ""); }
                prompt.error_message.clear();
            }
            Err(error) => prompt.error_message = error,
        }
        sync_write_dialogs_to_ui(app, desk);
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }

}

pub(super) fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) {
    let prompt = &mut desk.write.state.quick_entry;
    let (Some(mut selection), Some(client)) = (selection(state, prompt), state.erp_client.clone()) else { return };
    let warehouse = prompt.draft_doc["warehouse"].clone();
    let entries = entries(prompt);
    let quantity = entries.iter().map(|row| if truthy(&row["qty"]) { number(&row["qty"]) } else { 1.0 }).sum::<f64>();
    let confirm = json!({"entries": entries, "warehouse": warehouse});
    let error = if entries.is_empty() { "Please add at least one Serial No / Batch No.".into() }
        else if !truthy(&warehouse) { "Please select a Warehouse.".into() }
        else if (quantity * 1e6).round() != (selection.quantity() * 1e6).round() && prompt.draft_doc["confirm"] != confirm {
            prompt.draft_doc["confirm"] = confirm;
            format!("Total quantity is {quantity}. Press Add Serial / Batch Bundle again to update the item quantity.")
        } else { String::new() };
    if !error.is_empty() {
        prompt.error_message = error;
        sync_write_dialogs_to_ui(app, desk);
        return;
    }
    let original = selection.doc.clone();
    selection.row["warehouse"] = warehouse.clone();
    selection.row["serial_no"] = json!("");
    selection.row["batch_no"] = json!("");
    selection.doc["items"][selection.index] = selection.row.clone();
    let args = json!({"entries": entries,"child_row": selection.row,"doc": selection.doc,"warehouse": warehouse});
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Stock Entry").cloned();
    if spawn_form_operation(app, desk, move || {
        let bundle = client.post_method(ADD, &args).map_err(|error| friendly_message(error.as_ref()))?;
        let name = bundle["name"].as_str().filter(|name| !name.is_empty()).ok_or("ERPNext did not return a Serial and Batch Bundle.")?;
        let row = &mut selection.doc["items"][selection.index];
        let factor = number(&row["conversion_factor"]);
        row["serial_and_batch_bundle"] = json!(name);
        row["use_serial_batch_fields"] = json!(0);
        row["basic_rate"] = bundle["avg_rate"].clone();
        row["qty"] = json!(number(&bundle["total_qty"]).abs() / if factor == 0.0 { 1.0 } else { factor });
        row["transfer_qty"] = json!(number(&bundle["total_qty"]).abs());
        row["serial_no"] = json!("");
        row["batch_no"] = json!("");
        let settings = super::super::transaction_totals::TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        let precision = settings.precision(&selection.doc);
        super::stock_entry::edit_row(&client, &mut selection.doc, selection.index, "basic_rate", &precision)?;
        Ok(selection.doc)
    }, move |app, state, desk, result: Result<Value, String>| {
        let prompt = &mut desk.write.state.quick_entry;
        prompt.busy = false;
        match result {
            Ok(doc) if state.frappe_current_document_payload.as_ref() == Some(&original) => {
                prompt.close();
                state.frappe_current_document_payload = Some(doc);
                state.frappe_form_dirty = true;
                app.set_frappe_primary_action_text("Save".into());
                repaint_frappe_form(app, state);
                crate::frappe_core::form::save_frappe_form(app, state, desk);
            }
            Ok(_) => prompt.error_message = "The form changed. Open the selector again.".into(),
            Err(error) => prompt.error_message = error,
        }
        sync_write_dialogs_to_ui(app, desk);
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
}

pub(super) fn edit_full_form(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let prompt = &desk.write.state.quick_entry;
    let Some(selection) = selection(state, prompt) else { return };
    let doctype = "Serial and Batch Bundle";
    let warehouse = prompt.draft_doc["warehouse"].clone();
    if let Some(name) = selection.row["serial_and_batch_bundle"].as_str().filter(|name| !name.is_empty()) {
        navigate_and_load(app, state, desk, Route::Form { doctype: doctype.into(), name: name.into() });
    } else {
        let draft = json!({
            "doctype": doctype, "docstatus": 0, "item_code": selection.row["item_code"], "warehouse": warehouse,
            "has_serial_no": selection.row["has_serial_no"], "has_batch_no": selection.row["has_batch_no"],
            "type_of_transaction": selection.row["type_of_transaction"], "company": selection.doc["company"],
            "voucher_type": "Stock Entry"
        });
        desk_writes::open_new_form(app, state, desk, doctype.into(), Some(draft));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, run_ui};

    #[test]
    fn stock_entry_bundle_selector_fetches_fifo_stock_and_applies_the_bundle() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no": 0, "has_batch_no": 1})
                } else if request.route.ends_with(".get_auto_data") {
                    json!([{"batch_no": "B1", "qty": 4}])
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name": "BUNDLE-1", "total_qty": -4, "avg_rate": 7.25})
                } else {
                    json!({})
                };
                DeskReply::json(json!({"message": message}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Stock Entry".into(), name: "STE-1".into() });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Stock Entry".into()];
                state.frappe_current_document = "STE-1".into();
                state.frappe_metadata.insert("Stock Entry".into(), json!({"docs":[
                    {"name":"Stock Entry","fields":[{"fieldname":"items","fieldtype":"Table","options":"Stock Entry Detail"}]},
                    {"name":"Stock Entry Detail","fields":[{"fieldname":"add_serial_batch_bundle","fieldtype":"Button",
                        "label":"Add Serial / Batch No","depends_on":"eval:doc.use_serial_batch_fields === 0"}]}
                ]}));
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Stock Entry","name":"STE-1","docstatus":0,"company":"Co","purpose":"Material Issue",
                    "posting_date":"2026-12-09","posting_time":"09:30:00","items":[
                        {"name":"LINE","doctype":"Stock Entry Detail","parent":"STE-1","item_code":"PART",
                         "s_warehouse":"Stores","qty":2,"transfer_qty":4,"conversion_factor":2,"use_serial_batch_fields":0}
                    ]
                }));
            }
            fixture.app.set_frappe_show_primary_action(true);
            fixture.app.invoke_frappe_grid_open("items".into(), 0);
            assert!(fixture.app.get_child_modal_fields().iter().any(|field| field.key == "add_serial_batch_bundle"));
            fixture.app.invoke_child_modal_field_accepted("add_serial_batch_bundle".into(), "".into());
            events.until("stock entry batch selector", || fixture.app.get_quick_entry_open());
            fixture.app.invoke_quick_entry_save_clicked();
            events.until("updated bundle", || fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["items"][0]["serial_and_batch_bundle"] == "BUNDLE-1"));
            {
                let state = fixture.state.borrow();
                let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
                assert_eq!(row["qty"].as_f64(), Some(2.0));
                assert_eq!(row["basic_rate"], 7.25);
                assert_eq!(row["use_serial_batch_fields"], 0);
                assert!(state.frappe_form_dirty);
            }
            let requests = server.requests.lock().unwrap();
            let auto = requests.iter().find(|req| req.route.ends_with(".get_auto_data")).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&auto.body).unwrap(), json!({
                "item_code":"PART","warehouse":"Stores","qty":4.0,"based_on":"FIFO","has_serial_no":0,"has_batch_no":1,
                "posting_date":"2026-12-09","posting_time":"09:30:00"
            }));
            let add = requests.iter().find(|req| req.route.ends_with(".add_serial_batch_ledgers")).unwrap();
            let payload: Value = serde_json::from_str(&add.body).unwrap();
            assert_eq!(payload["entries"], json!([{"batch_no":"B1","qty":4}]));
            assert_eq!(payload["warehouse"], "Stores");
            assert_eq!(payload["child_row"]["name"], "LINE");
            assert_eq!(payload["child_row"]["type_of_transaction"], "Outward");
            assert_eq!(payload["doc"]["name"], "STE-1");
        });
    }
}
