use super::*;
use crate::frappe_core::{boot::frappe_boot_user_can, form::frappe_truthy};
use crate::frappe_write::child_table::add_child_row;
use serde_json::{Value, json};
use slint::Model;

const DELIVERY_NOTE_RESERVATION_ARGS: &str = r#"{"for_reserved_stock":1}"#;
const MAPPED_DOC: &str = "frappe.model.mapper.make_mapped_doc";
const REQUEST_STOCK_ENTRY: &str = "erpnext.stock.doctype.material_request.material_request.make_stock_entry";
const REQUEST_TRANSIT: &str = "erpnext.stock.doctype.material_request.material_request.make_in_transit_stock_entry";
const REQUEST_WORK_ORDERS: &str = "erpnext.stock.doctype.material_request.material_request.raise_work_orders";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::frappe_core) enum ActionGroup {
    Create,
    Standalone,
}

enum CreatePermission {
    Target,
    CurrentForm,
    Unrestricted,
}

struct MappedAction {
    source: &'static str,
    label: &'static str,
    target: &'static str,
    group: ActionGroup,
    mapper: &'static str,
    permission: CreatePermission,
    visible: fn(&Value, &Value) -> bool,
}

const PURCHASE_RETURN: MappedAction = MappedAction {
    source: "Purchase Receipt",
    label: "Purchase Return",
    target: "Purchase Receipt",
    group: ActionGroup::Create,
    mapper: "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_return",
    permission: CreatePermission::Unrestricted,
    visible: |doc, _| !frappe_truthy(doc.get("is_return")) && doc["status"] != "Closed",
};

const fn request_action(label: &'static str, target: &'static str, mapper: &'static str,
    visible: fn(&Value, &Value) -> bool) -> MappedAction {
    MappedAction { source: "Material Request", label, target, group: ActionGroup::Create,
        mapper, permission: CreatePermission::Unrestricted, visible }
}

const MAPPED_ACTIONS: &[MappedAction] = &[
    PURCHASE_RETURN,
    request_action("Pick List", "Pick List", "erpnext.stock.doctype.material_request.material_request.create_pick_list",
        |doc, _| doc["material_request_type"] == "Material Transfer"
            && items(doc).any(|row| number(&row["stock_qty"]) > number(&row["picked_qty"]))),
    request_action("Material Transfer", "Stock Entry", REQUEST_STOCK_ENTRY,
        |doc, _| doc["material_request_type"] == "Material Transfer"),
    request_action("Material Transfer (In Transit)", "Stock Entry", REQUEST_TRANSIT,
        |doc, _| doc["material_request_type"] == "Material Transfer"),
    request_action("Issue Material", "Stock Entry", REQUEST_STOCK_ENTRY,
        |doc, _| doc["material_request_type"] == "Material Issue"),
    request_action("Material Receipt", "Stock Entry", REQUEST_STOCK_ENTRY,
        |doc, _| doc["material_request_type"] == "Customer Provided"),
    request_action("Request for Quotation", "Request for Quotation",
        "erpnext.stock.doctype.material_request.material_request.make_request_for_quotation",
        |doc, _| doc["material_request_type"] == "Purchase"),
    request_action("Supplier Quotation", "Supplier Quotation",
        "erpnext.stock.doctype.material_request.material_request.make_supplier_quotation",
        |doc, _| doc["material_request_type"] == "Purchase"),
    request_action("Work Order", "Work Order", REQUEST_WORK_ORDERS,
        |doc, _| doc["material_request_type"] == "Manufacture"),
    MappedAction {
        source: "Sales Order",
        label: "Material Request",
        target: "Material Request",
        group: ActionGroup::Create,
        mapper: "erpnext.selling.doctype.sales_order.sales_order.make_material_request",
        permission: CreatePermission::Target,
        visible: |doc, _| doc["status"] != "Closed" && doc["status"] != "On Hold"
            && !frappe_truthy(doc.get("is_subcontracted"))
            && (!frappe_truthy(doc.get("order_type"))
                || (doc["order_type"] != "Maintenance" && number(&doc["per_delivered"]) < 100.0)),
    },
    MappedAction {
        source: "Sales Invoice",
        label: "Return / Credit Note",
        target: "Sales Invoice",
        group: ActionGroup::Create,
        mapper: "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_sales_return",
        permission: CreatePermission::Target,
        visible: can_return_invoice,
    },
    MappedAction {
        source: "Sales Invoice",
        label: "Delivery Note",
        target: "Delivery Note",
        group: ActionGroup::Create,
        mapper: "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_delivery_note",
        permission: CreatePermission::Target,
        visible: |doc, _| {
            !frappe_truthy(doc.get("is_return"))
                && number(&doc["update_stock"]).trunc() != 1.0
                && !items(doc).any(|item| frappe_truthy(item.get("is_delivered_by_supplier")))
                && items(doc).any(|item| {
                    number(&item["qty"]) > number(&item["delivered_qty"])
                        && !frappe_truthy(item.get("scio_detail"))
                        && !frappe_truthy(item.get("dn_detail"))
                        && !frappe_truthy(item.get("delivered_by_supplier"))
                })
        },
    },
    MappedAction {
        source: "Delivery Note",
        label: "Sales Return",
        target: "Delivery Note",
        group: ActionGroup::Create,
        mapper: "erpnext.stock.doctype.delivery_note.delivery_note.make_sales_return",
        permission: CreatePermission::CurrentForm,
        visible: |doc, _| !frappe_truthy(doc.get("is_return")) && doc["status"] != "Closed",
    },
    MappedAction {
        source: "Delivery Note",
        label: "Credit Note",
        target: "Sales Invoice",
        group: ActionGroup::Create,
        mapper: "erpnext.stock.doctype.delivery_note.delivery_note.make_sales_invoice",
        permission: CreatePermission::Target,
        visible: |doc, _| doc["is_return"].as_f64() == Some(1.0)
            && doc["per_billed"].as_f64() != Some(100.0),
    },
    MappedAction {
        source: "Purchase Invoice",
        label: "Return / Debit Note",
        target: "Purchase Invoice",
        group: ActionGroup::Create,
        mapper: "erpnext.accounts.doctype.purchase_invoice.purchase_invoice.make_debit_note",
        permission: CreatePermission::Target,
        visible: can_return_invoice,
    },
    MappedAction {
        source: "Sales Order",
        label: "Pick List",
        target: "Pick List",
        group: ActionGroup::Create,
        mapper: "erpnext.selling.doctype.sales_order.sales_order.create_pick_list",
        permission: CreatePermission::Target,
        visible: |doc, onload| {
            doc["status"] != "Closed"
                && doc["status"] != "On Hold"
                && number(&doc["per_picked"]) < 100.0
                && number(&doc["per_delivered"]) < 100.0
                && !frappe_truthy(onload.get("has_reserved_stock"))
                && !frappe_truthy(doc.get("is_subcontracted"))
        },
    },
    MappedAction {
        source: "Stock Entry",
        label: "End Transit",
        target: "Stock Entry",
        group: ActionGroup::Standalone,
        mapper: "erpnext.stock.doctype.stock_entry.stock_entry.make_stock_in_entry",
        permission: CreatePermission::Unrestricted,
        visible: |doc, _| frappe_truthy(doc.get("add_to_transit"))
            && doc["purpose"] == "Material Transfer"
            && number(&doc["per_transferred"]) < 100.0,
    },
];

fn number(value: &Value) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).unwrap_or_default()
}

fn items(doc: &Value) -> impl Iterator<Item = &Value> {
    doc["items"].as_array().into_iter().flatten()
}

fn request_can_create(doc: &Value, boot: Option<&Value>) -> bool {
    let precision = boot.and_then(|boot| boot["sysdefaults"].get("float_precision"))
        .map_or(3.0, number).clamp(0.0, 15.0) as i32;
    let factor = 10_f64.powi(precision);
    doc["status"] != "Stopped" && (number(&doc["per_ordered"]) * factor).round() < 100.0 * factor
}

fn transit_field(warehouse: &str) -> FrappeDialogField {
    FrappeDialogField { key: "in_transit_warehouse".into(), label: "In Transit Warehouse".into(),
        fieldtype: "Link".into(), options: "Warehouse".into(), value: warehouse.into(), required: true,
        ..Default::default() }
}

pub(super) fn request_transit_event(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers,
    action: &str, value: &str) {
    if !app.get_request_transit_open() { return; }
    match action {
        "close" => {
            app.set_request_transit_open(false);
            if desk.write.state.link_popup.open {
                desk.write.dismiss_link_popup();
                sync_write_dialogs_to_ui(app, desk);
            }
        }
        "edit" => app.set_request_transit_warehouse(value.into()),
        "choose" => {
            app.set_request_transit_warehouse(value.into());
            app.set_request_transit_fields(slint_model(vec![transit_field(value)]));
        }
        "lookup" => {
            let Some(client) = state.erp_client.clone() else { return };
            desk_writes::start_link_search(app, desk, client, "in_transit_warehouse", "In Transit Warehouse",
                "Warehouse", app.get_request_transit_warehouse().as_str(), state, None);
        }
        "submit" => {
            let Some(doc) = state.frappe_current_document_payload.as_ref() else { return };
            if !visible_mapped_actions("Material Request", ActionGroup::Create, doc, &Value::Null,
                state.frappe_boot.as_ref(), false).any(|label| label == "Material Transfer (In Transit)") { return; }
            let warehouse = app.get_request_transit_warehouse();
            if warehouse.trim().is_empty() { return show_alert("In Transit Warehouse is required.", "orange"); }
            let args = json!({"source_name": state.frappe_current_document, "in_transit_warehouse": warehouse.trim()});
            app.set_request_transit_open(false);
            fetch_draft(app, state, desk, "Stock Entry", REQUEST_TRANSIT, args);
        }
        _ => {}
    }
}

pub(super) fn show_created_orders(app: &AppWindow, doctype: &str, orders: &[Value]) -> bool {
    let names: Vec<SharedString> = orders.iter().filter_map(|name| name.as_str().map(Into::into)).collect();
    if names.is_empty() { return false; }
    app.set_created_order_doctype(doctype.into());
    app.set_created_order_names(slint_model(names));
    app.set_frappe_message_title(format!("Created {doctype}{}", if orders.len() > 1 { "s" } else { "" }).into());
    app.set_frappe_message_text("".into());
    app.set_frappe_message_open(true);
    true
}

pub(in crate::frappe_core) fn delivery_note_can_invoice(doc: &Value) -> bool {
    !frappe_truthy(doc.get("is_return"))
        && number(&doc["per_returned"]) != 100.0
        && doc["status"] != "Closed"
        && number(&doc["per_billed"]) < 100.0
        && !items(doc).any(|item| frappe_truthy(item.get("against_sales_invoice")))
}

fn can_return_invoice(doc: &Value, _: &Value) -> bool {
    let outstanding = number(&doc["outstanding_amount"]);
    !frappe_truthy(doc.get("is_return"))
        && (outstanding >= 0.0 || outstanding.abs() < number(&doc["grand_total"]))
}

pub(in crate::frappe_core) fn visible_mapped_actions<'a>(
    source: &'a str,
    group: ActionGroup,
    doc: &'a Value,
    onload: &'a Value,
    boot: Option<&'a Value>,
    can_create_current: bool,
) -> impl Iterator<Item = &'static str> + 'a {
    MAPPED_ACTIONS.iter().filter(move |action| {
        action.source == source && action.group == group && number(&doc["docstatus"]) == 1.0
            && (source != "Material Request" || request_can_create(doc, boot))
            && match action.permission {
                CreatePermission::Target => frappe_boot_user_can(boot, "can_create", action.target),
                CreatePermission::CurrentForm => can_create_current,
                CreatePermission::Unrestricted => true,
            }
            && (action.visible)(doc, onload)
    }).map(|action| action.label)
}

fn mapped_doc_args(method: &str, name: &str, selected: &Value) -> Value {
    json!({"method": method, "source_name": name, "args": "", "selected_children": selected.to_string()})
}

fn selected_children(app: &AppWindow, doc: &Value) -> Value {
    let mut selected = json!({});
    for row in app.get_frappe_child_rows().iter().filter(|row| row.selected) {
        let key = row.table_key.as_str();
        let Some(name) = doc[key].get(row.row_index as usize).and_then(|item| item["name"].as_str()) else {
            continue;
        };
        if !selected[key].is_array() {
            selected[key] = json!([]);
        }
        selected[key].as_array_mut().unwrap().push(json!(name));
    }
    selected
}

#[derive(Clone, Copy)]
enum SalesOrderStatusAction {
    Close,
    Reopen,
}

impl SalesOrderStatusAction {
    const ALL: [Self; 2] = [Self::Close, Self::Reopen];
    const METHOD: &str = "erpnext.selling.doctype.sales_order.sales_order.update_status";

    fn label(self) -> &'static str {
        match self {
            Self::Close => "Close",
            Self::Reopen => "Re-open",
        }
    }

    fn visible(self, doc: &Value) -> bool {
        number(&doc["docstatus"]) == 1.0 && match self {
            Self::Close => doc["status"] != "Closed"
                && (number(&doc["per_delivered"]) < 100.0 || number(&doc["per_billed"]) < 100.0),
            Self::Reopen => doc["status"] == "Closed",
        }
    }

    fn args(self, name: &str) -> Value {
        let status = match self {
            Self::Close => "Closed",
            Self::Reopen => "Draft",
        };
        json!({"name": name, "status": status})
    }
}

pub(in crate::frappe_core) fn sales_order_status_labels(doc: &Value) -> impl Iterator<Item = &'static str> + '_ {
    SalesOrderStatusAction::ALL.into_iter().filter(|action| action.visible(doc)).map(SalesOrderStatusAction::label)
}

fn change_sales_order_status(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, action: SalesOrderStatusAction) {
    let Some(client) = state.erp_client.clone() else { return };
    let name = state.frappe_current_document.clone();
    let args = action.args(&name);
    spawn_form_write(app, desk, move || {
        client.post_method(SalesOrderStatusAction::METHOD, &args)
            .map_err(|error| friendly_message(error.as_ref()))?;
        Ok((("Sales Order".into(), name.clone()), name))
    }, move |app, state, _, result| match result {
        Ok(name) => crate::frappe_core::form::refresh_frappe_form(app, state, &name),
        Err(message) => show_alert(message, "red"),
    });
}

const ACCOUNT_VIEWS: &[&str] = &[
    "Chart of Cost Centers",
    "Opening Invoice Creation Tool",
    "Trial Balance",
    "General Ledger",
    "Balance Sheet",
    "Profit and Loss Statement",
    "Cash Flow",
    "Accounts Payable",
    "Accounts Receivable",
];

fn labels(values: &[&str]) -> slint::ModelRc<SharedString> {
    slint_model(values.iter().copied().map(SharedString::from).collect())
}

pub(in crate::frappe_core) fn project(
    app: &AppWindow,
    doctype: &str,
    meta: &Value,
    boot: Option<&Value>,
) {
    let calendars = boot
        .and_then(|boot| boot["calendars"].as_array())
        .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_else(|| {
            vec![
                "Event",
                "Holiday List",
                "Sales Order",
                "Task",
                "ToDo",
                "Work Order",
            ]
        });
    let gantt = frappe_boolish(meta.get("is_calendar_and_gantt")) || calendars.contains(&doctype);
    let mut options = vec!["List", "Report", "Dashboard"];
    if gantt {
        options.push("Gantt");
    }
    options.push("Kanban");
    if gantt || calendars.contains(&doctype) {
        options.push("Calendar");
    }
    if frappe_boolish(meta.get("is_tree")) || app.get_current_screen() == 7 {
        options.push("Tree");
    }
    if meta["image_field"]
        .as_str()
        .is_some_and(|field| !field.is_empty())
    {
        options.push("Image");
    }
    app.set_frappe_view_options(labels(&options));
    app.set_frappe_calendar_options(labels(&calendars));

    let can_import = crate::frappe_core::boot::frappe_boot_user_can(boot, "can_import", doctype);
    let can_import = can_import || (boot.is_none() && frappe_boolish(meta.get("allow_import")));
    app.set_frappe_add_options(if can_import {
        labels(&["Add manually", "Import"])
    } else {
        labels(&[])
    });

    let related = if doctype == "Account" {
        ACCOUNT_VIEWS
    } else {
        &[]
    };
    app.set_frappe_tree_related_views(labels(related));
    let mut menu = related.to_vec();
    menu.push("Print");
    app.set_frappe_tree_menu_items(labels(&menu));
}

fn report(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    name: &str,
    filters: Value,
) {
    navigate_route(app, state, desk, Route::Report { name: name.into() });
    open_report_async(
        app,
        state,
        desk,
        name,
        ReportEntry::Query,
        filters.as_object().cloned().unwrap_or_default(),
    );
}

pub(super) fn action(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    action: &str,
) {
    let doctype = active_frappe_doctype(state).to_owned();
    match action {
        "Customize Quick Filters" if app.get_current_screen() == 5 => {
            crate::frappe_core::list::open_group_field_editor(app, state);
        }
        name if name.starts_with("Settings - ") => {
            navigate_and_load(
                app,
                state,
                desk,
                Route::Form {
                    doctype: "DocType".into(),
                    name: doctype,
                },
            );
        }
        "Import" => desk_writes::open_new_form(
            app,
            state,
            desk,
            "Data Import".into(),
            Some(
                json!({"doctype": "Data Import", "reference_doctype": doctype, "import_type": "Insert New Records", "docstatus": 0}),
            ),
        ),
        "User Permissions" | "Role Permissions Manager" => {
            let target = if action == "User Permissions" {
                "User Permission"
            } else {
                "Custom DocPerm"
            };
            open_filtered_list(app, state, desk, target, vec![]);
        }
        "Chart of Cost Centers" => navigate_and_load(
            app,
            state,
            desk,
            Route::Tree {
                doctype: "Cost Center".into(),
            },
        ),
        name if ACCOUNT_VIEWS.contains(&name) && name != "Opening Invoice Creation Tool" => {
            report(
                app,
                state,
                desk,
                name,
                json!({"company": app.get_frappe_tree_company().as_str()}),
            );
        }
        _ => show_alert(format!("{action} is available in web Desk"), "orange"),
    }
}

const PAYMENT_REQUEST: &str = "erpnext.accounts.doctype.payment_request.payment_request.make_payment_request";
const AVAILABLE_PAYMENT_SCHEDULES: &str =
    "erpnext.accounts.doctype.payment_request.payment_request.get_available_payment_schedules";

pub(in crate::frappe_core) fn can_request_invoice_payment(doc: &Value, boot: Option<&Value>) -> bool {
    doc["docstatus"] == 1
        && !crate::frappe_core::form::frappe_truthy(doc.get("is_return"))
        && doc["outstanding_amount"].as_f64().or_else(|| doc["outstanding_amount"].as_str()?.parse().ok())
            .is_some_and(|amount| amount > 0.0)
        && crate::frappe_core::boot::frappe_boot_user_can(boot, "in_create", "Payment Request")
}

fn request_invoice_payment(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.clone() else { return };
    let Some(client) = state.erp_client.clone() else { return };
    let name = state.frappe_current_document.clone();
    if doc["doctype"] != "Sales Invoice" || name.is_empty()
        || !can_request_invoice_payment(&doc, state.frappe_boot.as_ref())
    {
        return;
    }
    spawn_form_operation(app, desk, move || {
        let schedules = client.post_method(AVAILABLE_PAYMENT_SCHEDULES, &json!({
            "reference_doctype": "Sales Invoice", "reference_name": name
        }))?;
        let schedules = schedules.as_array().cloned().unwrap_or_default();
        if schedules.is_empty() {
            return Ok(Vec::new());
        }
        let enabled = client.get_method("frappe.client.get_single_value", &[
            ("doctype", "Accounts Settings"), ("field", "fetch_payment_schedule_in_payment_request"),
        ])?;
        Ok(if crate::frappe_core::form::frappe_truthy(Some(&enabled)) { schedules } else { Vec::new() })
    }, move |app, state, desk, result: khitmee_erp::ErpResult<Vec<Value>>| match result {
        Ok(schedules) if schedules.is_empty() => make_invoice_payment_request(app, state, desk, &doc, None),
        Ok(schedules) => {
            let schedules = schedules.into_iter().filter(Value::is_object).map(|mut row| {
                row["__checked"] = json!(1);
                row["currency"] = doc["currency"].clone();
                row
            }).collect::<Vec<_>>();
            desk.payment_schedules = schedules;
            project_payment_schedules(app, &desk.payment_schedules);
            app.set_payment_schedule_dialog_open(true);
        }
        Err(error) => show_alert(friendly_message(error.as_ref()), "red"),
    });
}

fn project_payment_schedules(app: &AppWindow, schedules: &[Value]) {
    let fields = schedules.iter().enumerate().map(|(index, row)| {
        let text = |field| row[field].as_str().unwrap_or_default();
        let amount = row["payment_amount"].as_f64().map(|n| format!("{n:.2}")).unwrap_or_default();
        crate::FrappeDialogField {
            key: index.to_string().into(),
            label: [text("payment_term").to_owned(), text("due_date").to_owned(),
                format!("{} {amount}", text("currency"))].join(" · ").into(),
            fieldtype: "Check".into(),
            checked: row["__checked"] == 1,
            ..Default::default()
        }
    }).collect();
    app.set_payment_schedule_fields(slint_model(fields));
}

pub(super) fn update_payment_schedule(app: &AppWindow, desk: &mut FullDeskControllers, key: &str, checked: bool) {
    let Ok(index) = key.parse::<usize>() else { return };
    if let Some(row) = desk.payment_schedules.get_mut(index) {
        row["__checked"] = json!(u8::from(checked));
        project_payment_schedules(app, &desk.payment_schedules);
    }
}

pub(super) fn confirm_invoice_payment_schedules(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.clone() else { return };
    if !app.get_payment_schedule_dialog_open() {
        return;
    }
    let selected = desk.payment_schedules.iter().filter(|row| row["__checked"] == 1).cloned().collect::<Vec<_>>();
    if selected.is_empty() {
        show_alert("Please select at least one schedule.", "orange");
        return;
    }
    desk.payment_schedules.clear();
    app.set_payment_schedule_dialog_open(false);
    make_invoice_payment_request(app, state, desk, &doc, Some(selected));
}

fn make_invoice_payment_request(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, doc: &Value, schedules: Option<Vec<Value>>,
) {
    let text = |field| doc[field].as_str().unwrap_or_default();
    let mut args = json!({
        "dt": "Sales Invoice", "dn": text("name"), "recipient_id": text("contact_email"),
        "payment_request_type": "Inward", "party_type": "Customer",
        "party": text("customer"), "party_name": text("customer_name"),
    });
    if let Some(schedules) = schedules {
        args["reference_doctype"] = json!("Sales Invoice");
        args["reference_name"] = json!(text("name"));
        args["schedules"] = json!(json!(schedules).to_string());
    }
    fetch_draft(app, state, desk, "Payment Request", PAYMENT_REQUEST, args);
}


pub(in crate::frappe_core) fn stock_balance_filters(
    doctype: &str,
    name: &str,
    doc: &Value,
    boot: Option<&Value>,
) -> Option<Value> {
    if name.is_empty() {
        return None;
    }
    match doctype {
        "Item" if crate::frappe_core::form::frappe_truthy(doc.get("is_stock_item")) => {
            Some(json!({"item_code": name}))
        }
        "Warehouse" if boot.and_then(|boot| boot["allowed_reports"].get("Stock Balance")).is_some() => {
            Some(json!({"warehouse": name, "company": doc["company"]}))
        }
        _ => None,
    }
}

pub(super) fn form_action(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    action: &str,
) {
    let doctype = active_frappe_doctype(state).to_owned();
    let docname = state.frappe_current_document.clone();
    if let Some(mapped) = MAPPED_ACTIONS.iter().find(|mapped| mapped.source == doctype && mapped.label == action) {
        let Some(doc) = state.frappe_current_document_payload.as_ref() else {
            return;
        };
        if (doctype == "Material Request" || action == "Material Request")
            && !visible_mapped_actions(&doctype, ActionGroup::Create, doc, &Value::Null,
                state.frappe_boot.as_ref(), false).any(|label| label == action)
        {
            return;
        }
        if mapped.mapper == REQUEST_TRANSIT && !docname.is_empty() {
            app.set_request_transit_warehouse("".into());
            app.set_request_transit_fields(slint_model(vec![transit_field("")]));
            app.set_request_transit_open(true);
            return;
        }
        if mapped.mapper == REQUEST_WORK_ORDERS && !docname.is_empty() {
            let Some(client) = state.erp_client.clone() else { return };
            let args = json!({"material_request": docname, "company": doc["company"]});
            spawn_form_write(app, desk, move || {
                let orders = client.post_method(REQUEST_WORK_ORDERS, &args)
                    .map_err(|error| friendly_message(error.as_ref()))?;
                Ok((("Material Request".into(), docname.clone()), (docname, orders)))
            }, move |app, state, _, result| match result {
                Ok((name, orders)) => {
                    if orders.as_array().is_some_and(|orders| show_created_orders(app, "Work Order", orders)) {
                        crate::frappe_core::form::refresh_frappe_form(app, state, &name);
                    }
                }
                Err(error) => show_alert(error, "red"),
            });
            return;
        }
        if mapped.label == PURCHASE_RETURN.label {
            if !docname.is_empty() && number(&doc["docstatus"]) == 1.0 && (mapped.visible)(doc, &Value::Null) {
                if items(doc).any(|row| number(&row["rejected_qty"]) > 0.0) {
                    app.set_purchase_return_prompt_open(true);
                } else {
                    make_purchase_return(app, state, desk, false);
                }
            }
            return;
        }
        if state.frappe_form_dirty {
            show_alert("You have unsaved changes in this form. Please save before you continue.", "orange");
        } else if !docname.is_empty() && number(&doc["docstatus"]) == 1.0 {
            let args = mapped_doc_args(mapped.mapper, &docname, &selected_children(app, doc));
            fetch_draft(app, state, desk, mapped.target, MAPPED_DOC, args);
        }
        return;
    }
    if doctype == "Journal Entry" {
        let method = match action {
            "get_balance" => Some("get_balance"),
            "get_balance_for_periodic_accounting" => Some("get_balance_for_periodic_accounting"),
            _ => None,
        };
        if let Some(method) = method {
            desk_writes::journal_balance(app, state, desk, method);
            return;
        }
    }
    if doctype == "Payment Entry" && super::payment_outstanding::open(app, state, desk, action) {
        return;
    }
    if action == super::update_items::LABEL {
        super::update_items::open(app, state, desk);
        return;
    }
    if create_from_transaction(app, state, desk, action) {
        return;
    }
    let Some(document) = state.frappe_current_document_payload.as_ref() else {
        return;
    };
    if doctype == "Sales Order" {
        if let Some(status_action) = SalesOrderStatusAction::ALL.into_iter().find(|entry| entry.label() == action) {
            if !docname.is_empty() && status_action.visible(document) {
                change_sales_order_status(app, state, desk, status_action);
            }
            return;
        }
    }
    let company = document["company"].as_str().unwrap_or_default();
    let ledger_filters = if doctype == "Customer" {
        // The report controller takes the party as filter text and splits it for MultiSelectList.
        json!({"party_type": "Customer", "party": docname})
    } else {
        json!({"company": company, "voucher_no": docname})
    };
    match action {
        "Accounting Ledger" => report(app, state, desk, "General Ledger", ledger_filters),
        "Stock Ledger" => report(app, state, desk, "Stock Ledger", ledger_filters),
        "Stock Balance" => {
            if let Some(filters) = stock_balance_filters(&doctype, &docname, document, state.frappe_boot.as_ref()) {
                report(app, state, desk, "Stock Balance", filters);
            }
        }
        "Accounts Receivable" => report(app, state, desk, action, ledger_filters),
        "Quotation" | "Sales Order" | "Opportunity" | "Payment Entry" | "Pricing Rule"
        | "Bank Account"
            if doctype == "Customer" =>
        {
            let mut draft = json!({"doctype": action, "docstatus": 0});
            match action {
                "Quotation" | "Opportunity" => {
                    let party_kind = if action == "Opportunity" {
                        "opportunity_from"
                    } else {
                        "quotation_to"
                    };
                    draft[party_kind] = json!("Customer");
                    draft["party_name"] = json!(docname);
                }
                "Payment Entry" | "Bank Account" => {
                    draft["party_type"] = json!("Customer");
                    draft["party"] = json!(docname);
                }
                _ => draft["customer"] = json!(docname),
            }
            desk_writes::open_new_form(app, state, desk, action.into(), Some(draft));
        }
        "Payment Request" if doctype == "Sales Invoice" => request_invoice_payment(app, state, desk),
        _ => show_alert(format!("{action} is available in web Desk"), "orange"),
    }
}

pub(in crate::frappe_core) fn item_sources(target: &str) -> &'static [(&'static str, &'static str)] {
    match target {
        "Sales Order" => &[
            ("Quotation", "erpnext.selling.doctype.quotation.quotation.make_sales_order"),
        ],
        "Delivery Note" => &[
            ("Sales Order", "erpnext.selling.doctype.sales_order.sales_order.make_delivery_note"),
            ("Pick List", "erpnext.stock.doctype.pick_list.pick_list.create_dn_for_pick_lists"),
        ],
        "Sales Invoice" => &[
            ("Sales Order", "erpnext.selling.doctype.sales_order.sales_order.make_sales_invoice"),
            ("Quotation", "erpnext.selling.doctype.quotation.quotation.make_sales_invoice"),
            ("Timesheet", "erpnext.projects.doctype.timesheet.timesheet.make_sales_invoice"),
            ("Delivery Note", "erpnext.stock.doctype.delivery_note.delivery_note.make_sales_invoice"),
        ],
        "Purchase Order" => &[
            ("Product Bundle", "erpnext.stock.doctype.packed_item.packed_item.get_items_from_product_bundle"),
            ("Material Request", "erpnext.stock.doctype.material_request.material_request.make_purchase_order"),
            ("Supplier Quotation", "erpnext.buying.doctype.supplier_quotation.supplier_quotation.make_purchase_order"),
        ],
        "Purchase Receipt" => &[
            ("Purchase Invoice", "erpnext.accounts.doctype.purchase_invoice.purchase_invoice.make_purchase_receipt"),
            ("Purchase Order", "erpnext.buying.doctype.purchase_order.purchase_order.make_purchase_receipt"),
        ],
        "Purchase Invoice" => &[
            ("Purchase Order", "erpnext.buying.doctype.purchase_order.purchase_order.make_purchase_invoice"),
            ("Purchase Receipt", "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_invoice"),
        ],
        _ => &[],
    }
}

/// The Create menu and Connections use the same server-side transaction mappers.
pub(super) fn create_from_transaction(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    action: &str,
) -> bool {
    let source = active_frappe_doctype(state);
    let name = state.frappe_current_document.clone();
    let target = if action == "Payment" { "Payment Entry" } else { action };
    let (endpoint, args) = match (source, target) {
        ("Sales Invoice" | "Purchase Invoice", "Payment Entry") => (
            "erpnext.accounts.doctype.payment_entry.payment_entry.get_payment_entry",
            json!({"dt": source, "dn": name}),
        ),
        ("Quotation", "Sales Order")
        | ("Sales Order", "Delivery Note" | "Sales Invoice")
        | ("Delivery Note", "Sales Invoice")
        | ("Purchase Order", "Purchase Receipt" | "Purchase Invoice")
        | ("Purchase Receipt", "Purchase Invoice") => {
            let Some(method) = item_source_method(target, source) else {
                return false;
            };
            let mut args = json!({"method": method, "source_name": name});
            if (source, target) == ("Sales Order", "Delivery Note") {
                args["args"] = DELIVERY_NOTE_RESERVATION_ARGS.into();
            }
            ("frappe.model.mapper.make_mapped_doc", args)
        }
        _ => return false,
    };
    if name.is_empty() || !state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| doc["docstatus"] == 1)
    {
        show_alert(format!("Submit the {source} before creating a {target}."), "orange");
        return true;
    }
    fetch_draft(app, state, desk, target, endpoint, args);
    true
}

pub(super) fn make_purchase_return(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    rejected: bool,
) {
    if active_frappe_doctype(state) != PURCHASE_RETURN.source {
        return;
    }
    let name = &state.frappe_current_document;
    let Some(doc) = state.frappe_current_document_payload.as_ref()
        .filter(|doc| number(&doc["docstatus"]) == 1.0 && (PURCHASE_RETURN.visible)(doc, &Value::Null))
    else {
        return;
    };
    if name.is_empty() {
        return;
    }
    if !rejected && state.frappe_form_dirty {
        show_alert("You have unsaved changes in this form. Please save before you continue.", "orange");
        return;
    }
    let (endpoint, args) = if rejected {
        (
            "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_return_against_rejected_warehouse",
            json!({"source_name": name}),
        )
    } else {
        (MAPPED_DOC, mapped_doc_args(PURCHASE_RETURN.mapper, name, &selected_children(app, doc)))
    };
    fetch_draft(app, state, desk, PURCHASE_RETURN.target, endpoint, args);
}

fn item_source_method(target: &str, source: &str) -> Option<&'static str> {
    item_sources(target).iter().find_map(|&(label, method)| (label == source).then_some(method))
}

pub(super) fn item_source(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    source: &str,
    name: &str,
    quantity: &str,
) {
    let Route::NewForm { doctype } = desk.router.current() else {
        return;
    };
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    let Some(method) = item_source_method(doctype, source) else {
        return;
    };
    let Some(mut draft) = state.frappe_current_document_payload.clone() else {
        return;
    };
    let target = doctype.clone();
    let items_meta = desk_writes::grid_fields(state, "items");
    if let Some((_, child)) = &items_meta {
        desk_writes::remove_untouched_starter_row(&mut draft, "items", child);
    }
    if source == "Product Bundle" {
        let Ok(quantity) = quantity.trim().parse::<f64>() else {
            show_alert("Enter a valid quantity.", "red");
            return;
        };
        if !quantity.is_finite() || quantity <= 0.0 {
            show_alert("Enter a quantity greater than zero.", "red");
            return;
        }
        let Some((table, child)) = items_meta else {
            return;
        };
        let row = json!({
            "item_code": name, "quantity": quantity, "parenttype": target,
            "parent": draft["name"], "supplier": draft["supplier"], "currency": draft["currency"],
            "conversion_rate": draft["conversion_rate"], "price_list": draft["buying_price_list"],
            "price_list_currency": draft["price_list_currency"], "plc_conversion_rate": draft["plc_conversion_rate"],
            "company": draft["company"], "is_subcontracted": draft["is_subcontracted"],
            "transaction_date": draft["transaction_date"], "ignore_pricing_rule": draft["ignore_pricing_rule"],
            "doctype": target,
        });
        load_draft(app, state, desk, target, move |client| {
            let items = khitmee_erp::views::retry_when_busy(|| {
                client.get_method(method, &[("row", &row.to_string())])
            }).map_err(|error| friendly_message(error.as_ref()))?;
            let items = items.as_array().filter(|items| !items.is_empty())
                .ok_or_else(|| "ERPNext did not return any bundle items.".to_owned())?;
            let first = crate::frappe_write::child_row_count(&draft, "items") + 1;
            for item in items.iter().filter_map(Value::as_object) {
                let index = add_child_row(
                    &mut draft, "items", table["options"].as_str().unwrap_or_default(), Some(&child),
                );
                for (key, value) in item {
                    if !matches!(key.as_str(), "doctype" | "name" | "parent" | "parenttype" | "parentfield" | "idx")
                        && !value.is_null()
                    {
                        draft["items"][index][key] = value.clone();
                    }
                }
            }
            let last = crate::frappe_write::child_row_count(&draft, "items");
            // Bundle rates come from ERPNext pricing. A zero returned by item details
            // must go through pricing rules, just like any newly added item.
            for row in first..=last {
                let mut preview = khitmee_erp::views::retry_when_busy(|| {
                    client.preview_transaction_item_edit(&draft, row, "qty")
                }).map_err(|error| friendly_message(error.as_ref()))?;
                for key in ["__islocal", "__onload"] {
                    if let Some(value) = draft.get(key) {
                        preview[key] = value.clone();
                    }
                }
                draft = preview;
            }
            Ok(draft)
        });
        return;
    }
    let mut args = json!({
        "method": method, "source_names": json!([name]).to_string(), "target_doc": draft.to_string(),
    });
    match (target.as_str(), source) {
        ("Delivery Note", "Sales Order") => args["args"] = DELIVERY_NOTE_RESERVATION_ARGS.into(),
        ("Delivery Note", "Pick List") => args["args"] = json!({"customer": draft["customer"]}).to_string().into(),
        _ => {}
    }
    fetch_draft(
        app,
        state,
        desk,
        &target,
        "frappe.model.mapper.map_docs",
        args,
    );
}

fn fetch_draft(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    target: &str,
    endpoint: &'static str,
    args: Value,
) {
    load_draft(app, state, desk, target.to_owned(), move |client| {
        client
            .post_method(endpoint, &args)
            .map_err(|error| friendly_message(error.as_ref()))
    });
}

fn load_draft(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    target: String,
    load: impl FnOnce(khitmee_erp::ErpClient) -> Result<Value, String> + Send + 'static,
) {
    let Some(client) = state.erp_client.clone() else {
        return;
    };
    if !desk.form_draft.begin_operation() {
        return;
    }
    app.set_frappe_form_busy(true);
    let view = FormView::capture(desk, app.get_current_screen());
    let current_document = state.frappe_current_document_payload.clone();
    spawn_erp(
        app.as_weak(),
        move || load(client),
        move |app, result| {
            with_desk_state(|state, desk| {
                if !view.is_current(desk, app.get_current_screen()) {
                    return;
                }
                desk.form_draft.pending.set(false);
                app.set_frappe_form_busy(false);
                if state.frappe_current_document_payload != current_document {
                    show_alert(
                        "The form changed. Run the action again to use the current values.",
                        "orange",
                    );
                    return;
                }
                match result {
                    Ok(mut response) if response["doctype"] == target
                        && response["docstatus"].as_i64().unwrap_or(0) == 0 =>
                    {
                        if let Some(name) = saved_mapped_draft_name(&response) {
                            navigate_and_load(&app, state, desk, Route::Form {
                                doctype: target,
                                name: name.to_owned(),
                            });
                            return;
                        }
                        // Server mappers can return a document without a client-side local name.
                        // Give it a draft identity so form loading preserves the mapped values.
                        response["__islocal"] = json!(1);
                        response["__unsaved"] = json!(1);
                        if response["name"].as_str().is_none_or(str::is_empty) {
                            response["name"] = khitmee_erp::write_path::local_doc_name(&target, 1).into();
                        }
                        desk_writes::open_new_form(
                            &app,
                            state,
                            desk,
                            target,
                            Some(response),
                        );
                    }
                    Ok(_) => show_alert("ERPNext did not return a draft document", "red"),
                    Err(error) => show_alert(error, "red"),
                }
            });
        },
    );
}

fn saved_mapped_draft_name(response: &Value) -> Option<&str> {
    response["name"].as_str().filter(|name| {
        !name.is_empty() && !frappe_boolish(response.get("__islocal"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, run_ui};

    #[test]
    fn mapped_actions_render_and_send_desk_mapper_arguments() {
        const ROUTE: &str = "POST /api/method/frappe.model.mapper.make_mapped_doc";
        let cases = [
            ("Sales Invoice", "Return / Credit Note", "Sales Invoice",
             "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_sales_return",
             json!({"outstanding_amount": 10}), json!({"is_return": 1})),
            ("Sales Invoice", "Delivery Note", "Delivery Note",
             "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_delivery_note",
             json!({"items": [{"qty": 5, "delivered_qty": 3}]}), json!({"update_stock": 1})),
            ("Delivery Note", "Sales Return", "Delivery Note",
             "erpnext.stock.doctype.delivery_note.delivery_note.make_sales_return",
             json!({"status": "Completed"}), json!({"status": "Closed"})),
            ("Delivery Note", "Credit Note", "Sales Invoice",
             "erpnext.stock.doctype.delivery_note.delivery_note.make_sales_invoice",
             json!({"is_return": 1, "per_billed": 99.9}), json!({"per_billed": 100.0})),
            ("Purchase Invoice", "Return / Debit Note", "Purchase Invoice",
             "erpnext.accounts.doctype.purchase_invoice.purchase_invoice.make_debit_note",
             json!({"outstanding_amount": -5, "grand_total": 10}), json!({"outstanding_amount": -10})),
            ("Sales Order", "Pick List", "Pick List",
             "erpnext.selling.doctype.sales_order.sales_order.create_pick_list",
             json!({"per_delivered": 99.9}), json!({"__onload": {"has_reserved_stock": true}})),
            ("Stock Entry", "End Transit", "Stock Entry",
             "erpnext.stock.doctype.stock_entry.stock_entry.make_stock_in_entry",
             json!({"add_to_transit": 1, "purpose": "Material Transfer", "per_transferred": 1}),
             json!({"per_transferred": 100})),
            ("Material Request", "Pick List", "Pick List",
             "erpnext.stock.doctype.material_request.material_request.create_pick_list",
             json!({"material_request_type": "Material Transfer", "items": [{"stock_qty": 5, "picked_qty": 3}]}),
             json!({"items": [{"stock_qty": 5, "picked_qty": 5}]})),
            ("Material Request", "Material Transfer", "Stock Entry",
             "erpnext.stock.doctype.material_request.material_request.make_stock_entry",
             json!({"material_request_type": "Material Transfer"}), json!({"status": "Stopped"})),
            ("Material Request", "Issue Material", "Stock Entry",
             "erpnext.stock.doctype.material_request.material_request.make_stock_entry",
             json!({"material_request_type": "Material Issue"}), json!({"per_ordered": 100})),
            ("Material Request", "Material Receipt", "Stock Entry",
             "erpnext.stock.doctype.material_request.material_request.make_stock_entry",
             json!({"material_request_type": "Customer Provided"}), json!({"material_request_type": "Purchase"})),
            ("Material Request", "Request for Quotation", "Request for Quotation",
             "erpnext.stock.doctype.material_request.material_request.make_request_for_quotation",
             json!({"material_request_type": "Purchase"}), json!({"per_ordered": 100})),
            ("Material Request", "Supplier Quotation", "Supplier Quotation",
             "erpnext.stock.doctype.material_request.material_request.make_supplier_quotation",
             json!({"material_request_type": "Purchase"}), json!({"status": "Stopped"})),
            ("Sales Order", "Material Request", "Material Request",
             "erpnext.selling.doctype.sales_order.sales_order.make_material_request",
             json!({"order_type": "Sales", "per_delivered": 50}), json!({"status": "On Hold"})),
        ];

        run_ui(|events| {
            for (source, label, target, method, fields, hidden) in cases {
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    ROUTE => DeskReply::json(json!({"message": {
                        "doctype": target, "name": "new-mapped-1", "docstatus": 0, "__islocal": 1
                    }})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: source.into(),
                    name: "SOURCE-1".into(),
                });
                let app = &fixture.app;
                let meta = |doctype: &str| json!({"docs": [
                    {"doctype": "DocType", "name": doctype, "fields": []}
                ]});
                let mut doc = json!({"doctype": source, "name": "SOURCE-1", "docstatus": 1});
                doc.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![source.into(), target.into()];
                    state.frappe_current_document = "SOURCE-1".into();
                    state.frappe_metadata.insert(source.into(), meta(source));
                    state.frappe_metadata.insert(target.into(), meta(target));
                    state.frappe_boot = Some(json!({"user": {"name": "Administrator", "can_create": [target]}}));
                    state.desk_loads.form_extras = Some(Default::default());
                    let mut hidden_doc = doc.clone();
                    hidden_doc.as_object_mut().unwrap().extend(hidden.as_object().unwrap().clone());
                    state.frappe_current_document_payload = Some(hidden_doc);
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                let rendered = || app.get_frappe_form_create_actions().iter()
                    .chain(app.get_frappe_form_custom_buttons().iter()).any(|item| item == label);
                assert!(!rendered(), "{source}: {label}");
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_current_document_payload = Some(doc);
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert!(rendered(), "{source}: {label}");
                if label == "Credit Note" {
                    assert!(!app.get_frappe_form_create_actions().iter().any(|item| item == "Sales Invoice"));
                }
                assert!(server.requests.lock().unwrap().iter().all(|request| request.route != ROUTE));
                app.invoke_frappe_action_selected(label.into());
                events.until(label, || matches!(
                    fixture.desk.borrow().router.current(), Route::NewForm { doctype } if doctype == target
                ));
                let requests = server.requests.lock().unwrap();
                let mapper = requests.iter().filter(|request| request.route == ROUTE).collect::<Vec<_>>();
                assert_eq!(mapper.len(), 1);
                assert_eq!(serde_json::from_str::<Value>(&mapper[0].body).unwrap(), json!({
                    "method": method, "source_name": "SOURCE-1", "args": "", "selected_children": "{}"
                }));
            }
        });
    }

    #[test]
    fn material_request_in_transit_filters_warehouses_and_opens_mapped_stock_entry() {
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                "POST /api/method/frappe.desk.search.search_link" => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args["doctype"], "Warehouse");
                    assert_eq!(args["filters"], json!({"company": "Test Co", "is_group": 0, "warehouse_type": "Transit"}));
                    DeskReply::json(json!({"message": [{"value": "Transit Warehouse"}]}))
                }
                "POST /api/method/erpnext.stock.doctype.material_request.material_request.make_in_transit_stock_entry" => {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(),
                        json!({"source_name": "MR-1", "in_transit_warehouse": "Transit Warehouse"}));
                    DeskReply::json(json!({"message": {"doctype": "Stock Entry", "name": "new-stock-entry-1",
                        "docstatus": 0, "__islocal": 1, "add_to_transit": 1, "to_warehouse": "Transit Warehouse"}}))
                }
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Material Request".into(), name: "MR-1".into() });
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Material Request".into(), "Stock Entry".into()];
                state.frappe_current_document = "MR-1".into();
                state.frappe_metadata.insert("Stock Entry".into(), json!({"docs": [
                    {"doctype": "DocType", "name": "Stock Entry", "fields": []}
                ]}));
                state.frappe_current_document_payload = Some(json!({"doctype": "Material Request", "name": "MR-1",
                    "docstatus": 1, "material_request_type": "Material Transfer", "company": "Test Co"}));
            }
            app.invoke_frappe_action_selected("Material Transfer (In Transit)".into());
            assert!(app.get_request_transit_open());
            app.invoke_request_transit_event("lookup".into(), "".into());
            events.until("transit warehouses", || app.get_link_popup_options().row_count() == 1);
            app.invoke_link_popup_option_selected("Transit Warehouse".into());
            app.invoke_request_transit_event("submit".into(), "".into());
            events.until("in-transit Stock Entry", || fixture.state.borrow().frappe_current_document_payload
                .as_ref().is_some_and(|doc| doc["add_to_transit"] == 1 && doc["to_warehouse"] == "Transit Warehouse"));
            assert!(!app.get_request_transit_open());
        });
    }

    #[test]
    fn material_request_work_order_sends_source_and_company_then_reloads() {
        run_ui(|events| {
            const MAKE: &str = "POST /api/method/erpnext.stock.doctype.material_request.material_request.raise_work_orders";
            let updated = json!({"name": "MR-1", "doctype": "Material Request", "docstatus": 1,
                "material_request_type": "Manufacture", "status": "Ordered", "per_ordered": 100});
            let server = DeskServer::new(move |request| match request.route.as_str() {
                MAKE => {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(),
                        json!({"material_request": "MR-1", "company": "Test Co"}));
                    DeskReply::json(json!({"message": ["WO-1"]}))
                }
                "GET /api/resource/Material%20Request/MR-1" => DeskReply::json(json!({"data": updated})),
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Material Request".into(), name: "MR-1".into() });
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Material Request".into()];
                state.frappe_current_document = "MR-1".into();
                state.frappe_metadata.insert("Material Request".into(), json!({"docs": [
                    {"doctype": "DocType", "name": "Material Request", "fields": []}
                ]}));
                state.frappe_current_document_payload = Some(json!({"doctype": "Material Request", "name": "MR-1", "docstatus": 1,
                    "material_request_type": "Manufacture", "company": "Test Co", "status": "Pending"}));
                state.desk_loads.form_extras = Some(Default::default());
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            assert!(app.get_frappe_form_create_actions().iter().any(|label| label == "Work Order"));
            app.invoke_frappe_action_selected("Work Order".into());
            events.until("reloaded Material Request", || fixture.state.borrow().frappe_current_document_payload
                .as_ref().is_some_and(|doc| doc["status"] == "Ordered"));
            assert!(!app.get_frappe_form_create_actions().iter().any(|label| label == "Work Order"));
            assert_eq!(app.get_created_order_names().row_data(0).unwrap(), "WO-1");
            assert!(app.get_frappe_message_open());
            app.invoke_created_order_picked("WO-1".into());
            assert_eq!(fixture.desk.borrow().router.current(), &Route::Form { doctype: "Work Order".into(), name: "WO-1".into() });
        });
    }

    #[test]
    fn sales_order_status_actions_send_desk_status_and_reload() {
        run_ui(|events| {
            for (label, before, after) in [("Close", "On Hold", "Closed"), ("Re-open", "Closed", "Draft")] {
                const UPDATE: &str = "POST /api/method/erpnext.selling.doctype.sales_order.sales_order.update_status";
                let result = json!({"name": "SO-1", "doctype": "Sales Order", "docstatus": 1, "status": after});
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    "POST /api/method/frappe.desk.form.load.getdoc" => DeskReply::json(json!({"docs": [result]})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Sales Order".into(), name: "SO-1".into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Sales Order".into()];
                    state.frappe_current_document = "SO-1".into();
                    state.frappe_metadata.insert("Sales Order".into(), json!({"docs": [
                        {"doctype": "DocType", "name": "Sales Order", "fields": []}
                    ]}));
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": "Sales Order", "name": "SO-1", "docstatus": 1, "status": before
                    }));
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    assert_eq!(app.get_frappe_form_status_actions().row_count(), 0);
                    state.frappe_boot = Some(json!({"user": {"name": "Administrator"}}));
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert_eq!(app.get_frappe_form_status_actions().row_data(0).unwrap(), label);
                app.invoke_frappe_action_selected(label.into());
                events.until(label, || fixture.state.borrow().frappe_current_document_payload
                    .as_ref().is_some_and(|doc| doc["status"] == after));
                let requests = server.requests.lock().unwrap();
                let writes = requests.iter().filter(|request| request.route == UPDATE).collect::<Vec<_>>();
                assert_eq!(writes.len(), 1);
                assert_eq!(serde_json::from_str::<Value>(&writes[0].body).unwrap(),
                    json!({"name": "SO-1", "status": after}));
            }
        });
    }

    #[test]
    fn payment_request_uses_the_invoice_and_selected_payment_schedules() {
        const LOOKUP: &str = "POST /api/method/erpnext.accounts.doctype.payment_request.payment_request.get_available_payment_schedules";
        const MAKE: &str = "POST /api/method/erpnext.accounts.doctype.payment_request.payment_request.make_payment_request";
        run_ui(|events| {
            for mode in ["no schedules", "disabled", "selected"] {
                let schedules = json!([
                    {"name": "TERM-1", "payment_term": "Now", "payment_amount": 30, "due_date": "2026-12-09"},
                    {"name": "TERM-2", "payment_term": "Later", "payment_amount": 70, "due_date": "2026-12-20"}
                ]);
                let rows = schedules.clone();
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    LOOKUP => DeskReply::json(json!({"message": if mode == "no schedules" { json!([]) } else { rows.clone() }})),
                    "GET /api/method/frappe.client.get_single_value?doctype=Accounts+Settings&field=fetch_payment_schedule_in_payment_request" => {
                        DeskReply::json(json!({"message": u8::from(mode == "selected")}))
                    }
                    MAKE => DeskReply::json(json!({"message": {
                        "doctype": "Payment Request", "name": "new-request-1", "docstatus": 0, "__islocal": 1
                    }})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Sales Invoice".into(), name: "INV-1".into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Sales Invoice".into(), "Payment Request".into()];
                    state.frappe_current_document = "INV-1".into();
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": "Sales Invoice", "name": "INV-1", "docstatus": 1, "outstanding_amount": 100,
                        "customer": "CUST-1", "customer_name": "Example", "contact_email": "accounts@example.test",
                        "currency": "USD"
                    }));
                    for doctype in ["Sales Invoice", "Payment Request"] {
                        state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                            {"doctype": "DocType", "name": doctype, "fields": []}
                        ]}));
                    }
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    assert_eq!(app.get_frappe_form_create_actions().row_count(), 0);
                    state.frappe_boot = Some(json!({"user": {"in_create": ["Payment Request"]}}));
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert_eq!(app.get_frappe_form_create_actions().row_data(0).unwrap(), "Payment Request");
                assert!(server.requests.lock().unwrap().iter().all(|request| !matches!(request.route.as_str(), LOOKUP | MAKE)));
                app.invoke_frappe_action_selected("Payment Request".into());
                if mode == "selected" {
                    events.until("schedule selection", || app.get_payment_schedule_dialog_open());
                    assert!(app.get_payment_schedule_fields().row_data(0).unwrap().checked);
                    app.invoke_payment_schedule_toggled("0".into(), false);
                    app.invoke_payment_schedule_confirmed();
                }
                events.until("Payment Request draft", || matches!(
                    fixture.desk.borrow().router.current(), Route::NewForm { doctype } if doctype == "Payment Request"
                ));
                let requests = server.requests.lock().unwrap();
                let lookup = requests.iter().find(|request| request.route == LOOKUP).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&lookup.body).unwrap(), json!({
                    "reference_doctype": "Sales Invoice", "reference_name": "INV-1"
                }));
                let make = requests.iter().find(|request| request.route == MAKE).unwrap();
                let mut expected = json!({
                    "dt": "Sales Invoice", "dn": "INV-1", "recipient_id": "accounts@example.test",
                    "payment_request_type": "Inward", "party_type": "Customer",
                    "party": "CUST-1", "party_name": "Example"
                });
                if mode == "selected" {
                    let mut row = schedules[1].clone();
                    row["__checked"] = json!(1);
                    row["currency"] = json!("USD");
                    expected["reference_doctype"] = json!("Sales Invoice");
                    expected["reference_name"] = json!("INV-1");
                    expected["schedules"] = json!(json!([row]).to_string());
                }
                assert_eq!(serde_json::from_str::<Value>(&make.body).unwrap(), expected);
            }
        });
    }

    #[test]
    fn purchase_return_chooses_the_desk_mapper_for_the_selected_warehouse() {
        const MAPPED: &str = "POST /api/method/frappe.model.mapper.make_mapped_doc";
        const REJECTED: &str = "POST /api/method/erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_return_against_rejected_warehouse";
        run_ui(|events| {
            for (rejected_qty, use_rejected) in [(0, false), (2, false), (2, true)] {
                let server = DeskServer::new(|request| match request.route.as_str() {
                    MAPPED | REJECTED => DeskReply::json(json!({"message": {
                        "doctype": "Purchase Receipt", "name": "new-return-1",
                        "docstatus": 0, "__islocal": 1, "is_return": 1, "return_against": "PR-1"
                    }})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Purchase Receipt".into(), name: "PR-1".into(),
                });
                let app = &fixture.app;
                let render = |status: &str| {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Purchase Receipt".into()];
                    state.frappe_current_document = "PR-1".into();
                    state.frappe_metadata.insert("Purchase Receipt".into(), json!({"docs": [
                        {"doctype": "DocType", "name": "Purchase Receipt", "fields": []}
                    ]}));
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": "Purchase Receipt", "name": "PR-1", "docstatus": 1,
                        "status": status, "items": [{"rejected_qty": rejected_qty}]
                    }));
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                };
                render("Closed");
                assert!(!app.get_frappe_form_create_actions().iter().any(|x| x == "Purchase Return"));
                render("Completed");
                assert!(app.get_frappe_form_create_actions().iter().any(|x| x == "Purchase Return"));
                app.invoke_frappe_action_selected("Purchase Return".into());
                assert_eq!(app.get_purchase_return_prompt_open(), rejected_qty > 0);
                if rejected_qty > 0 {
                    assert!(server.requests.lock().unwrap().iter().all(|request| !matches!(request.route.as_str(), MAPPED | REJECTED)));
                    app.invoke_purchase_return_decided(use_rejected);
                }
                events.until("return draft", || matches!(
                    fixture.desk.borrow().router.current(), Route::NewForm { doctype } if doctype == "Purchase Receipt"
                ));
                let requests = server.requests.lock().unwrap();
                let calls = requests.iter().filter(|request| matches!(request.route.as_str(), MAPPED | REJECTED))
                    .collect::<Vec<_>>();
                assert_eq!(calls.len(), 1);
                let (route, args) = if use_rejected {
                    (REJECTED, json!({"source_name": "PR-1"}))
                } else {
                    (MAPPED, json!({
                        "method": "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_return",
                        "source_name": "PR-1", "args": "", "selected_children": "{}"
                    }))
                };
                assert_eq!(calls[0].route, route);
                assert_eq!(serde_json::from_str::<Value>(&calls[0].body).unwrap(), args);
            }
        });
    }

    #[test]
    fn stock_balance_form_views_run_the_report_with_desk_route_filters() {
        const RUN: &str = "POST /api/method/frappe.desk.query_report.run";
        run_ui(|events| {
            for (doctype, doc_fields, boot) in [
                ("Item", json!({"is_stock_item": 1}), json!({})),
                ("Warehouse", json!({"company": "ACME"}), json!({"allowed_reports": {"Stock Balance": {}}})),
            ] {
                let server = DeskServer::new(|request| match request.route.as_str() {
                    "POST /api/method/frappe.client.get" => DeskReply::json(json!({"message": {
                        "name": "Stock Balance", "report_type": "Script Report", "ref_doctype": "Stock Ledger Entry",
                        "filters": [
                            {"fieldname": "company", "fieldtype": "Link", "options": "Company"},
                            {"fieldname": "item_code", "fieldtype": "MultiSelectList", "options": "Item"},
                            {"fieldname": "warehouse", "fieldtype": "MultiSelectList", "options": "Warehouse"}
                        ]
                    }})),
                    RUN => DeskReply::json(json!({"message": {"result": [], "columns": []}})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: doctype.into(), name: "SOURCE-1".into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into()];
                    state.frappe_current_document = "SOURCE-1".into();
                    state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                        {"doctype": "DocType", "name": doctype, "fields": []}
                    ]}));
                    state.frappe_current_document_payload = Some(json!({"doctype": doctype, "name": "SOURCE-1"}));
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    assert_eq!(app.get_frappe_form_view_actions().row_count(), 0);
                    state.frappe_boot = Some(boot);
                    state.frappe_current_document_payload.as_mut().unwrap().as_object_mut().unwrap()
                        .extend(doc_fields.as_object().unwrap().clone());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert_eq!(app.get_frappe_form_view_actions().row_data(0).unwrap(), "Stock Balance");
                assert!(server.requests.lock().unwrap().iter().all(|request| request.route != RUN));
                app.invoke_frappe_action_selected("Stock Balance".into());
                events.until("Stock Balance report request", || {
                    server.requests.lock().unwrap().iter().any(|request| request.route == RUN)
                });
                assert!(matches!(fixture.desk.borrow().router.current(), Route::Report { name } if name == "Stock Balance"));
                let requests = server.requests.lock().unwrap();
                let run = requests.iter().find(|request| request.route == RUN).unwrap();
                let expected = if doctype == "Item" {
                    json!({"item_code": ["SOURCE-1"]})
                } else {
                    json!({"warehouse": ["SOURCE-1"], "company": "ACME"})
                };
                let body: Value = serde_json::from_str(&run.body).unwrap();
                assert_eq!(body["report_name"], "Stock Balance");
                assert_eq!(body["filters"], expected);
            }
        });
    }


    #[test]
    fn a_saved_mapping_keeps_its_document_identity() {
        assert_eq!(
            saved_mapped_draft_name(&json!({"name": "MAT-DN-00001", "docstatus": 0})),
            Some("MAT-DN-00001")
        );
        assert_eq!(
            saved_mapped_draft_name(&json!({"name": "new-delivery-note-1", "__islocal": 1})),
            None
        );
        assert_eq!(saved_mapped_draft_name(&json!({"docstatus": 0})), None);
    }

    #[test]
    fn mapping_drops_only_an_untouched_local_starter_row() {
        let child = json!({"fields": [
            {"fieldname": "item_code", "reqd": 1},
            {"fieldname": "qty", "in_list_view": 1},
            {"fieldname": "conversion_factor", "fieldtype": "Float", "default": "1", "reqd": 1},
            {"fieldname": "amount", "in_list_view": 1, "read_only": 1}
        ]});
        let empty = json!({"__islocal": 1, "item_code": "", "qty": 0, "conversion_factor": 1.0, "amount": 100});
        let mut doc = json!({"items": [empty.clone()]});
        desk_writes::remove_untouched_starter_row(&mut doc, "items", &child);
        assert_eq!(doc["items"], json!([]));

        for rows in [
            json!([{"item_code": ""}]),
            json!([{"__islocal": 1, "qty": 2}]),
            json!([{"__islocal": 1, "conversion_factor": 2.0}]),
            json!([{"__islocal": 1, "item_code": "SKU"}]),
            json!([empty.clone(), empty]),
        ] {
            let mut doc = json!({"items": rows});
            desk_writes::remove_untouched_starter_row(&mut doc, "items", &child);
            assert_eq!(doc["items"], rows);
        }
    }
}
