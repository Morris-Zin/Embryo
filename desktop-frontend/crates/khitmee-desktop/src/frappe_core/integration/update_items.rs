use super::*;
use crate::frappe_write::state::{coerce_field_json_value, json_value_to_display_string};
use crate::frappe_core::form::frappe_truthy;
use khitmee_erp::write_path::extract_doctype_meta;
use serde_json::{json, Map, Value};
use std::{collections::HashMap, time::Duration};

pub(in crate::frappe_core) const LABEL: &str = "Update Items";
const METHOD: &str = "erpnext.controllers.accounts_controller.update_child_qty_rate";
const ITEM_DETAILS: &str = "erpnext.stock.get_item_details.get_item_details";
const CONVERSION: &str = "erpnext.stock.get_item_details.get_conversion_factor";
const LOOKUP_DELAY: Duration = Duration::from_millis(250);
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
    lookups: HashMap<(String, LookupField), PendingLookup>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum LookupField {
    ItemCode,
    Uom,
}

#[derive(Default)]
struct PendingLookup {
    generation: RouteGeneration,
    edited_fields: HashSet<String>,
}

impl Drop for PendingLookup {
    fn drop(&mut self) {
        self.generation.bump();
    }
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
    desk.update_items = Some(UpdateItems {
        doc: doc.clone(),
        rows,
        fields,
        current: None,
        next_key: 1,
        reserved,
        lookups: HashMap::new(),
    });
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

pub(super) enum EditOrigin {
    TextInput,
    LinkPicker,
}

pub(super) fn edit(
    app: &AppWindow,
    state: &PilotState,
    desk: &mut FullDeskControllers,
    key: &str,
    value: &str,
    origin: EditOrigin,
) {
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
    if matches!(origin, EditOrigin::LinkPicker) {
        project_field_value(app, key, Some(&value));
    }
    let name = row["name"].as_str().unwrap_or_default();
    for ((row_name, _), lookup) in &mut dialog.lookups {
        if row_name == name {
            lookup.edited_fields.insert(key.to_owned());
        }
    }
    if row.get(key) == Some(&value) {
        return;
    }
    let lookup_field = match key {
        "item_code" => Some(LookupField::ItemCode),
        "uom" => Some(LookupField::Uom),
        _ => None,
    };
    let name = name.to_owned();
    let lookup_needed = frappe_truthy(Some(&value));
    row[key] = value;
    if let Some(lookup) = lookup_field.map(|field| (name, field)) {
        if let Some(client) = state.erp_client.clone().filter(|_| lookup_needed) {
            let generation = dialog.lookups.entry(lookup.clone()).or_default().generation.clone();
            let token = generation.bump();
            let app = app.as_weak();
            slint::Timer::single_shot(LOOKUP_DELAY, move || {
                if let Some(app) = app.upgrade().filter(|_| generation.is_current(token)) {
                    with_desk_state(|_, desk| start_lookup(&app, desk, client, lookup));
                }
            });
        } else {
            dialog.lookups.remove(&lookup);
        }
    }
    project(app, desk, false);
}

fn start_lookup(app: &AppWindow, desk: &mut FullDeskControllers, client: ErpClient, lookup: (String, LookupField)) {
    let Some(dialog) = desk.update_items.as_mut() else { return };
    let Some(row) = dialog.rows.iter().find(|row| row["name"] == lookup.0).cloned() else { return };
    let Some(pending) = dialog.lookups.get_mut(&lookup) else { return };
    pending.edited_fields.clear();
    let doc = dialog.doc.clone();
    let request_row = row.clone();
    let is_uom = lookup.1 == LookupField::Uom;
    spawn_desk_background(
        app,
        &pending.generation,
        move || fetch_lookup(&client, &doc, &request_row, is_uom),
        move |app, _, desk, result| {
            let Some(dialog) = desk.update_items.as_mut() else { return };
            let Some(pending) = dialog.lookups.remove(&lookup) else { return };
            let Some(index) = dialog.rows.iter().position(|row| row["name"] == lookup.0) else { return };
            if is_uom && pending.edited_fields.contains("item_code") {
                return;
            }
            let mut updates = match result {
                Ok(updates) => updates,
                Err(error) => {
                    show_alert(error, "red");
                    return;
                }
            };
            let current = &mut dialog.rows[index];
            if !is_uom && current.get("uom") != row.get("uom") {
                updates.remove("conversion_factor");
            }
            updates.retain(|key, _| !pending.edited_fields.contains(key) && current.get(key) == row.get(key));
            if updates.is_empty() {
                return;
            }
            if dialog.current == Some(index) {
                for (key, value) in &updates {
                    project_field_value(app, key, Some(value));
                }
            }
            current.as_object_mut().unwrap().extend(updates);
            project(app, desk, false);
        },
    );
}

fn project_field_value(app: &AppWindow, key: &str, value: Option<&Value>) {
    let model = app.get_update_items_fields();
    if let Some((index, mut field)) = model.iter().enumerate().find(|(_, field)| field.key == key) {
        field.value = json_value_to_display_string(value).into();
        model.set_row_data(index, field);
    }
}

fn fetch_lookup(client: &ErpClient, doc: &Value, row: &Value, is_uom: bool) -> Result<Map<String, Value>, String> {
    let mut updates = Map::new();
    if is_uom {
        let response = client
            .post_method(CONVERSION, &json!({"item_code": row["item_code"], "uom": row["uom"]}))
            .map_err(|error| friendly_message(error.as_ref()))?;
        updates.extend(copy(&response, &["conversion_factor"]));
    }
    let existing = frappe_truthy(row.get("docname"));
    if !is_uom || !existing {
        let details = client
            .post_method(ITEM_DETAILS, &item_context(doc, row))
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
    Ok(updates)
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
    if !dialog.lookups.is_empty() {
        show_alert("Item details are still loading", "orange");
        return;
    }
    if dialog.reserved && !confirmed {
        app.set_update_items_confirm(true);
        return;
    }
    app.set_update_items_confirm(false);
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
    spawn_form_write(
        app,
        desk,
        move || {
            client.post_method(METHOD, &args).map_err(|error| friendly_message(error.as_ref()))?;
            Ok(((doctype, name.clone()), name))
        },
        |app, state, desk, result| match result {
            Ok(name) => {
                close(app, desk);
                refresh_frappe_form(app, state, &name);
            }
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
                let removed = dialog.rows.remove(index);
                dialog.lookups.retain(|(name, _), _| removed["name"] != name.as_str());
                for (idx, row) in dialog.rows.iter_mut().enumerate() {
                    row["idx"] = json!(idx + 1);
                }
                project(&app, &desk, true);
            }
        }
    });
    app.on_update_items_edit({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move |key, value| {
            edit(&app.unwrap(), &state.borrow(), &mut desk.borrow_mut(), &key, &value, EditOrigin::TextInput);
        }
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
                    &state,
                    None,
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
        move || {
            let app = app.unwrap();
            if !app.get_frappe_form_busy() {
                close(&app, &mut desk.borrow_mut());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{click_element, run_ui, DeskFixture, DeskReply, DeskServer};
    use super::*;

    fn open_dialog(server: &DeskServer, doc: Value, child_fields: Value) -> DeskFixture {
        let doctype = doc["doctype"].as_str().unwrap();
        let name = doc["name"].as_str().unwrap();
        let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: doctype.into(), name: name.into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec![doctype.into()];
            state.frappe_current_document = name.into();
            state.frappe_metadata.insert(
                doctype.into(),
                json!({"docs": [
                    {"doctype": "DocType", "name": doctype, "fields": []},
                    {"doctype": "DocType", "name": format!("{doctype} Item"), "fields": child_fields},
                ]}),
            );
            state.frappe_boot = Some(json!({"user": {"name": "Administrator", "can_create": ["Sales Order"]}}));
            state.frappe_current_document_payload = Some(doc);
            state.desk_loads.form_extras = Some(Default::default());
            repaint_frappe_form(&fixture.app, &mut state);
        }
        assert!(fixture.app.get_frappe_form_custom_buttons().iter().any(|label| label == LABEL));
        fixture.app.invoke_frappe_action_selected(LABEL.into());
        assert!(fixture.app.get_update_items_open());
        fixture
    }

    fn field_value(app: &AppWindow, key: &str) -> SharedString {
        app.get_update_items_fields().iter().find(|field| field.key == key).unwrap().value
    }

    #[test]
    fn update_items_keeps_edits_during_item_and_uom_lookups() {
        use std::sync::{mpsc, Mutex};
        use std::time::Duration;

        run_ui(|events| {
            let (started, first_request) = mpsc::channel();
            let (release, delayed_reply) = mpsc::channel();
            let delayed_reply = Mutex::new(delayed_reply);
            let server = DeskServer::new(move |request| {
                if request.route == format!("POST /api/method/{ITEM_DETAILS}") {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    let context: Value = serde_json::from_str(args["ctx"].as_str().unwrap()).unwrap();
                    let code = context["item_code"].as_str().unwrap();
                    started.send(code.to_owned()).unwrap();
                    let _ = delayed_reply.lock().unwrap().recv_timeout(Duration::from_secs(3));
                    if code == "LOOKUP-1" {
                        return DeskReply::json(json!({"message": {"item_name": "Stale item", "description": "Stale description"}}));
                    }
                    assert_eq!(context["item_code"], "LOOKUP-2");
                    assert_eq!(context["qty"], 7.0);
                    assert_eq!(context["uom"], "Boxes");
                    return DeskReply::json(json!({"message": {"item_name": "Latest item", "description": "Default description"}}));
                }
                if request.route == format!("POST /api/method/{CONVERSION}") {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args, json!({"item_code": "LOOKUP-2", "uom": "Boxes"}));
                    return DeskReply::json(json!({"message": {"conversion_factor": 12}}));
                }
                DeskReply::json(json!({"message": {}}))
            });
            let fixture = open_dialog(&server, json!({
                "doctype": "Sales Order", "name": "ORDER-1", "docstatus": 1,
                "items": [{"name": "item-row", "item_code": "OLD", "uom": "Nos", "conversion_factor": 1, "qty": 1}]
            }), json!([]));
            let app = &fixture.app;
            app.invoke_update_items_select(0);
            app.invoke_update_items_edit("item_code".into(), "LOOKUP-1".into());
            let flush_debounce = || {
                std::thread::sleep(LOOKUP_DELAY + Duration::from_millis(10));
                slint::platform::update_timers_and_animations();
            };
            flush_debounce();
            assert_eq!(first_request.recv_timeout(Duration::from_secs(2)).unwrap(), "LOOKUP-1");

            for (key, value) in [
                ("item_code", "LOOKUP-"), ("item_code", "LOOKUP-2"),
                ("uom", "Bo"), ("uom", "Boxes"), ("qty", "7"),
            ] {
                app.invoke_update_items_edit(key.into(), value.into());
            }
            assert_eq!(app.get_update_items_rows().row_data(0).unwrap().code, "LOOKUP-2");
            release.send(()).unwrap();
            flush_debounce();
            assert_eq!(first_request.recv_timeout(Duration::from_secs(2)).unwrap(), "LOOKUP-2");
            app.invoke_update_items_edit("description".into(), "My description".into());
            release.send(()).unwrap();
            events.until("latest item details and conversion", || {
                field_value(app, "item_name") == "Latest item" && field_value(app, "conversion_factor") == "12"
            });
            app.invoke_update_items_select(-1);
            app.invoke_update_items_select(0);
            assert_eq!(field_value(app, "item_code"), "LOOKUP-2");
            assert_eq!(field_value(app, "uom"), "Boxes");
            assert_eq!(field_value(app, "description"), "My description");
            assert_eq!(app.get_update_items_rows().row_data(0).unwrap().qty, "7.0");
            let requests = server.requests.lock().unwrap();
            let lookups = requests.iter().filter(|request| {
                matches!(request.route.strip_prefix("POST /api/method/"), Some(ITEM_DETAILS | CONVERSION))
            });
            assert_eq!(lookups.count(), 3);
        });
    }

    #[test]
    fn update_items_conversion_waits_for_the_latest_uom_on_a_new_row() {
        use std::sync::{mpsc, Mutex};

        run_ui(|events| {
            let (started, first_request) = mpsc::channel();
            let (release, delayed_reply) = mpsc::channel();
            let delayed_reply = Mutex::new(delayed_reply);
            let server = DeskServer::new(move |request| {
                let method = request.route.strip_prefix("POST /api/method/");
                if !matches!(method, Some(CONVERSION | ITEM_DETAILS)) {
                    return DeskReply::json(json!({"message": {}}));
                }
                let args: Value = serde_json::from_str(&request.body).unwrap();
                if method == Some(CONVERSION) {
                    assert_eq!(args, json!({"item_code": "CODE", "uom": "Boxes"}));
                    delayed_reply.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                    return DeskReply::json(json!({"message": {"conversion_factor": 12}}));
                }
                let ctx: Value = serde_json::from_str(args["ctx"].as_str().unwrap()).unwrap();
                assert_eq!(ctx["item_code"], "CODE");
                if ctx["uom"].is_null() {
                    started.send(()).unwrap();
                    delayed_reply.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                    return DeskReply::json(json!({"message": {
                        "item_name": "Product", "uom": "Nos", "conversion_factor": 1
                    }}));
                }
                assert_eq!(ctx["uom"], "Boxes");
                DeskReply::json(json!({"message": {"price_list_rate": 50}}))
            });
            let fixture = open_dialog(&server, json!({
                "doctype": "Sales Order", "name": "ORDER-1", "docstatus": 1, "items": []
            }), json!([]));
            let app = &fixture.app;
            app.invoke_update_items_add();
            app.invoke_update_items_edit("item_code".into(), "CODE".into());
            std::thread::sleep(LOOKUP_DELAY + Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
            first_request.recv_timeout(Duration::from_secs(2)).unwrap();
            app.invoke_update_items_edit("uom".into(), "Boxes".into());
            release.send(()).unwrap();
            std::thread::sleep(LOOKUP_DELAY + Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
            events.until("item defaults returned before UOM conversion", || field_value(app, "item_name") == "Product");
            let pending_conversion = field_value(app, "conversion_factor");
            release.send(()).unwrap();
            assert_eq!(pending_conversion, "");
            events.until("latest conversion", || field_value(app, "conversion_factor") == "12");
            app.invoke_update_items_select(0);
            assert_eq!(field_value(app, "uom"), "Boxes");
            let requests = server.requests.lock().unwrap();
            let lookup_count = requests.iter().filter(|request| {
                matches!(request.route.strip_prefix("POST /api/method/"), Some(ITEM_DETAILS | CONVERSION))
            }).count();
            assert_eq!(lookup_count, 3);
        });
    }

    #[test]
    fn update_items_retains_failed_submission_for_retry() {
        use std::sync::atomic::{AtomicBool, Ordering};

        run_ui(|events| {
            let doc = json!({
                "doctype": "Sales Order", "name": "ORDER-1", "docstatus": 1,
                "delivery_date": "2099-02-01", "grand_total": 2,
                "items": [{
                    "name": "item-row", "item_code": "CODE", "uom": "Nos", "delivery_date": "2099-02-01",
                    "qty": 1, "rate": 2,
                }],
            });
            let mut updated = doc.clone();
            updated["grand_total"] = json!(14);
            let reject = AtomicBool::new(true);
            let server = DeskServer::new(move |request| {
                if request.route == format!("POST /api/method/{METHOD}") && reject.swap(false, Ordering::SeqCst) {
                    return DeskReply::json(json!({"exc_type": "ValidationError"})).status("417 Expectation Failed");
                }
                if request.route == "POST /api/method/frappe.desk.form.load.getdoc" {
                    return DeskReply::json(json!({"docs": [updated]}));
                }
                if request.route.starts_with("GET /api/resource/") {
                    return DeskReply::json(json!({"data": updated}));
                }
                DeskReply::json(json!({"message": {}}))
            });
            let fixture = open_dialog(&server, doc, json!([]));
            let app = &fixture.app;
            app.invoke_update_items_select(0);
            app.invoke_update_items_edit("qty".into(), "3.5".into());
            app.invoke_update_items_edit("rate".into(), "4".into());
            app.invoke_update_items_submit(false);
            assert!(app.get_frappe_form_busy());
            app.invoke_update_items_close();
            assert!(app.get_update_items_open());
            events.until("failed submission", || !app.get_frappe_form_busy());
            assert!(app.get_update_items_open());
            assert_eq!(app.get_update_items_row(), 0);
            assert_eq!(app.get_update_items_rows().row_data(0).unwrap().qty, "3.5");

            app.invoke_update_items_submit(false);
            events.until("successful retry", || {
                fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["grand_total"] == 14
            });
            assert!(!app.get_update_items_open());
            let requests = server.requests.lock().unwrap();
            let writes = requests.iter().filter(|request| request.route == format!("POST /api/method/{METHOD}"))
                .collect::<Vec<_>>();
            assert_eq!(writes.len(), 2);
            assert_eq!(writes[0].body, writes[1].body);
            let args: Value = serde_json::from_str(&writes[1].body).unwrap();
            let rows: Value = serde_json::from_str(args["trans_items"].as_str().unwrap()).unwrap();
            assert_eq!(rows[0]["qty"], 3.5);
            assert_eq!(rows[0]["rate"], 4.0);
        });
    }

    #[test]
    fn update_items_keeps_draft_when_reserved_stock_release_is_declined() {
        run_ui(|events| {
            let doc = json!({
                "doctype": "Sales Order", "name": "ORDER-1", "docstatus": 1,
                "__onload": {"has_reserved_stock": 1}, "delivery_date": "2099-02-01",
                "items": [{"name": "row-1", "item_code": "CODE", "uom": "Nos",
                    "delivery_date": "2099-02-01", "qty": 1, "rate": 2}],
            });
            let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
            let fixture = open_dialog(&server, doc, json!([]));
            let app = &fixture.app;
            app.window().set_size(slint::LogicalSize::new(1440.0, 1000.0));
            app.show().unwrap();
            app.invoke_update_items_select(0);
            app.invoke_update_items_edit("qty".into(), "5".into());
            app.invoke_update_items_submit(false);
            assert!(app.get_update_items_confirm());
            click_element(app, "No");
            assert!(!app.get_update_items_confirm());
            assert!(app.get_update_items_open());
            assert_eq!(app.get_update_items_row(), 0);
            let row = app.get_update_items_rows().row_data(0).unwrap();
            assert_eq!(row.qty.parse::<f64>().unwrap(), 5.0);
            let route = format!("POST /api/method/{METHOD}");
            assert!(!server.requests.lock().unwrap().iter().any(|request| request.route == route));

            app.invoke_update_items_submit(false);
            assert!(app.get_update_items_confirm());
            click_element(app, "Yes");
            events.until("updated items sent", || !app.get_frappe_form_busy());
            let requests = server.requests.lock().unwrap();
            let writes = requests.iter().filter(|request| request.route == route).collect::<Vec<_>>();
            assert_eq!(writes.len(), 1);
            let args: Value = serde_json::from_str(&writes[0].body).unwrap();
            assert_eq!(args["parent_doctype"], "Sales Order");
            assert_eq!(args["parent_doctype_name"], "ORDER-1");
            assert_eq!(args["child_docname"], "items");
            let rows: Value = serde_json::from_str(args["trans_items"].as_str().unwrap()).unwrap();
            assert_eq!(rows[0]["docname"], "row-1");
            assert_eq!(rows[0]["qty"], 5.0);
        });
    }

    #[test]
    fn update_items_projects_warehouse_and_finished_good_picker_choices() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                if request.route != "POST /api/method/frappe.desk.search.search_link" {
                    return DeskReply::json(json!({"message": {}}));
                }
                let args: Value = serde_json::from_str(&request.body).unwrap();
                let value = if args["doctype"] == "Warehouse" {
                    assert_eq!(args["filters"], json!({"company": "Khitmee", "is_group": 0, "disabled": 0}));
                    "Stores"
                } else {
                    assert_eq!(args["doctype"], "Item");
                    assert_eq!(args["query"], "erpnext.controllers.queries.subcontracted_item_query");
                    "FG-1"
                };
                DeskReply::json(json!({"message": [{"value": value}]}))
            });
            let fixture = open_dialog(&server, json!({
                "doctype": "Purchase Order", "name": "ORDER-1", "company": "Khitmee",
                "docstatus": 1, "is_subcontracted": 1, "items": []
            }), json!([{"fieldname": "warehouse", "label": "Warehouse"}]));
            let app = &fixture.app;
            app.invoke_update_items_add();
            for (key, target, choice) in [("warehouse", "Warehouse", "Stores"), ("fg_item", "Item", "FG-1")] {
                app.invoke_update_items_search(key.into(), target.into());
                events.until(key, || app.get_link_popup_options().iter().any(|option| option.value == choice));
                app.invoke_link_popup_option_selected(choice.into());
                assert!(!app.get_link_popup_open());
                assert_eq!(field_value(app, key), choice);
            }
            assert_eq!(app.get_update_items_rows().row_data(0).unwrap().warehouse, "Stores");
        });
    }

    #[test]
    fn update_items_sends_desk_rows_and_reloads_sales_order() {
        assert_submitted_transaction_updated("Sales Order", Some("delivery_date"));
    }

    #[test]
    fn update_items_sends_desk_rows_and_reloads_purchase_order() {
        assert_submitted_transaction_updated("Purchase Order", Some("schedule_date"));
    }

    #[test]
    fn update_items_sends_desk_rows_and_reloads_quotation() {
        assert_submitted_transaction_updated("Quotation", None);
    }

    fn assert_submitted_transaction_updated(doctype: &str, date: Option<&str>) {
        run_ui(|events| {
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
            let fixture = open_dialog(&server, doc, json!([]));
            let app = &fixture.app;
            assert_eq!(app.get_update_items_rows().row_data(0).unwrap().qty, "1");
            app.invoke_update_items_select(0);
            app.invoke_update_items_edit("qty".into(), "3.5".into());
            app.invoke_update_items_edit("rate".into(), "4".into());
            app.invoke_update_items_submit(false);
            assert!(app.get_frappe_form_busy(), "{doctype} Update Items did not submit");
            events.until(&format!("reloading {doctype}"), || {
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
        });
    }
}
