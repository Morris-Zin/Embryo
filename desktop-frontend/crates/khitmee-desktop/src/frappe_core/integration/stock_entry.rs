use super::{friendly_message, ErpClient};
use crate::frappe_core::list::{frappe_js_equal, frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_core::transaction_totals::{rounded_field, TransactionPrecision};
use khitmee_erp::write_path::local_doc_name;
use serde_json::{json, Value};

const STOCK_ENTRY: &str = "Stock Entry";
const CHILD: &str = "Stock Entry Detail";
const UOM: &str = "erpnext.stock.doctype.stock_entry.stock_entry.get_uom_details";
const SCAN: &str = "erpnext.stock.utils.scan_barcode";
const SAMPLE: &str = "erpnext.stock.doctype.stock_entry.stock_entry.validate_sample_quantity";
const RATE: &str = "erpnext.stock.utils.get_incoming_rate";

pub(super) fn handles(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == STOCK_ENTRY && match table {
        "items" => matches!(field, "item_code" | "uom" | "qty" | "conversion_factor" | "transfer_qty" | "basic_rate"
            | "serial_no" | "batch_no" | "sample_quantity" | "set_basic_rate_manually"
            | "secondary_item_type" | "valuation_type" | "expense_account" | "cost_center"),
        "additional_costs" => matches!(field, "expense_account" | "amount"),
        _ => false,
    }
}

pub(super) fn edit_additional_cost(
    client: &ErpClient, doc: &mut Value, index: usize, field: &str, boot: Option<&Value>,
    precision: &TransactionPrecision<'_>,
) -> Result<(), String> {
    if field == "amount" {
        let row = &mut doc["additional_costs"][index];
        row["base_amount"] = json!(rounded_field(
            number(&row["amount"]) * number(&row["exchange_rate"]), "base_amount", row, precision,
        ));
        return Ok(());
    }
    let row = &doc["additional_costs"][index];
    let Some(account) = row["expense_account"].as_str().filter(|account| !account.is_empty()) else {
        return Ok(());
    };
    let values = client.get_method("frappe.client.get_value", &[
        ("doctype", "Account"), ("filters", account), ("fieldname", "account_currency"),
    ]).map_err(|error| friendly_message(error.as_ref()))?;
    let currency = &values["account_currency"];
    let rate = if currency.as_str().is_some_and(|currency| {
        super::super::boot::frappe_company_currency(boot, doc) == Some(currency)
    }) {
        json!(1)
    } else if !truthy(&row["exchange_rate"]) || number(&row["exchange_rate"]) == 1.0 {
        client.post_method("erpnext.accounts.doctype.journal_entry.journal_entry.get_exchange_rate", &json!({
            "posting_date":doc["posting_date"], "account":account, "account_currency":currency,
            "company":doc["company"],
        })).map_err(|error| friendly_message(error.as_ref()))?
    } else {
        Value::Null
    };
    let row = &mut doc["additional_costs"][index];
    row["account_currency"] = currency.clone();
    if truthy(&rate) {
        row["exchange_rate"] = rate;
    }
    Ok(())
}

pub(super) fn edit_row(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    field: &str,
    precision: &TransactionPrecision<'_>,
) -> Result<(), String> {
    let field = if field == "serial_no" {
        let row = &mut doc["items"][index];
        let Some(serials) = row["serial_no"].as_str().filter(|serials| !serials.is_empty()) else { return Ok(()) };
        let serials = serials.replace(',', "\n");
        let quantity = serials.split('\n').filter(|serial| !serial.is_empty()).count() as f64;
        row["serial_no"] = json!(serials);
        activate_legacy_fields(row);
        let factor = number(&row["conversion_factor"]);
        if !truthy(&row["conversion_factor"]) {
            row["conversion_factor"] = json!(1);
        }
        let quantity = quantity / if factor == 0.0 { 1.0 } else { factor };
        if number(&row["qty"]) == quantity { return Ok(()); }
        row["qty"] = json!(quantity);
        "qty"
    } else {
        if field == "batch_no" && truthy(&doc["items"][index]["batch_no"]) {
            activate_legacy_fields(&mut doc["items"][index]);
        }
        field
    };
    if matches!(field, "expense_account" | "cost_center") {
        let value = doc["items"][index][field].clone();
        if truthy(&value) {
            for row in doc["items"].as_array_mut().into_iter().flatten() {
                if !truthy(&row[field]) {
                    row[field] = value.clone();
                }
            }
        }
        return Ok(());
    }
    let warehouse = |row: &Value| {
        ["s_warehouse", "t_warehouse"].into_iter()
            .find_map(|field| row[field].as_str().filter(|value| !value.is_empty()))
            .unwrap_or_default().to_owned()
    };
    if field == "item_code" {
        doc["items"][index]["image"] = "".into();
        if !truthy(&doc["items"][index]["item_code"]) {
            return Ok(());
        }
    }
    if doc["items"][index]["name"].is_null() && field != "basic_rate" {
        let rows = doc["items"].as_array().unwrap();
        let name = (index + 1..).map(|sequence| local_doc_name(CHILD, sequence))
            .find(|candidate| rows.iter().all(|row| row["name"] != candidate.as_str()))
            .unwrap();
        doc["items"][index]["name"] = name.into();
    }

    if field == "set_basic_rate_manually" {
        return Ok(());
    }
    if matches!(field, "secondary_item_type" | "valuation_type") {
        let row = &mut doc["items"][index];
        if truthy(&row["bom_secondary_item"]) {
            return Ok(());
        }
        if field == "secondary_item_type" {
            if !truthy(&row["secondary_item_type"]) {
                if truthy(&row["valuation_type"]) {
                    row["valuation_type"] = json!("");
                    row["set_basic_rate_manually"] = json!(0);
                }
                return Ok(());
            }
            if !truthy(&row["valuation_type"]) {
                row["valuation_type"] = json!("Valuation Rate");
                row["set_basic_rate_manually"] = json!(0);
            }
        } else if truthy(&row["secondary_item_type"]) {
            row["set_basic_rate_manually"] = json!(if row["valuation_type"] == "Manual" { 1 } else { 0 });
        }
        return Ok(());
    }
    let row = &doc["items"][index];
    let from_source = truthy(&row["s_warehouse"]);
    let mut rate_calls = 0;
    let mut recalculate_amount = false;
    let mut changed_uom = field == "uom";
    match field {
        "item_code" => {
            let mut args = json!({
                "warehouse":warehouse(row), "company":doc["company"], "voucher_type":STOCK_ENTRY,
                "voucher_no":row["name"], "allow_zero_valuation":1,
            });
            for field in ["item_code", "transfer_qty", "serial_no", "batch_no", "bom_no",
                "expense_account", "cost_center", "qty"] {
                if let Some(value) = row.get(field) {
                    args[field] = value.clone();
                }
            }
            let mut result = client.call_document_method(doc, "get_item_details", &args)
                .map_err(|error| friendly_message(error.as_ref()))?;
            if let Some(fields) = result.as_object_mut() {
                fields.retain(|_, value| truthy(value));
                changed_uom = fields.get("uom").is_some_and(|uom| !frappe_js_equal(uom, &row["uom"]));
                for field in ["qty", "conversion_factor", "basic_rate"] {
                    if fields.get(field).is_some_and(|value| !frappe_js_equal(value, &row[field])) {
                        recalculate_amount = true;
                        if field == "conversion_factor" || field == "qty" && from_source {
                            rate_calls += 1;
                        }
                    }
                }
                doc["items"][index].as_object_mut().unwrap().append(fields);
            }
        }
        "qty" => {
            rate_calls = u8::from(from_source);
            recalculate_amount = true;
        }
        "conversion_factor" | "batch_no" => rate_calls = 1,
        "transfer_qty" => {
            let qty = number(&row["qty"]);
            let transfer = number(&row["transfer_qty"]);
            let factor = if qty != 0.0 && transfer != 0.0 { transfer / qty } else { 1.0 };
            if number(&row["conversion_factor"]) != factor {
                doc["items"][index]["conversion_factor"] = json!(factor);
                rate_calls = 1;
            }
        }
        "basic_rate" => recalculate_amount = true,
        _ => {}
    }
    let row = &doc["items"][index];
    if changed_uom && truthy(&row["uom"]) && truthy(&row["item_code"]) {
        let mut result = client.post_method(UOM, &json!({
            "item_code":row["item_code"], "uom":row["uom"], "qty":row["qty"],
        })).map_err(|error| friendly_message(error.as_ref()))?;
        if let Some(fields) = result.as_object_mut() {
            if fields.get("conversion_factor").is_some_and(|value| !frappe_js_equal(value, &row["conversion_factor"])) {
                rate_calls += 1;
            }
            doc["items"][index].as_object_mut().unwrap().append(fields);
        }
    }
    if field == "qty" || rate_calls > 0 {
        let row = &mut doc["items"][index];
        row["transfer_qty"] = json!(number(&row["qty"]) * number(&row["conversion_factor"]));
    }
    for _ in 0..rate_calls {
        let row = &doc["items"][index];
        if truthy(&row["set_basic_rate_manually"]) {
            recalculate_amount = true;
        } else if truthy(&row["item_code"]) || truthy(&row["serial_no"]) {
            let qty = number(&row["transfer_qty"]);
            let qty = if doc["purpose"] == "Material Receipt" && truthy(&row["batch_no"]) {
                -qty.abs()
            } else if from_source {
                -qty
            } else {
                qty
            };
            let mut args = json!({
                "posting_date":doc["posting_date"], "posting_time":doc["posting_time"],
                "warehouse":warehouse(row), "company":doc["company"], "qty":qty,
                "voucher_type":STOCK_ENTRY, "voucher_no":row["name"], "allow_zero_valuation":1,
            });
            for field in ["item_code", "serial_no", "batch_no"] {
                if let Some(value) = row.get(field) {
                    args[field] = value.clone();
                }
            }
            let rate = client.post_method(RATE, &json!({"args":args}))
                .map_err(|error| friendly_message(error.as_ref()))?;
            doc["items"][index]["basic_rate"] = json!(number(&rate));
            recalculate_amount = true;
        }
    }
    if recalculate_amount {
        let row = &mut doc["items"][index];
        row["basic_amount"] = json!(rounded_field(
            number(&row["transfer_qty"]) * number(&row["basic_rate"]), "basic_amount", row, precision,
        ));
        let total = doc["additional_costs"].as_array().into_iter().flatten()
            .map(|row| number(&row["base_amount"])).sum();
        doc["total_additional_costs"] = json!(rounded_field(total, "total_additional_costs", doc, precision));
    }
    let row = &doc["items"][index];
    if matches!(field, "batch_no" | "sample_quantity") && doc["purpose"] == "Material Receipt"
        && truthy(&row["sample_quantity"]) && truthy(&row["transfer_qty"])
    {
        let quantity = client.post_method(SAMPLE, &json!({
            "batch_no": row["batch_no"], "item_code": row["item_code"], "sample_quantity": row["sample_quantity"],
            "qty": row["transfer_qty"], "company": doc["company"],
        })).map_err(|error| friendly_message(error.as_ref()))?;
        doc["items"][index]["sample_quantity"] = quantity;
    }
    Ok(())
}

pub(super) struct ScanOutcome {
    pub message: String,
    pub selector_row: Option<usize>,
}

pub(in crate::frappe_core) fn legacy_tracking_preferred(boot: Option<&Value>) -> bool {
    let Some(value) = boot.and_then(|boot| boot["user"]["defaults"].get("use_serial_batch_fields")) else { return false };
    number(value.as_array().and_then(|values| values.first()).unwrap_or(value)) == 1.0
}

pub(in crate::frappe_core) fn inherit_tracking_preference(row: &mut Value, legacy_tracking: bool) {
    if legacy_tracking && !truthy(&row["serial_and_batch_bundle"]) {
        row["use_serial_batch_fields"] = json!(1);
    }
}

pub(super) fn scan(
    client: &ErpClient, doc: &mut Value, input: &str, child: Option<&Value>, precision: &TransactionPrecision<'_>,
) -> Result<ScanOutcome, String> {
    doc["scan_barcode"] = json!("");
    let mut context = json!({});
    for field in ["company", "set_warehouse"] {
        if let Some(value) = doc.get(field) { context[field] = value.clone(); }
    }
    let data = client.post_method(SCAN, &json!({"search_value": input, "ctx": context}))
        .map_err(|error| friendly_message(error.as_ref()))?;
    let warehouse_field = if doc["purpose"] == "Material Receipt" { "t_warehouse" } else { "s_warehouse" };
    if let Some(warehouse) = data["warehouse"].as_str().filter(|value| !value.is_empty()) {
        doc["last_scanned_warehouse"] = json!(warehouse);
        let label = if warehouse_field == "t_warehouse" { "Target Warehouse" } else { "Source Warehouse" };
        return Ok(ScanOutcome {
            message: format!("{warehouse} will be set as the {label} in subsequently scanned items"),
            selector_row: None,
        });
    }
    let item = data["item_code"].as_str().filter(|value| !value.is_empty())
        .ok_or_else(|| "Cannot find Item or Warehouse with this Barcode".to_owned())?;
    let warehouse = doc["last_scanned_warehouse"].as_str().filter(|value| !value.is_empty());
    let default_warehouse = warehouse.or_else(|| data["default_warehouse"].as_str().filter(|value| !value.is_empty()));
    let items = doc["items"].as_array();
    let matching = items.and_then(|rows| rows.iter().position(|row| {
        row["item_code"] == item && !truthy(&row["has_item_scanned"])
            && (!truthy(&data["uom"]) || frappe_js_equal(&data["uom"], &row["uom"]))
            && (!truthy(&data["batch_no"]) || !truthy(&row["batch_no"]) || frappe_js_equal(&row["batch_no"], &data["batch_no"]))
            && default_warehouse.is_none_or(|warehouse| !truthy(&row[warehouse_field]) || row[warehouse_field] == warehouse)
    }));
    let empty = items.and_then(|rows| rows.iter().position(|row| !truthy(&row["item_code"])));
    let index = matching.or(empty).unwrap_or_else(|| {
        let index = crate::frappe_write::child_table::add_child_row(doc, "items", CHILD, child);
        super::stock_warehouses::inherit_row_defaults(doc, index);
        index
    });
    let warehouse = doc["last_scanned_warehouse"].clone();
    let row = &mut doc["items"][index];
    let serial = data["serial_no"].as_str().filter(|value| !value.is_empty());
    let serials = row["serial_no"].as_str().unwrap_or_default();
    if let Some(serial) = serial {
        if serials.contains(serial) { return Err(format!("Serial No {serial} already scanned")); }
    }
    if truthy(&data["barcode"]) { row["barcode"] = data["barcode"].clone(); }
    if truthy(&warehouse) { row[warehouse_field] = warehouse; }
    let new_item = !truthy(&row["item_code"]);
    row["item_code"] = json!(item);
    row["use_serial_batch_fields"] = json!(1);
    row["qty"] = json!(number(&row["qty"]) + 1.0);
    if new_item { edit_row(client, doc, index, "item_code", precision)?; }
    edit_row(client, doc, index, "qty", precision)?;
    if let Some(serial) = serial {
        let row = &mut doc["items"][index];
        let existing = row["serial_no"].as_str().unwrap_or_default();
        row["serial_no"] = json!(if existing.is_empty() { serial.to_owned() } else { format!("{existing}\n{serial}") });
        edit_row(client, doc, index, "serial_no", precision)?;
    }
    for (field, key) in [("batch_no", "batch_no"), ("uom", "uom")] {
        if truthy(&data[key]) && !frappe_js_equal(&doc["items"][index][field], &data[key]) {
            doc["items"][index][field] = data[key].clone();
            edit_row(client, doc, index, field, precision)?;
        }
    }
    let number = index + 1;
    let needs_tracking = [("has_batch_no", "batch_no"), ("has_serial_no", "serial_no")]
        .into_iter().any(|(tracked, value)| truthy(&data[tracked]) && !truthy(&data[value]));
    Ok(ScanOutcome {
        message: if new_item { format!("Row #{number}: Item added") } else { format!("Row #{number}: Qty increased by 1") },
        selector_row: (new_item && needs_tracking).then_some(index),
    })
}

fn activate_legacy_fields(row: &mut Value) {
    row["use_serial_batch_fields"] = json!(1);
    row["serial_and_batch_bundle"] = json!("");
}

#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use super::super::stock_entry_actions::{ALTERNATE, MATERIAL_REQUEST, RETENTION};
    use crate::frappe_core::Route;
    use serde_json::{json, Value};
    use slint::{ComponentHandle, Model};
    use std::collections::HashMap;

    const ITEM: &str = "POST /api/method/run_doc_method";
    const UOM: &str = "POST /api/method/erpnext.stock.doctype.stock_entry.stock_entry.get_uom_details";
    const RATE: &str = "POST /api/method/erpnext.stock.utils.get_incoming_rate";

    #[test]
    fn stock_entry_alternate_item_searches_and_refreshes_the_existing_row() {
        run_ui(|events| {
            const STOCK_QTY: &str = "POST /api/method/erpnext.stock.utils.get_latest_stock_qty";
            let server = DeskServer::new(|request| {
                let message = match request.route.as_str() {
                    route if route.contains("search_link") => json!([{"value":"ALT","description":""}]),
                    route if route.contains("validate_link_and_fetch") => {
                        json!({"name":if route.contains("docname=ALT") {"ALT"} else {"Other Store"}})
                    }
                    STOCK_QTY => json!(18),
                    ITEM => json!({"item_name":"Alternate part"}),
                    _ => Value::Null,
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["purpose"] = json!("Manufacture");
                doc["items"][0]["allow_alternative_item"] = json!(1);
                doc["items"][0]["actual_qty"] = json!(7);
                doc["items"].as_array_mut().unwrap().push(json!({"item_code":"FINISHED", "allow_alternative_item":1}));
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            assert!(app.get_frappe_form_grouped_actions().iter().any(|label| label == ALTERNATE));
            app.invoke_frappe_action_selected(ALTERNATE.into());
            assert_eq!(app.get_quick_entry_prompt_title(), "Select Alternate Item");
            assert_eq!(app.get_quick_entry_fields().row_count(), 4);
            assert_eq!(app.get_quick_entry_fields().row_data(3).unwrap().value, "7");
            for (field, target, value) in [("warehouse", "Warehouse", "Other Store"), ("alternate_item", "Item", "ALT")] {
                app.invoke_quick_entry_link_search_requested(format!("{field}:0").into(), target.into());
                events.until("alternate item lookup", || !app.get_link_popup_loading());
                app.invoke_link_popup_option_selected(value.into());
                events.until("alternate stock quantity", || !app.get_quick_entry_busy());
                assert_eq!(app.get_quick_entry_fields().row_data(3).unwrap().value, "18");
            }
            app.invoke_quick_entry_save_clicked();
            events.until("alternate item details", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["items"][0]["item_code"], "ALT");
            assert_eq!(doc["items"][0]["original_item"], "OLD");
            assert_eq!(doc["items"][0]["item_name"], "Alternate part");
            assert_eq!(doc["items"][0]["qty"], 3);
            assert_eq!(doc["items"][0]["s_warehouse"], "Stores");
            assert_eq!(doc["items"][1]["item_code"], "FINISHED");
            let requests = server.requests.lock().unwrap();
            let search = requests.iter().find(|request| request.route.contains("get_alternative_items")).unwrap();
            let url = reqwest::Url::parse(&format!("http://localhost{}", search.route.split_once(' ').unwrap().1)).unwrap();
            let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(params["doctype"], "Item");
            assert_eq!(params["link_fieldname"], "alternate_item");
            assert_eq!(params["query"], "erpnext.stock.doctype.item_alternative.item_alternative.get_alternative_items");
            assert_eq!(params["filters"], r#"{"item_code":"OLD"}"#);
            let quantities: Vec<Value> = requests.iter().filter(|request| request.route == STOCK_QTY)
                .map(|request| serde_json::from_str(&request.body).unwrap()).collect();
            assert_eq!(quantities, vec![json!({"item_code":"OLD","warehouse":"Other Store"}),
                json!({"item_code":"ALT","warehouse":"Other Store"})]);
            let item = requests.iter().find(|request| request.route == ITEM).unwrap();
            let args = reqwest::Url::parse(&format!("http://localhost/?{}", item.body)).unwrap();
            assert!(args.query_pairs().any(|(key, value)| key == "method" && value == "get_item_details"));
            let payload: Value = serde_json::from_str(&args.query_pairs().find(|(key, _)| key == "args").unwrap().1).unwrap();
            assert_eq!(payload, json!({"warehouse":"Stores","company":"Co","voucher_type":"Stock Entry",
                "voucher_no":"line","allow_zero_valuation":1,"item_code":"ALT","transfer_qty":3,"serial_no":"",
                "batch_no":"","bom_no":"","expense_account":"","cost_center":"Main","qty":3}));
        });
    }

    #[test]
    fn stock_entry_creates_material_request_from_selected_rows_or_all_rows() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"docs":[{"name":"Material Request","fields":[
                {"fieldname":"material_request_type","fieldtype":"Select","default":"Purchase"},
            ]}]})));
            for selected in [false, true] {
                let fixture = fixture(&server);
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    let doc = state.frappe_current_document_payload.as_mut().unwrap();
                    doc["work_order"] = json!("WO-1");
                    doc["items"].as_array_mut().unwrap().push(json!({"name":"other","item_code":"OTHER","qty":2}));
                    doc["subcontracting_inward_order"] = json!("SIO-1");
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    assert!(!app.get_frappe_form_create_actions().iter().any(|label| label == MATERIAL_REQUEST));
                    state.frappe_current_document_payload.as_mut().unwrap()["subcontracting_inward_order"] = Value::Null;
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert!(app.get_frappe_form_create_actions().iter().any(|label| label == MATERIAL_REQUEST));
                if selected {
                    app.set_frappe_child_rows(super::super::slint_model(vec![crate::FrappeChildRow {
                        table_key: "items".into(), row_index: 0, selected: true, ..Default::default()
                    }]));
                }
                app.invoke_frappe_action_selected(MATERIAL_REQUEST.into());
                events.until("new Material Request", || !app.get_frappe_form_busy());
                assert_eq!(fixture.desk.borrow().router.current(), &Route::NewForm { doctype: MATERIAL_REQUEST.into() });
                let state = fixture.state.borrow();
                let draft = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(draft["material_request_type"], "Purchase");
                assert_eq!(draft["work_order"], "WO-1");
                assert_eq!(draft["items"].as_array().unwrap().len(), if selected { 1 } else { 2 });
                let item = &draft["items"][0];
                assert_eq!(item["item_code"], "OLD");
                assert_eq!(item["warehouse"], "Stores");
                assert_eq!(item["qty"], 3);
                assert_eq!(item["conversion_factor"], 1);
                assert_eq!(item["required_date"], chrono::Utc::now().date_naive().to_string());
            }
            let requests = server.requests.lock().unwrap();
            assert!(requests.iter().any(|req| req.route == "GET /api/method/frappe.desk.form.load.getdoctype?doctype=Material+Request&with_parent=1"));
            assert!(requests.iter().all(|req| !req.route.contains("make_mapped_doc")));
        });
    }

    #[test]
    fn stock_entry_sample_retention_sends_submitted_rows_and_opens_transfer_draft() {
        run_ui(|events| {
            const MOVE: &str = "POST /api/method/erpnext.stock.doctype.stock_entry.stock_entry.move_sample_to_retention_warehouse";
            let server = DeskServer::new(|request| {
                let message = if request.route == MOVE { json!({"doctype":"Stock Entry","docstatus":0,"purpose":"Material Transfer",
                    "items":[{"item_code":"OLD","qty":1,"s_warehouse":"Stores","t_warehouse":"Retention"}]}) }
                    else { Value::Null };
                DeskReply::json(json!({"message":message}))
            });
            for purpose in ["Material Receipt", "Manufacture"] {
                let fixture = fixture(&server);
                let app = &fixture.app;
                let items = {
                    let mut state = fixture.state.borrow_mut();
                    let doc = state.frappe_current_document_payload.as_mut().unwrap();
                    doc["purpose"] = json!(purpose);
                    doc["docstatus"] = json!(1);
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    assert!(!app.get_frappe_form_create_actions().iter().any(|label| label == RETENTION));
                    let doc = state.frappe_current_document_payload.as_mut().unwrap();
                    doc["items"][0]["sample_quantity"] = json!(1);
                    doc["items"][0]["serial_and_batch_bundle"] = json!("BUNDLE-1");
                    let items = doc["items"].clone();
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    items
                };
                assert!(app.get_frappe_form_create_actions().iter().any(|label| label == RETENTION));
                app.invoke_frappe_action_selected(RETENTION.into());
                events.until("sample retention draft", || !app.get_frappe_form_busy());
                assert_eq!(fixture.desk.borrow().router.current(), &Route::NewForm { doctype: "Stock Entry".into() });
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc["purpose"], "Material Transfer");
                assert_eq!(doc["items"][0]["t_warehouse"], "Retention");
                let requests = server.requests.lock().unwrap();
                assert_eq!(serde_json::from_str::<Value>(&requests.iter().rfind(|req| req.route == MOVE).unwrap().body).unwrap(),
                    json!({"company":"Co","items":items}));
            }
        });
    }

    #[test]
    fn stock_entry_barcode_opens_bundle_only_for_incomplete_tracking() {
        run_ui(|events| {
            for complete in [false, true] {
                let server = DeskServer::new(move |request| {
                    let message = match request.route.as_str() {
                        "POST /api/method/erpnext.stock.utils.scan_barcode" => json!({
                            "item_code":"TRACKED","barcode":"TRACK","has_batch_no":1,
                            "batch_no":if complete {"B1"} else {""},
                        }),
                        ITEM => json!({"has_batch_no":1,"conversion_factor":1,"transfer_qty":1}),
                        RATE => json!(5),
                        route if route.starts_with("GET /api/method/frappe.client.get_value?") =>
                            json!({"has_batch_no":1,"has_serial_no":0}),
                        route if route.ends_with(".get_auto_data") => json!([{"batch_no":"B1","qty":1}]),
                        _ => json!({}),
                    };
                    DeskReply::json(json!({"message":message}))
                });
                let fixture = fixture(&server);
                fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["from_warehouse"] = json!("Stores");
                let app = &fixture.app;
                assert!(super::super::desk_writes::edit_transaction_header(
                    app, &fixture.state.borrow(), &fixture.desk.borrow(), "scan_barcode", "Data", "TRACK"));
                events.until("tracked scan settled", || !app.get_frappe_form_busy());
                assert_eq!(app.get_quick_entry_open(), !complete);
                let state = fixture.state.borrow();
                let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][1];
                assert_eq!(row["item_code"], "TRACKED");
                assert_eq!(row["qty"].as_f64(), Some(1.0));
                if complete {
                    assert_eq!(row["batch_no"], "B1");
                }
                let requests = server.requests.lock().unwrap();
                let scan = requests.iter().find(|request| request.route.ends_with(".scan_barcode")).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&scan.body).unwrap(), json!({
                    "search_value":"TRACK","ctx":{"company":"Co"}
                }));
                let auto = requests.iter().find(|request| request.route.ends_with(".get_auto_data"));
                assert_eq!(auto.is_some(), !complete);
                if let Some(auto) = auto {
                    assert_eq!(serde_json::from_str::<Value>(&auto.body).unwrap(), json!({
                        "item_code":"TRACKED","warehouse":"Stores","qty":1.0,"based_on":"FIFO",
                        "has_serial_no":0,"has_batch_no":1,"posting_date":"2026-12-09","posting_time":"10:00:00",
                    }));
                }
            }
        });
    }

    #[test]
    fn stock_entry_new_rows_inherit_legacy_tracking_preference() {
        run_ui(|_| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
            let fixture = fixture(&server);
            let app = &fixture.app;
            fixture.state.borrow_mut().frappe_boot = Some(json!({
                "user":{"defaults":{"use_serial_batch_fields":["1"]},"can_write":["Stock Entry"]}
            }));
            app.invoke_frappe_grid_add("items".into());
            let state = fixture.state.borrow();
            let rows = state.frappe_current_document_payload.as_ref().unwrap()["items"].as_array().unwrap();
            assert!(rows[0]["use_serial_batch_fields"].is_null());
            assert_eq!(rows[1]["use_serial_batch_fields"], 1);
        });
    }

    #[test]
    fn stock_entry_finished_goods_and_quality_inspections_send_selected_rows() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = match request.route.rsplit('.').next().unwrap_or_default() {
                    "get_fg_mapping" => json!({
                        "fg_values":[{"fg_field":"fg_serial_no","value":"SAME"},{"fg_field":"fg_batch_no","value":"SAME"}],
                        "raw_materials":[{"name":"RM-1","item_code":"PART","serial_no":"PART-1","qty":-1}]
                    }),
                    "check_item_quality_inspection" => json!([
                        {"name":"line","item_code":"FG","item_name":"Finished good","is_finished_item":1,"qty":1,"sample_quantity":1}
                    ]),
                    "make_quality_inspections" => json!(["QI-1"]),
                    _ => json!({}),
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["purpose"] = json!("Manufacture");
                doc["inspection_required"] = json!(1);
                state.frappe_doctypes.push("Quality Inspection".into());
                state.desk_loads.form_extras = Some(Default::default());
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            app.invoke_frappe_action_selected("Map Raw Materials to Finished Goods".into());
            events.until("finished goods prompt", || app.get_quick_entry_open());
            app.invoke_quick_entry_field_edited("0".into(), "SAME (Batch No)".into());
            app.invoke_quick_entry_save_clicked();
            events.until("mapping saved", || !app.get_quick_entry_open());
            app.invoke_frappe_action_selected("Quality Inspection(s)".into());
            events.until("inspection prompt", || app.get_quick_entry_open());
            app.invoke_quick_entry_field_edited("0".into(), "1".into());
            app.invoke_quick_entry_save_clicked();
            events.until("inspection form", || matches!(fixture.desk.borrow().router.current(),
                Route::Form { doctype, name } if doctype == "Quality Inspection" && name == "QI-1"));
            let original = json!({"item_code":"FG","item_name":"Finished good","qty":1,
                "sample_size":1,"child_row_reference":"line","__checked":1});
            let requests = server.requests.lock().unwrap();
            for (endpoint, expected) in [
                (".get_fg_mapping", json!({"stock_entry":"STE-1"})),
                (".set_fg_mapping", json!({"stock_entry":"STE-1","mapping":{"RM-1":{"fg_field":"fg_batch_no","value":"SAME"}}})),
                (".make_quality_inspections", json!({"company":"Co","doctype":"Stock Entry","docname":"STE-1",
                    "inspection_type":"Incoming","items":[original]})),
            ] {
                let request = requests.iter().find(|request| request.route.ends_with(endpoint)).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), expected);
            }
            let request = requests.iter().find(|request| request.route.ends_with(".check_item_quality_inspection")).unwrap();
            let args: Value = serde_json::from_str(&request.body).unwrap();
            assert_eq!(args["doctype"], "Stock Entry");
            assert_eq!(args["docstatus"], 0);
            assert_eq!(args["items"][0]["name"], "line");
        });
    }

    #[test]
    fn stock_entry_quality_inspection_link_prefills_saved_row_context() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":[]})));
            let fixture = fixture(&server);
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_boot = Some(json!({"user":{"can_create":["Quality Inspection"],"can_write":["Stock Entry"]}}));
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["inspection_required"] = json!(1);
                doc["items"][0]["serial_no"] = json!("FIRST\nSECOND");
                doc["items"][0]["batch_no"] = json!("B1");
                state.frappe_doctypes.push("Quality Inspection".into());
            }
            let app = &fixture.app;
            app.invoke_frappe_grid_open("items".into(), 0);
            app.invoke_child_modal_link_search_requested("quality_inspection".into(), "Quality Inspection".into());
            events.until("inspection link search", || app.get_link_popup_allow_create());
            app.invoke_link_popup_create_requested();
            assert!(matches!(fixture.desk.borrow().router.current(), Route::NewForm { doctype } if doctype == "Quality Inspection"));
            let state = fixture.state.borrow();
            let draft = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(draft["reference_type"], "Stock Entry");
            assert_eq!(draft["reference_name"], "STE-1");
            assert_eq!(draft["child_row_reference"], "line");
            assert_eq!(draft["inspection_type"], "Outgoing");
            assert_eq!(draft["item_serial_no"], "FIRST");
            assert_eq!(draft["batch_no"], "B1");
        });
    }

    #[test]
    fn stock_entry_item_selection_uses_draft_warehouse_and_updates_valuation() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = match request.route.as_str() {
                    ITEM => json!({
                        "uom":"Nos", "stock_uom":"Nos", "item_name":"Widget",
                        "qty":3, "conversion_factor":1, "transfer_qty":3, "actual_qty":24,
                        "basic_rate":8.25, "expense_account":"Stock Variance", "image":"",
                        "barcode":"1234", "has_serial_no":0, "has_batch_no":0
                    }),
                    UOM => json!({"conversion_factor":1, "transfer_qty":3}),
                    _ => json!({}),
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            app.invoke_frappe_grid_edit("items".into(), 0, "item_code".into(), "SKU".into());
            events.until("stock item details", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            let row = &doc["items"][0];
            assert_eq!(row["uom"], "Nos");
            assert_eq!(row["actual_qty"], 24);
            assert_eq!(row["basic_rate"], 8.25);
            assert_eq!(row["basic_amount"], 24.75);
            assert_eq!(row["barcode"], "1234");
            assert_eq!(row["qty"], 3);
            assert_eq!(row["image"], "");
            assert_eq!(row["expense_account"], "Stock Variance");
            assert_eq!(doc["total_additional_costs"].as_f64(), Some(2.0));

            let requests = server.requests.lock().unwrap();
            let relevant: Vec<_> = requests.iter()
                .filter(|req| matches!(req.route.as_str(), ITEM | UOM | RATE)).collect();
            assert_eq!(relevant.iter().map(|req| req.route.as_str()).collect::<Vec<_>>(), [ITEM, UOM]);
            let url = reqwest::Url::parse(&format!("http://localhost/?{}", relevant[0].body)).unwrap();
            let fields: HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(fields["method"], "get_item_details");
            let sent: Value = serde_json::from_str(&fields["docs"]).unwrap();
            assert_eq!(sent["name"], "STE-1");
            assert_eq!(sent["items"][0]["item_code"], "SKU");
            assert_eq!(sent["items"][0]["image"], "");
            assert_eq!(serde_json::from_str::<Value>(&fields["args"]).unwrap(), json!({
                "item_code":"SKU", "warehouse":"Stores", "transfer_qty":3, "serial_no":"",
                "batch_no":"", "bom_no":"", "expense_account":"", "cost_center":"Main",
                "company":"Co", "qty":3, "voucher_type":"Stock Entry", "voucher_no":"line",
                "allow_zero_valuation":1,
            }));
            assert_eq!(serde_json::from_str::<Value>(&relevant[1].body).unwrap(),
                json!({"item_code":"SKU", "uom":"Nos", "qty":3}));
        });
    }

    #[test]
    fn stock_entry_source_qty_revalues_stock_and_open_modal() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":4.5})));
            let fixture = fixture(&server);
            let app = &fixture.app;
            app.invoke_frappe_grid_open("items".into(), 0);
            app.invoke_child_modal_field_edited("qty".into(), "5".into());
            app.invoke_child_modal_field_committed("qty".into(), "5".into());
            events.until("stock valuation", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
            assert_eq!(row["transfer_qty"].as_f64(), Some(5.0));
            assert_eq!(row["basic_rate"], 4.5);
            assert_eq!(row["basic_amount"], 22.5);
            assert!(fixture.desk.borrow().write.state.child_row_modal.fields.iter()
                .any(|field| field.key == "basic_amount" && field.value == "22.5"));
            let requests = server.requests.lock().unwrap();
            let calls: Vec<_> = requests.iter().filter(|req| req.route == RATE).collect();
            assert_eq!(calls.len(), 1);
            assert_eq!(serde_json::from_str::<Value>(&calls[0].body).unwrap(), json!({"args":{
                "item_code":"OLD", "posting_date":"2026-12-09", "posting_time":"10:00:00",
                "warehouse":"Stores", "serial_no":"", "batch_no":"", "company":"Co",
                "qty":-5.0, "voucher_type":"Stock Entry", "voucher_no":"line", "allow_zero_valuation":1,
            }}));
        });
    }


    #[test]
    fn stock_entry_transfer_qty_editability_and_uom_visibility_match_desk() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route == RATE { json!(5) } else { Value::Null };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.desk_loads.form_extras.as_mut().unwrap().stock_entry_transfer_qty_editable = true;
                state.frappe_current_document_payload.as_mut().unwrap()["items"][0]["stock_uom"] = json!("Nos");
            }
            app.invoke_frappe_grid_open("items".into(), 0);
            {
                let desk = fixture.desk.borrow();
                let fields = &desk.write.state.child_row_modal.fields;
                assert!(fields.iter().any(|field| field.key == "conversion_factor"));
                assert!(fields.iter().any(|field| field.key == "expense_account"));
                let transfer = fields.iter().find(|field| field.key == "transfer_qty").unwrap();
                assert!(!transfer.read_only);
            }
            app.invoke_child_modal_field_edited("transfer_qty".into(), "6".into());
            app.invoke_child_modal_field_committed("transfer_qty".into(), "6".into());
            events.until("transfer quantity valuation", || !app.get_frappe_form_busy());
            {
                let state = fixture.state.borrow();
                let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
                assert_eq!(row["conversion_factor"].as_f64(), Some(2.0));
                assert_eq!(row["transfer_qty"].as_f64(), Some(6.0));
                assert_eq!(row["basic_rate"].as_f64(), Some(5.0));
                assert_eq!(row["basic_amount"].as_f64(), Some(30.0));
            }
            let requests = server.requests.lock().unwrap();
            let rates: Vec<_> = requests.iter().filter(|request| request.route == RATE).collect();
            assert_eq!(rates.len(), 1);
            assert_eq!(serde_json::from_str::<Value>(&rates[0].body).unwrap()["args"]["qty"], -6.0);
            drop(requests);
            app.invoke_child_modal_closed();
            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["items"][0]["uom"] = json!("Nos");
            app.invoke_frappe_grid_open("items".into(), 0);
            let desk = fixture.desk.borrow();
            let fields = &desk.write.state.child_row_modal.fields;
            assert!(!fields.iter().any(|field| field.key == "conversion_factor"));
            assert!(!fields.iter().any(|field| field.key == "transfer_qty"));
        });
    }

    #[test]
    fn stock_entry_uom_selection_fetches_conversion_factor_and_transfer_qty() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route == UOM {
                    json!({"conversion_factor":2,"transfer_qty":6})
                } else if request.route == RATE {
                    json!(5)
                } else {
                    Value::Null
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                let row = &mut state.frappe_current_document_payload.as_mut().unwrap()["items"][0];
                row["uom"] = json!("Nos");
                row["stock_uom"] = json!("Nos");
                row["conversion_factor"] = json!(1);
                row["transfer_qty"] = json!(3);
            }
            app.invoke_frappe_grid_open("items".into(), 0);
            {
                let desk = fixture.desk.borrow();
                let fields = &desk.write.state.child_row_modal.fields;
                assert!(!fields.iter().any(|field| field.key == "conversion_factor"));
                assert!(!fields.iter().any(|field| field.key == "transfer_qty"));
            }
            app.invoke_child_modal_field_edited("uom".into(), "Box".into());
            app.invoke_child_modal_field_committed("uom".into(), "Box".into());
            events.until("uom conversion", || !app.get_frappe_form_busy());
            {
                let state = fixture.state.borrow();
                let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
                assert_eq!(row["conversion_factor"].as_f64(), Some(2.0));
                assert_eq!(row["transfer_qty"].as_f64(), Some(6.0));
                assert_eq!(row["basic_rate"].as_f64(), Some(5.0));
                assert_eq!(row["basic_amount"].as_f64(), Some(30.0));
                let desk = fixture.desk.borrow();
                let fields = &desk.write.state.child_row_modal.fields;
                assert!(fields.iter().any(|field| field.key == "conversion_factor"));
                assert!(fields.iter().any(|field| field.key == "transfer_qty" && field.read_only));
            }
            let requests = server.requests.lock().unwrap();
            let uoms: Vec<_> = requests.iter().filter(|request| request.route == UOM).collect();
            assert_eq!(uoms.len(), 1);
            assert_eq!(serde_json::from_str::<Value>(&uoms[0].body).unwrap(), json!({"item_code":"OLD","uom":"Box","qty":3}));
            let rates: Vec<_> = requests.iter().filter(|request| request.route == RATE).collect();
            assert_eq!(rates.len(), 1);
            assert_eq!(serde_json::from_str::<Value>(&rates[0].body).unwrap()["args"]["qty"], -6.0);
        });
    }

    #[test]
    fn stock_entry_secondary_valuation_follows_type_until_cleared() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
            let fixture = fixture(&server);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["purpose"] = json!("Manufacture");
                doc["items"][0]["s_warehouse"] = json!("");
                doc["items"][0]["t_warehouse"] = json!("Finished Goods");
                doc["items"][0]["is_finished_item"] = json!(0);
            }
            app.invoke_frappe_grid_open("items".into(), 0);
            {
                let desk = fixture.desk.borrow();
                let fields = &desk.write.state.child_row_modal.fields;
                assert!(fields.iter().any(|field| field.key == "secondary_item_type"));
                assert!(!fields.iter().any(|field| field.key == "valuation_type"));
            }
            app.invoke_child_modal_field_edited("secondary_item_type".into(), "By-Product".into());
            app.invoke_child_modal_field_committed("secondary_item_type".into(), "By-Product".into());
            events.until("secondary valuation default", || !app.get_frappe_form_busy());
            {
                let state = fixture.state.borrow();
                let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
                assert_eq!(row["valuation_type"], "Valuation Rate");
                assert_eq!(row["set_basic_rate_manually"], 0);
                let desk = fixture.desk.borrow();
                let valuation = desk.write.state.child_row_modal.fields.iter()
                    .find(|field| field.key == "valuation_type").unwrap();
                assert!(!valuation.read_only);
                assert_eq!(valuation.options, "\nValuation Rate\nManual");
            }
            app.invoke_child_modal_field_edited("valuation_type".into(), "Manual".into());
            app.invoke_child_modal_field_committed("valuation_type".into(), "Manual".into());
            events.until("manual secondary valuation", || !app.get_frappe_form_busy());
            assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["items"][0]["set_basic_rate_manually"], 1);
            assert!(fixture.desk.borrow().write.state.child_row_modal.fields.iter()
                .any(|field| field.key == "basic_rate" && !field.read_only));
            app.invoke_child_modal_field_edited("secondary_item_type".into(), "".into());
            app.invoke_child_modal_field_committed("secondary_item_type".into(), "".into());
            events.until("secondary valuation cleared", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
            assert_eq!(row["valuation_type"], "");
            assert_eq!(row["set_basic_rate_manually"], 0);
            let desk = fixture.desk.borrow();
            assert!(!desk.write.state.child_row_modal.fields.iter().any(|field| field.key == "valuation_type"));
            assert!(desk.write.state.child_row_modal.fields.iter()
                .any(|field| field.key == "basic_rate" && field.read_only));
        });
    }

    #[test]
    fn stock_entry_repack_manual_rate_toggle_unlocks_basic_rate() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
            let fixture = fixture(&server);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["purpose"] = json!("Repack");
                doc["items"][0]["s_warehouse"] = json!("");
                doc["items"][0]["t_warehouse"] = json!("Finished Goods");
                doc["items"][0]["set_basic_rate_manually"] = json!(0);
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            assert!(app.get_frappe_child_cells().iter()
                .any(|cell| cell.field_key == "basic_rate" && !cell.editable));
            app.invoke_frappe_grid_open("items".into(), 0);
            {
                let desk = fixture.desk.borrow();
                let fields = &desk.write.state.child_row_modal.fields;
                assert!(fields.iter().any(|field| field.key == "set_basic_rate_manually"));
                assert!(fields.iter().any(|field| field.key == "basic_rate" && field.read_only));
            }
            app.invoke_child_modal_field_edited("set_basic_rate_manually".into(), "1".into());
            app.invoke_child_modal_field_committed("set_basic_rate_manually".into(), "1".into());
            events.until("manual rate enabled", || !app.get_frappe_form_busy());
            events.until("manual rate grid editable", || app.get_frappe_child_cells().iter()
                .any(|cell| cell.field_key == "basic_rate" && cell.editable));
            {
                let state = fixture.state.borrow();
                assert_eq!(state.frappe_current_document_payload.as_ref().unwrap()["items"][0]["set_basic_rate_manually"], 1);
                let desk = fixture.desk.borrow();
                assert!(desk.write.state.child_row_modal.fields.iter()
                    .any(|field| field.key == "basic_rate" && !field.read_only));
            }
            app.invoke_child_modal_field_edited("basic_rate".into(), "7".into());
            app.invoke_child_modal_field_committed("basic_rate".into(), "7".into());
            events.until("manual rate amount", || !app.get_frappe_form_busy());
            {
                let state = fixture.state.borrow();
                let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
                assert_eq!(row["basic_rate"].as_f64(), Some(7.0));
                assert_eq!(row["basic_amount"].as_f64(), Some(21.0));
            }
            let requests = server.requests.lock().unwrap();
            assert!(requests.iter().all(|request| request.route != RATE));
        });
    }

    #[test]
    fn stock_entry_process_loss_fields_update_each_other_without_getting_items() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
            for (field, fieldtype, input, dependent, expected) in [
                ("process_loss_qty", "Float", "2", "process_loss_percentage", 25.0),
                ("process_loss_percentage", "Percent", "10", "process_loss_qty", 0.8),
            ] {
                let fixture = fixture(&server);
                {
                    let mut state = fixture.state.borrow_mut();
                    let doc = state.frappe_current_document_payload.as_mut().unwrap();
                    doc["purpose"] = json!("Manufacture");
                    doc["fg_completed_qty"] = json!(8);
                    doc["process_loss_qty"] = json!(0);
                    doc["process_loss_percentage"] = json!(0);
                }
                assert!(super::super::desk_writes::edit_transaction_header(
                    &fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(), field, fieldtype, input,
                ));
                events.until("process loss calculated", || !fixture.app.get_frappe_form_busy());
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc[dependent].as_f64(), Some(expected));
            }
            let requests = server.requests.lock().unwrap();
            assert!(requests.iter().all(|request| !request.body.contains("method=get_items")));
        });
    }

    #[test]
    fn stock_entry_rows_inherit_receipt_and_customer_targets() {
        run_ui(|_| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
            let customer_fixture = fixture(&server);
            {
                let mut state = customer_fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["purpose"] = json!("Receive from Customer");
                doc["to_warehouse"] = json!("Header Target");
                doc["items"][0]["scio_detail"] = json!("SIO-ITEM");
                doc["items"][0]["t_warehouse"] = json!("Customer Target");
            }
            customer_fixture.app.invoke_frappe_grid_add("items".into());
            {
                let state = customer_fixture.state.borrow();
                let rows = state.frappe_current_document_payload.as_ref().unwrap()["items"].as_array().unwrap();
                assert_eq!(rows[1]["t_warehouse"], "Customer Target");
            }

            let receipt_fixture = fixture(&server);
            {
                let mut state = receipt_fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["purpose"] = json!("Material Receipt");
                doc["to_warehouse"] = json!("Receipts");
                crate::frappe_core::form::repaint_frappe_form(&receipt_fixture.app, &mut state);
            }
            receipt_fixture.app.invoke_frappe_grid_add("items".into());
            {
                let state = receipt_fixture.state.borrow();
                let rows = state.frappe_current_document_payload.as_ref().unwrap()["items"].as_array().unwrap();
                assert_eq!(rows[1]["t_warehouse"], "Receipts");
            }
            receipt_fixture.app.invoke_frappe_grid_open("items".into(), 0);
            assert!(receipt_fixture.desk.borrow().write.state.child_row_modal.fields.iter()
                .any(|field| field.key == "basic_rate" && !field.read_only));
            assert!(receipt_fixture.app.get_frappe_child_cells().iter()
                .any(|cell| cell.field_key == "basic_rate" && cell.editable));
        });
    }

    #[test]
    fn stock_entry_legacy_serial_and_batch_edits_clear_bundle_and_revalue() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message": 5})));
            let fixture = fixture(&server);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["items"][0]["conversion_factor"] = json!(2);
                doc["items"][0]["serial_and_batch_bundle"] = json!("OLD-BUNDLE");
            }
            app.invoke_frappe_grid_open("items".into(), 0);
            app.invoke_child_modal_field_edited("serial_no".into(), "SN1,,SN2,SN3,SN4".into());
            app.invoke_child_modal_field_committed("serial_no".into(), "SN1,,SN2,SN3,SN4".into());
            events.until("serial quantities and valuation", || !app.get_frappe_form_busy());
            app.invoke_child_modal_field_committed("batch_no".into(), "B1".into());
            events.until("batch valuation", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
            assert_eq!(row["serial_no"], "SN1\n\nSN2\nSN3\nSN4");
            assert_eq!(row["qty"].as_f64(), Some(2.0));
            assert_eq!(row["transfer_qty"].as_f64(), Some(4.0));
            assert_eq!(row["basic_amount"].as_f64(), Some(20.0));
            assert_eq!(row["use_serial_batch_fields"], 1);
            assert_eq!(row["serial_and_batch_bundle"], "");
            assert_eq!(row["batch_no"], "B1");
            let requests = server.requests.lock().unwrap();
            let args: Vec<_> = requests.iter().filter(|req| req.route == RATE)
                .map(|req| serde_json::from_str::<Value>(&req.body).unwrap()).collect();
            let expected = json!({"args": {
                "item_code": "OLD", "posting_date": "2026-12-09", "posting_time": "10:00:00",
                "warehouse": "Stores", "serial_no": row["serial_no"], "batch_no": "", "company": "Co",
                "qty": -4.0, "voucher_type": "Stock Entry", "voucher_no": "line", "allow_zero_valuation": 1
            }});
            assert_eq!(args.len(), 2);
            assert_eq!(args[0], expected);
            let mut expected_batch = expected;
            expected_batch["args"]["batch_no"] = json!("B1");
            assert_eq!(args[1], expected_batch);
        });
    }


    #[test]
    fn stock_entry_barcode_uses_desk_scan_context_and_increments_a_matching_row() {
        const SCAN: &str = "POST /api/method/erpnext.stock.utils.scan_barcode";
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route == SCAN {
                    json!({"item_code": "OLD", "barcode": "BAR-1", "uom": "Box"})
                } else {
                    json!(5)
                };
                DeskReply::json(json!({"message": message}))
            });
            let fixture = fixture(&server);
            assert!(super::super::desk_writes::edit_transaction_header(
                &fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(), "scan_barcode", "Data", "BAR-1",
            ));
            events.until("barcode stock edit", || !fixture.app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["items"].as_array().unwrap().len(), 1);
            let row = &doc["items"][0];
            assert_eq!(row["barcode"], "BAR-1");
            assert_eq!(row["qty"].as_f64(), Some(4.0));
            assert_eq!(row["basic_amount"].as_f64(), Some(20.0));
            assert_eq!(row["use_serial_batch_fields"], 1);
            assert_eq!(doc["scan_barcode"], "");
            let requests = server.requests.lock().unwrap();
            let scan = requests.iter().find(|req| req.route == SCAN).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&scan.body).unwrap(), json!({
                "search_value": "BAR-1", "ctx": {"company": "Co"}
            }));
            let rate = requests.iter().find(|req| req.route == RATE).unwrap();
            let rate: Value = serde_json::from_str(&rate.body).unwrap();
            assert_eq!(rate["args"]["qty"].as_f64(), Some(-4.0));
            assert_eq!(rate["args"]["warehouse"], "Stores");
        });
    }

    #[test]
    fn stock_entry_manufacturing_sources_fetch_details_then_document_items() {
        run_ui(|events| {
            for (field, value, purpose, endpoint, request_args) in [
                ("work_order", "WO-1", "Manufacture", ".get_work_order_details", json!({"work_order":"WO-1","company":"Co"})),
                ("source_stock_entry", "STE-PAST", "Disassemble", ".get_disassembly_available_qty", json!({"stock_entry_name":"STE-PAST"})),
            ] {
                let server = DeskServer::new(move |request| {
                    if request.route.ends_with(endpoint) {
                        DeskReply::json(json!({"message":if field == "work_order" {
                            json!({"from_bom":1,"bom_no":"BOM-1","fg_completed_qty":3,"use_multi_level_bom":1,
                                "wip_warehouse":"WIP","fg_warehouse":"Finished"})
                        } else { json!(3) }}))
                    } else if request.route == ITEM {
                        let url = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                        let form: HashMap<_, _> = url.query_pairs().collect();
                        let mut doc: Value = serde_json::from_str(&form["docs"]).unwrap();
                        doc["items"] = json!([{"doctype":"Stock Entry Detail","item_code":"MAPPED","qty":3}]);
                        DeskReply::json(json!({"docs":[doc]}))
                    } else {
                        DeskReply::json(json!({"message":{}}))
                    }
                });
                let fixture = fixture(&server);
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_current_document_payload.as_mut().unwrap()["purpose"] = json!(purpose);
                }
                let app = &fixture.app;
                assert!(super::super::desk_writes::edit_transaction_header(app, &fixture.state.borrow(),
                    &fixture.desk.borrow(), field, "Link", value));
                events.until("manufacturing items", || !app.get_frappe_form_busy());
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc["items"][0]["item_code"], "MAPPED");
                assert_eq!(doc["fg_completed_qty"], 3);
                let requests = server.requests.lock().unwrap();
                let rpc = requests.iter().find(|req| req.route.ends_with(endpoint)).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&rpc.body).unwrap(), request_args);
                let rpc = requests.iter().find(|req| req.route == ITEM).unwrap();
                let url = reqwest::Url::parse(&format!("http://localhost/?{}", rpc.body)).unwrap();
                let form: HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(form["method"], "get_items");
                assert!(!form.contains_key("args"));
                let sent: Value = serde_json::from_str(&form["docs"]).unwrap();
                assert_eq!(sent["__unsaved"], 1);
                assert_eq!(sent[field], value);
                assert_eq!(sent["fg_completed_qty"], 3);
                if field == "work_order" {
                    assert_eq!(sent["bom_no"], "BOM-1");
                    assert_eq!(sent["from_warehouse"], "WIP");
                    assert_eq!(sent["to_warehouse"], "Finished");
                }
            }
        });
    }

    #[test]
    fn stock_entry_disassemble_from_work_order_opens_mapped_draft() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.ends_with(".get_disassembly_available_qty") {
                    json!(4)
                } else if request.route.ends_with(".make_stock_entry") {
                    json!({"doctype":"Stock Entry","name":"new-stock-entry-1","__islocal":1,"docstatus":0,
                        "purpose":"Disassemble","work_order":"WO-1","source_stock_entry":"STE-1","fg_completed_qty":2})
                } else {
                    json!({})
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["docstatus"] = json!(1);
                doc["purpose"] = json!("Manufacture");
                doc["work_order"] = json!("WO-1");
                crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
            }
            let app = &fixture.app;
            app.invoke_frappe_action_selected("Disassemble".into());
            events.until("disassemble prompt", || app.get_quick_entry_prompt_title() == "Disassemble");
            app.invoke_quick_entry_field_edited("qty".into(), "2".into());
            app.invoke_quick_entry_save_clicked();
            events.until("disassembly draft", || matches!(fixture.desk.borrow().router.current(), Route::NewForm { .. }));
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["source_stock_entry"], "STE-1");
            assert_eq!(doc["fg_completed_qty"], 2);
            let requests = server.requests.lock().unwrap();
            for (endpoint, expected) in [
                (".get_disassembly_available_qty", json!({"stock_entry_name":"STE-1"})),
                (".make_stock_entry", json!({"work_order_id":"WO-1","purpose":"Disassemble","qty":2.0,"source_stock_entry":"STE-1"})),
            ] {
                let request = requests.iter().find(|request| request.route.ends_with(endpoint)).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), expected);
            }
        });
    }

    #[test]
    fn stock_entry_csv_upload_applies_cells_without_item_selection_requests() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route == ITEM {
                    json!({"uom": "Nos", "stock_uom": "Nos", "qty": 2, "conversion_factor": 1, "transfer_qty": 2})
                } else {
                    json!({})
                };
                DeskReply::json(json!({"message": message}))
            });
            let fixture = fixture(&server);
            {
                let mut state = fixture.state.borrow_mut();
                let meta = state.frappe_metadata.get_mut("Stock Entry").unwrap();
                meta["docs"][0]["fields"][0]["allow_bulk_edit"] = json!(1);
                meta["docs"][1]["fields"].as_array_mut().unwrap().extend([
                    json!({"fieldname":"uom", "fieldtype":"Link", "options":"UOM"}),
                    json!({"fieldname":"conversion_factor", "fieldtype":"Float"}),
                ]);
            }
            let app = &fixture.app;
            assert!(app.invoke_frappe_grid_bulk_add("items".into(), true,
                "item_code,qty,uom,conversion_factor\nSKU,2,Box,12\n".into()));
            events.until("stock CSV applied", || fixture.state.borrow().desk_loads.form_enriched);
            let state = fixture.state.borrow();
            let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][1];
            assert_eq!(row["item_code"], "SKU");
            assert_eq!(row["qty"].as_f64(), Some(2.0));
            assert_eq!(row["uom"], "Box");
            assert_eq!(row["conversion_factor"].as_f64(), Some(12.0));
            assert!(state.frappe_form_dirty);
            assert!(!server.requests.lock().unwrap().iter()
                .any(|request| matches!(request.route.as_str(), ITEM | UOM | RATE)));
        });
    }

    #[test]
    fn stock_entry_outgoing_link_replaces_rows_from_the_stock_in_document_method() {
        run_ui(|events| {
            let items = json!([{"doctype":"Stock Entry Detail","item_code":"SKU","qty":3,
                "s_warehouse":"Transit","against_stock_entry":"STE-OUT","ste_detail":"out-line",
                "uom":"Box","stock_uom":"Nos","conversion_factor":2}]);
            let mapped = items.clone();
            let server = DeskServer::new(move |request| {
                if request.route == ITEM {
                    let form = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                    let fields: HashMap<_, _> = form.query_pairs().collect();
                    let mut doc: Value = serde_json::from_str(&fields["docs"]).unwrap();
                    assert_eq!(fields["method"], "set_items_for_stock_in");
                    assert!(!fields.contains_key("args"));
                    assert_eq!(doc["purpose"], "Material Transfer");
                    assert_eq!(doc["to_warehouse"], "Destination");
                    doc["items"] = if doc["outgoing_stock_entry"] == "STE-OUT" { mapped.clone() } else {
                        assert_eq!(doc["outgoing_stock_entry"], "");
                        json!([])
                    };
                    DeskReply::json(json!({"docs":[doc]}))
                } else {
                    DeskReply::json(json!({"message":{"name":"STE-OUT"}}))
                }
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            let read = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["purpose"] = json!("Material Transfer");
                doc["to_warehouse"] = json!("Destination");
            }
            super::super::desk_writes::choose_form_link(app, &fixture.state.borrow(), &fixture.desk.borrow(),
                "outgoing_stock_entry".into(), "Stock Entry".into(), "STE-OUT".into());
            events.until("receive from transit", || !app.get_frappe_form_busy());
            assert_eq!(read()["items"], items);
            assert_eq!(read()["outgoing_stock_entry"], "STE-OUT");
            super::super::desk_writes::choose_form_link(app, &fixture.state.borrow(), &fixture.desk.borrow(),
                "outgoing_stock_entry".into(), "Stock Entry".into(), "STE-OUT".into());
            events.until("reselect outbound link", || !app.get_frappe_form_busy());
            assert!(super::super::desk_writes::edit_transaction_header(app, &fixture.state.borrow(),
                &fixture.desk.borrow(), "outgoing_stock_entry", "Link", ""));
            events.until("clear outbound link", || !app.get_frappe_form_busy());
            assert_eq!(read()["items"], json!([]));
            assert_eq!(server.requests.lock().unwrap().iter().filter(|req| req.route == ITEM).count(), 2);
        });
    }

    #[test]
    fn stock_entry_putaway_rebuilds_split_rows_and_runs_web_qty_handler() {
        run_ui(|events| {
            const PUTAWAY: &str = "POST /api/method/erpnext.stock.doctype.putaway_rule.putaway_rule.apply_putaway_rule";
            let server = DeskServer::new(|request| {
                if request.route == PUTAWAY {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    let mut first = args["items"][0].clone();
                    first["qty"] = json!(1);
                    first["t_warehouse"] = json!("Bin A");
                    let mut second = first.clone();
                    second["qty"] = json!(2);
                    second["t_warehouse"] = json!("Bin B");
                    let warning = json!({"title":"Insufficient Capacity",
                        "message":"Could not be accomodated:<br><br><table><thead><td>Item</td><td>Unassigned Qty</td></thead><td><a href='/app/item/SKU'>SKU</a></td><td><b>4</b></td></tr></table>"});
                    let applied = json!({"message":"Applied putaway rules.","alert":1});
                    return DeskReply::json(json!({"message":[first,second],
                        "_server_messages":json!([warning.to_string(), applied.to_string()]).to_string()}));
                }
                DeskReply::json(json!({"message":4.5}))
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            crate::runtime::services::alerts::install(app);
            for purpose in ["Material Transfer", "Material Receipt"] {
                let original = {
                    let mut state = fixture.state.borrow_mut();
                    let doc = state.frappe_current_document_payload.as_mut().unwrap();
                    doc["purpose"] = json!(purpose);
                    doc["apply_putaway_rule"] = json!(0);
                    doc["items"] = json!([{"name":"old-row","doctype":"Stock Entry Detail","item_code":"SKU",
                        "idx":1,"qty":3,"conversion_factor":2,"s_warehouse":if purpose == "Material Transfer" {"Stores"} else {""},
                        "t_warehouse":"Old","basic_rate":4.5}]);
                    doc["items"].clone()
                };
                server.requests.lock().unwrap().clear();
                assert!(super::super::desk_writes::edit_transaction_header(app, &fixture.state.borrow(),
                    &fixture.desk.borrow(), "apply_putaway_rule", "Check", "1"));
                events.until("apply putaway rules", || !app.get_frappe_form_busy());
                assert!(app.get_frappe_message_open());
                assert_eq!(app.get_frappe_message_title(), "Insufficient Capacity");
                assert!(app.get_frappe_message_text().contains("SKU    4"));
                assert!(app.global::<crate::Theme>().get_desk_alerts().iter()
                    .any(|alert| alert.text == "Applied putaway rules." && alert.kind == "info"));
                let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
                assert_eq!(doc["apply_putaway_rule"], 1);
                let requests = server.requests.lock().unwrap();
                let putaway = requests.iter().find(|req| req.route == PUTAWAY).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&putaway.body).unwrap(), json!({
                    "doctype":"Stock Entry","company":"Co","purpose":purpose,"sync":true,"items":original,
                }));
                let rates: Vec<_> = requests.iter().filter(|req| req.route == RATE).collect();
                assert_eq!(rates.len(), if purpose == "Material Transfer" {2} else {0});
                for (i, (bin, qty, amount)) in [("Bin A", 2.0, 9.0), ("Bin B", 4.0, 18.0)].into_iter().enumerate() {
                    let row = &doc["items"][i];
                    assert_eq!(row["idx"], i + 1);
                    assert_ne!(row["name"], "old-row");
                    assert_eq!(row["t_warehouse"], bin);
                    assert_eq!(row["transfer_qty"], json!(qty));
                    assert_eq!(row["basic_amount"], json!(amount));
                    if let Some(rate) = rates.get(i) {
                        assert_eq!(serde_json::from_str::<Value>(&rate.body).unwrap(), json!({"args":{
                            "item_code":"SKU","posting_date":"2026-12-09","posting_time":"10:00:00",
                            "warehouse":"Stores","qty":-qty,"company":"Co","voucher_type":"Stock Entry",
                            "voucher_no":row["name"],"allow_zero_valuation":1,
                        }}));
                    }
                }
            }
        });
    }

    #[test]
    fn stock_entry_warehouse_addresses_refresh_and_clear_independently() {
        run_ui(|events| {
            const DISPLAY: &str = "POST /api/method/frappe.contacts.doctype.address.address.get_address_display";
            let server = DeskServer::new(|request| {
                let message = if request.route == DISPLAY { json!("Warehouse<br>Yangon") }
                    else { json!({"name":"Stores-Address"}) };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            for (field, display) in [("source_warehouse_address", "source_address_display"),
                ("target_warehouse_address", "target_address_display")]
            {
                super::super::desk_writes::choose_form_link(&fixture.app, &fixture.state.borrow(),
                    &fixture.desk.borrow(), field.into(), "Address".into(), "Stores-Address".into());
                events.until("warehouse address display", || !fixture.app.get_frappe_form_busy());
                assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()[display],
                    "Warehouse<br>Yangon");
                assert!(super::super::desk_writes::edit_transaction_header(&fixture.app, &fixture.state.borrow(),
                    &fixture.desk.borrow(), field, "Link", ""));
                events.until("clear warehouse address display", || !fixture.app.get_frappe_form_busy());
                assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()[display], "");
            }
            let requests = server.requests.lock().unwrap();
            let displays: Vec<Value> = requests.iter().filter(|request| request.route == DISPLAY)
                .map(|request| serde_json::from_str(&request.body).unwrap()).collect();
            assert_eq!(displays, vec![json!({"address_dict":"Stores-Address"}); 2]);
        });
    }

    #[test]
    fn stock_entry_putaway_displays_capacity_feedback_returned_by_save() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                if !request.route.ends_with("savedocs") { return DeskReply::json(json!({})); }
                let form = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                let args: HashMap<_, _> = form.query_pairs().into_owned().collect();
                let doc: Value = serde_json::from_str(&args["doc"]).unwrap();
                assert_eq!(doc["apply_putaway_rule"], 1);
                assert_eq!(args["action"], "Save");
                let warning = json!({"title":"Insufficient Capacity","message":"SKU<br>Unassigned Qty: 2"});
                DeskReply::json(json!({"docs":[doc],"_server_messages":json!([warning.to_string()]).to_string()}))
            });
            let fixture = fixture(&server);
            let app = &fixture.app;
            app.set_frappe_primary_action_text("Save".into());
            let mut state = fixture.state.borrow_mut();
            state.frappe_form_dirty = true;
            state.frappe_current_document_payload.as_mut().unwrap()["apply_putaway_rule"] = json!(1);
            crate::frappe_core::form::save_frappe_form(app, &mut state, &mut fixture.desk.borrow_mut());
            drop(state);
            events.until("capacity warning from save", || app.get_frappe_message_open());
            assert_eq!(app.get_frappe_message_title(), "Insufficient Capacity");
            assert_eq!(app.get_frappe_message_text(), "SKU\nUnassigned Qty: 2");
        });
    }

    #[test]
    fn stock_entry_header_cost_center_fills_only_blank_rows() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{"name":"Production"}})));
            let fixture = fixture(&server);
            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["items"] =
                json!([{"cost_center":"Existing"},{"cost_center":""},{}]);
            super::super::desk_writes::choose_form_link(&fixture.app, &fixture.state.borrow(),
                &fixture.desk.borrow(), "cost_center".into(), "Cost Center".into(), "Production".into());
            events.until("copy cost center", || !fixture.app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["cost_center"], "Production");
            assert_eq!(doc["items"], json!([{"cost_center":"Existing"},{"cost_center":"Production"},{"cost_center":"Production"}]));
            let requests = server.requests.lock().unwrap();
            let edits: Vec<_> = requests.iter().filter(|req| req.route.ends_with("validate_link_and_fetch")).collect();
            assert_eq!(edits.len(), 1);
            assert!(edits[0].body.contains("docname=Production"));
        });
    }

    #[test]
    fn stock_entry_account_fields_follow_company_perpetual_inventory() {
        run_ui(|_| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":null})));
            let fixture = fixture(&server);
            let app = &fixture.app;
            for (enabled, visible) in [(1, true), (0, false)] {
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_boot = Some(json!({
                        "user":{"can_write":["Stock Entry"]},
                        "docs":[{"doctype":":Company","name":"Co","enable_perpetual_inventory":enabled}]
                    }));
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                let columns = app.get_frappe_child_columns();
                assert_eq!(columns.iter().any(|column| column.label == "Difference Account"), visible);
                assert_eq!(columns.iter().any(|column| column.label == "Cost Center"), visible);
                app.invoke_frappe_grid_open("items".into(), 0);
                {
                    let desk = fixture.desk.borrow();
                    let fields = &desk.write.state.child_row_modal.fields;
                    assert_eq!(fields.iter().any(|field| field.key == "expense_account"), visible);
                    assert_eq!(fields.iter().any(|field| field.key == "cost_center"), visible);
                }
                app.invoke_child_modal_closed();
            }
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_boot = Some(json!({"user":{"can_write":["Stock Entry"]}}));
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            let columns = app.get_frappe_child_columns();
            assert!(columns.iter().any(|column| column.label == "Difference Account"));
            assert!(columns.iter().any(|column| column.label == "Cost Center"));
            app.invoke_frappe_grid_open("items".into(), 0);
            let desk = fixture.desk.borrow();
            let fields = &desk.write.state.child_row_modal.fields;
            assert!(fields.iter().any(|field| field.key == "expense_account"));
            assert!(fields.iter().any(|field| field.key == "cost_center"));
        });
    }

    #[test]
    fn stock_entry_item_account_edits_copy_only_blank_rows() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":null})));
            let fixture = fixture(&server);
            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["items"] = json!([
                {"doctype":"Stock Entry Detail","idx":1,"item_code":"A","expense_account":"","cost_center":""},
                {"doctype":"Stock Entry Detail","idx":2,"item_code":"B","expense_account":"","cost_center":""},
                {"doctype":"Stock Entry Detail","idx":3,"item_code":"C","expense_account":"Existing Account","cost_center":"Existing Center"}
            ]);
            let app = &fixture.app;
            app.invoke_frappe_grid_open("items".into(), 0);
            app.invoke_child_modal_field_committed("expense_account".into(), "Operations".into());
            events.until("copy expense account", || !app.get_frappe_form_busy());
            app.invoke_child_modal_field_committed("cost_center".into(), "Production".into());
            events.until("copy cost center", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let rows = &state.frappe_current_document_payload.as_ref().unwrap()["items"];
            assert_eq!(rows[0]["expense_account"], "Operations");
            assert_eq!(rows[1]["expense_account"], "Operations");
            assert_eq!(rows[2]["expense_account"], "Existing Account");
            assert_eq!(rows[0]["cost_center"], "Production");
            assert_eq!(rows[1]["cost_center"], "Production");
            assert_eq!(rows[2]["cost_center"], "Existing Center");
        });
    }

    #[test]
    fn stock_entry_subcontracting_inward_blocks_add_for_return_and_delivery() {
        run_ui(|_| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":null})));
            let fixture = fixture(&server);
            for purpose in ["Return Raw Material to Customer", "Subcontracting Return", "Subcontracting Delivery", "Receive from Customer"] {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["subcontracting_inward_order"] = json!("SIO-1");
                doc["purpose"] = json!(purpose);
                crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
                drop(state);
                let allowed = purpose == "Receive from Customer";
                assert_eq!(fixture.app.get_frappe_child_tables().row_data(0).unwrap().show_add_row, allowed);
                fixture.app.set_frappe_show_primary_action(true);
                fixture.app.invoke_frappe_grid_add("items".into());
                assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["items"]
                    .as_array().unwrap().len(), if allowed { 2 } else { 1 });
            }
            assert!(server.requests.lock().unwrap().iter()
                .all(|request| request.route != ITEM && !request.route.ends_with(".savedocs")));
        });
    }

    #[test]
    fn stock_entry_additional_costs_use_account_currency_and_desk_exchange_rate() {
        run_ui(|events| {
            const ACCOUNT: &str = "GET /api/method/frappe.client.get_value?doctype=Account&filters=";
            const EXCHANGE: &str = "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_exchange_rate";
            const SAVE: &str = "POST /api/method/frappe.desk.form.save.savedocs";
            let server = DeskServer::new(|request| {
                let message = match request.route.as_str() {
                    SAVE => {
                        let form = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                        let fields: HashMap<_, _> = form.query_pairs().collect();
                        let mut doc: Value = serde_json::from_str(&fields["doc"]).unwrap();
                        assert_eq!(fields["action"], "Save");
                        assert_eq!(doc["additional_costs"][0]["amount"], 12.34);
                        assert_eq!(doc["additional_costs"][0]["exchange_rate"], 1);
                        doc["total_additional_costs"] = json!(12.34);
                        doc["items"][0]["additional_cost"] = json!(12.34);
                        return DeskReply::json(json!({"docs":[doc]}));
                    }
                    EXCHANGE => json!(2.5),
                    route if route.starts_with(ACCOUNT) => {
                        json!({"account_currency":if route.contains("Foreign") { "EUR" } else { "USD" }})
                    }
                    _ => json!({}),
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = fixture(&server);
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_boot = Some(json!({"docs":[{"doctype":":Company","name":"Co","default_currency":"USD"}]}));
                let docs = state.frappe_metadata.get_mut("Stock Entry").unwrap()["docs"].as_array_mut().unwrap();
                docs[0]["fields"].as_array_mut().unwrap().push(json!({"fieldname":"additional_costs",
                    "fieldtype":"Table","options":"Landed Cost Taxes and Charges"}));
                docs.push(json!({"name":"Landed Cost Taxes and Charges","fields":[
                    {"fieldname":"expense_account","fieldtype":"Link","options":"Account","in_list_view":1},
                    {"fieldname":"account_currency","fieldtype":"Link","options":"Currency","read_only":1},
                    {"fieldname":"exchange_rate","fieldtype":"Float"},
                    {"fieldname":"amount","fieldtype":"Currency","in_list_view":1},
                    {"fieldname":"base_amount","fieldtype":"Currency","precision":"2","read_only":1}
                ]}));
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                let hidden = crate::frappe_core::form::frappe_form_js_hidden_fields(&json!({}), None, doc, None);
                assert!(hidden.contains("additional_costs"));
                doc["purpose"] = json!("Material Receipt");
                doc["items"][0]["s_warehouse"] = json!("");
                doc["items"][0]["t_warehouse"] = json!("Stores");
                doc["additional_costs"] = json!([{"doctype":"Landed Cost Taxes and Charges","name":"cost","exchange_rate":1}]);
            }
            let app = &fixture.app;
            let read = || fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["additional_costs"][0].clone();
            app.invoke_frappe_grid_edit("additional_costs".into(), 0, "expense_account".into(), "Foreign".into());
            events.until("foreign cost account", || !app.get_frappe_form_busy());
            assert_eq!(read()["account_currency"], "EUR");
            assert_eq!(read()["exchange_rate"], 2.5);
            app.set_frappe_show_primary_action(true);
            app.invoke_frappe_grid_open("additional_costs".into(), 0);
            assert!(app.get_child_modal_fields().iter().any(|field| field.key == "exchange_rate"));
            app.invoke_child_modal_field_committed("amount".into(), "12.34".into());
            events.until("base cost amount", || !app.get_frappe_form_busy());
            assert_eq!(read()["base_amount"], 30.85);
            app.invoke_child_modal_field_accepted("expense_account".into(), "Domestic".into());
            events.until("domestic cost account", || !app.get_frappe_form_busy());
            assert_eq!(read()["account_currency"], "USD");
            assert_eq!(read()["exchange_rate"], 1);
            assert!(!app.get_child_modal_fields().iter().any(|field| field.key == "exchange_rate"));
            crate::frappe_core::form::save_frappe_form(app, &mut fixture.state.borrow_mut(), &mut fixture.desk.borrow_mut());
            events.until("saved server-allocated costs", || app.get_frappe_banner_text() == "Saved"
                && fixture.state.borrow().frappe_current_document_payload.is_some());
            let saved = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            assert_eq!(saved["total_additional_costs"], 12.34);
            assert_eq!(saved["items"][0]["additional_cost"], 12.34);
            let requests = server.requests.lock().unwrap();
            let calls: Vec<_> = requests.iter().filter(|req| req.route == EXCHANGE || req.route.starts_with(ACCOUNT)).collect();
            assert_eq!(calls.iter().map(|req| req.route.clone()).collect::<Vec<_>>(), [
                format!("{ACCOUNT}Foreign&fieldname=account_currency"), EXCHANGE.to_owned(),
                format!("{ACCOUNT}Domestic&fieldname=account_currency"),
            ]);
            assert_eq!(serde_json::from_str::<Value>(&calls[1].body).unwrap(), json!({
                "posting_date":"2026-12-09","account":"Foreign","account_currency":"EUR","company":"Co",
            }));
        });
    }

    #[test]
    fn stock_entry_received_entries_open_a_list_excluding_cancelled_receipts() {
        run_ui(|events| {
            const LIST: &str = "POST /api/method/frappe.desk.reportview.get";
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{"keys":["name"],"values":[]}})));
            let fixture = fixture(&server);
            let app = &fixture.app;
            let label = super::super::page_head::RECEIVED_STOCK_ENTRIES;
            fixture.state.borrow_mut().desk_loads.form_extras = Some(Default::default());
            for percent in [0, 35] {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["docstatus"] = json!(1);
                doc["per_transferred"] = json!(percent);
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                assert_eq!(app.get_frappe_form_view_actions().iter().any(|action| action == label), percent > 0);
            }
            app.invoke_frappe_action_selected(label.into());
            assert_eq!(fixture.desk.borrow().router.current(), &Route::List { doctype: "Stock Entry".into() });
            events.until("received entries list", || server.requests.lock().unwrap().iter().any(|req| req.route == LIST));
            let requests = server.requests.lock().unwrap();
            let call = requests.iter().find(|req| req.route == LIST).unwrap();
            let body: Value = serde_json::from_str(&call.body).unwrap();
            assert_eq!(body["doctype"], "Stock Entry");
            assert_eq!(body["filters"], json!([
                ["Stock Entry", "outgoing_stock_entry", "=", "STE-1"],
                ["Stock Entry", "docstatus", "!=", 2],
            ]));
        });
    }

    fn fixture(server: &DeskServer) -> DeskFixture {
        let fixture = DeskFixture::signed_in(&server.url,
            Route::Form { doctype:"Stock Entry".into(), name:"STE-1".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.desk_loads.form_extras = Some(Default::default());
            state.frappe_boot = Some(json!({"user":{"can_write":["Stock Entry"]}}));
            state.frappe_doctypes = vec!["Stock Entry".into()];
            state.frappe_current_document = "STE-1".into();
            state.frappe_metadata.insert("Stock Entry".into(), json!({"docs":[
                {"name":"Stock Entry","fields":[
                    {"fieldname":"items","fieldtype":"Table","options":"Stock Entry Detail"},
                    {"fieldname":"total_additional_costs","fieldtype":"Currency"}
                ]},
                {"name":"Stock Entry Detail","fields":[
                    {"fieldname":"item_code","fieldtype":"Link","options":"Item","in_list_view":1},
                    {"fieldname":"qty","fieldtype":"Float","in_list_view":1},
                    {"fieldname":"uom","fieldtype":"Link","options":"UOM"},
                    {"fieldname":"stock_uom","fieldtype":"Link","options":"UOM","read_only":1},
                    {"fieldname":"conversion_factor","fieldtype":"Float","depends_on":"eval:doc.uom != doc.stock_uom"},
                    {"fieldname":"transfer_qty","fieldtype":"Float","depends_on":"eval:doc.uom != doc.stock_uom","read_only":1},
                    {"fieldname":"expense_account","label":"Difference Account","fieldtype":"Link","options":"Account",
                        "depends_on":"eval:cint(erpnext.is_perpetual_inventory_enabled(parent.company))"},
                    {"fieldname":"cost_center","label":"Cost Center","fieldtype":"Link","options":"Cost Center",
                        "depends_on":"eval:cint(erpnext.is_perpetual_inventory_enabled(parent.company))"},
                    {"fieldname":"secondary_item_type","fieldtype":"Select","options":"\nCo-Product\nBy-Product\nScrap\nAdditional Finished Good",
                        "depends_on":"eval:parent.purpose == \"Manufacture\" && doc.t_warehouse && !doc.is_finished_item",
                        "read_only_depends_on":"eval:doc.bom_secondary_item"},
                    {"fieldname":"valuation_type","fieldtype":"Select","options":"\nValuation Rate\n% of Component Cost\nManual",
                        "depends_on":"secondary_item_type",
                        "read_only_depends_on":"eval:!doc.secondary_item_type || doc.bom_secondary_item"},
                    {"fieldname":"set_basic_rate_manually","fieldtype":"Check","default":"0",
                        "depends_on":"eval:parent.purpose===\"Repack\" && doc.t_warehouse"},
                    {"fieldname":"basic_rate","fieldtype":"Currency","in_list_view":1},
                    {"fieldname":"basic_amount","fieldtype":"Currency","read_only":1},
                    {"fieldname":"serial_no","fieldtype":"Small Text"},
                    {"fieldname":"batch_no","fieldtype":"Link","options":"Batch"},
                    {"fieldname":"quality_inspection","fieldtype":"Link","options":"Quality Inspection"}
                ]}
            ]}));
            state.frappe_current_document_payload = Some(json!({
                "doctype":"Stock Entry", "name":"STE-1", "docstatus":0, "company":"Co",
                "purpose":"Material Issue", "posting_date":"2026-12-09", "posting_time":"10:00:00",
                "items":[{"name":"line", "doctype":"Stock Entry Detail", "idx":1, "item_code":"OLD",
                    "qty":3, "transfer_qty":3, "conversion_factor":1, "s_warehouse":"Stores",
                    "uom":"Box", "cost_center":"Main", "image":"/old.png", "serial_no":"",
                    "batch_no":"", "bom_no":"", "expense_account":""}],
                "additional_costs":[{"base_amount":2}],
            }));
        }
        fixture.app.set_frappe_show_primary_action(true);
        fixture
    }
}
