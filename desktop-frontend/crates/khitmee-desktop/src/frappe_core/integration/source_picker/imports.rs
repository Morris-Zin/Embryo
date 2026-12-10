use super::*;
use crate::frappe_core::{form::frappe_truthy, transaction_totals::TransactionSettings,
    transaction_triggers::{apply_item_trigger, select_item}};
use crate::frappe_write::child_table::add_child_row;

#[derive(Clone, Copy)]
pub(super) enum ItemImport { Bom { stock_entry: bool }, Timesheets, ProductBundle }

impl ItemImport {
    pub(super) fn for_source(source: &str, doc: &Value) -> Option<Self> {
        match source {
            "Bill of Materials" => Some(Self::Bom { stock_entry: doc["doctype"] == "Stock Entry" }),
            "Timesheet" => Some(Self::Timesheets),
            "Product Bundle" if doc["doctype"] == "Material Request" => Some(Self::ProductBundle),
            _ => None,
        }
    }

    pub(super) fn fields(self, doc: &Value) -> Vec<FrappeDialogField> {
        let field = |key: &str, label: &str, kind: &str, options: &str, value: &str, required| FrappeDialogField {
            key: key.into(), label: label.into(), fieldtype: kind.into(), options: options.into(),
            value: value.into(), required, checked: kind == "Check" && value == "1",
            description: if kind == "Date" { "YYYY-MM-DD".into() } else { Default::default() },
            ..Default::default()
        };
        match self {
            Self::Bom { stock_entry } => {
                let mut fields = vec![field("bom", "BOM", "Link", "BOM", "", true)];
                if stock_entry {
                    if doc["purpose"] != "Material Receipt" {
                        fields.push(field("source_warehouse", "Source Warehouse", "Link", "Warehouse", "", false));
                    }
                    if doc["purpose"] != "Material Issue" {
                        fields.push(field("target_warehouse", "Target Warehouse", "Link", "Warehouse", "", false));
                    }
                } else {
                    fields.push(field("warehouse", "For Warehouse", "Link", "Warehouse", "", true));
                }
                fields.extend([
                    field("qty", "Quantity", "Float", "", "1", true),
                    field("fetch_exploded", "Fetch exploded BOM (including sub-assemblies)", "Check", "", "1", false),
                ]);
                fields
            }
            Self::Timesheets => vec![
                field("from_time", "From", "Date", "", "", true),
                field("to_time", "To", "Date", "", "", true),
                field("item_code", "Item Code", "Link", "Item", "", false),
                field("project", "Project", "Link", "Project", doc["project"].as_str().unwrap_or_default(), false),
            ],
            Self::ProductBundle => vec![
                field("product_bundle", "Product Bundle", "Link", "Product Bundle", "", true),
                field("quantity", "Quantity", "Currency", "", "1", true),
            ],
        }
    }

    pub(super) fn link_options(self, key: &str, doc: &Value) -> Value {
        match (self, key) {
            (Self::Bom { .. }, "bom") => json!({"filters": {"docstatus": 1, "is_active": 1}}),
            (Self::Bom { stock_entry: false }, "warehouse") => json!({"filters": {"company": doc["company"]}}),
            (Self::Timesheets, "item_code") => json!({"query": "erpnext.controllers.queries.item_query",
                "filters": {"is_sales_item": 1, "customer": doc["customer"], "has_variants": 0}}),
            (Self::ProductBundle, "product_bundle") => json!({"filters": {"disabled": 0}}),
            _ => json!({}),
        }
    }

    fn request(self, fields: &[FrappeDialogField], doc: &Value) -> Result<(&'static str, Value), &'static str> {
        let value = |key: &str| fields.iter().find(|field| field.key == key).map(|field| field.value.trim()).unwrap_or_default();
        let quantity = |key: &str| value(key).parse::<f64>().ok().filter(|qty| qty.is_finite() && *qty > 0.0)
            .ok_or("Enter a quantity greater than zero.");
        match self {
            Self::Bom { stock_entry } => {
                if doc["company"].as_str().is_none_or(str::is_empty) { return Err("Company field is required"); }
                let qty = value("qty").parse::<f64>().ok()
                    .filter(|qty| qty.is_finite() && (stock_entry || *qty > 0.0))
                    .ok_or(if stock_entry { "Enter a valid quantity." } else { "Enter a quantity greater than zero." })?;
                let mut args = json!({
                    "bom": value("bom"), "company": doc["company"],
                    "qty": qty, "fetch_exploded": u8::from(value("fetch_exploded") == "1"),
                });
                let warehouse_fields = if stock_entry { &["source_warehouse", "target_warehouse"][..] }
                    else { &["warehouse"][..] };
                for &key in warehouse_fields {
                    if !value(key).is_empty() { args[key] = json!(value(key)); }
                }
                Ok(("erpnext.manufacturing.doctype.bom.bom.get_bom_items", args))
            }
            Self::Timesheets => {
                let mut args = json!({});
                for key in ["from_time", "to_time"] {
                    let date = chrono::NaiveDate::parse_from_str(value(key), "%Y-%m-%d")
                        .map_err(|_| "Enter dates in YYYY-MM-DD format.")?;
                    args[key] = json!(date.format("%Y-%m-%d").to_string());
                }
                for key in ["project", "item_code"] {
                    if !value(key).is_empty() { args[key] = json!(value(key)); }
                }
                Ok(("erpnext.projects.doctype.timesheet.timesheet.get_projectwise_timesheet_data", args))
            }
            Self::ProductBundle => Ok((page_head::PRODUCT_BUNDLE_ITEMS,
                page_head::product_bundle_row(doc, "Material Request", value("product_bundle"), quantity("quantity")?))),
        }
    }

    pub(super) fn submit(self, app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) {
        let (Some(picker), Some(doc), Some(client)) = (&desk.source_picker,
            &state.frappe_current_document_payload, state.erp_client.clone()) else { return };
        let (method, args) = match self.request(&picker.fields, doc) {
            Ok(request) => request,
            Err(error) => return show_alert(error, "orange"),
        };
        let (table, child_type) = match self {
            Self::Bom { stock_entry: true } => ("items", "Stock Entry Detail"),
            Self::Bom { stock_entry: false } | Self::ProductBundle => ("items", "Material Request Item"),
            Self::Timesheets => ("timesheets", "Sales Invoice Timesheet"),
        };
        let child = desk_writes::grid_fields(state, table).map(|(_, child)| child);
        let invoice_item = desk_writes::grid_fields(state, "items").map(|(_, child)| child);
        let original = doc.clone();
        let mut draft = doc.clone();
        let defaults = state.sysdefaults.clone();
        let boot = state.frappe_boot.clone();
        let meta = state.frappe_metadata.get(active_frappe_doctype(state)).cloned();
        if spawn_form_operation(app, desk, move || -> Result<Value, String> {
            let rows = match self {
                Self::ProductBundle => client.get_method(method, &[("row", &args.to_string())]),
                _ => client.post_method(method, &args),
            }.map_err(|error| friendly_message(error.as_ref()))?;
            match self {
                Self::Bom { stock_entry } => {
                    let rows = rows.as_array().ok_or("BOM does not contain any stock item")?;
                    if stock_entry {
                        if let Some(items) = draft[table].as_array_mut().filter(|items| {
                            items.first().is_some_and(|row| !frappe_truthy(row.get("item_code")))
                        }) {
                            items.remove(0);
                        }
                    } else if let Some(child) = &child {
                        desk_writes::remove_untouched_starter_row(&mut draft, table, child);
                    }
                    let settings = TransactionSettings { defaults: &defaults, boot: boot.as_ref(), metadata: meta.as_ref() };
                    for row in rows {
                        let index = add_child_row(&mut draft, table, child_type, child.as_ref());
                        let item = &mut draft[table][index];
                        copy_fields(item, row, &["item_code", "item_name", "stock_uom", "qty", "project"]);
                        item["uom"] = row["stock_uom"].clone();
                        item["conversion_factor"] = json!(1);
                        if stock_entry {
                            copy_fields(item, row, &["item_group", "expense_account"]);
                            item["s_warehouse"] = args["source_warehouse"].clone();
                            item["t_warehouse"] = args["target_warehouse"].clone();
                            if frappe_truthy(row.get("conversion_factor")) {
                                item["conversion_factor"] = row["conversion_factor"].clone();
                            }
                            let precision = settings.precision(&draft);
                            super::super::stock_entry::edit_row(&client, &mut draft, index, "conversion_factor", &precision)?;
                        } else {
                            copy_fields(item, row, &["description"]);
                            item["warehouse"] = args["warehouse"].clone();
                        }
                    }
                }
                Self::Timesheets => {
                    let rows = rows.as_array().ok_or("ERPNext did not return timesheet rows.")?;
                    let (hours, amount) = add_timesheets(&client, &mut draft, rows, child.as_ref())?;
                    draft["total_billing_hours"] = json!(hours);
                    draft["total_billing_amount"] = json!(amount);
                    if let Some(item_code) = args["item_code"].as_str() {
                        let index = add_child_row(&mut draft, "items", "Sales Invoice Item", invoice_item.as_ref());
                        draft["items"][index]["item_code"] = json!(item_code);
                        draft["items"][index]["qty"] = json!(hours);
                        let settings = TransactionSettings { defaults: &defaults, boot: boot.as_ref(), metadata: meta.as_ref() };
                        let legacy = frappe_truthy(boot.as_ref().and_then(|boot| boot["sysdefaults"].get("use_legacy_js_reactivity")));
                        draft = select_item(&client, draft, "items", index, legacy, &settings)?
                            .ok_or("ERPNext did not return the initialized invoice item.")?;
                        if number(&draft["items"][index]["qty"]) != hours {
                            draft["items"][index]["qty"] = json!(hours);
                            draft = apply_item_trigger(Some(&client), &draft, index, "qty", &settings)?;
                        }
                    }
                }
                Self::ProductBundle => {
                    let rows = rows.as_array().ok_or("ERPNext did not return any bundle items.")?;
                    if let Some(items) = draft[table].as_array_mut().filter(|items| items.first().is_some_and(|row|
                        row["item_code"].as_str().is_none_or(str::is_empty))) {
                        items.remove(0);
                    }
                    for row in rows.iter().filter_map(Value::as_object) {
                        let index = add_child_row(&mut draft, table, child_type, child.as_ref());
                        for (key, value) in row {
                            if !matches!(key.as_str(), "doctype" | "name" | "parent" | "parenttype" | "parentfield" | "idx") && !value.is_null() {
                                draft[table][index][key] = value.clone();
                            }
                        }
                    }
                }
            }
            Ok(draft)
        }, move |app, state, desk, result| {
            if state.frappe_current_document_payload.as_ref() != Some(&original) { return; }
            match result {
                Ok(draft) => {
                    if matches!(self, Self::Bom { .. }) { close(app, desk); }
                    state.frappe_current_document_payload = Some(draft);
                    state.frappe_form_dirty = true;
                    crate::frappe_core::form::repaint_frappe_form(app, state);
                }
                Err(error) => show_alert(error, "red"),
            }
        }) && !matches!(self, Self::Bom { .. }) {
            close(app, desk);
        }
    }
}

fn add_timesheets(client: &ErpClient, draft: &mut Value, rows: &[Value], child: Option<&Value>) -> Result<(f64, f64), String> {
    let currency = draft["currency"].clone();
    let mut rates = std::collections::HashMap::new();
    let (mut hours, mut amount) = (0.0, 0.0);
    draft["timesheets"] = json!([]);
    for row in rows {
        let mut rate = 1.0;
        if let Some(from) = row["currency"].as_str().filter(|_| row["currency"] != currency) {
            rate = if let Some(rate) = rates.get(from) { *rate } else {
                let result = client.post_method("erpnext.setup.utils.get_exchange_rate",
                    &json!({"from_currency": from, "to_currency": currency}))
                    .map_err(|error| friendly_message(error.as_ref()))?;
                let rate = number(&result);
                rates.insert(from, rate);
                rate
            };
        }
        let index = add_child_row(draft, "timesheets", "Sales Invoice Timesheet", child);
        let detail = &mut draft["timesheets"][index];
        copy_fields(detail, row, &["activity_type", "description", "time_sheet", "from_time", "to_time", "billing_hours", "project_name"]);
        let billing = number(&row["billing_amount"]) * rate;
        detail["billing_amount"] = json!(billing);
        detail["timesheet_detail"] = row["name"].clone();
        hours += number(&row["billing_hours"]);
        amount += billing;
    }
    Ok((hours, amount))
}

fn copy_fields(target: &mut Value, source: &Value, keys: &[&str]) {
    for &key in keys {
        if let Some(value) = source.get(key) { target[key] = value.clone(); }
    }
}

fn number(value: &Value) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.parse().ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, run_ui};

    #[test]
    fn stock_entry_bom_appends_valued_components_to_the_current_draft() {
        const FETCH: &str = "POST /api/method/erpnext.manufacturing.doctype.bom.bom.get_bom_items";
        const RATE: &str = "POST /api/method/erpnext.stock.utils.get_incoming_rate";
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                FETCH => DeskReply::json(json!({"message": [{
                    "item_code": "PART", "item_name": "Part", "item_group": "Parts", "stock_uom": "Nos",
                    "qty": 6, "expense_account": "Expense", "project": "P1"
                }]})),
                RATE => DeskReply::json(json!({"message": 12.25})),
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Stock Entry".into() });
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Stock Entry".into()];
                state.frappe_current_document = "new-stock-entry-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Stock Entry", "name": "new-stock-entry-1", "__islocal": 1,
                    "docstatus": 0, "company": "Co", "purpose": "Material Issue",
                    "posting_date": "2026-12-09", "posting_time": "09:30:00",
                    "items": [{"qty": 1}, {"item_code": "KEEP", "qty": 2}]
                }));
            }
            app.invoke_frappe_source_event("open".into(), "Bill of Materials".into(), "".into());
            assert!(app.get_frappe_source_direct());
            assert!(app.get_frappe_source_fields().iter().all(|field| field.key != "target_warehouse"));
            for (key, value) in [("bom", "BOM-1"), ("qty", "3"), ("source_warehouse", "Stores")] {
                app.invoke_frappe_source_event("filter".into(), key.into(), value.into());
            }
            app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
            events.until("BOM components", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            let rows = doc["items"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["item_code"], "KEEP");
            assert_eq!(rows[1]["item_code"], "PART");
            assert_eq!(rows[1]["transfer_qty"].as_f64(), Some(6.0));
            assert_eq!(rows[1]["basic_amount"], 73.5);
            assert!(state.frappe_form_dirty);
            let requests = server.requests.lock().unwrap();
            let request = requests.iter().find(|request| request.route == FETCH).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                "bom": "BOM-1", "company": "Co", "qty": 3.0, "fetch_exploded": 1, "source_warehouse": "Stores"
            }));
            let rate = requests.iter().find(|request| request.route == RATE).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&rate.body).unwrap(), json!({"args": {
                "item_code": "PART", "company": "Co", "posting_date": "2026-12-09", "posting_time": "09:30:00",
                "warehouse": "Stores", "qty": -6.0, "voucher_type": "Stock Entry",
                "voucher_no": rows[1]["name"], "allow_zero_valuation": 1
            }}));
        });
    }
}
