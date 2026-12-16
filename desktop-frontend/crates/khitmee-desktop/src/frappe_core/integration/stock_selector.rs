use super::*;
use crate::frappe_core::list::{frappe_js_equal as values_equal, frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_write::state::{QuickEntryState, json_value_to_display_string};
use serde_json::{Value, json};

pub(super) const TITLE: &str = "Add Serial / Batch Bundle";
const CREATE: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.create_serial_nos";
const DOWNLOAD: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.download_blank_csv_template";
const UPLOAD: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.upload_csv_file";
const AUTO: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.get_auto_data";
const LEDGERS: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.get_serial_batch_ledgers";
const ADD: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.add_serial_batch_ledgers";
const EXISTS: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.is_serial_batch_no_exists";
const SERIAL_BATCH: &str = "erpnext.stock.doctype.serial_and_batch_bundle.serial_and_batch_bundle.get_batch_no_from_serial_no";
const BATCH_QTY: &str = "erpnext.stock.doctype.batch.batch.get_batch_qty";

#[derive(Clone)]
struct Selection {
    index: usize,
    doc: Value,
    row: Value,
}

impl Selection {
    fn load(state: &PilotState, index: usize, rejected: bool) -> Option<Self> {
        let doc = state.frappe_current_document_payload.clone()
            .filter(|doc| doc["docstatus"] == 0)?;
        let mut row = doc["items"].get(index)?.clone();
        let doctype = doc["doctype"].as_str()?;
        if !truthy(&row["item_code"])
            || (matches!(doctype, "Sales Invoice" | "Purchase Invoice") && !truthy(&doc["update_stock"])) {
            return None;
        }
        let positive = number(&row["qty"]) > 0.0;
        let outward = match doctype {
            "Stock Entry" => truthy(&row["s_warehouse"]),
            "Stock Reconciliation" => false,
            "Sales Invoice" | "Delivery Note" => positive,
            "Purchase Invoice" | "Purchase Receipt" => {
                row["is_rejected"] = json!(rejected);
                if rejected { truthy(&doc["is_return"]) } else { !positive }
            }
            _ => return None,
        };
        row["type_of_transaction"] = json!(if outward { "Outward" } else { "Inward" });
        Some(Self { index, doc, row })
    }

    fn bundle_field(&self) -> &str {
        if truthy(&self.row["is_rejected"]) { "rejected_serial_and_batch_bundle" } else { "serial_and_batch_bundle" }
    }

    fn warehouse_field(&self) -> &str {
        if truthy(&self.row["is_rejected"]) { "rejected_warehouse" } else { "warehouse" }
    }

    fn quantity(&self) -> f64 {
        if truthy(&self.row["is_rejected"]) { return number(&self.row["rejected_qty"]).abs(); }
        ["stock_qty", "transfer_qty", "qty"].into_iter().map(|key| number(&self.row[key]))
            .find(|qty| *qty != 0.0).unwrap_or_default().abs()
    }

    fn outward(&self) -> bool { self.row["type_of_transaction"] == "Outward" }

    fn warehouse(&self) -> Value {
        if truthy(&self.row["is_rejected"]) { return self.row["rejected_warehouse"].clone(); }
        let key = if self.outward() { "s_warehouse" } else { "t_warehouse" };
        self.row.get("warehouse").filter(|value| truthy(value)).unwrap_or(&self.row[key]).clone()
    }

    fn auto(&self, client: &ErpClient, warehouse: &Value, qty: f64, based_on: &Value) -> Result<Vec<Value>, String> {
        if !self.outward() || qty == 0.0 { return Ok(Vec::new()); }
        let mut args = json!({
            "item_code": self.row["item_code"], "qty": qty, "based_on": based_on,
            "has_serial_no": self.row["has_serial_no"], "has_batch_no": self.row["has_batch_no"],
        });
        let warehouse = if !truthy(warehouse) && self.warehouse_field() == "warehouse" {
            self.row.get("s_warehouse").unwrap_or(warehouse)
        } else { warehouse };
        if !warehouse.is_null() { args["warehouse"] = warehouse.clone(); }
        for key in ["posting_date", "posting_time"] {
            if let Some(value) = self.doc.get(key) { args[key] = value.clone(); }
        }
        if let Some(detail) = self.row.get("scio_detail") { args["scio_detail"] = detail.clone(); }
        rows(client, AUTO, &args)
    }
}

fn rows(client: &ErpClient, method: &str, args: &Value) -> Result<Vec<Value>, String> {
    let result = client.post_method(method, args).map_err(|error| friendly_message(error.as_ref()))?;
    Ok(result.as_array().cloned().unwrap_or_default())
}

fn normalized_rows(rows: impl IntoIterator<Item = Value>) -> Vec<Value> {
    rows.into_iter().map(|mut row| {
        row["qty"] = json!(number(&row["qty"]).abs());
        if truthy(&row["child_row"]) { row["name"] = row["child_row"].clone(); }
        row
    }).collect()
}

pub(crate) fn row_button(key: &str, doctype: &Value) -> bool {
    match key {
        "pick_serial_and_batch" => matches!(doctype.as_str(), Some("Sales Invoice Item" | "Delivery Note Item")),
        "add_serial_batch_bundle" => matches!(doctype.as_str(), Some("Stock Entry Detail" | "Stock Reconciliation Item" | "Purchase Receipt Item" | "Purchase Invoice Item")),
        "add_serial_batch_for_rejected_qty" => matches!(doctype.as_str(), Some("Purchase Receipt Item" | "Purchase Invoice Item")),
        _ => false,
    }
}

pub(super) fn disabled(boot: Option<&Value>) -> bool {
    boot.is_some_and(|boot| truthy(&boot["sysdefaults"]["disable_serial_no_and_batch_selector"]))
}

// transaction.js: show_batch_dialog_if_required
pub(super) fn transaction_autopens(doc: &Value, row: &Value, boot: Option<&Value>) -> bool {
    let show = match doc["doctype"].as_str() {
        Some("Sales Invoice" | "Purchase Invoice") => truthy(&doc["update_stock"]),
        Some("Purchase Receipt" | "Delivery Note") => true,
        _ => false,
    };
    show && !truthy(&row["use_serial_batch_fields"]) && !disabled(boot)
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, index: usize, rejected: bool) {
    let (Some(mut selection), Some(client)) = (Selection::load(state, index, rejected), state.erp_client.clone()) else { return };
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
        let has_serial = truthy(&selection.row["has_serial_no"]);
        let has_batch = truthy(&selection.row["has_batch_no"]);
        let label = match (has_serial, has_batch) {
            (true, true) => "Serial Nos / Batch Nos",
            (true, _) => "Serial Nos",
            _ => "Batch Nos",
        };
        if matches!(selection.doc["doctype"].as_str(), Some("Sales Invoice" | "Delivery Note")) {
            selection.row["title"] = json!(match (has_serial, has_batch) {
                (true, true) => "Select Serial and Batch",
                (true, _) => "Select Serial No",
                _ => "Select Batch No",
            });
        }
        let bundle = &selection.row[selection.bundle_field()];
        let has_bundle = truthy(bundle);
        let mut entries = Vec::new();
        let mut error = String::new();
        let mut clear = None;
        let mut scanned = None;
        if selection.quantity() > 0.0 && !truthy(&selection.row["serial_and_batch_bundle"]) {
            let serial = &selection.row["serial_no"];
            let batch = &selection.row["batch_no"];
            if let Some(serial) = serial.as_str().filter(|serial| !serial.is_empty()) {
                clear = Some("serial_no");
                if serial.contains('\n') {
                    entries.extend(serial.split('\n').map(|serial| {
                        let mut entry = json!({"serial_no": serial});
                        if let Some(batch) = selection.row.get("batch_no") { entry["batch_no"] = batch.clone(); }
                        entry
                    }));
                } else if has_serial {
                    scanned = Some("scan_serial_no");
                }
            } else if truthy(batch) {
                clear = Some("batch_no");
                if !has_serial { scanned = Some("scan_batch_no"); }
            }
        }
        if let Some(key) = scanned {
            let result = if key == "scan_serial_no" {
                scan(&client, &selection, &mut entries, Some(&selection.row["serial_no"]), None)
            } else {
                scan(&client, &selection, &mut entries, None, Some(&selection.row["batch_no"]))
            };
            if let Err(message) = result { error = message; }
        }
        let is_return = truthy(&selection.doc["is_return"]);
        if has_bundle || (is_return && truthy(&selection.doc["return_against"])) {
            let voucher_no = if truthy(&selection.doc["__islocal"]) { json!("") } else { selection.row["parent"].clone() };
            let mut args = json!({
                "item_code": selection.row["item_code"], "voucher_no": voucher_no,
                "child_row": if is_return { selection.row.clone() } else { json!("") },
            });
            if let Some(bundle) = selection.row.get(selection.bundle_field()) { args["name"] = bundle.clone(); }
            match rows(&client, LEDGERS, &args) {
                Ok(rows) => entries.extend(normalized_rows(rows)),
                Err(message) => error = message,
            }
        } else if clear.is_none() && !truthy(&selection.row["serial_no"]) && !truthy(&selection.row["batch_no"]) {
            match selection.auto(&client, &selection.warehouse(), selection.quantity(), &json!(based_on)) {
                Ok(rows) => entries = rows,
                Err(message) => error = message,
            }
        }
        if let Some(key) = clear { selection.row[key] = json!(""); }
        let action = format!("{} {label}", if has_bundle { "Update" } else { "Add" });
        Ok(Some((selection, based_on, entries, action, error, clear)))
    }, move |app, state, desk, result: Result<_, String>| match result {
        Ok(Some((selection, based_on, entries, action, error, clear))) if state.frappe_current_document_payload.as_ref() == Some(&selection.doc) => {
            desk.write.state.child_row_modal.close();
            desk.write.dismiss_link_popup();
            let mut draft = json!({"warehouse": selection.warehouse(), "qty": selection.quantity(), "based_on": based_on});
            draft["last_fetch"] = fetch_values(&draft);
            let mut prompt = QuickEntryState {
                open: true, doctype: TITLE.into(), link_source: Some(index.to_string()),
                title: selection.row["title"].as_str().unwrap_or(&action).to_owned(),
                primary_action: action, draft_doc: draft, ..Default::default()
            };
            if selection.outward() {
                prompt.fields.push(field("qty", "Qty to Fetch", "Float", "", &prompt.draft_doc["qty"]));
                prompt.fields.push(field("based_on", "Fetch Based On", "Select", "FIFO\nLIFO\nExpiry", &prompt.draft_doc["based_on"]));
            }
            let mut item = field("item_code", "Item Code", "Data", "", &selection.row["item_code"]);
            item.read_only = true;
            prompt.fields.push(item);
            prompt.fields.push(field("warehouse", "Warehouse", "Link", "Warehouse", &prompt.draft_doc["warehouse"]));
            let has_serial = truthy(&selection.row["has_serial_no"]);
            let (scan, label) = if has_serial { ("scan_serial_no", "Scan Serial No") } else { ("scan_batch_no", "Scan Batch No") };
            prompt.fields.push(field(scan, label, "Data", "", &Value::Null));
            if !selection.outward() {
                if has_serial {
                    prompt.fields.push(field("enter_manually", "Enter Manually", "Check", "", &Value::Null));
                    prompt.update_field("enter_manually", if clear.is_none() && entries.is_empty() { "1" } else { "0" });
                    let mut range = field("serial_no_range", "Serial No Range", "Data", "", &Value::Null);
                    range.description = "SN-01::10 for SN-01 to SN-10".into();
                    prompt.fields.push(range);
                    let mut manual = field("upload_serial_nos", "Enter Serial Nos", "Small Text", "", &Value::Null);
                    manual.description = "Enter each serial no in a new line".into();
                    prompt.fields.push(manual);
                }
                prompt.fields.push(field("import_using_csv_file", "Import Using CSV file", "Check", "", &Value::Null));
                prompt.update_field("import_using_csv_file", if has_serial { "0" } else { "1" });
                prompt.fields.push(field("download_csv", "Download CSV Template", "Button", "", &Value::Null));
                prompt.fields.push(field("attach_serial_batch_csv", "Attach CSV File", "Attach", "", &Value::Null));
            }
            prompt.error_message = error;
            if clear.is_some() {
                state.frappe_form_dirty = true;
                app.set_frappe_primary_action_text("Save".into());
            }
            state.frappe_current_document_payload.as_mut().unwrap()["items"][index] = selection.row.clone();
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
        if index < entries.len() {
            let key = format!("entry_{index}_delete");
            prompt.fields.push(field(&key, &format!("Delete Row {}", index + 1), "Button", "", &Value::Null));
        }
    }
    prompt.draft_doc["entries"] = json!(entries);
}

pub(super) fn visible(prompt: &QuickEntryState, key: &str) -> bool {
    if prompt.doctype != TITLE { return true; }
    let manual = truthy(&prompt.draft_doc["enter_manually"]);
    let csv = truthy(&prompt.draft_doc["import_using_csv_file"]);
    match key {
        "enter_manually" | "download_csv" | "attach_serial_batch_csv" => {
            if key == "enter_manually" { !csv } else { csv }
        }
        "import_using_csv_file" => !manual,
        "serial_no_range" | "upload_serial_nos" => manual,
        _ if key.starts_with("entry_") => !manual || prompt.draft_doc["entries"].as_array().is_some_and(|rows| !rows.is_empty()),
        _ => true,
    }
}

pub(super) fn edited(prompt: &mut QuickEntryState, key: &str) {
    if prompt.doctype != TITLE { return; }
    if truthy(&prompt.draft_doc[key]) {
        match key {
            "enter_manually" => prompt.update_field("import_using_csv_file", "0"),
            "import_using_csv_file" => prompt.update_field("enter_manually", "0"),
            _ => {}
        }
    }
}

fn entry_key(key: &str) -> Option<(usize, &str)> {
    let rest = key.strip_prefix("entry_")?;
    let (index, column) = rest.split_once('_')?;
    Some((index.parse().ok()?, column))
}

fn entries(prompt: &QuickEntryState) -> Vec<Value> {
    let original = prompt.draft_doc["entries"].as_array().unwrap();
    (0..=original.len()).filter_map(|index| {
        let mut row = original.get(index).cloned().unwrap_or(json!({}));
        for key in ["serial_no", "batch_no", "qty"] {
            if let Some(value) = prompt.draft_doc.get(format!("entry_{index}_{key}")) {
                if !value.is_null() { row[key] = value.clone(); }
            }
        }
        (truthy(&row["serial_no"]) || truthy(&row["batch_no"])).then_some(row)
    }).collect()
}

fn selection(state: &PilotState, prompt: &QuickEntryState) -> Option<Selection> {
    let tracked = &prompt.draft_doc["tracked"];
    let mut selection = Selection::load(state, prompt.link_source.as_ref()?.parse().ok()?, truthy(&tracked["is_rejected"]))?;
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
    let stock_entry = doc["doctype"] == "Stock Entry";
    let reconciliation = doc["doctype"] == "Stock Reconciliation";
    let warehouse = ["s_warehouse", "t_warehouse", "warehouse"].into_iter()
        .map(|key| &row[key]).find(|value| truthy(value)).cloned().unwrap_or(Value::Null);
    if key == "warehouse" {
        Some(json!({"query": "erpnext.controllers.queries.warehouse_query", "filters": [
            ["Bin","item_code","=",row["item_code"]], ["Warehouse","is_group","=",0], ["Warehouse","company","=",doc["company"]]
        ]}))
    } else if key.ends_with("_serial_no") {
        let warehouse = if stock_entry { warehouse } else if selected.outward() || reconciliation {
            selected.warehouse()
        } else { json!("") };
        Some(json!({"filters": {"item_code": row["item_code"], "warehouse": ["=", warehouse]}}))
    } else if key.ends_with("_batch_no") {
        Some(json!({"query": "erpnext.controllers.queries.get_batch_no", "filters": {
            "item_code": row["item_code"], "warehouse": warehouse,
            "is_inward": (stock_entry && !selected.outward()) || (matches!(doc["doctype"].as_str(), Some("Purchase Invoice" | "Purchase Receipt")) && !truthy(&doc["is_return"])),
            "posting_date": doc["posting_date"], "posting_time": doc["posting_time"],
            "include_expired_batches": reconciliation || (stock_entry && matches!(doc["purpose"].as_str(), Some("Material Receipt" | "Material Transfer" | "Material Issue")))
        }}))
    } else {
        None
    }
}

fn fetch_values(doc: &Value) -> Value {
    json!([doc["warehouse"], doc["qty"], doc["based_on"]])
}

fn serial_range(value: &str) -> Option<String> {
    let mut parts = value.trim().split("::");
    let from = parts.next()?;
    let to = parts.next()?;
    let width = to.encode_utf16().count();
    let prefix_len = from.encode_utf16().count().saturating_sub(width);
    let split = from.char_indices().scan(0, |units, (index, ch)| {
        let at = *units;
        *units += ch.len_utf16();
        Some((at, index))
    }).find(|&(units, _)| units >= prefix_len)?.1;
    let (prefix, from) = from.split_at(split);
    let (from, to): (u64, u64) = (from.parse().ok()?, to.parse().ok()?);
    let count = usize::try_from(to.checked_sub(from)?.checked_add(1)?).ok()?;
    let mut serials = String::new();
    serials.try_reserve(count.checked_mul(prefix.len() + width + 1)?).ok()?;
    use std::fmt::Write;
    for number in from..=to {
        if number != from { serials.push('\n'); }
        write!(serials, "{prefix}{number:0width$}").ok()?;
    }
    Some(serials)
}

fn scan(client: &ErpClient, selection: &Selection, entries: &mut Vec<Value>, serial: Option<&Value>, batch: Option<&Value>) -> Result<(), String> {
    let mut args = json!({"item_code": selection.row["item_code"], "type_of_transaction": selection.row["type_of_transaction"]});
    for (name, value) in [("serial_no", serial), ("batch_no", batch)] {
        if let Some(value) = value { args[name] = value.clone(); }
    }
    client.post_method(EXISTS, &args).map_err(|error| friendly_message(error.as_ref()))?;
    if let Some(serial) = serial {
        if entries.iter().any(|entry| entry["serial_no"] == *serial) {
            return Err(format!("Serial No {} already exists", serial.as_str().unwrap_or_default()));
        }
        let mut entry = json!({"serial_no": serial});
        if truthy(&selection.row["has_batch_no"]) {
            entry["batch_no"] = client.post_method(SERIAL_BATCH, &json!({"serial_no": serial}))
                .map_err(|error| friendly_message(error.as_ref()))?;
        }
        entries.push(entry);
    } else if let Some(batch) = batch {
        if let Some(row) = entries.iter_mut().find(|entry| entry["batch_no"] == *batch) {
            row["qty"] = json!(number(&row["qty"]) + 1.0);
        } else {
            entries.push(json!({"batch_no": batch, "qty": 1}));
        }
    }
    Ok(())
}

enum ActionResult {
    Entries(Vec<Value>),
    Imported(Vec<Value>, String),
    Downloaded(std::path::PathBuf),
    Unchanged,
}

pub(super) fn action(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, key: &str) {
    let prompt = &mut desk.write.state.quick_entry;
    if !prompt.open || prompt.doctype != TITLE || prompt.busy { return; }
    if key == "serial_no_range" {
        expand_range(prompt);
        sync_write_dialogs_to_ui(app, desk);
        return;
    }
    if let Some((index, column)) = entry_key(key) {
        let mut rows = entries(prompt);
        if column == "delete" {
            if index < rows.len() { rows.remove(index); }
            set_entries(prompt, rows);
            sync_write_dialogs_to_ui(app, desk);
            return;
        }
        let edited = rows.get(index).cloned();
        set_entries(prompt, rows);
        sync_write_dialogs_to_ui(app, desk);
        if column == "batch_no" {
            if let Some(row) = edited.filter(|row| truthy(&row["batch_no"]) && number(&row["qty"]) == 0.0) {
                fetch_batch_qty(app, state, desk, index, row);
            }
        }
        return;
    }
    let fetch = matches!(key, "warehouse" | "qty" | "based_on");
    if !(fetch || matches!(key, "scan_serial_no" | "scan_batch_no" | "download_csv" | "attach_serial_batch_csv")) { return; }
    let (Some(selection), Some(client)) = (selection(state, prompt), state.erp_client.clone()) else { return };
    if fetch {
        let values = fetch_values(&prompt.draft_doc);
        if values == prompt.draft_doc["last_fetch"] { return; }
        if values[0] != prompt.draft_doc["last_fetch"][0] { prompt.draft_doc["warehouse_changed"] = json!(true); }
        prompt.draft_doc["last_fetch"] = values;
        if !selection.outward() || number(&prompt.draft_doc["qty"]) == 0.0 { return; }
    } else if matches!(key, "scan_serial_no" | "scan_batch_no") && !truthy(&prompt.draft_doc[key]) {
        return;
    }
    if matches!(key, "scan_serial_no" | "scan_batch_no") {
        prompt.update_field("enter_manually", "0");
    }
    let mut picked_file = None;
    if key == "attach_serial_batch_csv" && !truthy(&prompt.draft_doc[key]) {
        let Some(path) = pick_csv_file() else { return; };
        picked_file = Some(path);
    }
    let mut entries = entries(prompt);
    let mut data = prompt.draft_doc.clone();
    if let Some(path) = picked_file {
        data[key] = json!(path.to_string_lossy().as_ref());
    }
    let key = key.to_owned();
    let action = key.clone();
    if spawn_form_operation(app, desk, move || -> Result<ActionResult, String> {
        if fetch {
            let based_on = data["based_on"].as_str().filter(|value| !value.is_empty()).unwrap_or("FIFO");
            return selection.auto(&client, &data["warehouse"], number(&data["qty"]), &json!(based_on)).map(ActionResult::Entries);
        }
        match action.as_str() {
            "download_csv" => {
                let mut content = Vec::new();
                if truthy(&selection.row["has_serial_no"]) { content.push("Serial No"); }
                if truthy(&selection.row["has_batch_no"]) { content.extend(["Batch No", "Quantity"]); }
                let bytes = download_template(&client, &content)?;
                let path = crate::frappe_report::export::default_export_dir().join("serial_and_batch_bundle.csv");
                save_template(&path, &bytes).map(ActionResult::Downloaded)
            }
            "attach_serial_batch_csv" => {
                let path = data["attach_serial_batch_csv"].as_str().filter(|path| !path.is_empty())
                    .map(std::path::PathBuf::from);
                let Some(path) = path else { return Ok(ActionResult::Unchanged); };
                let upload = client.upload_file_path("", "", &path, true, None)
                    .map_err(|error| friendly_message(error.as_ref()))?;
                let file_url = upload.file_url;
                let result = client.post_method(UPLOAD, &json!({"item_code": selection.row["item_code"], "file_path": file_url.clone()}))
                    .map_err(|error| friendly_message(error.as_ref()))?;
                if let Some(imported) = ["serial_nos", "batch_nos"].into_iter()
                    .filter_map(|key| result[key].as_array()).find(|rows| !rows.is_empty()) {
                    entries.extend(normalized_rows(imported.iter().cloned()));
                }
                Ok(ActionResult::Imported(entries, file_url))
            }
            _ if truthy(&data[&action]) => {
                let serial = (action == "scan_serial_no").then_some(&data[&action]);
                let batch = (action == "scan_batch_no").then_some(&data[&action]);
                scan(&client, &selection, &mut entries, serial, batch)?;
                Ok(ActionResult::Entries(entries))
            }
            _ => Ok(ActionResult::Unchanged),
        }
    }, move |app, _, desk, result| {
        let prompt = &mut desk.write.state.quick_entry;
        if !prompt.open || prompt.doctype != TITLE { return; }
        prompt.busy = false;
        match result {
            Ok(ActionResult::Entries(entries)) => {
                set_entries(prompt, entries);
                if matches!(key.as_str(), "scan_serial_no" | "scan_batch_no") { prompt.update_field(&key, ""); }
                prompt.error_message.clear();
            }
            Ok(ActionResult::Imported(entries, file_url)) => {
                set_entries(prompt, entries);
                prompt.update_field("attach_serial_batch_csv", &file_url);
                prompt.error_message.clear();
            }
            Ok(ActionResult::Downloaded(path)) => show_alert(format!("Downloaded {}", path.display()), "green"),
            Ok(ActionResult::Unchanged) => {}
            Err(error) => {
                if fetch { prompt.draft_doc["last_fetch"] = Value::Null; }
                prompt.error_message = error;
            }
        }
        sync_write_dialogs_to_ui(app, desk);
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
}

fn fetch_batch_qty(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, index: usize, row: Value) {
    let prompt = &desk.write.state.quick_entry;
    let (Some(selection), Some(client)) = (selection(state, prompt), state.erp_client.clone()) else { return };
    if !selection.outward() { return; }
    let warehouse = ["s_warehouse", "t_warehouse", "warehouse"].into_iter()
        .map(|key| &selection.row[key]).find(|value| truthy(value)).cloned().unwrap_or(Value::Null);
    let batch = row["batch_no"].clone();
    let mut args = json!({"batch_no": batch.clone(), "warehouse": warehouse, "item_code": selection.row["item_code"]});
    for key in ["posting_date", "posting_time"] {
        if let Some(value) = selection.doc.get(key) { args[key] = value.clone(); }
    }
    if spawn_form_operation(app, desk, move || {
        client.post_method(BATCH_QTY, &args).map_err(|error| friendly_message(error.as_ref()))
    }, move |app, _, desk, result| {
        let prompt = &mut desk.write.state.quick_entry;
        if !prompt.open || prompt.doctype != TITLE { return; }
        prompt.busy = false;
        match result {
            Ok(qty) if number(&qty) != 0.0 => {
                if prompt.draft_doc["entries"].get(index).is_some_and(|entry| entry["batch_no"] == batch) {
                    prompt.draft_doc["entries"][index]["qty"] = qty.clone();
                    let key = format!("entry_{index}_qty");
                    let value = json_value_to_display_string(Some(&qty));
                    if prompt.fields.iter().any(|field| field.key == key) {
                        prompt.update_field(&key, &value);
                    } else {
                        prompt.draft_doc[&key] = qty;
                    }
                }
            }
            Ok(_) => {}
            Err(error) => prompt.error_message = error,
        }
        sync_write_dialogs_to_ui(app, desk);
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
}

fn expand_range(prompt: &mut QuickEntryState) {
    let range = &prompt.draft_doc["serial_no_range"];
    if *range != prompt.draft_doc["expanded_range"] {
        let expanded = range.as_str().and_then(serial_range);
        prompt.draft_doc["expanded_range"] = range.clone();
        if let Some(serials) = expanded { prompt.update_field("upload_serial_nos", &serials); }
    }
}

fn download_template(client: &ErpClient, headers: &[&str]) -> Result<Vec<u8>, String> {
    client.http_client().get(format!("{}/api/method/{DOWNLOAD}", client.base_url()))
        .query(&[("content", json!(headers).to_string())])
        .send().and_then(|response| response.error_for_status()?.bytes())
        .map(|bytes| bytes.to_vec()).map_err(|error| error.to_string())
}

fn save_template(path: &std::path::Path, bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    use std::io::{ErrorKind, Write};
    for index in 0.. {
        let path = if index == 0 { path.to_owned() } else { path.with_file_name(format!("serial_and_batch_bundle ({index}).csv")) };
        match std::fs::File::create_new(&path) {
            Ok(mut file) => return file.write_all(bytes).map(|()| path).map_err(|error| error.to_string()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    unreachable!()
}

#[cfg(windows)]
fn pick_csv_file() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OPENFILENAMEW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR};
    let mut path = [0u16; 32768];
    let filter: Vec<_> = "CSV files (*.csv)\0*.csv\0\0".encode_utf16().collect();
    let mut options = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: filter.as_ptr(),
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut options) } == 0 { return None; }
    let end = path.iter().position(|&ch| ch == 0)?;
    Some(std::ffi::OsString::from_wide(&path[..end]).into())
}

#[cfg(not(windows))]
fn pick_csv_file() -> Option<std::path::PathBuf> { None }

fn warehouse_bin_details(client: &ErpClient, doc: &mut Value, index: usize) -> Result<(), String> {
    let row = doc["items"][index].clone();
    if !truthy(&row["item_code"]) || !truthy(&row["warehouse"]) { return Ok(()); }
    let response = client.post_method("erpnext.stock.get_item_details.get_bin_details", &json!({
        "item_code": row["item_code"], "warehouse": row["warehouse"], "company": doc["company"],
        "include_child_warehouses": true,
    })).map_err(|error| friendly_message(error.as_ref()))?;
    if let Some(fields) = response.as_object() {
        let row = &mut doc["items"][index];
        for (key, value) in fields { row[key] = value.clone(); }
    }
    Ok(())
}

fn stock_reconciliation_amounts(
    row: &mut Value,
    precision: &super::super::transaction_totals::TransactionPrecision<'_>,
) {
    let qty = row.get("qty").filter(|value| !value.is_null()).unwrap_or(&row["current_qty"]).clone();
    let rate = row.get("valuation_rate").filter(|value| !value.is_null())
        .unwrap_or(&row["current_valuation_rate"]).clone();
    let amount = super::super::transaction_totals::rounded_field(
        number(&qty) * number(&rate), "amount", row, precision,
    );
    let current_amount = super::super::transaction_totals::rounded_field(
        number(&row["current_qty"]) * number(&row["current_valuation_rate"]), "current_amount", row, precision,
    );
    row["amount"] = json!(amount);
    row["current_amount"] = json!(current_amount);
    row["quantity_difference"] = json!(super::super::transaction_totals::rounded_field(
        number(&qty) - number(&row["current_qty"]), "qty", row, precision,
    ));
    row["amount_difference"] = json!(super::super::transaction_totals::rounded_field(
        amount - current_amount, "amount_difference", row, precision,
    ));
    if truthy(&row["use_serial_batch_fields"]) && number(&row["qty"]) == 0.0 && truthy(&row["serial_no"]) {
        row["serial_no"] = json!("");
    }
}

pub(super) fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, confirmed: bool) {
    if desk.write.state.confirm_dialog.open { return; }
    let prompt = &mut desk.write.state.quick_entry;
    if !prompt.open || prompt.doctype != TITLE || prompt.busy { return; }
    expand_range(prompt);
    let (Some(mut selection), Some(client)) = (selection(state, prompt), state.erp_client.clone()) else { return };
    let warehouse = prompt.draft_doc["warehouse"].clone();
    let entries = entries(prompt);
    if entries.is_empty() && truthy(&prompt.draft_doc["upload_serial_nos"]) {
        let args = json!({"item_code": selection.row["item_code"], "serial_nos": prompt.draft_doc["upload_serial_nos"]});
        if spawn_form_operation(app, desk, move || rows(&client, CREATE, &args), |app, state, desk, result| {
            let prompt = &mut desk.write.state.quick_entry;
            if !prompt.open || prompt.doctype != TITLE { return; }
            prompt.busy = false;
            match result {
                Ok(serials) if !serials.is_empty() => {
                    set_entries(prompt, normalized_rows(serials));
                    prompt.update_field("enter_manually", "0");
                    submit(app, state, desk, false);
                }
                Ok(_) => prompt.error_message = "Please enter Serial Nos".into(),
                Err(error) => prompt.error_message = error,
            }
            sync_write_dialogs_to_ui(app, desk);
        }) {
            desk.write.state.quick_entry.busy = true;
            sync_write_dialogs_to_ui(app, desk);
        }
        return;
    }
    let quantity = entries.iter().map(|row| {
        let qty = number(&row["qty"]);
        if qty == 0.0 { 1.0 } else { qty }
    }).sum::<f64>();
    let error = if entries.is_empty() { "Please add atleast one Serial No / Batch No" }
        else if !truthy(&warehouse) { "Please select a Warehouse" }
        else if truthy(&selection.row["is_rejected"]) && warehouse == selection.row["warehouse"] {
            "Rejected Warehouse and Accepted Warehouse cannot be same."
        } else { "" };
    if !error.is_empty() {
        prompt.error_message = error.into();
        sync_write_dialogs_to_ui(app, desk);
        return;
    }
    if !confirmed && (quantity * 1e6).round() != (selection.quantity() * 1e6).round() {
        let dialog = &mut desk.write.state.confirm_dialog;
        dialog.open_for(ConfirmActionKind::BundleQuantity, "", "");
        dialog.message = format!(
            "Total qty of the rows ({quantity}) does not match the Item Qty ({}). Qty of the item will be changed to {quantity}. Are you sure want to proceed?",
            selection.quantity()
        );
        sync_write_dialogs_to_ui(app, desk);
        return;
    }
    let original = selection.doc.clone();
    let original_row = original["items"][selection.index].clone();
    if warehouse != selection.warehouse() || truthy(&prompt.draft_doc["warehouse_changed"]) {
        let key = selection.warehouse_field().to_owned();
        selection.row[&key] = warehouse.clone();
    }
    selection.doc["items"][selection.index] = selection.row.clone();
    let args = json!({"entries": entries,"child_row": selection.row,"doc": selection.doc,"warehouse": warehouse});
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = selection.doc["doctype"].as_str().and_then(|doctype| state.frappe_metadata.get(doctype)).cloned();
    if spawn_form_operation(app, desk, move || {
        let bundle = client.post_method(ADD, &args).map_err(|error| friendly_message(error.as_ref()))?;
        let name = bundle["name"].as_str().filter(|name| !name.is_empty()).ok_or("ERPNext did not return a Serial and Batch Bundle.")?;
        let bundle_field = selection.bundle_field().to_owned();
        let warehouse_field = selection.warehouse_field().to_owned();
        let doctype = selection.doc["doctype"].as_str().unwrap().to_owned();
        let signed_qty = number(&bundle["total_qty"]).abs();
        let is_return = truthy(&selection.doc["is_return"]);
        let settings = super::super::transaction_totals::TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        let precision = settings.precision(&selection.doc);
        let basic_rate_changed;
        let quantity_changed;
        let warehouse_changed;
        {
            let row = &mut selection.doc["items"][selection.index];
            row[&bundle_field] = json!(name);
            if doctype != "Stock Reconciliation" { row["use_serial_batch_fields"] = json!(0); }
            let factor = super::super::transaction_totals::rounded_field(
                if truthy(&row["conversion_factor"]) { number(&row["conversion_factor"]) } else { 1.0 },
                "conversion_factor", row, &precision,
            );
            let quantity = if is_return { -signed_qty } else { signed_qty } / factor;
            if bundle_field == "rejected_serial_and_batch_bundle" {
                row["rejected_qty"] = json!(quantity);
            } else {
                row["qty"] = json!(if doctype == "Stock Reconciliation" { signed_qty } else { quantity });
            }
            if matches!(doctype.as_str(), "Purchase Receipt" | "Purchase Invoice" | "Stock Reconciliation") && truthy(&bundle["warehouse"]) {
                row[&warehouse_field] = bundle["warehouse"].clone();
            }
            match doctype.as_str() {
                "Stock Entry" => row["basic_rate"] = bundle["avg_rate"].clone(),
                "Sales Invoice" | "Delivery Note" => row["incoming_rate"] = bundle["avg_rate"].clone(),
                _ => {}
            }
            basic_rate_changed = !values_equal(&original_row["basic_rate"], &row["basic_rate"]);
            let quantity_field = if bundle_field == "rejected_serial_and_batch_bundle" { "rejected_qty" } else { "qty" };
            quantity_changed = !values_equal(&original_row[quantity_field], &row[quantity_field]);
            warehouse_changed = warehouse_field == "warehouse" && !values_equal(&original_row[&warehouse_field], &row[&warehouse_field]);
        }
        match doctype.as_str() {
            "Stock Entry" => {
                if basic_rate_changed {
                    super::stock_entry::edit_row(&client, &mut selection.doc, selection.index, "basic_rate", &precision)?;
                }
                if quantity_changed {
                    super::stock_entry::edit_row(&client, &mut selection.doc, selection.index, "qty", &precision)?;
                }
            }
            "Stock Reconciliation" => {
                if quantity_changed {
                    stock_reconciliation_amounts(&mut selection.doc["items"][selection.index], &precision);
                }
            }
            "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice"
            | "Supplier Quotation" | "Purchase Order" | "Purchase Receipt" | "Purchase Invoice" => {
                let mut row_index = selection.index;
                if quantity_changed {
                    let field = if bundle_field == "rejected_serial_and_batch_bundle" { "rejected_qty" } else { "qty" };
                    let (doc, next_index) = super::super::transaction_triggers::apply_item_trigger_with_row(
                        Some(&client), &selection.doc, selection.index, field, &settings,
                    )?;
                    selection.doc = doc;
                    row_index = next_index.unwrap_or(selection.index);
                }
                if warehouse_changed && matches!(doctype.as_str(), "Purchase Receipt" | "Purchase Invoice") {
                    warehouse_bin_details(&client, &mut selection.doc, row_index)?;
                }
            }
            _ => {}
        }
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
    desk.write.state.quick_entry.close();
    sync_write_dialogs_to_ui(app, desk);
    if let Some(name) = selection.row["serial_and_batch_bundle"].as_str().filter(|name| !name.is_empty()) {
        navigate_and_load(app, state, desk, Route::Form { doctype: doctype.into(), name: name.into() });
    } else {
        let draft = json!({
            "doctype": doctype, "docstatus": 0, "item_code": selection.row["item_code"], "warehouse": warehouse,
            "has_serial_no": selection.row["has_serial_no"], "has_batch_no": selection.row["has_batch_no"],
            "type_of_transaction": selection.row["type_of_transaction"], "company": selection.doc["company"],
            "voucher_type": selection.doc["doctype"]
        });
        desk_writes::open_new_form(app, state, desk, doctype.into(), Some(draft));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, UiEvents, run_ui};

    fn fixture(server: &DeskServer, doctype: &str, child: &str, button: &str, values: Value) -> DeskFixture {
        let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: doctype.into(), name: "DOC".into() });
        let mut row = json!({"name":"LINE","doctype":child,"parent":"DOC","parenttype":doctype,"docstatus":0,
            "item_code":"PART","qty":2,"conversion_factor":1,"use_serial_batch_fields":0});
        row.as_object_mut().unwrap().extend(values.as_object().unwrap().clone());
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec![doctype.into()];
            state.frappe_current_document = "DOC".into();
            state.frappe_metadata.insert(doctype.into(), json!({"docs":[
                {"name":doctype,"fields":[{"fieldname":"items","fieldtype":"Table","options":child}]},
                {"name":child,"fields":[
                    {"fieldname":"item_code","fieldtype":"Link","options":"Item"},
                    {"fieldname":"qty","fieldtype":"Float"},
                    {"fieldname":"warehouse","fieldtype":"Link","options":"Warehouse"},
                    {"fieldname":button,"fieldtype":"Button","label":"Add Serial / Batch No",
                    "depends_on":"eval:doc.use_serial_batch_fields === 0 && parent.docstatus == 0"}
                ]}
            ]}));
            state.frappe_current_document_payload = Some(json!({
                "doctype":doctype,"name":"DOC","docstatus":0,"company":"Co","purpose":"Material Issue",
                "update_stock":1,"posting_date":"2026-12-09","posting_time":"09:30:00","items":[row]
            }));
        }
        fixture.app.set_frappe_show_primary_action(true);
        fixture
    }

    fn open_dialog(fixture: &DeskFixture, events: &UiEvents, button: &str) {
        fixture.app.invoke_frappe_grid_open("items".into(), 0);
        assert!(fixture.app.get_child_modal_fields().iter().any(|field| field.key == button));
        fixture.app.invoke_child_modal_field_accepted(button.into(), "".into());
        events.until("selector opened", || fixture.app.get_quick_entry_open());
    }

    fn edit(fixture: &DeskFixture, key: &str, value: &str) {
        fixture.app.invoke_quick_entry_field_edited(key.into(), value.into());
        fixture.app.invoke_stock_selector_field_committed(key.into());
    }

    fn requests(server: &DeskServer, method: &str) -> Vec<Value> {
        server.requests.lock().unwrap().iter()
            .filter(|request| request.route == format!("POST /api/method/{method}"))
            .map(|request| serde_json::from_str(&request.body).unwrap()).collect()
    }

    fn apply(fixture: &DeskFixture, events: &UiEvents) -> Value {
        fixture.app.invoke_quick_entry_save_clicked();
        events.until("bundle applied", || !fixture.app.get_quick_entry_open());
        fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["items"][0].clone()
    }

    #[test]
    fn stock_selector_opens_automatically_only_when_transaction_requires_it() {
        run_ui(|events| {
            const RUN: &str = "POST /api/method/run_doc_method";
            for (label, doctype, child, button, values, update_stock, disabled, expected) in [
                ("delivery note", "Delivery Note", "Delivery Note Item", "pick_serial_and_batch", json!({"warehouse":"Stores"}), 1, false, true),
                ("delivery note legacy fields", "Delivery Note", "Delivery Note Item", "pick_serial_and_batch", json!({"warehouse":"Stores","use_serial_batch_fields":1}), 1, false, false),
                ("sales order", "Sales Order", "Sales Order Item", "pick_serial_and_batch", json!({"warehouse":"Stores"}), 1, false, false),
                ("invoice without stock update", "Sales Invoice", "Sales Invoice Item", "pick_serial_and_batch", json!({"warehouse":"Stores"}), 0, false, false),
                ("disabled selector", "Sales Invoice", "Sales Invoice Item", "pick_serial_and_batch", json!({"warehouse":"Stores"}), 1, true, false),
                ("purchase receipt", "Purchase Receipt", "Purchase Receipt Item", "add_serial_batch_bundle", json!({"warehouse":"Stores"}), 1, false, true),
            ] {
                let server = DeskServer::new(|request| {
                    match request.route.as_str() {
                        RUN => {
                            let url = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                            let fields: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
                            assert_eq!(fields["method"], "process_item_selection");
                            assert_eq!(serde_json::from_str::<Value>(&fields["args"]).unwrap(), json!({
                                "item_idx":1,"reset_item_details":true,"parentfield":"items"
                            }));
                            let mut doc: Value = serde_json::from_str(&fields["docs"]).unwrap();
                            doc["items"][0]["item_name"] = json!("Part");
                            DeskReply::json(json!({"docs":[doc]}))
                        }
                        route if route.starts_with("GET /api/method/frappe.client.get_value?") =>
                            DeskReply::json(json!({"message":{"has_serial_no":0,"has_batch_no":1}})),
                        route if route.ends_with(".get_auto_data") =>
                            DeskReply::json(json!({"message":[{"batch_no":"B1","qty":2}]})),
                        _ => DeskReply::json(json!({"message":{}})),
                    }
                });
                let fixture = fixture(&server, doctype, child, button, values);
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_current_document_payload.as_mut().unwrap()["update_stock"] = json!(update_stock);
                    if disabled {
                        state.frappe_boot = Some(json!({
                            "user":{"can_read":[doctype]},
                            "sysdefaults":{"disable_serial_no_and_batch_selector":1}
                        }));
                    }
                }
                fixture.app.invoke_frappe_grid_edit("items".into(), 0, "item_code".into(), "PART".into());
                events.until("item selection settled", || !fixture.app.get_frappe_form_busy());
                assert_eq!(fixture.app.get_quick_entry_open(), expected, "{label}");
                let value_calls = server.requests.lock().unwrap().iter()
                    .filter(|request| request.route.starts_with("GET /api/method/frappe.client.get_value?"))
                    .map(|request| request.route.clone()).collect::<Vec<_>>();
                assert_eq!(value_calls.len(), usize::from(expected), "{label}");
                if expected {
                    let query = value_calls[0].split_once('?').unwrap().1;
                    let url = reqwest::Url::parse(&format!("http://localhost/?{query}")).unwrap();
                    let fields: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
                    assert_eq!(fields["doctype"], "Item");
                    assert_eq!(fields["filters"], "PART");
                    assert_eq!(fields["fieldname"], r#"["has_batch_no","has_serial_no"]"#);
                    assert_eq!(requests(&server, AUTO).len(), usize::from(doctype == "Delivery Note"), "{label}");
                }
            }
        });
    }

    #[test]
    fn stock_selector_fetches_fifo_lifo_expiry_and_applies_the_stock_entry_bundle() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no":0,"has_batch_no":1})
                } else if request.route.ends_with(".get_auto_data") {
                    json!([{"batch_no":"B1","qty":4}])
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name":"BUNDLE-1","total_qty":-4,"avg_rate":7.25})
                } else { json!({}) };
                DeskReply::json(json!({"message":message}))
            });
            let button = "add_serial_batch_bundle";
            let fixture = fixture(&server, "Stock Entry", "Stock Entry Detail", button,
                json!({"s_warehouse":"Stores","transfer_qty":4,"conversion_factor":2,"scio_detail":"SCO-1"}));
            open_dialog(&fixture, &events, button);
            for (key, value) in [("qty", "5"), ("based_on", "LIFO"), ("based_on", "Expiry"), ("qty", "0")] {
                edit(&fixture, key, value);
                events.until("auto fetch complete", || !fixture.app.get_quick_entry_busy());
            }
            let auto = requests(&server, AUTO);
            let args = |qty, based_on| json!({"item_code":"PART","warehouse":"Stores","qty":qty,"based_on":based_on,
                "has_serial_no":0,"has_batch_no":1,"posting_date":"2026-12-09","posting_time":"09:30:00","scio_detail":"SCO-1"});
            assert_eq!(auto, [args(4.0, "FIFO"), args(5.0, "FIFO"), args(5.0, "LIFO"), args(5.0, "Expiry")]);
            let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            let row = apply(&fixture, &events);
            assert_eq!(row["serial_and_batch_bundle"], "BUNDLE-1");
            assert_eq!(row["qty"].as_f64(), Some(2.0));
            assert_eq!(row["basic_rate"], 7.25);
            assert_eq!(row["use_serial_batch_fields"], 0);
            assert_eq!(requests(&server, ADD), [json!({
                "entries":[{"batch_no":"B1","qty":4}],"child_row":doc["items"][0],"doc":doc,"warehouse":"Stores"
            })]);
        });
    }

    #[test]
    fn stock_selector_creates_range_and_pasted_serials_before_adding_a_purchase_bundle() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no":1,"has_batch_no":0})
                } else if request.route.ends_with(".create_serial_nos") {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    json!(args["serial_nos"].as_str().unwrap().lines()
                        .map(|serial| json!({"serial_no":serial,"qty":1})).collect::<Vec<_>>())
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name":"BUNDLE-1","total_qty":2,"warehouse":"Accepted"})
                } else { json!({}) };
                DeskReply::json(json!({"message":message}))
            });
            let button = "add_serial_batch_bundle";
            for (doctype, child, field, value, serials) in [
                ("Purchase Receipt", "Purchase Receipt Item", "serial_no_range", "SN-09::10", "SN-09\nSN-10"),
                ("Purchase Invoice", "Purchase Invoice Item", "upload_serial_nos", "S-A\nS-B", "S-A\nS-B"),
            ] {
                let fixture = fixture(&server, doctype, child, button, json!({"warehouse":"Receiving"}));
                open_dialog(&fixture, &events, button);
                assert!(requests(&server, AUTO).is_empty());
                edit(&fixture, field, value);
                let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
                let row = apply(&fixture, &events);
                assert_eq!(requests(&server, CREATE).last().unwrap(), &json!({"item_code":"PART","serial_nos":serials}));
                let entries = serials.lines().map(|serial| json!({"serial_no":serial,"qty":1.0})).collect::<Vec<_>>();
                assert_eq!(requests(&server, ADD).last().unwrap(), &json!({
                    "entries":entries,"child_row":doc["items"][0],"doc":doc,"warehouse":"Receiving"
                }));
                assert_eq!(row["serial_and_batch_bundle"], "BUNDLE-1");
                assert_eq!(row["warehouse"], "Accepted");
                assert_eq!(row["use_serial_batch_fields"], 0);
            }
        });
    }

    #[test]
    fn stock_selector_scans_updates_existing_bundles_and_validates_rows() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no":1,"has_batch_no":1})
                } else if request.route.ends_with(".get_serial_batch_ledgers") {
                    json!([{"serial_no":"S1","batch_no":"B1","qty":-1,"child_row":"OLD-ENTRY"}])
                } else if request.route.ends_with(".get_batch_no_from_serial_no") {
                    json!("B2")
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name":"OLD","total_qty":-2,"avg_rate":4.25})
                } else { json!({}) };
                DeskReply::json(json!({"message":message}))
            });
            let button = "pick_serial_and_batch";
            for (doctype, child) in [("Delivery Note", "Delivery Note Item"), ("Sales Invoice", "Sales Invoice Item")] {
                let fixture = fixture(&server, doctype, child, button, json!({"warehouse":"Stores","serial_and_batch_bundle":"OLD"}));
                open_dialog(&fixture, &events, button);
                assert!(requests(&server, AUTO).is_empty());
                assert_eq!(requests(&server, LEDGERS).last().unwrap(), &json!({"item_code":"PART","name":"OLD","voucher_no":"DOC","child_row":""}));
                edit(&fixture, "scan_serial_no", "S1");
                events.until("duplicate serial", || !fixture.app.get_quick_entry_busy());
                assert_eq!(fixture.app.get_quick_entry_error(), "Serial No S1 already exists");
                edit(&fixture, "scan_serial_no", "S2");
                events.until("serial scanned", || !fixture.app.get_quick_entry_busy());
                assert!(requests(&server, EXISTS).ends_with(&[
                    json!({"item_code":"PART","type_of_transaction":"Outward","serial_no":"S1"}),
                    json!({"item_code":"PART","type_of_transaction":"Outward","serial_no":"S2"}),
                ]));
                assert_eq!(requests(&server, SERIAL_BATCH).last().unwrap(), &json!({"serial_no":"S2"}));
                assert_eq!(fixture.desk.borrow().write.state.quick_entry.draft_doc["scan_serial_no"], "");
                let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
                let row = apply(&fixture, &events);
                assert_eq!(row["serial_and_batch_bundle"], "OLD");
                assert_eq!(row["incoming_rate"], 4.25);
                assert_eq!(row["use_serial_batch_fields"], 0);
                assert_eq!(requests(&server, ADD).last().unwrap(), &json!({
                    "entries":[{"serial_no":"S1","batch_no":"B1","qty":1.0,"child_row":"OLD-ENTRY","name":"OLD-ENTRY"},
                        {"serial_no":"S2","batch_no":"B2"}],
                    "child_row":doc["items"][0],"doc":doc,"warehouse":"Stores"
                }));
            }
        });
    }

    #[test]
    fn stock_selector_entry_grid_edits_adds_deletes_and_fetches_batch_qty() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no":0,"has_batch_no":1})
                } else if request.route.ends_with(".get_auto_data") {
                    json!([])
                } else if request.route.ends_with("batch.batch.get_batch_qty") {
                    json!(7.5)
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name":"BUNDLE-1","total_qty":-4,"avg_rate":7.25})
                } else { json!({}) };
                DeskReply::json(json!({"message":message}))
            });
            let button = "add_serial_batch_bundle";
            let fixture = fixture(&server, "Stock Entry", "Stock Entry Detail", button,
                json!({"s_warehouse":"Stores","transfer_qty":4,"conversion_factor":1}));
            open_dialog(&fixture, &events, button);

            edit(&fixture, "entry_0_batch_no", "B1");
            events.until("batch quantity fetched", || !fixture.app.get_quick_entry_busy());
            assert_eq!(requests(&server, BATCH_QTY), [json!({
                "batch_no":"B1","warehouse":"Stores","item_code":"PART",
                "posting_date":"2026-12-09","posting_time":"09:30:00"
            })]);
            assert_eq!(fixture.desk.borrow().write.state.quick_entry.draft_doc["entries"][0]["qty"], 7.5);

            edit(&fixture, "entry_0_qty", "2");
            assert!(fixture.desk.borrow().write.state.quick_entry.fields.iter()
                .any(|field| field.key == "entry_1_batch_no"));
            edit(&fixture, "entry_1_batch_no", "B2");
            events.until("second batch quantity fetched", || !fixture.app.get_quick_entry_busy());
            edit(&fixture, "entry_1_qty", "2");
            fixture.app.invoke_stock_selector_field_committed("entry_0_delete".into());
            assert!(fixture.desk.borrow().write.state.quick_entry.fields.iter()
                .all(|field| field.key != "entry_2_batch_no"));
            assert_eq!(fixture.desk.borrow().write.state.quick_entry.draft_doc["entries"].as_array().unwrap().len(), 1);
            assert_eq!(fixture.desk.borrow().write.state.quick_entry.draft_doc["entries"][0]["batch_no"], "B2");

            edit(&fixture, "entry_1_batch_no", "B3");
            events.until("replacement batch quantity fetched", || !fixture.app.get_quick_entry_busy());
            edit(&fixture, "entry_1_qty", "2");
            let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            fixture.app.invoke_quick_entry_save_clicked();
            events.until("bundle applied", || !fixture.app.get_quick_entry_open());
            assert_eq!(requests(&server, ADD), [json!({
                "entries":[{"batch_no":"B2","qty":2.0},{"batch_no":"B3","qty":2.0}],
                "child_row":doc["items"][0],"doc":doc,"warehouse":"Stores"
            })]);
        });
    }


    #[test]
    fn stock_selector_applies_transaction_qty_and_warehouse_triggers_after_bundle() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no":0,"has_batch_no":1})
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name":"BUNDLE-1","total_qty":3,"avg_rate":7.25,"warehouse":"Bin 2"})
                } else if request.route.ends_with("get_item_details.apply_price_list") {
                    json!({"parent":{},"children":[]})
                } else if request.route.ends_with("pricing_rule.apply_pricing_rule") {
                    json!([])
                } else if request.route.ends_with("get_item_details.get_bin_details") {
                    json!({"actual_qty":8,"projected_qty":8})
                } else { json!({}) };
                DeskReply::json(json!({"message":message}))
            });
            let button = "add_serial_batch_bundle";
            let fixture = fixture(&server, "Purchase Receipt", "Purchase Receipt Item", button,
                json!({"warehouse":"Stores","qty":2,"conversion_factor":1,"rate":90,"price_list_rate":100,"uom":"Nos","stock_uom":"Nos"}));
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["currency"] = json!("MMK");
                doc["conversion_rate"] = json!(1);
                doc["buying_price_list"] = json!("Standard Buying");
                doc["price_list_currency"] = json!("MMK");
                doc["plc_conversion_rate"] = json!(1);
            }
            open_dialog(&fixture, &events, button);
            edit(&fixture, "warehouse", "Bin 2");
            edit(&fixture, "entry_0_batch_no", "B1");
            edit(&fixture, "entry_0_qty", "3");
            fixture.app.invoke_quick_entry_save_clicked();
            assert!(fixture.app.get_confirm_dialog_open());
            fixture.app.invoke_confirm_dialog_confirmed("bundle-quantity".into());
            events.until("bundle applied", || !fixture.app.get_quick_entry_open());

            let row = fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["items"][0].clone();
            assert_eq!(row["serial_and_batch_bundle"], "BUNDLE-1");
            assert_eq!(row["warehouse"], "Bin 2");
            assert_eq!(row["qty"].as_f64(), Some(3.0));
            assert_eq!(row["stock_qty"].as_f64(), Some(3.0));
            assert_eq!(row["amount"].as_f64(), Some(270.0));
            assert_eq!(row["net_amount"].as_f64(), Some(270.0));
            assert_eq!(row["actual_qty"].as_f64(), Some(8.0));
            let price_list = requests(&server, "erpnext.stock.get_item_details.apply_price_list");
            assert_eq!(price_list.len(), 1);
            assert_eq!(price_list[0]["ctx"]["items"][0]["qty"].as_f64(), Some(3.0));
            assert_eq!(price_list[0]["doc"]["items"][0]["warehouse"], "Bin 2");
            assert_eq!(requests(&server, "erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule").len(), 1);
            assert_eq!(requests(&server, "erpnext.stock.get_item_details.get_bin_details"), [json!({
                "item_code":"PART","warehouse":"Bin 2","company":"Co","include_child_warehouses":true
            })]);
        });
    }

    #[test]
    fn stock_selector_applies_stock_reconciliation_amount_quantity_after_bundle() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no":0,"has_batch_no":1})
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name":"BUNDLE-1","total_qty":4,"avg_rate":7.25,"warehouse":"Stores"})
                } else { json!({}) };
                DeskReply::json(json!({"message":message}))
            });
            let button = "add_serial_batch_bundle";
            let fixture = fixture(&server, "Stock Reconciliation", "Stock Reconciliation Item", button,
                json!({"warehouse":"Stores","qty":2,"valuation_rate":10,"current_qty":5,"current_valuation_rate":8,"use_serial_batch_fields":0}));
            open_dialog(&fixture, &events, button);
            edit(&fixture, "entry_0_batch_no", "B1");
            edit(&fixture, "entry_0_qty", "4");
            fixture.app.invoke_quick_entry_save_clicked();
            assert!(fixture.app.get_confirm_dialog_open());
            fixture.app.invoke_confirm_dialog_confirmed("bundle-quantity".into());
            events.until("bundle applied", || !fixture.app.get_quick_entry_open());

            let row = fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["items"][0].clone();
            assert_eq!(row["serial_and_batch_bundle"], "BUNDLE-1");
            assert_eq!(row["qty"].as_f64(), Some(4.0));
            assert_eq!(row["use_serial_batch_fields"], 0);
            assert_eq!(row["amount"].as_f64(), Some(40.0));
            assert_eq!(row["current_amount"].as_f64(), Some(40.0));
            assert_eq!(row["quantity_difference"].as_f64(), Some(-1.0));
            assert_eq!(row["amount_difference"].as_f64(), Some(0.0));
            assert!(requests(&server, "erpnext.stock.get_item_details.apply_price_list").is_empty());
        });
    }

    #[cfg(windows)]
    #[test]
    fn stock_selector_downloads_csv_and_appends_uploaded_batches_to_reconciliation() {
        run_ui(|events| {
            let profile = tempfile::tempdir().unwrap();
            let downloads = profile.path().join("Downloads");
            std::fs::create_dir_all(&downloads).unwrap();
            std::env::set_var("USERPROFILE", profile.path());
            let server = DeskServer::new(|request| {
                if request.route.starts_with(&format!("GET /api/method/{DOWNLOAD}?")) {
                    return DeskReply::download("Batch No,Quantity\r\n");
                }
                let message = if request.route.starts_with("GET /api/method/frappe.client.get_value?") {
                    json!({"has_serial_no":0,"has_batch_no":1})
                } else if request.route == "POST /api/method/upload_file" {
                    json!({"name":"ATTACH","file_name":"batch.csv","file_url":"/private/files/batch.csv","is_private":1})
                } else if request.route.ends_with(".upload_csv_file") {
                    json!({"batch_nos":[{"batch_no":"B2","qty":-3}],"serial_nos":[]})
                } else if request.route.ends_with(".add_serial_batch_ledgers") {
                    json!({"name":"BUNDLE-1","total_qty":5})
                } else { json!({}) };
                DeskReply::json(json!({"message":message}))
            });
            let button = "add_serial_batch_bundle";
            let fixture = fixture(&server, "Stock Reconciliation", "Stock Reconciliation Item", button,
                json!({"warehouse":"Stores","qty":6}));
            open_dialog(&fixture, &events, button);
            {
                let desk = fixture.desk.borrow();
                let attach = desk.write.state.quick_entry.fields.iter()
                    .find(|field| field.key == "attach_serial_batch_csv").unwrap();
                assert_eq!((attach.fieldtype.as_str(), attach.label.as_str()), ("Attach", "Attach CSV File"));
            }
            let template_path = downloads.join("serial_and_batch_bundle.csv");
            fixture.app.invoke_stock_selector_field_committed("download_csv".into());
            events.until("CSV template downloaded", || template_path.exists());
            assert_eq!(std::fs::read(&template_path).unwrap(), b"Batch No,Quantity\r\n");
            fixture.app.invoke_quick_entry_save_clicked();
            assert_eq!(fixture.app.get_quick_entry_error(), "Please add atleast one Serial No / Batch No");
            for _ in 0..2 {
                edit(&fixture, "scan_batch_no", "B1");
                events.until("batch scanned", || !fixture.app.get_quick_entry_busy());
            }
            assert_eq!(requests(&server, EXISTS), vec![json!({"item_code":"PART","type_of_transaction":"Inward","batch_no":"B1"}); 2]);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("batch.csv");
            let client = fixture.state.borrow().erp_client.clone().unwrap();
            let bytes = download_template(&client, &["Batch No","Quantity"]).unwrap();
            assert_eq!(bytes, b"Batch No,Quantity\r\n");
            save_template(&path, &bytes).unwrap();
            std::fs::write(&path, "Batch No,Quantity\r\nB2,3\r\n").unwrap();
            edit(&fixture, "attach_serial_batch_csv", path.to_str().unwrap());
            events.until("CSV imported", || !fixture.app.get_quick_entry_busy());
            assert_eq!(requests(&server, UPLOAD), [json!({"item_code":"PART","file_path":"/private/files/batch.csv"})]);
            assert_eq!(fixture.desk.borrow().write.state.quick_entry.draft_doc["attach_serial_batch_csv"], "/private/files/batch.csv");
            fixture.app.invoke_quick_entry_field_edited("attach_serial_batch_csv".into(), "".into());
            assert_eq!(fixture.desk.borrow().write.state.quick_entry.draft_doc["attach_serial_batch_csv"], "");
            edit(&fixture, "warehouse", "");
            fixture.app.invoke_quick_entry_save_clicked();
            assert_eq!(fixture.app.get_quick_entry_error(), "Please select a Warehouse");
            edit(&fixture, "warehouse", "Stores");
            let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            fixture.app.invoke_quick_entry_save_clicked();
            assert!(fixture.app.get_confirm_dialog_open());
            assert!(fixture.app.get_confirm_dialog_message().contains("Item Qty (6)"));
            fixture.app.invoke_confirm_dialog_cancelled();
            assert!(requests(&server, ADD).is_empty());
            fixture.app.invoke_quick_entry_save_clicked();
            fixture.app.invoke_confirm_dialog_confirmed("bundle-quantity".into());
            events.until("bundle applied", || !fixture.app.get_quick_entry_open());
            let row = fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["items"][0].clone();
            assert_eq!(row["qty"], 5.0);
            assert_eq!(row["serial_and_batch_bundle"], "BUNDLE-1");
            assert_eq!(row["use_serial_batch_fields"], 0);
            assert_eq!(requests(&server, ADD), [json!({
                "entries":[{"batch_no":"B1","qty":2.0},{"batch_no":"B2","qty":3.0}],
                "child_row":doc["items"][0],"doc":doc,"warehouse":"Stores"
            })]);
            let logs = server.requests.lock().unwrap();
            let download = logs.iter().find(|req| req.route.starts_with(&format!("GET /api/method/{DOWNLOAD}?"))).unwrap();
            let url = reqwest::Url::parse(&format!("http://localhost{}", download.route.trim_start_matches("GET "))).unwrap();
            assert_eq!(url.query_pairs().next().unwrap(), ("content".into(), r#"["Batch No","Quantity"]"#.into()));
            let upload = logs.iter().find(|req| req.route == "POST /api/method/upload_file").unwrap();
            assert!(upload.body.contains("name=\"is_private\"\r\n\r\n1\r\n"));
            assert!(upload.body.contains("name=\"folder\"\r\n\r\nHome\r\n"));
            assert!(upload.body.contains("Batch No,Quantity\r\nB2,3\r\n"));
            assert!(!upload.body.contains("name=\"doctype\""));
        });
    }
}
