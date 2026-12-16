use super::{friendly_message, show_alert, AppWindow, ErpClient};
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_core::transaction_totals::{rounded_field, TransactionPrecision};
use khitmee_erp::{views::retry_when_busy, write_path::local_doc_name};
use serde_json::{json, Value};

pub(super) fn handles(doc: &Value, field: &str) -> bool {
    doc["doctype"] == "Stock Entry"
        && matches!(field, "stock_entry_type" | "from_warehouse" | "to_warehouse" | "add_to_transit"
            | "outgoing_stock_entry" | "apply_putaway_rule" | "cost_center" | "purchase_order" | "subcontracting_order"
            | "source_warehouse_address" | "target_warehouse_address")
}

pub(crate) fn restrict_row_add(doc: &Value, table: &str) -> bool {
    doc["doctype"] == "Stock Entry" && table == "items" && truthy(&doc["subcontracting_inward_order"])
        && matches!(doc["purpose"].as_str(), Some("Return Raw Material to Customer"
            | "Subcontracting Return" | "Subcontracting Delivery"))
}

pub(super) fn inherit_row_defaults(doc: &mut Value, index: usize) {
    for (header, child) in [("from_warehouse", "s_warehouse"), ("to_warehouse", "t_warehouse")] {
        if truthy(&doc[header]) {
            doc["items"][index][child] = doc[header].clone();
        }
    }
    if index > 0 && !(truthy(&doc["items"][index]["expense_account"])
        && truthy(&doc["items"][index]["cost_center"]))
    {
        for field in ["expense_account", "cost_center"] {
            if let Some(value) = doc["items"][0].get(field) {
                doc["items"][index][field] = value.clone();
            }
        }
    }
    if doc["purpose"] == "Receive from Customer" {
        let target = doc["items"].as_array().into_iter().flatten()
            .find(|row| truthy(&row["scio_detail"]))
            .and_then(|row| row["t_warehouse"].as_str().filter(|warehouse| !warehouse.is_empty()).map(str::to_owned));
        if let Some(target) = target {
            doc["items"][index]["t_warehouse"] = json!(target);
        }
    }
    if truthy(&doc["items"][index]["is_finished_item"]) {
        let process_loss = number(&doc["process_loss_qty"]);
        let completed: f64 = doc["items"].as_array().into_iter().flatten()
            .filter(|row| truthy(&row["is_finished_item"]))
            .map(|row| number(&row["transfer_qty"]) + process_loss)
            .sum();
        doc["fg_completed_qty"] = json!(completed);
    }
}

pub(super) fn apply_header(
    client: &ErpClient,
    doc: &mut Value,
    field: &str,
    previous_purpose: &Value,
    precision: &TransactionPrecision<'_>,
) -> Result<(), String> {
    match field {
        "purchase_order" | "subcontracting_order" => {
            let other = if field == "purchase_order" { "subcontracting_order" } else { "purchase_order" };
            let Some(source) = doc[field].as_str().filter(|source| !source.is_empty()).map(str::to_owned) else {
                return Ok(());
            };
            doc[other] = "".into();
            if doc["items"].as_array().and_then(|items| items.first())
                .is_some_and(|row| !truthy(&row["item_code"]))
            {
                doc["items"].as_array_mut().unwrap().remove(0);
            }
            let mut mapped = retry_when_busy(|| client.post_method("frappe.model.mapper.map_docs", &json!({
                "method":"erpnext.stock.doctype.stock_entry.stock_entry.get_items_from_subcontract_order",
                "source_names":json!([source.as_str()]).to_string(),
                "target_doc":doc.to_string(),
            }))).map_err(|error| friendly_message(error.as_ref()))?;
            if mapped["doctype"] == doc["doctype"] {
                for key in ["name", "__islocal", "__onload"] {
                    if mapped.get(key).is_none() {
                        if let Some(value) = doc.get(key) { mapped[key] = value.clone(); }
                    }
                }
                *doc = mapped;
                doc["__unsaved"] = json!(1);
            }
            return Ok(());
        }
        "outgoing_stock_entry" => {
            doc["__unsaved"] = json!(1);
            let response = client.call_document_method(doc, "set_items_for_stock_in", &Value::Null)
                .map_err(|error| friendly_message(error.as_ref()))?;
            let updated = response["docs"].as_array().into_iter().flatten()
                .find(|updated| updated["doctype"] == doc["doctype"] && updated["name"] == doc["name"])
                .ok_or("Set Items for Stock In did not return the draft.")?;
            doc["items"] = updated.get("items").cloned().unwrap_or_else(|| json!([]));
            return Ok(());
        }
        "source_warehouse_address" | "target_warehouse_address" => {
            let display = if field == "source_warehouse_address" { "source_address_display" } else { "target_address_display" };
            return super::transaction_triggers::refresh_address_display(client, doc, field, display);
        }
        "cost_center" => {
            let center = doc[field].clone();
            if truthy(&center) {
                for row in doc["items"].as_array_mut().into_iter().flatten() {
                    if !truthy(&row[field]) {
                        row[field] = center.clone();
                    }
                }
            }
            return Ok(());
        }
        _ => {}
    }
    if field == "stock_entry_type" && &doc["purpose"] != previous_purpose {
        let enabled = retry_when_busy(|| client.post_method(
            "erpnext.manufacturing.doctype.manufacturing_settings.manufacturing_settings.is_material_consumption_enabled",
            &json!({}),
        )).map_err(|err| friendly_message(err.as_ref()))?;
        if doc["purpose"] == "Material Consumption for Manufacture" && !truthy(&enabled) {
            doc["purpose"] = "Manufacture".into();
        }
        let purpose = doc["purpose"].as_str().unwrap_or_default();
        let fields: &[&str] = match purpose {
            "Send to Subcontractor" => &["customer", "customer_name", "customer_address", "delivery_note_no", "sales_invoice_no"],
            "Material Transfer" if truthy(&doc["is_return"]) =>
                &["customer", "customer_name", "customer_address", "delivery_note_no", "sales_invoice_no"],
            "Receive from Customer" => &["supplier", "supplier_name", "supplier_address", "purchase_receipt_no"],
            _ => &["customer", "customer_name", "customer_address", "delivery_note_no", "sales_invoice_no",
                "supplier", "supplier_name", "supplier_address", "purchase_receipt_no", "address_display"],
        };
        for field in fields {
            doc[*field] = Value::Null;
        }
        if doc["purpose"] == "Material Receipt" {
            doc["from_bom"] = json!(0);
        }
    }

    if doc["purpose"] == "Material Transfer" && truthy(&doc["add_to_transit"]) {
        if matches!(field, "stock_entry_type" | "add_to_transit") {
            doc["to_warehouse"] = "".into();
            spread_warehouse(client, doc, "t_warehouse", "", precision)?;
        }
        if matches!(field, "stock_entry_type" | "add_to_transit" | "from_warehouse")
            && !truthy(&doc["to_warehouse"]) && truthy(&doc["from_warehouse"])
        {
            const TRANSIT: &str = "default_in_transit_warehouse";
            for (doctype, key) in [("Warehouse", "from_warehouse"), ("Company", "company")] {
                let Some(name) = doc[key].as_str().filter(|name| !name.is_empty()) else { continue };
                let value = retry_when_busy(|| client.get_method("frappe.client.get_value", &[
                    ("doctype", doctype), ("filters", name), ("fieldname", TRANSIT),
                ])).map_err(|err| friendly_message(err.as_ref()))?;
                if let Some(warehouse) = value[TRANSIT].as_str().filter(|warehouse| !warehouse.is_empty()) {
                    doc["to_warehouse"] = warehouse.into();
                    spread_warehouse(client, doc, "t_warehouse", warehouse, precision)?;
                    break;
                }
            }
        }
    }

    let child = match field {
        "from_warehouse" => "s_warehouse",
        "to_warehouse" => "t_warehouse",
        _ => return Ok(()),
    };
    if let Some(warehouse) = doc[field].as_str().filter(|warehouse| !warehouse.is_empty()).map(str::to_owned) {
        spread_warehouse(client, doc, child, &warehouse, precision)?;
    }
    Ok(())
}

pub(super) fn apply_putaway_rule(
    client: &ErpClient, doc: &mut Value, precision: &TransactionPrecision<'_>,
) -> Result<Value, String> {
    if !truthy(&doc["apply_putaway_rule"]) {
        return Ok(Value::Null);
    }
    if !truthy(&doc["company"]) {
        return Err("Please select a Company first.".into());
    }
    if doc["items"].as_array().is_none_or(Vec::is_empty) {
        return Ok(Value::Null);
    }
    let result = client.post_method_body(
        "erpnext.stock.doctype.putaway_rule.putaway_rule.apply_putaway_rule",
        &json!({"doctype":"Stock Entry", "items":doc["items"], "company":doc["company"],
            "sync":true, "purpose":doc["purpose"]}),
    ).map_err(|error| friendly_message(error.as_ref()))?;
    let Some(rows) = result["message"].as_array() else { return Ok(result) };
    doc["items"] = json!([]);
    for mut row in rows.iter().filter_map(Value::as_object).cloned() {
        row.remove("name");
        let index = crate::frappe_write::child_table::add_child_row(doc, "items", "Stock Entry Detail", None);
        let child = doc["items"][index].as_object_mut().unwrap();
        child.append(&mut row);
        child.insert("idx".into(), json!(index + 1));
        super::stock_entry::edit_row(client, doc, index, "qty", precision)?;
    }
    Ok(result)
}

pub(crate) fn show_putaway_feedback(app: &AppWindow, result: &Value) {
    let Some(messages) = result["_server_messages"].as_str()
        .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok()) else { return };
    for message in messages {
        let message = message.as_str().and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or(message);
        let Some(html) = message["message"].as_str() else { continue };
        let text = html.lines().map(str::trim).collect::<String>()
            .replace("<br>", "\n").replace("</td>", "    ")
            .replace("</thead>", "\n").replace("</tr>", "\n");
        let text = crate::frappe_report::format::strip_html_tags(&text);
        if truthy(&message["alert"]) {
            show_alert(text, message["indicator"].as_str().unwrap_or("blue"));
        } else {
            app.set_frappe_message_title(message["title"].as_str().unwrap_or("Message").into());
            app.set_frappe_message_text(text.into());
            app.set_frappe_message_open(true);
        }
    }
}

fn spread_warehouse(
    client: &ErpClient,
    doc: &mut Value,
    field: &str,
    warehouse: &str,
    precision: &TransactionPrecision<'_>,
) -> Result<(), String> {
    let count = doc["items"].as_array().map_or(0, Vec::len);
    for index in 0..count {
        let row = &doc["items"][index];
        if row[field] == warehouse || warehouse.is_empty() && !truthy(&row[field]) {
            continue;
        }
        doc["items"][index][field] = warehouse.into();
        if field == "s_warehouse" && !warehouse.is_empty() {
            doc["items"][index]["allow_zero_valuation_rate"] = json!(0);
        }
        revalue_warehouse(client, doc, index, precision)?;
    }
    Ok(())
}

pub(super) fn revalue_warehouse(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    precision: &TransactionPrecision<'_>,
) -> Result<(), String> {
    let row = &doc["items"][index];
    if truthy(&row["bom_no"]) {
        return Ok(());
    }
    let source = row["s_warehouse"].as_str().unwrap_or_default();
    let warehouse = if source.is_empty() { row["t_warehouse"].as_str().unwrap_or_default() } else { source };
    let qty = number(&row["transfer_qty"]);
    let name = row["name"].as_str().map(str::to_owned).unwrap_or_else(|| local_doc_name("Stock Entry Detail", index + 1));
    let mut args = json!({
        "warehouse":warehouse, "qty":if source.is_empty() { qty } else { -qty },
        "posting_date":doc["posting_date"], "posting_time":doc["posting_time"], "company":doc["company"],
        "voucher_type":"Stock Entry", "voucher_no":name, "allow_zero_valuation":1,
    });
    for field in ["item_code", "transfer_qty", "serial_and_batch_bundle"] {
        if let Some(value) = row.get(field) {
            args[field] = value.clone();
        }
    }
    let result = retry_when_busy(|| client.post_method(
        "erpnext.stock.doctype.stock_entry.stock_entry.get_warehouse_details", &json!({"args":args}),
    )).map_err(|err| friendly_message(err.as_ref()))?;
    let receipt = doc["purpose"] == "Material Receipt";
    let row = &mut doc["items"][index];
    row["actual_qty"] = json!(number(&result["actual_qty"]));
    if !receipt {
        row["basic_rate"] = json!(number(&result["basic_rate"]));
    }
    row["basic_amount"] = json!(rounded_field(qty * number(&row["basic_rate"]), "basic_amount", row, precision));
    let total = doc["additional_costs"].as_array().into_iter().flatten()
        .map(|row| number(&row["base_amount"])).sum();
    doc["total_additional_costs"] = json!(rounded_field(total, "total_additional_costs", doc, precision));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer}, desk_writes};
    use crate::frappe_core::Route;
    use serde_json::{json, Value};
    use slint::Model;

    #[test]
    fn stock_entry_type_defaults_transit_then_header_warehouse_revalues_each_line() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = match request.route.as_str() {
                    "POST /api/method/frappe.client.validate_link_and_fetch" if request.body.contains("Stock+Entry+Type") =>
                        json!({"name":"Move via transit","purpose":"Material Transfer","add_to_transit":1}),
                    "POST /api/method/frappe.client.validate_link_and_fetch" => json!({"name":"New Source"}),
                    route if route.starts_with("GET /api/method/frappe.client.get_value") && route.contains("doctype=Warehouse") =>
                        json!({"default_in_transit_warehouse":null}),
                    route if route.starts_with("GET /api/method/frappe.client.get_value") =>
                        json!({"default_in_transit_warehouse":"Transit"}),
                    route if route.ends_with(".get_warehouse_details") => json!({"actual_qty":30,"basic_rate":4}),
                    _ => json!(0),
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype:"Stock Entry".into(), name:"STE-1".into(),
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Stock Entry".into()];
                state.frappe_current_document = "STE-1".into();
                state.frappe_metadata.insert("Stock Entry".into(), json!({"docs":[
                    {"name":"Stock Entry","fields":[
                        {"fieldname":"stock_entry_type","fieldtype":"Link","options":"Stock Entry Type"},
                        {"fieldname":"purpose","fieldtype":"Select","fetch_from":"stock_entry_type.purpose"},
                        {"fieldname":"add_to_transit","fieldtype":"Check","fetch_from":"stock_entry_type.add_to_transit"},
                        {"fieldname":"from_warehouse","fieldtype":"Link","options":"Warehouse"},
                        {"fieldname":"items","fieldtype":"Table","options":"Stock Entry Detail"}
                    ]},
                    {"name":"Stock Entry Detail","fields":[{"fieldname":"item_code","fieldtype":"Link","options":"Item"}]}
                ]}));
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Stock Entry","name":"STE-1","docstatus":0,"company":"Co",
                    "posting_date":"2026-12-09","posting_time":"10:00:00",
                    "purpose":"Material Receipt","from_warehouse":"Stores","to_warehouse":"Old Destination",
                    "items":[{"doctype":"Stock Entry Detail","name":"line","item_code":"SKU",
                        "s_warehouse":"Stores","t_warehouse":"Old Destination","transfer_qty":3,
                        "allow_zero_valuation_rate":1,"serial_and_batch_bundle":""}],
                }));
            }
            let app = &fixture.app;
            desk_writes::choose_form_link(app, &fixture.state.borrow(), &fixture.desk.borrow(),
                "stock_entry_type".into(), "Stock Entry Type".into(), "Move via transit".into());
            events.until("stock transit defaults", || !app.get_frappe_form_busy());
            let read = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            let transit = read();
            assert_eq!(transit["purpose"], "Material Transfer");
            assert_eq!(transit["add_to_transit"], 1);
            assert_eq!(transit["to_warehouse"], "Transit");
            assert_eq!(transit["items"][0]["t_warehouse"], "Transit");

            desk_writes::choose_form_link(app, &fixture.state.borrow(), &fixture.desk.borrow(),
                "from_warehouse".into(), "Warehouse".into(), "New Source".into());
            events.until("stock source details", || !app.get_frappe_form_busy());
            let source = read();
            assert_eq!(source["items"][0]["s_warehouse"], "New Source");
            assert_eq!(source["items"][0]["allow_zero_valuation_rate"], 0);
            assert_eq!(source["items"][0]["actual_qty"].as_f64(), Some(30.0));
            assert_eq!(source["items"][0]["basic_amount"].as_f64(), Some(12.0));
            app.set_frappe_show_primary_action(true);
            app.invoke_frappe_grid_add("items".into());
            let added = read();
            assert_eq!(added["items"][1]["s_warehouse"], "New Source");
            assert_eq!(added["items"][1]["t_warehouse"], "Transit");
            let requests = server.requests.lock().unwrap();
            let validated: Vec<_> = requests.iter().filter(|req|
                req.route.ends_with("validate_link_and_fetch") && req.body.contains("Stock+Entry+Type"))
                .collect();
            assert_eq!(validated.len(), 1);
            let url = reqwest::Url::parse(&format!("http://localhost/?{}",validated[0].body)).unwrap();
            assert!(url.query_pairs().any(|(field,value)| field == "fields_to_fetch"
                && value == r#"["purpose","add_to_transit"]"#));
            let lookups: Vec<_> = requests.iter()
                .filter(|req| req.route.starts_with("GET /api/method/frappe.client.get_value"))
                .map(|req| req.route.as_str()).collect();
            assert_eq!(lookups, [
                "GET /api/method/frappe.client.get_value?doctype=Warehouse&filters=Stores&fieldname=default_in_transit_warehouse",
                "GET /api/method/frappe.client.get_value?doctype=Company&filters=Co&fieldname=default_in_transit_warehouse",
            ]);
            let valuations: Vec<Value> = requests.iter().filter(|req| req.route.ends_with(".get_warehouse_details"))
                .map(|req| serde_json::from_str(&req.body).unwrap()).collect();
            assert_eq!(valuations.len(), 3);
            assert_eq!(valuations[2], json!({"args":{
                "item_code":"SKU","warehouse":"New Source","transfer_qty":3,"serial_and_batch_bundle":"",
                "qty":-3.0,"posting_date":"2026-12-09","posting_time":"10:00:00","company":"Co",
                "voucher_type":"Stock Entry","voucher_no":"line","allow_zero_valuation":1,
            }}));
        });
    }

    #[test]
    fn subcontracting_order_links_map_items_into_stock_entry() {
        const MAP: &str = "POST /api/method/frappe.model.mapper.map_docs";
        run_ui(|events| {
            for (field, target, source, other) in [
                ("purchase_order", "Purchase Order", "PO-1", "subcontracting_order"),
                ("subcontracting_order", "Subcontracting Order", "SCO-1", "purchase_order"),
            ] {
                let server = DeskServer::new(move |request| {
                    let message = match request.route.as_str() {
                        "POST /api/method/frappe.client.validate_link_and_fetch" => json!({"name":source}),
                        MAP => {
                            let args: Value = serde_json::from_str(&request.body).unwrap();
                            let mut mapped: Value = serde_json::from_str(args["target_doc"].as_str().unwrap()).unwrap();
                            mapped.as_object_mut().unwrap().remove("name");
                            mapped["supplier"] = json!("Vendor");
                            mapped["items"] = json!([{"item_code":"RM","qty":2,"s_warehouse":"Stores","t_warehouse":"Supplier"}]);
                            mapped
                        }
                        _ => json!({}),
                    };
                    DeskReply::json(json!({"message":message}))
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype:"Stock Entry".into(), name:"STE-1".into(),
                });
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Stock Entry".into()];
                    state.frappe_current_document = "STE-1".into();
                    state.frappe_metadata.insert("Stock Entry".into(), json!({"docs":[
                        {"name":"Stock Entry","fields":[
                            {"fieldname":"subcontracting_section","fieldtype":"Section Break"},
                            {"fieldname":"purchase_order","fieldtype":"Link","options":"Purchase Order","depends_on":"eval:erpnext.stock.is_subcontracting_or_return_transfer(doc)"},
                            {"fieldname":"subcontracting_order","fieldtype":"Link","options":"Subcontracting Order","depends_on":"eval:erpnext.stock.is_subcontracting_or_return_transfer(doc)"},
                        ]},
                    ]}));
                    let mut doc = json!({
                        "doctype":"Stock Entry","name":"STE-1","__islocal":1,"docstatus":0,"company":"Co",
                        "purpose":"Send to Subcontractor","items":[{"qty":1}],
                    });
                    doc[field] = Value::Null;
                    doc[other] = json!("OTHER");
                    state.frappe_current_document_payload = Some(doc);
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
                    assert!(fixture.app.get_frappe_form_fields().iter().any(|form_field| form_field.key == field));
                }
                desk_writes::choose_form_link(&fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(),
                    field.into(), target.into(), source.into());
                events.until("subcontracting items mapped", || !fixture.app.get_frappe_form_busy());
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc["name"], "STE-1");
                assert_eq!(doc["__islocal"], 1);
                assert_eq!(doc[field], source);
                assert_eq!(doc[other], "");
                assert_eq!(doc["supplier"], "Vendor");
                assert_eq!(doc["items"][0]["item_code"], "RM");
                assert!(state.frappe_form_dirty);
                let requests = server.requests.lock().unwrap();
                let request = requests.iter().find(|request| request.route == MAP).unwrap();
                let body: Value = serde_json::from_str(&request.body).unwrap();
                assert_eq!(body["method"], "erpnext.stock.doctype.stock_entry.stock_entry.get_items_from_subcontract_order");
                assert_eq!(body["source_names"], json!([source]).to_string());
                let target_doc: Value = serde_json::from_str(body["target_doc"].as_str().unwrap()).unwrap();
                assert_eq!(target_doc[field], source);
                assert_eq!(target_doc[other], "");
                assert!(target_doc["items"].as_array().unwrap().is_empty());
            }
        });
    }

}
