use super::*;
use crate::frappe_core::{form::frappe_truthy, transaction_totals::TransactionSettings,
    transaction_triggers::{apply_item_trigger, select_item}};
use crate::frappe_write::child_table::add_child_row;

#[derive(Clone, Copy)]
pub(super) enum ItemImport { Bom, Timesheets, ProductBundle }

impl ItemImport {
    pub(super) fn for_source(source: &str, target: &Value) -> Option<Self> {
        match source {
            "Bill of Materials" => Some(Self::Bom),
            "Timesheet" => Some(Self::Timesheets),
            "Product Bundle" if target["doctype"] == "Material Request" => Some(Self::ProductBundle),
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
            Self::Bom => vec![
                field("bom", "BOM", "Link", "BOM", "", true),
                field("warehouse", "For Warehouse", "Link", "Warehouse", "", true),
                field("qty", "Quantity", "Float", "", "1", true),
                field("fetch_exploded", "Fetch exploded BOM (including sub-assemblies)", "Check", "", "1", false),
            ],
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
            (Self::Bom, "bom") => json!({"filters": {"docstatus": 1, "is_active": 1}}),
            (Self::Bom, "warehouse") => json!({"filters": {"company": doc["company"]}}),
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
            Self::Bom => {
                if doc["company"].as_str().is_none_or(str::is_empty) { return Err("Company field is required"); }
                let qty = quantity("qty")?;
                Ok(("erpnext.manufacturing.doctype.bom.bom.get_bom_items", json!({
                    "bom": value("bom"), "warehouse": value("warehouse"), "company": doc["company"],
                    "qty": qty, "fetch_exploded": u8::from(value("fetch_exploded") == "1"),
                })))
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
            Self::Bom | Self::ProductBundle => ("items", "Material Request Item"),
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
                Self::Bom => {
                    let rows = rows.as_array().ok_or("BOM does not contain any stock item")?;
                    if let Some(child) = &child { desk_writes::remove_untouched_starter_row(&mut draft, table, child); }
                    for row in rows {
                        let index = add_child_row(&mut draft, table, child_type, child.as_ref());
                        let item = &mut draft[table][index];
                        copy_fields(item, row, &["item_code", "item_name", "description", "stock_uom", "qty", "project"]);
                        item["warehouse"] = args["warehouse"].clone();
                        item["uom"] = row["stock_uom"].clone();
                        item["conversion_factor"] = json!(1);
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
                    if matches!(self, Self::Bom) { close(app, desk); }
                    state.frappe_current_document_payload = Some(draft);
                    state.frappe_form_dirty = true;
                    crate::frappe_core::form::repaint_frappe_form(app, state);
                }
                Err(error) => show_alert(error, "red"),
            }
        }) && !matches!(self, Self::Bom) {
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
