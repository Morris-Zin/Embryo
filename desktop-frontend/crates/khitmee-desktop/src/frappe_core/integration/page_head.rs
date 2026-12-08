use super::*;
use crate::frappe_write::child_table::add_child_row;
use serde_json::{Value, json};
use slint::Model;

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
        "Purchase Return" if can_make_purchase_return(&doctype, document) => {
            let has_rejected_qty = document["items"].as_array().into_iter().flatten()
                .any(|row| row["rejected_qty"].as_f64().unwrap_or_default() > 0.0);
            if has_rejected_qty {
                app.set_purchase_return_prompt_open(true);
            } else {
                make_purchase_return(app, state, desk, false);
            }
        }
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

pub(in crate::frappe_core) fn can_make_purchase_return(doctype: &str, doc: &Value) -> bool {
    doctype == "Purchase Receipt"
        && doc["docstatus"] == 1
        && !crate::frappe_core::form::frappe_truthy(doc.get("is_return"))
        && doc["status"] != "Closed"
}

pub(super) fn make_purchase_return(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    rejected: bool,
) {
    let name = &state.frappe_current_document;
    let Some(doc) = state.frappe_current_document_payload.as_ref()
        .filter(|doc| can_make_purchase_return(active_frappe_doctype(state), doc))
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
        let mut selection = std::collections::BTreeMap::<String, Vec<&str>>::new();
        for row in app.get_frappe_child_rows().iter().filter(|row| row.selected) {
            let key = row.table_key.as_str();
            if let Some(name) = doc[key].get(row.row_index as usize).and_then(|row| row["name"].as_str()) {
                selection.entry(key.into()).or_default().push(name);
            }
        }
        (
            "frappe.model.mapper.make_mapped_doc",
            json!({
                "method": "erpnext.stock.doctype.purchase_receipt.purchase_receipt.make_purchase_return",
                "source_name": name,
                "args": "",
                "selected_children": json!(selection).to_string(),
            }),
        )
    };
    fetch_draft(app, state, desk, "Purchase Receipt", endpoint, args);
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
