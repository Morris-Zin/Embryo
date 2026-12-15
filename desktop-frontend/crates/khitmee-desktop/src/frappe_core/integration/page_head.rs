use super::*;
use crate::frappe_core::{boot::frappe_boot_user_can, form::frappe_truthy};
use crate::frappe_write::child_table::add_child_row;
use serde_json::{Value, json};
use slint::Model;
use std::collections::HashMap;

const DELIVERY_NOTE_RESERVATION_ARGS: &str = r#"{"for_reserved_stock":1}"#;
pub(super) const MAPPED_DOC: &str = "frappe.model.mapper.make_mapped_doc";
const REQUEST_STOCK_ENTRY: &str = "erpnext.stock.doctype.material_request.material_request.make_stock_entry";
const REQUEST_TRANSIT: &str = "erpnext.stock.doctype.material_request.material_request.make_in_transit_stock_entry";
const REQUEST_WORK_ORDERS: &str = "erpnext.stock.doctype.material_request.material_request.raise_work_orders";
pub(super) const EXPIRED_BATCHES: &str = "Expired Batches";
const PRODUCT_BUNDLE_ITEMS: &str = "erpnext.stock.doctype.packed_item.packed_item.get_items_from_product_bundle";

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
    visible: |doc, _| purchase_receipt_open(doc),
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
        source: "Purchase Invoice",
        label: "Purchase Receipt",
        target: "Purchase Receipt",
        group: ActionGroup::Create,
        mapper: "erpnext.accounts.doctype.purchase_invoice.purchase_invoice.make_purchase_receipt",
        permission: CreatePermission::Target,
        visible: |doc, _| number(&doc["per_received"]) < 100.0
            && number(&doc["update_stock"]) == 0.0,
    },
    MappedAction {
        source: "Purchase Receipt",
        label: "Purchase Invoice",
        target: "Purchase Invoice",
        group: ActionGroup::Create,
        mapper: "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_invoice",
        permission: CreatePermission::Unrestricted,
        visible: |doc, _| purchase_receipt_open(doc) && number(&doc["per_billed"]) < 100.0,
    },
    MappedAction {
        source: "Purchase Receipt",
        label: "Debit Note",
        target: "Purchase Invoice",
        group: ActionGroup::Create,
        mapper: "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_invoice",
        permission: CreatePermission::Unrestricted,
        visible: |doc, _| number(&doc["is_return"]) == 1.0 && number(&doc["per_billed"]) != 100.0,
    },
    MappedAction {
        source: "Purchase Receipt",
        label: "Delivery Note",
        target: "Delivery Note",
        group: ActionGroup::Create,
        mapper: "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_inter_company_delivery_note",
        permission: CreatePermission::Unrestricted,
        visible: |doc, _| frappe_truthy(doc.get("is_internal_supplier"))
            && !frappe_truthy(doc.get("inter_company_reference")),
    },
    MappedAction {
        source: "Purchase Receipt",
        label: "Make Stock Entry",
        target: "Stock Entry",
        group: ActionGroup::Create,
        mapper: "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_stock_entry",
        permission: CreatePermission::Unrestricted,
        visible: |doc, _| purchase_receipt_open(doc),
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

pub(in crate::frappe_core) const RECEIVED_STOCK_ENTRIES: &str = "Received Stock Entries";

pub(in crate::frappe_core) fn can_view_received_stock_entries(doc: &Value) -> bool {
    doc["doctype"] == "Stock Entry" && doc["docstatus"] == 1 && number(&doc["per_transferred"]) > 0.0
}

pub(super) fn request_can_create(doc: &Value, boot: Option<&Value>) -> bool {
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
            if state.frappe_form_dirty {
                return show_alert("You have unsaved changes in this form. Please save before you continue.", "orange");
            }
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

fn purchase_receipt_open(doc: &Value) -> bool {
    !frappe_truthy(doc.get("is_return")) && doc["status"] != "Closed"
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

pub(super) fn mapped_doc_args(method: &str, name: &str, selected: &Value) -> Value {
    json!({"method": method, "source_name": name, "args": "", "selected_children": selected.to_string()})
}

pub(super) fn selected_children(app: &AppWindow, doc: &Value) -> Value {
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

#[derive(Clone, Copy)]
enum MaterialRequestStatusAction {
    Stop,
    Reopen,
}

impl MaterialRequestStatusAction {
    const ALL: [Self; 2] = [Self::Stop, Self::Reopen];
    const METHOD: &str = "erpnext.stock.doctype.material_request.material_request.update_status";

    fn label(self) -> &'static str {
        match self {
            Self::Stop => "Stop",
            Self::Reopen => "Re-open",
        }
    }

    fn visible(self, doc: &Value, boot: Option<&Value>) -> bool {
        if number(&doc["docstatus"]) != 1.0 {
            return false;
        }
        match self {
            Self::Stop => {
                let precision = boot.and_then(|boot| boot["sysdefaults"].get("float_precision"))
                    .map_or(3.0, number).clamp(0.0, 15.0) as i32;
                let factor = 10_f64.powi(precision);
                doc["status"] != "Stopped" && (number(&doc["per_received"]) * factor).round() < 100.0 * factor
            }
            Self::Reopen => doc["status"] == "Stopped",
        }
    }

    fn args(self, name: &str) -> Value {
        let status = match self {
            Self::Stop => "Stopped",
            Self::Reopen => "Submitted",
        };
        json!({"name": name, "status": status})
    }
}

pub(in crate::frappe_core) fn material_request_status_labels<'a>(
    doc: &'a Value,
    boot: Option<&'a Value>,
) -> impl Iterator<Item = &'static str> + 'a {
    MaterialRequestStatusAction::ALL.into_iter()
        .filter(move |action| action.visible(doc, boot))
        .map(MaterialRequestStatusAction::label)
}

fn change_material_request_status(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, action: MaterialRequestStatusAction) {
    let Some(client) = state.erp_client.clone() else { return };
    let name = state.frappe_current_document.clone();
    let args = action.args(&name);
    spawn_form_write(app, desk, move || {
        client.post_method(MaterialRequestStatusAction::METHOD, &args)
            .map_err(|error| friendly_message(error.as_ref()))?;
        Ok((("Material Request".into(), name.clone()), name))
    }, move |app, state, _, result| match result {
        Ok(name) => crate::frappe_core::form::refresh_frappe_form(app, state, &name),
        Err(message) => show_alert(message, "red"),
    });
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

pub(in crate::frappe_core) fn can_create_landed_cost_voucher(doc: &Value, boot: Option<&Value>) -> bool {
    doc["docstatus"] == 1 && match doc["doctype"].as_str() {
        Some("Purchase Receipt") => true,
        Some("Purchase Invoice") => frappe_truthy(doc.get("update_stock"))
            && frappe_boot_user_can(boot, "can_create", "Landed Cost Voucher"),
        _ => false,
    }
}

pub(in crate::frappe_core) fn can_request_invoice_payment(doc: &Value, boot: Option<&Value>) -> bool {
    doc["docstatus"] == 1
        && !frappe_truthy(doc.get("is_return"))
        && (doc["doctype"] != "Purchase Invoice" || !frappe_truthy(doc.get("on_hold")))
        && doc["outstanding_amount"].as_f64().or_else(|| doc["outstanding_amount"].as_str()?.parse().ok())
            .is_some_and(|amount| amount > 0.0)
        && crate::frappe_core::boot::frappe_boot_user_can(boot, "in_create", "Payment Request")
}

fn request_invoice_payment(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.clone() else { return };
    let Some(client) = state.erp_client.clone() else { return };
    let name = state.frappe_current_document.clone();
    let doctype = match doc["doctype"].as_str() {
        Some("Sales Invoice") => "Sales Invoice",
        Some("Purchase Invoice") => "Purchase Invoice",
        _ => return,
    };
    if name.is_empty() || !can_request_invoice_payment(&doc, state.frappe_boot.as_ref())
    {
        return;
    }
    spawn_form_operation(app, desk, move || {
        let schedules = client.post_method(AVAILABLE_PAYMENT_SCHEDULES, &json!({
            "reference_doctype": doctype, "reference_name": name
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
    let doctype = text("doctype");
    let (direction, party_type, party, party_name) = if doctype == "Purchase Invoice" {
        ("Outward", "Supplier", "supplier", "supplier_name")
    } else {
        ("Inward", "Customer", "customer", "customer_name")
    };
    let mut args = json!({
        "dt": doctype, "dn": text("name"), "recipient_id": text("contact_email"),
        "payment_request_type": direction, "party_type": party_type,
        "party": text(party), "party_name": text(party_name),
    });
    if let Some(schedules) = schedules {
        args["reference_doctype"] = json!(doctype);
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
    if super::party_groups::invoke(app, state, desk, action) {
        return;
    }
    let doctype = active_frappe_doctype(state).to_owned();
    let docname = state.frappe_current_document.clone();
    if super::stock_entry_actions::invoke(app, state, desk, action) {
        return;
    }
    if doctype == "Stock Entry" && super::stock_production::open(app, state, desk, action) {
        return;
    }
    if doctype == "Stock Entry" && super::stock_manufacturing::invoke(app, state, desk, action) {
        return;
    }
    if doctype == "Item" && action == super::item_opening::OPENING {
        super::item_opening::open(app, state, desk);
        return;
    }
    if super::procurement::open(app, state, desk, action) {
        return;
    }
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
    if doctype == "Exchange Rate Revaluation" && super::exchange_rate_revaluation::invoke(app, state, desk, action) {
        return;
    }
    if doctype == "Journal Entry" {
        if super::journal_actions::invoke(app, state, desk, action) {
            return;
        }
        let Some(doc) = state.frappe_current_document_payload.as_ref() else { return; };
        if action == "Ledger" && matches!(doc["docstatus"].as_i64(), Some(1 | 2)) {
            let modified_date = doc["modified"].as_str().and_then(|modified| modified.get(..10));
            report(app, state, desk, "General Ledger", json!({
                "voucher_no": doc["name"], "from_date": doc["posting_date"], "to_date": modified_date,
                "company": doc["company"], "finance_book": doc["finance_book"], "categorize_by": "",
                "show_cancelled_entries": doc["docstatus"] == 2,
            }));
            return;
        }
        let method = match action {
            "get_balance" => Some("get_balance"),
            "get_balance_for_periodic_accounting" => Some("get_balance_for_periodic_accounting"),
            "get_outstanding_invoices" if doc["voucher_type"] == "Write Off Entry" => Some("get_outstanding_invoices"),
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
    if action == super::unreconcile::LABEL {
        super::unreconcile::open(app, state, desk);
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
    if doctype == "Material Request" {
        if let Some(status_action) = MaterialRequestStatusAction::ALL.into_iter().find(|entry| entry.label() == action) {
            if !docname.is_empty() && status_action.visible(document, state.frappe_boot.as_ref()) {
                change_material_request_status(app, state, desk, status_action);
            }
            return;
        }
    }
    if doctype == "Sales Order" {
        if let Some(status_action) = SalesOrderStatusAction::ALL.into_iter().find(|entry| entry.label() == action) {
            if !docname.is_empty() && status_action.visible(document) {
                change_sales_order_status(app, state, desk, status_action);
            }
            return;
        }
    }
    let company = document["company"].as_str().unwrap_or_default();
    let party_name_field = match doctype.as_str() {
        "Customer" => Some("customer_name"),
        "Supplier" => Some("supplier_name"),
        _ => None,
    };
    let ledger_filters = if party_name_field.is_some() {
        json!({"party_type": doctype, "party": docname})
    } else {
        json!({"company": company, "voucher_no": docname})
    };
    match action {
        RECEIVED_STOCK_ENTRIES if can_view_received_stock_entries(document) => {
            open_filtered_list(app, state, desk, "Stock Entry", vec![
                json!(["Stock Entry", "outgoing_stock_entry", "=", docname]),
                json!(["Stock Entry", "docstatus", "!=", 2]),
            ]);
        }
        "Accounting Ledger" => {
            let mut filters = ledger_filters;
            if let Some(field) = party_name_field {
                filters["party_name"] = document[field].clone();
            }
            report(app, state, desk, "General Ledger", filters);
        }
        "Stock Ledger" | "Stock Projected Qty" if doctype == "Item" => {
            if let Some(filters) = stock_balance_filters(&doctype, &docname, document, state.frappe_boot.as_ref()) {
                report(app, state, desk, action, filters);
            }
        }
        "Stock Ledger" => report(app, state, desk, "Stock Ledger", ledger_filters),
        "Stock Balance" => {
            if let Some(filters) = stock_balance_filters(&doctype, &docname, document, state.frappe_boot.as_ref()) {
                report(app, state, desk, "Stock Balance", filters);
            }
        }
        "Accounts Receivable" | "Accounts Payable" if party_name_field.is_some() =>
            report(app, state, desk, action, ledger_filters),
        "Quotation" | "Sales Order" | "Opportunity" | "Payment Entry" | "Pricing Rule"
        | "Bank Account" | "Purchase Order" | "Purchase Invoice" | "Request for Quotation" | "Supplier Quotation"
            if !docname.is_empty() && matches!(doctype.as_str(), "Customer" | "Supplier") =>
        {
            let mut draft = json!({"doctype": action, "docstatus": 0});
            match (doctype.as_str(), action) {
                ("Customer", "Sales Order") => draft["customer"] = json!(docname),
                ("Supplier", "Purchase Order" | "Purchase Invoice" | "Supplier Quotation") => {
                    draft["supplier"] = json!(docname);
                }
                ("Supplier", "Request for Quotation") => {
                    let row = crate::frappe_write::child_table::add_child_row(
                        &mut draft, "suppliers", "Request for Quotation Supplier", state.frappe_metadata.get(action),
                    );
                    let fields = draft["suppliers"][row].as_object_mut().unwrap();
                    fields.entry("send_email").or_insert(json!(1));
                    fields.entry("email_sent").or_insert(json!(0));
                    fields.entry("quote_status").or_insert(json!("Pending"));
                    fields.insert("supplier".into(), json!(docname));
                }
                ("Customer", "Pricing Rule") => {
                    draft["applicable_for"] = json!("Customer");
                    draft["selling"] = json!(1);
                    draft["customer"] = json!(docname);
                }
                ("Supplier", "Pricing Rule") => {
                    draft["applicable_for"] = json!("Supplier");
                    draft["buying"] = json!(1);
                    draft["supplier"] = json!(docname);
                }
                (_, "Bank Account") => {
                    draft["party_type"] = json!(doctype);
                    draft["party"] = json!(docname);
                }
                _ => {
                    show_alert(format!("{action} is available in web Desk"), "orange");
                    return;
                }
            }
            desk_writes::open_new_form(app, state, desk, action.into(), Some(draft));
        }
        "Landed Cost Voucher" if !docname.is_empty()
            && can_create_landed_cost_voucher(document, state.frappe_boot.as_ref()) =>
        {
            fetch_draft(app, state, desk, "Landed Cost Voucher",
                "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_lcv",
                json!({"doctype": doctype, "docname": docname}));
        }
        "Payment Request" if matches!(doctype.as_str(), "Sales Invoice" | "Purchase Invoice") =>
            request_invoice_payment(app, state, desk),
        _ => show_alert(format!("{action} is available in web Desk"), "orange"),
    }
}

pub(in crate::frappe_core) fn item_sources(target: &str) -> &'static [(&'static str, &'static str)] {
    match target {
        "Quotation" => &[
            ("Opportunity", "erpnext.crm.doctype.opportunity.opportunity.make_quotation"),
        ],
        "Material Request" => &[
            ("Bill of Materials", "erpnext.manufacturing.doctype.bom.bom.get_bom_items"),
            ("Sales Order", "erpnext.selling.doctype.sales_order.sales_order.make_material_request"),
            ("Product Bundle", PRODUCT_BUNDLE_ITEMS),
        ],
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
            ("Timesheet", "erpnext.projects.doctype.timesheet.timesheet.get_projectwise_timesheet_data"),
            ("Delivery Note", "erpnext.stock.doctype.delivery_note.delivery_note.make_sales_invoice"),
        ],
        "Purchase Order" => &[
            ("Product Bundle", PRODUCT_BUNDLE_ITEMS),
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
        "Stock Entry" => &[
            ("Transit Entry", "erpnext.stock.doctype.stock_entry.stock_entry.make_stock_in_entry"),
            ("Purchase Order", "erpnext.stock.doctype.stock_entry.stock_entry.get_items_from_subcontract_order"),
            ("Subcontracting Order", "erpnext.stock.doctype.stock_entry.stock_entry.get_items_from_subcontract_order"),
            ("Purchase Invoice", "erpnext.accounts.doctype.purchase_invoice.purchase_invoice.make_stock_entry"),
            ("Material Request", REQUEST_STOCK_ENTRY),
            (EXPIRED_BATCHES, "erpnext.stock.doctype.stock_entry.stock_entry.get_expired_batch_items"),
            ("Bill of Materials", "erpnext.manufacturing.doctype.bom.bom.get_bom_items"),
        ],
        _ => &[],
    }
}

pub(in crate::frappe_core) fn item_source_visible(source: &str, doc: &Value, boot: Option<&Value>) -> bool {
    if doc["doctype"] == "Stock Entry" && source == "Bill of Materials" {
        return matches!(doc["purpose"].as_str(), Some("Material Issue" | "Material Receipt" | "Material Transfer" | "Send to Subcontractor"))
            && !frappe_truthy(doc.get("subcontracting_inward_order"));
    }
    match (doc["doctype"].as_str(), source) {
        (Some("Stock Entry"), "Purchase Order" | "Subcontracting Order") =>
            !frappe_truthy(doc.get("subcontracting_inward_order"))
                && (doc["purpose"] == "Send to Subcontractor"
                    || doc["purpose"] == "Material Transfer" && frappe_truthy(doc.get("is_return"))),
        (Some("Stock Entry"), _) => !frappe_truthy(doc.get("subcontracting_inward_order"))
            && (source != EXPIRED_BATCHES || doc["purpose"] == "Material Issue"),
        (_, "Opportunity") => frappe_boot_user_can(boot, "can_read", source),
        (Some("Sales Invoice"), source) => source == "Delivery Note" || !frappe_truthy(doc.get("is_return")),
        _ => true,
    }
}

pub(super) fn item_source_doctype(source: &str) -> &str {
    match source {
        "Transit Entry" => "Stock Entry",
        _ => source,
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
    if let Some(mapper) = match (source, target) {
        ("Customer", "Quotation") => Some("erpnext.selling.doctype.customer.customer.make_quotation"),
        ("Customer", "Opportunity") => Some("erpnext.selling.doctype.customer.customer.make_opportunity"),
        ("Customer", "Payment Entry") => Some("erpnext.selling.doctype.customer.customer.make_payment_entry"),
        _ => None,
    } {
        if state.frappe_form_dirty {
            show_alert("You have unsaved changes in this form. Please save before you continue.", "orange");
        } else if !name.is_empty() {
            let selected = state.frappe_current_document_payload.as_ref()
                .map_or_else(|| json!({}), |doc| selected_children(app, doc));
            fetch_draft(app, state, desk, target, MAPPED_DOC, mapped_doc_args(mapper, &name, &selected));
        }
        return true;
    }
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return false };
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
            (MAPPED_DOC, mapped_doc_args(method, &name, &selected_children(app, doc)))
        }
        _ => return false,
    };
    if name.is_empty() || doc["docstatus"] != 1 {
        show_alert(format!("Submit the {source} before creating a {target}."), "orange");
        return true;
    }
    if endpoint == MAPPED_DOC && state.frappe_form_dirty {
        show_alert("You have unsaved changes in this form. Please save before you continue.", "orange");
        return true;
    }
    if (source, target) == ("Sales Order", "Delivery Note") {
        open_delivery_note(app, state, desk, args);
    } else {
        fetch_draft(app, state, desk, target, endpoint, args);
    }
    true
}

fn open_delivery_note(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers,
    args: Value,
) {
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return };
    let mut dates = Vec::new();
    for date in items(doc).filter_map(|row| row["delivery_date"].as_str()) {
        if !dates.contains(&date) { dates.push(date); }
    }
    if dates.len() < 2 || selected_children(app, doc)["items"].as_array().is_some_and(|rows| !rows.is_empty()) {
        send_delivery_note(app, state, desk, args, Vec::new());
        return;
    }
    let today = crate::frappe_views::calendar::tape_clock()
        .map_or_else(|| Local::now().date_naive(), |(date, _)| date);
    let fields = dates.into_iter().map(|date| FrappeDialogField {
        key: date.into(), label: date.into(), fieldtype: "Check".into(),
        checked: chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok_and(|date| date <= today),
        ..Default::default()
    }).collect();
    app.set_delivery_date_fields(slint_model(fields));
    app.set_delivery_date_dialog_open(true);
}

pub(super) fn confirm_delivery_note(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    if !app.get_delivery_date_dialog_open() { return }
    app.set_delivery_date_dialog_open(false);
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| {
        doc["doctype"] == "Sales Order" && doc["docstatus"] == 1 && !state.frappe_form_dirty
    }) else { return };
    let Some(method) = item_source_method("Delivery Note", "Sales Order") else { return };
    let args = mapped_doc_args(method, &state.frappe_current_document, &selected_children(app, doc));
    let dates = app.get_delivery_date_fields().iter().filter(|field| field.checked)
        .map(|field| field.key.to_string()).collect();
    send_delivery_note(app, state, desk, args, dates);
}

fn send_delivery_note(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers,
    mut args: Value, dates: Vec<String>,
) {
    args["args"] = json!({"delivery_dates": dates, "for_reserved_stock": true}).to_string().into();
    fetch_draft(app, state, desk, "Delivery Note", MAPPED_DOC, args);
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

fn material_request_bundle_row(draft: &Value, name: &str, quantity: f64) -> Value {
    let mut row = json!({
        "item_code": name, "quantity": quantity, "parenttype": "Material Request",
        "doctype": "Material Request",
    });
    for field in ["supplier", "currency", "conversion_rate", "price_list_currency", "plc_conversion_rate",
        "company", "is_subcontracted", "ignore_pricing_rule"] {
        if let Some(value) = draft.get(field).filter(|value| !value.is_null()) {
            row[field] = value.clone();
        }
    }
    if let Some(value) = draft.get("buying_price_list").filter(|value| !value.is_null()) {
        row["price_list"] = value.clone();
    }
    if let Some(value) = draft.get("transaction_date").or_else(|| draft.get("posting_date")).filter(|value| !value.is_null()) {
        row["transaction_date"] = value.clone();
    }
    if let Some(parent) = draft["name"].as_str().filter(|parent| !parent.is_empty()) {
        row["parent"] = json!(parent);
    }
    row
}

pub(super) fn item_source(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    source: &str,
    name: &str,
    quantity: &str,
) {
    let name = name.trim();
    if source == EXPIRED_BATCHES {
        map_item_sources(app, state, desk, source, &[], quantity, None);
    } else if !name.is_empty() {
        map_item_sources(app, state, desk, source, &[name.to_owned()], quantity, None);
    }
}

pub(super) fn map_item_sources(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    source: &str,
    names: &[String],
    quantity: &str,
    mapping_args: Option<&Value>,
) {
    if names.is_empty() && source != EXPIRED_BATCHES {
        return;
    }
    let (doctype, name) = match desk.router.current() {
        Route::Form { doctype, name } => (doctype, Some(name.as_str())),
        Route::NewForm { doctype } => (doctype, None),
        _ => return,
    };
    let Some(method) = item_source_method(doctype, source) else {
        return;
    };
    let Some(mut draft) = state.frappe_current_document_payload.clone()
        .filter(|draft| {
            draft["docstatus"] == 0 && draft["doctype"] == doctype.as_str()
                && name.is_none_or(|name| draft["name"] == name)
                && item_source_visible(source, draft, state.frappe_boot.as_ref())
        })
    else {
        return;
    };
    let target = doctype.clone();
    let items_meta = desk_writes::grid_fields(state, "items");
    if source == EXPIRED_BATCHES {
        load_draft(app, state, desk, DraftDestination::Current(target), move |client| {
            let rows = client.post_method(method, &json!({}))
                .map_err(|error| friendly_message(error.as_ref()))?;
            let rows = rows.as_array().ok_or_else(|| "ERPNext did not return expired batch items.".to_owned())?;
            let child = items_meta.as_ref().map(|(_, child)| child);
            draft["items"] = json!([]);
            for row in rows {
                let index = add_child_row(&mut draft, "items", "Stock Entry Detail", child);
                let detail = &mut draft["items"][index];
                for (field, source) in [("item_code", "item"), ("s_warehouse", "warehouse"),
                    ("qty", "qty"), ("transfer_qty", "qty"), ("uom", "stock_uom"), ("batch_no", "batch_no")]
                {
                    detail[field] = row[source].clone();
                }
                detail["conversion_factor"] = json!(1);
            }
            Ok(DraftOutcome::Mapped(draft, Vec::new()))
        });
        return;
    }
    let request_bundle = target == "Material Request" && source == "Product Bundle";
    if request_bundle {
        if draft["items"].as_array().and_then(|items| items.first())
            .is_some_and(|row| !frappe_truthy(row.get("item_code")))
        {
            crate::frappe_write::child_table::delete_child_row(&mut draft, "items", 0);
        }
    } else if target == "Stock Entry" {
        if let Some(items) = draft["items"].as_array_mut().filter(|items| {
            items.first().is_some_and(|row| !frappe_truthy(row.get("item_code")))
        }) {
            items.remove(0);
        }
        if matches!(source, "Purchase Order" | "Subcontracting Order") {
            let field = if source == "Purchase Order" { "purchase_order" } else { "subcontracting_order" };
            let other = if field == "purchase_order" { "subcontracting_order" } else { "purchase_order" };
            draft[field] = json!(names[0].as_str());
            draft[other] = "".into();
        }
    } else if let Some((_, child)) = &items_meta {
        desk_writes::remove_untouched_starter_row(&mut draft, "items", child);
    }
    if source == "Product Bundle" {
        let Some(name) = names.first() else { return };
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
        let row = if request_bundle {
            material_request_bundle_row(&draft, name, quantity)
        } else {
            json!({
                "item_code": name, "quantity": quantity, "parenttype": target,
                "parent": draft["name"], "supplier": draft["supplier"], "currency": draft["currency"],
                "conversion_rate": draft["conversion_rate"], "price_list": draft["buying_price_list"],
                "price_list_currency": draft["price_list_currency"], "plc_conversion_rate": draft["plc_conversion_rate"],
                "company": draft["company"], "is_subcontracted": draft["is_subcontracted"],
                "transaction_date": draft["transaction_date"], "ignore_pricing_rule": draft["ignore_pricing_rule"],
                "doctype": target,
            })
        };
        load_draft(app, state, desk, DraftDestination::Current(target), move |client| {
            let items = khitmee_erp::views::retry_when_busy(|| {
                client.get_method(method, &[("row", &row.to_string())])
            }).map_err(|error| friendly_message(error.as_ref()))?;
            let items = items.as_array().filter(|items| !items.is_empty())
                .ok_or_else(|| "ERPNext did not return any bundle items.".to_owned())?;
            let first = crate::frappe_write::child_row_count(&draft, "items") + 1;
            let required_by = draft.get("schedule_date").filter(|date| frappe_truthy(Some(date)))
                .or_else(|| draft["items"].get(0).and_then(|row| row.get("schedule_date"))).cloned();
            for item in items.iter().filter_map(Value::as_object) {
                let index = add_child_row(
                    &mut draft, "items", table["options"].as_str().unwrap_or_default(), Some(&child),
                );
                if request_bundle {
                    if let Some(required_by) = &required_by {
                        draft["items"][index]["schedule_date"] = required_by.clone();
                    }
                }
                for (key, value) in item {
                    if !matches!(key.as_str(), "doctype" | "name" | "parent" | "parenttype" | "parentfield" | "idx")
                        && !value.is_null()
                    {
                        draft["items"][index][key] = value.clone();
                    }
                }
            }
            if request_bundle {
                return Ok(DraftOutcome::Mapped(draft, Vec::new()));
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
            Ok(DraftOutcome::Mapped(draft, Vec::new()))
        });
        return;
    }
    let mut args = json!({
        "method": method, "target_doc": draft.to_string(),
    });
    if let Some(mapping_args) = mapping_args {
        args["args"] = mapping_args.to_string().into();
    }
    let source = item_source_doctype(source);
    let source_field = items_meta.as_ref().and_then(|(_, child)| {
        crate::frappe_core::boot::frappe_fields(child).iter().rev()
            .find(|field| field["options"] == source)?["fieldname"].as_str().map(str::to_owned)
    });
    let source = source.to_owned();
    let names = names.to_vec();
    load_draft(app, state, desk, DraftDestination::Current(target), move |client| {
        let mut pending = Vec::new();
        let mut duplicates = Vec::new();
        for name in &names {
            if let Some(field) = &source_field {
                let imported = item_quantities(items(&draft).filter(|row| row[field] == name.as_str()));
                if !imported.is_empty() {
                    let source_doc = client.load_doc_with_info(&source, name)
                        .map_err(|error| friendly_message(error.as_ref()))?.doc;
                    if item_quantities(items(&source_doc)).into_iter().all(|(item, qty)| {
                        qty <= imported.get(item).copied().unwrap_or_default()
                    }) {
                        duplicates.push(format!("{source} {name}"));
                        continue;
                    }
                }
            }
            pending.push(name);
        }
        if pending.is_empty() {
            return Ok(DraftOutcome::DuplicateSource(duplicates));
        }
        args["source_names"] = json!(pending).to_string().into();
        client.post_method("frappe.model.mapper.map_docs", &args)
            .map(|document| DraftOutcome::Mapped(document, duplicates))
            .map_err(|error| friendly_message(error.as_ref()))
    });
}

fn item_quantities<'a>(rows: impl Iterator<Item = &'a Value>) -> HashMap<&'a str, f64> {
    let mut quantities = HashMap::new();
    for row in rows {
        if let Some(item) = row["item_code"].as_str() {
            let stock_qty = crate::frappe_report::format::value_as_f64(&row["stock_qty"])
                .filter(|qty| qty.is_finite()).unwrap_or_else(|| {
                    let factor = crate::frappe_report::format::value_as_f64(&row["conversion_factor"])
                        .filter(|factor| factor.is_finite() && *factor > 0.0).unwrap_or(1.0);
                    number(&row["qty"]) * factor
                });
            *quantities.entry(item).or_default() += stock_qty;
        }
    }
    quantities
}

pub(super) enum DraftOutcome {
    Mapped(Value, Vec<String>),
    DuplicateSource(Vec<String>),
}

fn show_duplicate_sources(app: &AppWindow, sources: Vec<String>) {
    if sources.is_empty() {
        return;
    }
    let message = sources.iter().map(|source| format!("You have already selected items from {source}"))
        .collect::<Vec<_>>().join("\n");
    app.set_frappe_message_title("Message".into());
    app.set_frappe_message_text(message.into());
    app.set_frappe_message_open(true);
}

pub(super) enum DraftDestination {
    Created(String),
    Current(String),
}

pub(super) fn fetch_draft(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    target: &str,
    endpoint: &'static str,
    args: Value,
) {
    load_draft(app, state, desk, DraftDestination::Created(target.to_owned()), move |client| {
        client
            .post_method(endpoint, &args)
            .map(|document| DraftOutcome::Mapped(document, Vec::new()))
            .map_err(|error| friendly_message(error.as_ref()))
    });
}

fn load_draft(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    destination: DraftDestination,
    load: impl FnOnce(khitmee_erp::ErpClient) -> Result<DraftOutcome, String> + Send + 'static,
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
                show_mapped_response(&app, state, desk, destination, result);
            });
        },
    );
}

pub(super) fn show_mapped_response(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    destination: DraftDestination,
    result: Result<DraftOutcome, String>,
) {
    let target = match &destination {
        DraftDestination::Created(target) | DraftDestination::Current(target) => target,
    };
    match result {
        Ok(DraftOutcome::DuplicateSource(sources)) => show_duplicate_sources(app, sources),
        Ok(DraftOutcome::Mapped(mut response, duplicates))
            if response["doctype"] == target.as_str() && response["docstatus"].as_i64().unwrap_or(0) == 0 =>
        {
            if matches!(&destination, DraftDestination::Current(_)) {
                if let Some(before) = state.frappe_current_document_payload.as_ref() {
                    if !response["name"].is_null() && response["name"] != before["name"] {
                        show_alert("ERPNext returned a different draft document", "red");
                        return;
                    }
                    for key in ["name", "__islocal", "__onload"] {
                        if let Some(value) = before.get(key) {
                            response[key] = value.clone();
                        }
                    }
                }
                response["__unsaved"] = json!(1);
                state.frappe_current_document_payload = Some(response);
                state.frappe_form_dirty = true;
                crate::frappe_core::form::repaint_frappe_form(app, state);
                show_duplicate_sources(app, duplicates);
                return;
            }
            if let Some(name) = saved_mapped_draft_name(&response) {
                navigate_and_load(app, state, desk, Route::Form {
                    doctype: target.clone(),
                    name: name.to_owned(),
                });
                return;
            }
            response["__islocal"] = json!(1);
            response["__unsaved"] = json!(1);
            if response["name"].as_str().is_none_or(str::is_empty) {
                response["name"] = khitmee_erp::write_path::local_doc_name(target, 1).into();
            }
            desk_writes::open_new_form(app, state, desk, target.clone(), Some(response));
        }
        Ok(_) => show_alert("ERPNext did not return a draft document", "red"),
        Err(error) => show_alert(error, "red"),
    }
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
    fn stock_entry_item_sources_send_desk_mappers_and_update_the_draft() {
        const MAP: &str = "POST /api/method/frappe.model.mapper.map_docs";
        run_ui(|events| {
            for (label, mapper) in [
                ("Purchase Invoice", "erpnext.accounts.doctype.purchase_invoice.purchase_invoice.make_stock_entry"),
                ("Material Request", "erpnext.stock.doctype.material_request.material_request.make_stock_entry"),
                ("Transit Entry", "erpnext.stock.doctype.stock_entry.stock_entry.make_stock_in_entry"),
            ] {
                let name = "STE-1";
                let draft = json!({"doctype": "Stock Entry", "name": name, "docstatus": 0,
                    "company": "Example", "purpose": "Material Transfer", "items": [
                        {"name": "empty", "qty": 1}, {"name": "detail", "item_code": "EXISTING"}
                    ]});
                let mut mapped = draft.clone();
                mapped["items"] = json!([{"item_code": "EXISTING"}, {"item_code": "MAPPED", "qty": 4}]);
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    MAP => DeskReply::json(json!({"message": mapped})),
                    route if route.starts_with("GET /api/method/frappe.desk.search.search_widget?") =>
                        DeskReply::json(json!({"message": [{"name": "SOURCE-1"}, {"name": "SOURCE-2"}]})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Stock Entry".into(), name: name.into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Stock Entry".into()];
                    state.frappe_current_document = name.into();
                    state.frappe_current_document_payload = Some(draft.clone());
                    state.frappe_metadata.insert("Stock Entry".into(), json!({"docs": [
                        {"doctype": "DocType", "name": "Stock Entry", "fields": []}
                    ]}));
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                let actions = app.get_frappe_form_source_actions();
                assert!((0..actions.row_count()).any(|i| actions.row_data(i).unwrap() == label));
                app.invoke_frappe_source_event("open".into(), label.into(), "".into());
                events.until_with_timers(&format!("{label} source results"), || app.get_frappe_source_rows().row_count() == 2);
                for name in ["SOURCE-1", "SOURCE-2"] {
                    app.invoke_frappe_source_event("check".into(), name.into(), "1".into());
                }
                app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
                events.until("mapped Stock Entry", || fixture.state.borrow().frappe_current_document_payload
                    .as_ref().is_some_and(|doc| doc["items"][1]["item_code"] == "MAPPED"));
                let requests = server.requests.lock().unwrap();
                let search = requests.iter().find_map(|request| request.route.strip_prefix("GET /api/method/frappe.desk.search.search_widget?")).unwrap();
                let url = reqwest::Url::parse(&format!("http://example.test/?{search}")).unwrap();
                let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
                let filters: Value = serde_json::from_str(&query["filters"]).unwrap();
                let expected = match label {
                    "Material Request" => json!([[label,"docstatus","=",1],[label,"material_request_type","in",["Material Transfer","Material Issue","Customer Provided"]],[label,"status","not in",["Transferred","Issued","Cancelled","Stopped"]],[label,"material_request_type","=","Material Transfer"]]),
                    "Transit Entry" => json!([["Stock Entry","docstatus","=",1],["Stock Entry","purpose","=","Material Transfer"],["Stock Entry","add_to_transit","=",1],["Stock Entry","per_transferred","<",100],["Stock Entry","stock_entry_type","=","Material Transfer"],["Stock Entry","purpose","=","Material Transfer"],["Stock Entry","add_to_transit","=",1]]),
                    _ => json!([[label,"docstatus","=",1]]),
                };
                assert_eq!(filters, expected);
                assert_eq!(query["doctype"], item_source_doctype(label));
                let request = requests.iter().find(|request| request.route == MAP).unwrap();
                let mut expected = draft;
                expected["items"].as_array_mut().unwrap().remove(0);
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                    "method": mapper, "source_names": "[\"SOURCE-1\",\"SOURCE-2\"]", "target_doc": expected.to_string()
                }));
                assert!(fixture.state.borrow().frappe_form_dirty);
                assert!(matches!(fixture.desk.borrow().router.current(), Route::Form { name, .. } if name == "STE-1"));
            }
        });
    }

    #[test]
    fn stock_entry_subcontracting_sources_mark_the_target_doc_before_mapping() {
        const MAP: &str = "POST /api/method/frappe.model.mapper.map_docs";
        run_ui(|events| {
            for (label, field, other, source) in [
                ("Purchase Order", "purchase_order", "subcontracting_order", "PO-1"),
                ("Subcontracting Order", "subcontracting_order", "purchase_order", "SCO-1"),
            ] {
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    MAP => {
                        let args: Value = serde_json::from_str(&request.body).unwrap();
                        let mut mapped: Value = serde_json::from_str(args["target_doc"].as_str().unwrap()).unwrap();
                        mapped["supplier"] = json!("Vendor");
                        mapped["items"] = json!([{"item_code":"RM","qty":2}]);
                        DeskReply::json(json!({"message": mapped}))
                    }
                    route if route.starts_with("GET /api/method/frappe.desk.search.search_widget?") =>
                        DeskReply::json(json!({"message": [{"name": source}]})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Stock Entry".into(), name: "STE-1".into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Stock Entry".into()];
                    state.frappe_current_document = "STE-1".into();
                    let mut doc = json!({"doctype": "Stock Entry", "name": "STE-1", "docstatus": 0,
                        "company": "Co", "purpose": "Send to Subcontractor", "items": [{"qty": 1}]});
                    doc[other] = json!("OTHER");
                    state.frappe_current_document_payload = Some(doc);
                    state.frappe_metadata.insert("Stock Entry".into(), json!({"docs": [
                        {"doctype": "DocType", "name": "Stock Entry", "fields": []}
                    ]}));
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert!(app.get_frappe_form_source_actions().iter().any(|action| action == label));
                app.invoke_frappe_source_event("open".into(), label.into(), "".into());
                events.until_with_timers(&format!("{label} source results"), || app.get_frappe_source_rows().row_count() == 1);
                app.invoke_frappe_source_event("check".into(), source.into(), "1".into());
                app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
                events.until("mapped subcontracting items", || fixture.state.borrow().frappe_current_document_payload
                    .as_ref().is_some_and(|doc| doc["items"][0]["item_code"] == "RM"));
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc[field], source);
                assert_eq!(doc[other], "");
                assert_eq!(doc["supplier"], "Vendor");
                assert!(state.frappe_form_dirty);
                let requests = server.requests.lock().unwrap();
                let search = requests.iter().find_map(|request| request.route.strip_prefix("GET /api/method/frappe.desk.search.search_widget?")).unwrap();
                let url = reqwest::Url::parse(&format!("http://example.test/?{search}")).unwrap();
                let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
                let filters: Value = serde_json::from_str(&query["filters"]).unwrap();
                let expected = if label == "Purchase Order" {
                    json!([[label,"docstatus","=",1],[label,"is_old_subcontracting_flow","=",1],[label,"company","=","Co"]])
                } else {
                    json!([[label,"docstatus","=",1],[label,"company","=","Co"],[label,"status","not in",["Completed","Closed"]]])
                };
                assert_eq!(filters, expected);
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

    #[test]
    fn stock_entry_item_sources_expired_batches_replace_rows() {
        const EXPIRED: &str = "POST /api/method/erpnext.stock.doctype.stock_entry.stock_entry.get_expired_batch_items";
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                EXPIRED => DeskReply::json(json!({"message": [
                    {"item": "EXPIRED", "warehouse": "Main", "stock_uom": "Nos", "qty": 3, "batch_no": "B1"}
                ]})),
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Stock Entry".into() });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Stock Entry".into()];
                state.frappe_current_document = "new-stock-entry-1".into();
                state.frappe_current_document_payload = Some(json!({"doctype": "Stock Entry",
                    "name": "new-stock-entry-1", "__islocal": 1, "docstatus": 0, "purpose": "Material Issue",
                    "items": [{"item_code": "OLD"}]}));
            }
            fixture.app.invoke_frappe_source_event("open".into(), "Expired Batches".into(), "".into());
            events.until("expired batch rows", || fixture.state.borrow().frappe_current_document_payload
                .as_ref().is_some_and(|doc| doc["items"][0]["item_code"] == "EXPIRED"));
            let state = fixture.state.borrow();
            let rows = state.frappe_current_document_payload.as_ref().unwrap()["items"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            for (field, value) in json!({"item_code": "EXPIRED", "s_warehouse": "Main", "uom": "Nos",
                "qty": 3, "transfer_qty": 3, "conversion_factor": 1, "batch_no": "B1"}).as_object().unwrap()
            {
                assert_eq!(rows[0][field], *value);
            }
            let requests = server.requests.lock().unwrap();
            let request = requests.iter().find(|request| request.route == EXPIRED).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({}));
            assert!(state.frappe_form_dirty);
        });
    }

    #[test]
    fn item_mapping_shows_feedback_for_a_fully_imported_source() {
        const SOURCE: &str = "POST /api/method/frappe.desk.form.load.getdoc";
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                SOURCE => DeskReply::json(json!({"docs": [{
                    "name": "PO-1", "doctype": "Purchase Order", "items": [{"item_code": "Widget", "qty": 3}],
                }]})),
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Purchase Invoice".into(), name: "PI-1".into(),
            });
            let app = &fixture.app;
            let doc = json!({"doctype": "Purchase Invoice", "name": "PI-1", "docstatus": 0,
                "items": [{"item_code": "Widget", "qty": 1, "purchase_order": "PO-1"},
                          {"item_code": "Widget", "qty": 2, "purchase_order": "PO-1"}],
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Purchase Invoice".into()];
                state.frappe_current_document = "PI-1".into();
                state.frappe_current_document_payload = Some(doc.clone());
                state.frappe_metadata.insert("Purchase Invoice".into(), json!({"docs": [
                    {"doctype": "DocType", "name": "Purchase Invoice", "fields": [
                        {"fieldname": "items", "fieldtype": "Table", "options": "Purchase Invoice Item"},
                    ]},
                    {"doctype": "DocType", "name": "Purchase Invoice Item", "fields": [
                        {"fieldname": "purchase_order", "fieldtype": "Link", "options": "Purchase Order"},
                    ]},
                ]}));
            }
            app.invoke_frappe_form_source_picked("Purchase Order".into(), "PO-1".into(), "".into());
            events.until("duplicate source message", || app.get_frappe_message_open());
            assert_eq!(app.get_frappe_message_text(), "You have already selected items from Purchase Order PO-1");
            assert_eq!(fixture.state.borrow().frappe_current_document_payload, Some(doc));
            let requests = server.requests.lock().unwrap();
            assert!(requests.iter().all(|request| !request.route.ends_with(".map_docs")));
            let source = requests.iter().find(|request| request.route == SOURCE).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&source.body).unwrap(),
                json!({"doctype": "Purchase Order", "name": "PO-1"}));
        });
    }

    #[test]
    fn item_mapping_refreshes_the_current_saved_draft_without_reloading_it() {
        const MAPPER: &str = "POST /api/method/frappe.model.mapper.map_docs";
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                match request.route.as_str() {
                    MAPPER => DeskReply::json(json!({"message": {
                        "doctype": "Purchase Invoice", "name": "PI-1", "docstatus": 0,
                        "items": [{"item_code": "Imported", "purchase_order": "PO-1"}],
                        "remarks": "Unsaved note",
                    }})),
                    _ => DeskReply::json(json!({"message": {}})),
                }
            });
            let route = Route::Form { doctype: "Purchase Invoice".into(), name: "PI-1".into() };
            let fixture = DeskFixture::signed_in(&server.url, route.clone());
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Purchase Invoice".into()];
                state.frappe_current_document = "PI-1".into();
                state.frappe_metadata.insert("Purchase Invoice".into(), json!({"docs": [
                    {"doctype": "DocType", "name": "Purchase Invoice", "fields": []}
                ]}));
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Purchase Invoice", "name": "PI-1", "docstatus": 0,
                    "remarks": "Unsaved note", "items": [],
                }));
                state.desk_loads.form_extras = Some(Default::default());
                state.frappe_active_tab = 1;
                state.frappe_form_dirty = true;
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            assert!(app.get_frappe_form_source_actions().iter().any(|action| action == "Purchase Order"));
            app.invoke_frappe_form_source_picked("Purchase Order".into(), "PO-1".into(), "".into());
            events.until("imported items", || fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["items"][0]["item_code"] == "Imported"));
            let state = fixture.state.borrow();
            assert_eq!(fixture.desk.borrow().router.current(), &route);
            assert_eq!(state.frappe_current_document, "PI-1");
            assert_eq!(state.frappe_active_tab, 1);
            assert!(state.frappe_form_dirty);
            let requests = server.requests.lock().unwrap();
            assert!(requests.iter().all(|request| !request.route.ends_with("/PI-1")
                && !request.route.ends_with(".getdoc")));
            let mapped = requests.iter().filter(|request| request.route == MAPPER).collect::<Vec<_>>();
            assert_eq!(mapped.len(), 1);
            let args: Value = serde_json::from_str(&mapped[0].body).unwrap();
            assert_eq!(args["method"], "erpnext.buying.doctype.purchase_order.purchase_order.make_purchase_invoice");
            assert_eq!(args["source_names"], r#"["PO-1"]"#);
            let target: Value = serde_json::from_str(args["target_doc"].as_str().unwrap()).unwrap();
            assert_eq!(target["name"], "PI-1");
            assert_eq!(target["remarks"], "Unsaved note");
        });
    }

    #[test]
    fn item_mapping_picker_skips_only_fully_imported_sources() {
        const SOURCE: &str = "POST /api/method/frappe.desk.form.load.getdoc";
        const MAPPER: &str = "POST /api/method/frappe.model.mapper.map_docs";
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                route if route.starts_with("GET /api/method/frappe.desk.search.search_widget") => {
                    DeskReply::json(json!({"message": [{"name": "PO-1"}, {"name": "PO-2"}, {"name": "PO-3"}]}))
                }
                SOURCE => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args["doctype"], "Purchase Order");
                    let rows = match args["name"].as_str().unwrap() {
                        "PO-1" => vec![json!({"item_code": "Widget", "qty": 3, "stock_qty": 12})],
                        "PO-2" => vec![
                            json!({"item_code": "Widget", "qty": 3, "conversion_factor": 2}),
                            json!({"item_code": "Widget", "qty": 3, "conversion_factor": 2}),
                        ],
                        _ => vec![json!({"item_code": "Widget", "qty": 3, "conversion_factor": 2})],
                    };
                    DeskReply::json(json!({"docs": [{
                        "doctype": "Purchase Order", "name": args["name"], "items": rows,
                    }]}))
                }
                MAPPER => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args["source_names"], r#"["PO-2"]"#);
                    let mut target: Value = serde_json::from_str(args["target_doc"].as_str().unwrap()).unwrap();
                    assert_eq!(target["name"], "PI-1");
                    target["items"].as_array_mut().unwrap()
                        .push(json!({"item_code": "Widget", "qty": 3, "purchase_order": "PO-2"}));
                    DeskReply::json(json!({"message": target}))
                }
                _ => DeskReply::json(json!({"message": {}})),
            });
            let route = Route::Form { doctype: "Purchase Invoice".into(), name: "PI-1".into() };
            let fixture = DeskFixture::signed_in(&server.url, route.clone());
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Purchase Invoice".into()];
                state.frappe_current_document = "PI-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Purchase Invoice", "name": "PI-1", "docstatus": 0,
                    "items": [
                        {"item_code": "Widget", "qty": 1, "conversion_factor": 6, "purchase_order": "PO-1"},
                        {"item_code": "Widget", "qty": 1, "conversion_factor": 6, "purchase_order": "PO-1"},
                        {"item_code": "Widget", "qty": 6, "purchase_order": "PO-2"},
                        {"item_code": "Widget", "qty": 1, "stock_qty": 6, "purchase_order": "PO-3"},
                    ],
                }));
                state.frappe_metadata.insert("Purchase Invoice".into(), json!({"docs": [
                    {"doctype": "DocType", "name": "Purchase Invoice", "fields": [
                        {"fieldname": "items", "fieldtype": "Table", "options": "Purchase Invoice Item"},
                    ]},
                    {"doctype": "DocType", "name": "Purchase Invoice Item", "fields": [
                        {"fieldname": "purchase_order", "fieldtype": "Link", "options": "Purchase Order"},
                    ]},
                ]}));
            }
            app.invoke_frappe_source_event("open".into(), "Purchase Order".into(), "".into());
            events.until_with_timers("purchase order choices", || app.get_frappe_source_rows().row_count() == 3);
            for name in ["PO-1", "PO-2", "PO-3"] {
                app.invoke_frappe_source_event("check".into(), name.into(), "1".into());
            }
            app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
            events.until("duplicate sources message", || app.get_frappe_message_open());
            assert_eq!(app.get_frappe_message_text(),
                "You have already selected items from Purchase Order PO-1\nYou have already selected items from Purchase Order PO-3");
            assert_eq!(fixture.desk.borrow().router.current(), &route);
            let state = fixture.state.borrow();
            assert!(state.frappe_form_dirty);
            assert_eq!(state.frappe_current_document_payload.as_ref().unwrap()["items"].as_array().unwrap().len(), 5);
        });
    }

    #[test]
    fn sales_order_delivery_note_uses_selected_delivery_dates_and_opens_draft() {
        const MAPPER: &str = "POST /api/method/frappe.model.mapper.make_mapped_doc";

        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                MAPPER => DeskReply::json(json!({"message": {
                    "doctype": "Delivery Note", "name": "new-delivery-note-1",
                    "docstatus": 0, "__islocal": 1, "customer": "Test Customer",
                }})),
                _ => DeskReply::json(json!({"message": {}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Sales Order".into(), name: "SO-1".into(),
            });
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Sales Order".into(), "Delivery Note".into()];
                state.frappe_current_document = "SO-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Sales Order", "name": "SO-1", "docstatus": 1,
                    "items": [
                        {"name": "row-1", "delivery_date": "2000-01-01"},
                        {"name": "row-2", "delivery_date": "2099-01-01"},
                    ],
                }));
                state.frappe_form_dirty = true;
            }
            app.invoke_frappe_action_selected("Delivery Note".into());
            assert!(!app.get_delivery_date_dialog_open());
            assert!(server.requests.lock().unwrap().iter().all(|request| request.route != MAPPER));
            fixture.state.borrow_mut().frappe_form_dirty = false;
            app.invoke_frappe_action_selected("Delivery Note".into());
            assert!(app.get_delivery_date_dialog_open());
            assert!(app.get_delivery_date_fields().row_data(0).unwrap().checked);
            assert!(!app.get_delivery_date_fields().row_data(1).unwrap().checked);
            app.invoke_delivery_date_toggled("2099-01-01".into(), true);
            app.invoke_delivery_date_confirmed();
            events.until("mapped Delivery Note", || {
                fixture.state.borrow().frappe_current_document_payload.as_ref()
                    .is_some_and(|doc| doc["name"] == "new-delivery-note-1" && doc["customer"] == "Test Customer")
            });
            assert!(fixture.state.borrow().frappe_form_dirty);
            assert_eq!(fixture.desk.borrow().router.current(), &Route::NewForm { doctype: "Delivery Note".into() });
            let requests = server.requests.lock().unwrap();
            let request = requests.iter().find(|request| request.route == MAPPER).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                "method": "erpnext.selling.doctype.sales_order.sales_order.make_delivery_note",
                "source_name": "SO-1", "selected_children": "{}",
                "args": r#"{"delivery_dates":["2000-01-01","2099-01-01"],"for_reserved_stock":true}"#,
            }));
        });
    }

    #[test]
    fn landed_cost_voucher_uses_the_submitted_purchase_document() {
        const MAKE: &str = "POST /api/method/erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_lcv";
        run_ui(|events| {
            for doctype in ["Purchase Receipt", "Purchase Invoice"] {
                let server = DeskServer::new(|request| match request.route.as_str() {
                    MAKE => DeskReply::json(json!({"message": {
                        "doctype": "Landed Cost Voucher", "name": "new-voucher-1", "docstatus": 0, "__islocal": 1,
                    }})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: doctype.into(), name: "PUR-1".into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into(), "Landed Cost Voucher".into()];
                    state.frappe_current_document = "PUR-1".into();
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": doctype, "name": "PUR-1", "docstatus": 1, "update_stock": 1,
                    }));
                    state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                        {"doctype": "DocType", "name": doctype, "fields": []}
                    ]}));
                    state.frappe_boot = Some(if doctype == "Purchase Invoice" {
                        json!({"user": {"can_create": ["Landed Cost Voucher"]}})
                    } else { json!({"user": {}}) });
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert!(app.get_frappe_form_create_actions().iter().any(|label| label == "Landed Cost Voucher"));
                app.invoke_frappe_action_selected("Landed Cost Voucher".into());
                events.until("landed cost draft", || matches!(fixture.desk.borrow().router.current(),
                    Route::NewForm { doctype } if doctype == "Landed Cost Voucher"));
                let requests = server.requests.lock().unwrap();
                let mapper = requests.iter().find(|request| request.route == MAKE).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&mapper.body).unwrap(),
                    json!({"doctype": doctype, "docname": "PUR-1"}));
            }
        });
    }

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
            ("Purchase Invoice", "Purchase Receipt", "Purchase Receipt",
             "erpnext.accounts.doctype.purchase_invoice.purchase_invoice.make_purchase_receipt",
             json!({"update_stock": 0, "per_received": 20}), json!({"update_stock": 1})),
            ("Purchase Receipt", "Debit Note", "Purchase Invoice",
             "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_invoice",
             json!({"is_return": 1, "per_billed": 20}), json!({"per_billed": 100})),
            ("Purchase Receipt", "Delivery Note", "Delivery Note",
             "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_inter_company_delivery_note",
             json!({"is_internal_supplier": 1}), json!({"inter_company_reference": "DN-1"})),
            ("Purchase Receipt", "Make Stock Entry", "Stock Entry",
             "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_stock_entry",
             json!({"status": "To Bill"}), json!({"status": "Closed"})),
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
                if label == "Debit Note" {
                    assert!(!app.get_frappe_form_create_actions().iter().any(|item| item == "Purchase Invoice"));
                }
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
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                        "source_name": "MR-1",
                        "in_transit_warehouse": "Transit Warehouse"
                    }));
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
            fixture.state.borrow_mut().frappe_form_dirty = true;
            app.invoke_request_transit_event("submit".into(), "".into());
            assert!(app.get_request_transit_open());
            assert!(server.requests.lock().unwrap().iter().all(|request|
                request.route != "POST /api/method/erpnext.stock.doctype.material_request.material_request.make_in_transit_stock_entry"));
            fixture.state.borrow_mut().frappe_form_dirty = false;
            app.invoke_request_transit_event("submit".into(), "".into());
            events.until("in-transit Stock Entry", || fixture.state.borrow().frappe_current_document_payload
                .as_ref().is_some_and(|doc| doc["add_to_transit"] == 1 && doc["to_warehouse"] == "Transit Warehouse"));
            assert!(!app.get_request_transit_open());
        });
    }

    #[test]
    fn customer_create_actions_use_the_desk_mapper_and_keep_its_draft() {
        const ROUTE: &str = "POST /api/method/frappe.model.mapper.make_mapped_doc";
        run_ui(|events| {
            for (target, method, named_field, value) in [
                ("Quotation", "make_quotation", "selling_price_list", "Retail"),
                ("Opportunity", "make_opportunity", "opportunity_type", "Sales"),
                ("Payment Entry", "make_payment_entry", "paid_from", "Debtors"),
            ] {
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    ROUTE => {
                        let mut draft = json!({
                            "doctype": target, "name": "new-mapped-1", "docstatus": 0, "__islocal": 1,
                        });
                        draft[named_field] = json!(value);
                        DeskReply::json(json!({"message": draft}))
                    }
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Customer".into(), name: "CUSTOMER-1".into(),
                });
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Customer".into(), target.into()];
                    state.frappe_current_document = "CUSTOMER-1".into();
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": "Customer", "name": "CUSTOMER-1", "docstatus": 0,
                    }));
                    state.frappe_boot = Some(json!({"user": {"name": "Administrator", "can_create": [target]}}));
                    state.desk_loads.form_extras = Some(Default::default());
                    for doctype in ["Customer", target] {
                        state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                            {"doctype": "DocType", "name": doctype, "fields": []}
                        ]}));
                    }
                    crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
                    state.frappe_form_dirty = true;
                }
                assert!(fixture.app.get_frappe_form_create_actions().iter().any(|label| label == target));
                fixture.app.invoke_frappe_action_selected(target.into());
                assert!(matches!(fixture.desk.borrow().router.current(), Route::Form { doctype, .. } if doctype == "Customer"));
                assert!(server.requests.lock().unwrap().iter().all(|request| request.route != ROUTE));
                fixture.state.borrow_mut().frappe_form_dirty = false;
                if target == "Opportunity" {
                    fixture.app.invoke_frappe_dashboard_create(target.into(), "party_name".into());
                } else {
                    fixture.app.invoke_frappe_action_selected(target.into());
                }
                events.until(target, || matches!(
                    fixture.desk.borrow().router.current(), Route::NewForm { doctype } if doctype == target
                ));
                assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()[named_field], value);
                let requests = server.requests.lock().unwrap();
                let calls = requests.iter().filter(|request| request.route == ROUTE).collect::<Vec<_>>();
                assert_eq!(calls.len(), 1);
                assert_eq!(serde_json::from_str::<Value>(&calls[0].body).unwrap(), json!({
                    "method": format!("erpnext.selling.doctype.customer.customer.{method}"),
                    "source_name": "CUSTOMER-1", "args": "", "selected_children": "{}",
                }));
            }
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
    fn supplier_create_actions_seed_the_same_draft_fields_as_desk() {
        run_ui(|_| {
            for (target, expected) in [
                ("Purchase Order", json!({"supplier": "SUP-1"})),
                ("Purchase Invoice", json!({"supplier": "SUP-1"})),
                ("Request for Quotation", json!({"suppliers": [{
                    "supplier": "SUP-1", "doctype": "Request for Quotation Supplier",
                }]})),
                ("Supplier Quotation", json!({"supplier": "SUP-1"})),
                ("Bank Account", json!({"party_type": "Supplier", "party": "SUP-1"})),
                ("Pricing Rule", json!({"applicable_for": "Supplier", "supplier": "SUP-1", "buying": 1})),
            ] {
                let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Supplier".into(), name: "SUP-1".into(),
                });
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Supplier".into(), target.into()];
                    state.frappe_current_document = "SUP-1".into();
                    state.frappe_current_document_payload = Some(json!({"doctype": "Supplier", "name": "SUP-1"}));
                    state.frappe_boot = Some(json!({"user": {"name": "Administrator", "can_create": [target]}}));
                    state.desk_loads.form_extras = Some(Default::default());
                    for doctype in ["Supplier", target] {
                        state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                            {"doctype": "DocType", "name": doctype, "fields": []}
                        ]}));
                    }
                    crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
                }
                assert!(fixture.app.get_frappe_form_create_actions().iter().any(|label| label == target));
                fixture.app.invoke_frappe_action_selected(target.into());
                assert!(matches!(fixture.desk.borrow().router.current(), Route::NewForm { doctype } if doctype == target));
                let state = fixture.state.borrow();
                let draft = state.frappe_current_document_payload.as_ref().unwrap();
                for (field, value) in expected.as_object().unwrap() {
                    if field == "suppliers" {
                        assert_eq!(draft[field].as_array().unwrap().len(), 1);
                        assert_eq!(draft[field][0]["supplier"], value[0]["supplier"]);
                        assert_eq!(draft[field][0]["doctype"], value[0]["doctype"]);
                        assert_eq!(draft[field][0]["send_email"], 1);
                        assert_eq!(draft[field][0]["email_sent"], 0);
                        assert_eq!(draft[field][0]["quote_status"], "Pending");
                    } else {
                        assert_eq!(&draft[field], value);
                    }
                }
                assert!(server.requests.lock().unwrap().iter().all(|request| !request.route.contains("make_mapped_doc")));
            }
        });
    }

    #[test]
    fn material_request_status_actions_send_desk_status_and_reload() {
        run_ui(|events| {
            for (label, before, after) in [("Stop", "Pending", "Stopped"), ("Re-open", "Stopped", "Submitted")] {
                const UPDATE: &str = "POST /api/method/erpnext.stock.doctype.material_request.material_request.update_status";
                let result = json!({"name": "MR-1", "doctype": "Material Request", "docstatus": 1, "status": after});
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    "GET /api/resource/Material%20Request/MR-1" => DeskReply::json(json!({"data": result})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: "Material Request".into(), name: "MR-1".into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Material Request".into()];
                    state.frappe_current_document = "MR-1".into();
                    state.frappe_boot = Some(json!({"user": {"name": "Administrator"}, "sysdefaults": {"float_precision": 2}}));
                    state.frappe_metadata.insert("Material Request".into(), json!({"docs": [
                        {"doctype": "DocType", "name": "Material Request", "fields": []}
                    ]}));
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": "Material Request", "name": "MR-1", "docstatus": 1, "status": before,
                        "per_received": if label == "Stop" { 40.0 } else { 0.0 }
                    }));
                    state.desk_loads.form_extras = Some(Default::default());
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
                    json!({"name": "MR-1", "status": after}));
            }
        });
    }

    #[test]
    fn material_request_stop_hides_once_fully_received() {
        run_ui(|_| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Material Request".into(), name: "MR-1".into(),
            });
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Material Request".into()];
            state.frappe_current_document = "MR-1".into();
            state.frappe_boot = Some(json!({"user": {"name": "Administrator"}, "sysdefaults": {"float_precision": 2}}));
            state.frappe_metadata.insert("Material Request".into(), json!({"docs": [
                {"doctype": "DocType", "name": "Material Request", "fields": []}
            ]}));
            state.frappe_current_document_payload = Some(json!({
                "doctype": "Material Request", "name": "MR-1", "docstatus": 1, "status": "Pending", "per_received": 100.0
            }));
            state.desk_loads.form_extras = Some(Default::default());
            crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
            assert_eq!(fixture.app.get_frappe_form_status_actions().row_count(), 0);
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
            for (doctype, mode, direction, party_type) in [
                ("Sales Invoice", "no schedules", "Inward", "Customer"),
                ("Sales Invoice", "disabled", "Inward", "Customer"),
                ("Sales Invoice", "selected", "Inward", "Customer"),
                ("Purchase Invoice", "selected", "Outward", "Supplier"),
            ] {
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
                    doctype: doctype.into(), name: "INV-1".into(),
                });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into(), "Payment Request".into()];
                    state.frappe_current_document = "INV-1".into();
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": doctype, "name": "INV-1", "docstatus": 1, "outstanding_amount": 100,
                        "customer": "PARTY-1", "customer_name": "Example", "supplier": "PARTY-1", "supplier_name": "Example", "contact_email": "accounts@example.test",
                        "currency": "USD"
                    }));
                    for doctype in [doctype, "Payment Request"] {
                        state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                            {"doctype": "DocType", "name": doctype, "fields": []}
                        ]}));
                    }
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    assert_eq!(app.get_frappe_form_create_actions().row_count(), 0);
                    state.frappe_boot = Some(json!({"user": {"in_create": ["Payment Request"]}}));
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    if doctype == "Purchase Invoice" {
                        state.frappe_current_document_payload.as_mut().unwrap()["on_hold"] = json!(1);
                        crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                        assert!(!app.get_frappe_form_create_actions().iter().any(|value| value == "Payment Request"));
                        state.frappe_current_document_payload.as_mut().unwrap()["on_hold"] = json!(0);
                        crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                    }
                }
                assert!(app.get_frappe_form_create_actions().iter().any(|value| value == "Payment Request"));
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
                    "reference_doctype": doctype, "reference_name": "INV-1"
                }));
                let make = requests.iter().find(|request| request.route == MAKE).unwrap();
                let mut expected = json!({
                    "dt": doctype, "dn": "INV-1", "recipient_id": "accounts@example.test",
                    "payment_request_type": direction, "party_type": party_type,
                    "party": "PARTY-1", "party_name": "Example"
                });
                if mode == "selected" {
                    let mut row = schedules[1].clone();
                    row["__checked"] = json!(1);
                    row["currency"] = json!("USD");
                    expected["reference_doctype"] = json!(doctype);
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
    fn master_form_views_open_reports_with_the_selected_item_or_party() {
        const RUN: &str = "POST /api/method/frappe.desk.query_report.run";
        run_ui(|events| {
            for (doctype, doc_fields, action, report_name, filters) in [
                ("Item", json!({"is_stock_item": 1}), "Stock Ledger", "Stock Ledger",
                    json!({"item_code": ["SOURCE-1"]})),
                ("Item", json!({"is_stock_item": 1}), "Stock Projected Qty", "Stock Projected Qty",
                    json!({"item_code": "SOURCE-1"})),
                ("Customer", json!({"customer_name": "Retail Buyer"}), "Accounting Ledger", "General Ledger",
                    json!({"party_type": "Customer", "party": ["SOURCE-1"], "party_name": "Retail Buyer"})),
                ("Supplier", json!({"supplier_name": "Parts Vendor"}), "Accounting Ledger", "General Ledger",
                    json!({"party_type": "Supplier", "party": ["SOURCE-1"], "party_name": "Parts Vendor"})),
                ("Supplier", json!({"supplier_name": "Parts Vendor"}), "Accounts Payable", "Accounts Payable",
                    json!({"party_type": "Supplier", "party": ["SOURCE-1"]})),
            ] {
                let server = DeskServer::new(move |request| match request.route.as_str() {
                    "POST /api/method/frappe.client.get" => DeskReply::json(json!({"message": {
                        "name": report_name, "report_type": "Script Report", "ref_doctype": doctype,
                        "filters": [
                            {"fieldname": "item_code", "options": "Item",
                             "fieldtype": if report_name == "Stock Projected Qty" { "Link" } else { "MultiSelectList" }},
                            {"fieldname": "party_type", "fieldtype": "Autocomplete"},
                            {"fieldname": "party", "fieldtype": "MultiSelectList", "options": "party_type"},
                            {"fieldname": "party_name", "fieldtype": "Data", "hidden": 1}
                        ]
                    }})),
                    RUN => DeskReply::json(json!({"message": {"result": [], "columns": []}})),
                    _ => DeskReply::json(json!({"message": {}})),
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                    doctype: doctype.into(), name: "SOURCE-1".into(),
                });
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into()];
                    state.frappe_current_document = "SOURCE-1".into();
                    state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                        {"doctype": "DocType", "name": doctype, "fields": []}
                    ]}));
                    let mut doc = json!({"doctype": doctype, "name": "SOURCE-1"});
                    doc.as_object_mut().unwrap().extend(doc_fields.as_object().unwrap().clone());
                    state.frappe_current_document_payload = Some(doc);
                    state.desk_loads.form_extras = Some(Default::default());
                    crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
                }
                assert!(fixture.app.get_frappe_form_view_actions().iter().any(|label| label == action));
                assert!(server.requests.lock().unwrap().iter().all(|request| request.route != RUN));
                fixture.app.invoke_frappe_action_selected(action.into());
                events.until("filtered master report", || {
                    server.requests.lock().unwrap().iter().any(|request| request.route == RUN)
                });
                assert!(matches!(fixture.desk.borrow().router.current(), Route::Report { name } if name == report_name));
                let requests = server.requests.lock().unwrap();
                let run = requests.iter().find(|request| request.route == RUN).unwrap();
                let body: Value = serde_json::from_str(&run.body).unwrap();
                assert_eq!(body["report_name"], report_name);
                assert_eq!(body["filters"], filters);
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

    #[test]
    fn get_items_from_drops_untouched_starter_row_before_calling_map_docs() {
        const MAPPER: &str = "POST /api/method/frappe.model.mapper.map_docs";
        run_ui(|events| {
            let server = DeskServer::new(|request| match request.route.as_str() {
                MAPPER => DeskReply::json(json!({"message": {
                    "doctype": "Sales Invoice",
                    "name": "new-sales-invoice-1",
                    "__islocal": 1,
                    "docstatus": 0,
                    "items": [{"item_code": "SKU-1", "qty": 2, "sales_order": "SO-1"}],
                }})),
                _ => DeskReply::json(json!({"message": {}})),
            });
            let route = Route::NewForm { doctype: "Sales Invoice".into() };
            let fixture = DeskFixture::signed_in(&server.url, route);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Sales Invoice".into()];
                state.frappe_current_document.clear();
                state.frappe_metadata.insert("Sales Invoice".into(), json!({"docs": [
                    {"doctype": "DocType", "name": "Sales Invoice", "fields": [
                        {"fieldname": "items", "fieldtype": "Table", "options": "Sales Invoice Item"}
                    ]},
                    {"doctype": "DocType", "name": "Sales Invoice Item", "fields": [
                        {"fieldname": "item_code", "fieldtype": "Link", "options": "Item", "reqd": 1, "in_list_view": 1},
                        {"fieldname": "qty", "fieldtype": "Float", "in_list_view": 1},
                        {"fieldname": "conversion_factor", "fieldtype": "Float", "default": "1", "reqd": 1},
                        {"fieldname": "sales_order", "fieldtype": "Link", "options": "Sales Order"}
                    ]}
                ]}));
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Sales Invoice",
                    "name": "new-sales-invoice-1",
                    "__islocal": 1,
                    "docstatus": 0,
                    "items": [{"__islocal": 1, "item_code": "", "qty": 0, "conversion_factor": 1.0}],
                }));
                state.desk_loads.form_extras = Some(Default::default());
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            app.invoke_frappe_form_source_picked("Sales Order".into(), "SO-1".into(), "".into());
            events.until("mapped sales order item", || {
                fixture.state.borrow().frappe_current_document_payload.as_ref().is_some_and(|doc| {
                    doc["items"].as_array().is_some_and(|items| {
                        items.len() == 1 && items[0]["item_code"] == "SKU-1"
                    })
                })
            });
            let requests = server.requests.lock().unwrap();
            let mapped = requests.iter().find(|request| request.route == MAPPER).unwrap();
            let args: Value = serde_json::from_str(&mapped.body).unwrap();
            let target: Value = serde_json::from_str(args["target_doc"].as_str().unwrap()).unwrap();
            assert_eq!(target["items"], json!([]));
        });
    }
}
