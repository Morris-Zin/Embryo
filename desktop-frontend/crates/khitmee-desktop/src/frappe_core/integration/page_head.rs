use super::*;
use crate::frappe_write::child_table::add_child_row;
use serde_json::{Value, json};

const DELIVERY_NOTE_RESERVATION_ARGS: &str = r#"{"for_reserved_stock":1}"#;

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
        false,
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

pub(super) fn form_action(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    action: &str,
) {
    let doctype = active_frappe_doctype(state).to_owned();
    let docname = state.frappe_current_document.clone();
    if create_from_transaction(app, state, desk, action) {
        return;
    }
    let Some(document) = state.frappe_current_document_payload.as_ref() else {
        return;
    };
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
        "Return / Credit Note" if doctype == "Sales Invoice" => fetch_draft(
            app,
            state,
            desk,
            "Sales Invoice",
            "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_sales_return",
            json!({"source_name": docname}),
        ),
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
