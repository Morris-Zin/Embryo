use super::*;
use crate::frappe_write::state::{coerce_field_json_value, json_value_to_display_string};
use crate::frappe_core::form::frappe_truthy;
use khitmee_erp::write_path::extract_doctype_meta;
use serde_json::{json, Map, Value};

pub(in crate::frappe_core) const LABEL: &str = "Update Items";
const METHOD: &str = "erpnext.controllers.accounts_controller.update_child_qty_rate";
const ITEM_DETAILS: &str = "erpnext.stock.get_item_details.get_item_details";
const CONVERSION: &str = "erpnext.stock.get_item_details.get_conversion_factor";
const COPY_FIELDS: &[&str] = &[
    "name",
    "item_code",
    "item_name",
    "delivery_date",
    "schedule_date",
    "conversion_factor",
    "qty",
    "rate",
    "uom",
    "warehouse",
    "fg_item",
    "fg_item_qty",
    "description",
];

pub(super) struct UpdateItems {
    doc: Value,
    rows: Vec<Value>,
    fields: Vec<DialogFieldSpec>,
    current: Option<usize>,
    next_key: usize,
    reserved: bool,
}

pub(in crate::frappe_core) fn visible(doc: &Value, onload: Option<&Value>, boot: Option<&Value>, write: bool) -> bool {
    if doc["docstatus"] != 1 {
        return false;
    }
    let status = doc["status"].as_str().unwrap_or_default();
    let can_update =
        onload.filter(|flags| !flags.is_null()).is_none_or(|flags| frappe_truthy(flags.get("can_update_items")));
    let under = |key| numeric(&doc[key]) < 100.0;
    match doc["doctype"].as_str() {
        Some("Sales Order") => {
            status != "Closed"
                && under("per_delivered")
                && under("per_billed")
                && ((write && !frappe_truthy(doc.get("is_subcontracted"))) || (status != "Completed" && can_update))
        }
        Some("Purchase Order") => {
            !matches!(status, "Closed" | "Delivered") && under("per_received") && under("per_billed") && can_update
        }
        Some("Quotation") => {
            let today = Local::now().date_naive().to_string();
            !matches!(status, "Lost" | "Ordered")
                && frappe_boot_user_can(boot, "can_create", "Sales Order")
                && (boot.is_some_and(|boot| {
                    frappe_truthy(boot["sysdefaults"].get("allow_sales_order_creation_for_expired_quotation"))
                }) || doc["valid_till"].as_str().is_none_or(|date| date.is_empty() || date >= today.as_str()))
        }
        _ => false,
    }
}

fn numeric(value: &Value) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.parse().ok()).unwrap_or_default()
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return };
    if app.get_frappe_form_busy() || !app.get_frappe_form_custom_buttons().iter().any(|label| label == LABEL) {
        return;
    }
    let doctype = doc["doctype"].as_str().unwrap_or_default();
    let child = state
        .frappe_metadata
        .get(doctype)
        .and_then(|payload| extract_doctype_meta(payload, &format!("{doctype} Item")));
    let warehouse = child
        .as_ref()
        .and_then(|meta| frappe_fields(meta).iter().find(|field| field["fieldname"] == "warehouse"))
        .and_then(|field| field["label"].as_str());
    let mut fields = vec![
        field("item_code", "Item Code", "Link", "Item", false),
        field("item_name", "Item Name", "Data", "", false),
    ];
    if let Some(label) = warehouse {
        fields.push(field("warehouse", label, "Link", "Warehouse", false));
    }
    if let Some((key, label)) = order_date(doctype) {
        fields.extend([
            field(key, label, "Date", "", true),
            field("conversion_factor", "Conversion Factor", "Float", "", false),
        ]);
    }
    fields.extend([
        field("uom", "UOM", "Link", "UOM", true),
        field("qty", "Qty", "Float", "", false),
        field("rate", "Rate", "Currency", "", false),
        field("description", "Description", "Text", "", false),
    ]);
    let subcontracted = frappe_truthy(doc.get("is_subcontracted"));
    if doctype != "Quotation" && subcontracted && !frappe_truthy(doc.get("is_old_subcontracting_flow")) {
        fields.extend([
            field("fg_item", "Finished Good Item", "Link", "Item", true),
            field("fg_item_qty", "Finished Good Item Qty", "Float", "", true),
        ]);
    }
    let rows = doc["items"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(idx, row)| {
            let mut item = copy(row, COPY_FIELDS);
            item.insert("docname".into(), row["name"].clone());
            item.insert("idx".into(), json!(idx + 1));
            Value::Object(item)
        })
        .collect();
    let onload =
        state.desk_loads.form_extras.as_ref().and_then(|extras| extras.onload.as_ref()).unwrap_or(&doc["__onload"]);
    let reserved = doctype == "Sales Order"
        && !subcontracted
        && numeric(&doc["per_picked"]) == 0.0
        && frappe_truthy(onload.get("has_reserved_stock"));
    desk.update_items = Some(UpdateItems { doc: doc.clone(), rows, fields, current: None, next_key: 1, reserved });
    app.set_update_items_open(true);
    project(app, desk, true);
}

fn order_date(doctype: &str) -> Option<(&'static str, &'static str)> {
    match doctype {
        "Sales Order" => Some(("delivery_date", "Delivery Date")),
        "Purchase Order" => Some(("schedule_date", "Reqd by date")),
        _ => None,
    }
}

fn field(key: &str, label: &str, kind: &str, options: &str, required: bool) -> DialogFieldSpec {
    DialogFieldSpec {
        key: key.into(),
        label: label.into(),
        fieldtype: kind.into(),
        options: options.into(),
        value: String::new(),
        required,
        checked: false,
        read_only: false,
        description: String::new(),
    }
}

fn copy(value: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter().filter_map(|&key| value.get(key).map(|value| (key.into(), value.clone()))).collect()
}

fn project(app: &AppWindow, desk: &FullDeskControllers, project_fields: bool) {
    let Some(dialog) = &desk.update_items else { return };
    let date = order_date(dialog.doc["doctype"].as_str().unwrap_or_default()).map_or("", |(key, _)| key);
    app.set_update_items_rows(slint_model(
        dialog
            .rows
            .iter()
            .map(|row| {
                let display = |key| json_value_to_display_string(row.get(key)).into();
                crate::UpdateItemsRow {
                    code: display("item_code"),
                    name: display("item_name"),
                    warehouse: display("warehouse"),
                    date: display(date),
                    qty: display("qty"),
                    rate: display("rate"),
                }
            })
            .collect(),
    ));
    app.set_update_items_row(dialog.current.map_or(-1, |row| row as i32));
    if project_fields {
        let fields = dialog
            .current
            .and_then(|idx| dialog.rows.get(idx))
            .into_iter()
            .flat_map(|row| {
                dialog.fields.iter().map(move |template| {
                    let mut field = template.clone();
                    field.value = json_value_to_display_string(row.get(&field.key));
                    field.read_only =
                        field.key == "item_name" || (field.key == "warehouse" && frappe_truthy(row.get("docname")));
                    dialog_field_to_slint(&field)
                })
            })
            .collect();
        app.set_update_items_fields(slint_model(fields));
    }
}

pub(super) fn close(app: &AppWindow, desk: &mut FullDeskControllers) {
    if desk.update_items.take().is_some() {
        desk.write.dismiss_link_popup();
        sync_write_dialogs_to_ui(app, desk);
    }
    app.set_update_items_open(false);
    app.set_update_items_confirm(false);
}

impl UpdateItems {
    pub(super) fn search_options(&self, key: &str) -> Option<Value> {
        let subcontracted = frappe_truthy(self.doc.get("is_subcontracted"));
        let old_flow = frappe_truthy(self.doc.get("is_old_subcontracting_flow"));
        match key {
            "warehouse" => Some(json!({"filters": {"company": self.doc["company"], "is_group": 0, "disabled": 0}})),
            "fg_item" => Some(json!({"query": "erpnext.controllers.queries.subcontracted_item_query"})),
            "item_code" => Some(json!({"query": "erpnext.controllers.queries.item_query",
                "filters": match self.doc["doctype"].as_str() {
                    Some("Sales Order") if subcontracted => json!({"is_sales_item": 1, "is_stock_item": 0}),
                    Some("Sales Order") => json!({"is_sales_item": 1}),
                    Some("Purchase Order") if subcontracted && old_flow => json!({"is_sub_contracted_item": 1}),
                    Some("Purchase Order") if subcontracted => json!({"is_stock_item": 0}),
                    Some("Purchase Order") => json!({"is_purchase_item": 1}),
                    _ => Value::Null,
                }
            })),
            _ => None,
        }
    }
}

pub(super) fn edit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, key: &str, value: &str) {
    if app.get_frappe_form_busy() {
        return;
    }
    let Some(dialog) = desk.update_items.as_mut() else { return };
    let Some(idx) = dialog.current else { return };
    let Some(field) = dialog.fields.iter().find(|field| field.key == key) else { return };
    let row = &mut dialog.rows[idx];
    if key == "item_name" || (key == "warehouse" && frappe_truthy(row.get("docname"))) {
        return;
    }
    let value = coerce_field_json_value(&field.fieldtype, value);
    if row.get(key) == Some(&value) {
        return;
    }
    row[key] = value.clone();
    let key = key.to_owned();
    if !matches!(key.as_str(), "item_code" | "uom") || !frappe_truthy(Some(&value)) {
        project(app, desk, false);
        return;
    }
    let Some(client) = state.erp_client.clone() else { return };
    let doc = dialog.doc.clone();
    let row = row.clone();
    project(app, desk, false);
    spawn_form_operation(
        app,
        desk,
        move || {
            let is_uom = key == "uom";
            let mut updates = Map::new();
            if is_uom {
                let response = client
                    .post_method(CONVERSION, &json!({"item_code": row["item_code"], "uom": value}))
                    .map_err(|error| friendly_message(error.as_ref()))?;
                if let Some(factor) = response.get("conversion_factor") {
                    updates.insert("conversion_factor".into(), factor.clone());
                }
            }
            let existing = frappe_truthy(row.get("docname"));
            if !is_uom || !existing {
                let details = client
                    .post_method(ITEM_DETAILS, &item_context(&doc, &row))
                    .map_err(|error| friendly_message(error.as_ref()))?;
                if is_uom {
                    updates.extend(copy(&details, &["price_list_rate"]));
                } else {
                    updates.extend(copy(&details, &["price_list_rate", "item_name", "bom_no"]));
                    for (dest, src) in [
                        ("qty", "qty"),
                        ("rate", "price_list_rate"),
                        ("description", "description"),
                        ("uom", "uom"),
                        ("conversion_factor", "conversion_factor"),
                        ("warehouse", "warehouse"),
                    ] {
                        if !(frappe_truthy(row.get(dest)) || dest == "warehouse" && existing) {
                            if let Some(value) = details.get(src) {
                                updates.insert(dest.into(), value.clone());
                            }
                        }
                    }
                }
            }
            Ok::<_, String>((row["name"].clone(), updates))
        },
        |app, _, desk, result| {
            match result {
                Ok((name, updates)) => {
                    if let Some(row) = desk
                        .update_items
                        .as_mut()
                        .and_then(|dialog| dialog.rows.iter_mut().find(|row| row["name"] == name))
                    {
                        row.as_object_mut().unwrap().extend(updates);
                    }
                }
                Err(error) => show_alert(error, "red"),
            }
            project(app, desk, true);
        },
    );
}

fn item_context(doc: &Value, row: &Value) -> Value {
    let mut ctx = copy(
        doc,
        &[
            "set_warehouse",
            "quotation_to",
            "supplier",
            "currency",
            "is_internal_supplier",
            "is_internal_customer",
            "conversion_rate",
            "price_list_currency",
            "plc_conversion_rate",
            "company",
            "order_type",
            "is_subcontracted",
            "ignore_pricing_rule",
            "doctype",
            "name",
            "tax_category",
            "is_old_subcontracting_flow",
        ],
    );
    ctx.extend(copy(row, &["item_code", "uom"]));
    let fallback = |first: &str, second: &str| {
        doc.get(first).filter(|value| frappe_truthy(Some(value))).or_else(|| doc.get(second)).cloned()
    };
    ctx.extend(fallback("customer", "party_name").map(|value| ("customer".into(), value)));
    ctx.extend(fallback("selling_price_list", "buying_price_list").map(|value| ("price_list".into(), value)));
    ctx.insert("qty".into(), row.get("qty").filter(|value| frappe_truthy(Some(value))).cloned().unwrap_or(json!(1)));
    ctx.insert("child_doctype".into(), format!("{} Item", doc["doctype"].as_str().unwrap_or_default()).into());
    for key in ["is_pos", "is_return"] {
        ctx.insert(key.into(), json!(numeric(&doc[key]) as i64));
    }
    if numeric(&doc["is_pos"]) == 0.0 {
        ctx.insert("pos_profile".into(), "".into());
    } else {
        ctx.extend(copy(doc, &["pos_profile"]));
    }
    json!({"doc": doc.to_string(), "ctx": Value::Object(ctx).to_string()})
}

fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, confirmed: bool) {
    if app.get_frappe_form_busy() {
        return;
    }
    let (Some(dialog), Some(client)) = (desk.update_items.as_ref(), state.erp_client.clone()) else { return };
    if dialog.reserved && !confirmed {
        app.set_update_items_confirm(true);
        return;
    }
    let rows = dialog.rows.iter().filter(|item| frappe_truthy(item.get("item_code"))).collect::<Vec<_>>();
    if rows.is_empty() {
        show_alert("Items is required", "orange");
        return;
    }
    for row in &rows {
        if let Some(field) = dialog.fields.iter().find(|field| field.required && !frappe_truthy(row.get(&field.key)))
        {
            show_alert(format!("Row {}: {} is required", row["idx"], field.label), "orange");
            return;
        }
    }
    let name = dialog.doc["name"].as_str().unwrap_or_default().to_owned();
    let doctype = dialog.doc["doctype"].as_str().unwrap_or_default().to_owned();
    let args = json!({"parent_doctype": doctype, "parent_doctype_name": name,
        "trans_items": json!(rows).to_string(), "child_docname": "items"});
    close(app, desk);
    spawn_form_write(
        app,
        desk,
        move || {
            client.post_method(METHOD, &args).map_err(|error| friendly_message(error.as_ref()))?;
            Ok(((doctype, name.clone()), name))
        },
        |app, state, _, result| match result {
            Ok(name) => refresh_frappe_form(app, state, &name),
            Err(error) => show_alert(error, "red"),
        },
    );
}

pub(super) fn bind(app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>) {
    app.on_update_items_select({
        let (app, desk) = (app.as_weak(), desk.clone());
        move |index| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            if let Some(dialog) = desk.update_items.as_mut() {
                dialog.current = usize::try_from(index).ok().filter(|idx| *idx < dialog.rows.len());
                project(&app, &desk, true);
            }
        }
    });
    app.on_update_items_add({
        let (app, desk) = (app.as_weak(), desk.clone());
        move || {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            let Some(dialog) = desk.update_items.as_mut().filter(|_| !app.get_frappe_form_busy()) else { return };
            let idx = dialog.rows.len();
            let mut row = json!({"idx": idx + 1, "name": format!("row {}", dialog.next_key), "__islocal": true, "qty": 0, "rate": 0});
            dialog.next_key += 1;
            if let Some((field, _)) = order_date(dialog.doc["doctype"].as_str().unwrap_or("")) {
                if let Some(value) = dialog.doc.get(field) {
                    row[field] = value.clone();
                }
            }
            if dialog.fields.iter().any(|field| field.key == "fg_item_qty") {
                row["fg_item_qty"] = 0.into();
            }
            dialog.rows.push(row);
            dialog.current = Some(idx);
            project(&app, &desk, true);
        }
    });
    app.on_update_items_delete({
        let (app, desk) = (app.as_weak(), desk.clone());
        move || {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            let Some(dialog) = desk.update_items.as_mut().filter(|_| !app.get_frappe_form_busy()) else { return };
            if let Some(index) = dialog.current.take() {
                dialog.rows.remove(index);
                for (idx, row) in dialog.rows.iter_mut().enumerate() {
                    row["idx"] = json!(idx + 1);
                }
                project(&app, &desk, true);
            }
        }
    });
    app.on_update_items_edit({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |key, value| edit(&app.unwrap(), &state.borrow(), &mut desk.borrow_mut(), &key, &value)
    });
    app.on_update_items_search({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |key, target| {
            let state = state.borrow();
            if let Some(client) = state.erp_client.clone() {
                desk_writes::start_link_search(
                    &app.unwrap(),
                    &mut desk.borrow_mut(),
                    client,
                    &key,
                    &key,
                    &target,
                    "",
                    active_frappe_doctype(&state).into(),
                );
            }
        }
    });
    app.on_update_items_submit({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |confirmed| submit(&app.unwrap(), &state.borrow(), &mut desk.borrow_mut(), confirmed)
    });
    app.on_update_items_close({
        let (app, desk) = (app.as_weak(), desk.clone());
        move || close(&app.unwrap(), &mut desk.borrow_mut())
    });
}

#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use super::*;

    #[test]
    fn update_items_sends_desk_rows_and_reloads_submitted_transactions() {
        run_ui(|events| {
            for (doctype, date) in
                [("Sales Order", Some("delivery_date")), ("Purchase Order", Some("schedule_date")), ("Quotation", None)]
            {
                let mut row = json!({
                    "name": "item-row", "item_code": "CODE", "item_name": "Product", "qty": 1,
                    "rate": 2, "conversion_factor": 1, "uom": "Nos", "description": "Product details",
                    "parent": "ORDER-1", "amount": 2
                });
                if let Some(date) = date {
                    row[date] = json!("2099-02-01");
                }
                let doc = json!({"doctype": doctype, "name": "ORDER-1", "docstatus": 1,
                    "status": "Open", "items": [row], "grand_total": 2});
                let mut updated = doc.clone();
                updated["items"][0]["qty"] = json!(3.5);
                updated["items"][0]["rate"] = json!(4);
                updated["grand_total"] = json!(14);
                let server = DeskServer::new(move |request| {
                    if request.route == "POST /api/method/frappe.desk.form.load.getdoc" {
                        DeskReply::json(json!({"docs": [updated]}))
                    } else if request.route.starts_with("GET /api/resource/") {
                        DeskReply::json(json!({"data": updated}))
                    } else {
                        DeskReply::json(json!({"message": {}}))
                    }
                });
                let fixture = DeskFixture::signed_in(
                    &server.url,
                    Route::Form { doctype: doctype.into(), name: "ORDER-1".into() },
                );
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into()];
                    state.frappe_current_document = "ORDER-1".into();
                    state.frappe_metadata.insert(
                        doctype.into(),
                        json!({"docs": [
                            {"doctype": "DocType", "name": doctype, "fields": []}
                        ]}),
                    );
                    state.frappe_boot = Some(json!({"user": {"name": "Administrator", "can_create": ["Sales Order"]}}));
                    state.frappe_current_document_payload = Some(doc);
                    state.desk_loads.form_extras = Some(Default::default());
                    repaint_frappe_form(app, &mut state);
                }
                assert!(app.get_frappe_form_custom_buttons().iter().any(|label| label == LABEL));
                app.invoke_frappe_action_selected(LABEL.into());
                assert!(app.get_update_items_open());
                assert_eq!(app.get_update_items_rows().row_data(0).unwrap().qty, "1");
                app.invoke_update_items_select(0);
                app.invoke_update_items_edit("qty".into(), "3.5".into());
                app.invoke_update_items_edit("rate".into(), "4".into());
                app.invoke_update_items_submit(false);
                events.until(LABEL, || {
                    fixture
                        .state
                        .borrow()
                        .frappe_current_document_payload
                        .as_ref()
                        .is_some_and(|doc| doc["grand_total"] == 14)
                });
                assert!(!app.get_update_items_open());
                let requests = server.requests.lock().unwrap();
                let writes = requests
                    .iter()
                    .filter(|request| request.route == format!("POST /api/method/{METHOD}"))
                    .collect::<Vec<_>>();
                assert_eq!(writes.len(), 1);
                let args: Value = serde_json::from_str(&writes[0].body).unwrap();
                let mut expected = json!({"docname": "item-row", "name": "item-row", "idx": 1,
                    "item_code": "CODE", "item_name": "Product", "qty": 3.5, "rate": 4.0, "uom": "Nos",
                    "conversion_factor": 1, "description": "Product details"});
                if let Some(date) = date {
                    expected[date] = json!("2099-02-01");
                }
                assert_eq!(
                    serde_json::from_str::<Value>(args["trans_items"].as_str().unwrap()).unwrap(),
                    json!([expected])
                );
                assert_eq!(args["parent_doctype"], doctype);
                assert_eq!(args["parent_doctype_name"], "ORDER-1");
                assert_eq!(args["child_docname"], "items");
                assert_eq!(
                    fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["items"][0]["qty"],
                    3.5
                );
            }
        });
    }
}
