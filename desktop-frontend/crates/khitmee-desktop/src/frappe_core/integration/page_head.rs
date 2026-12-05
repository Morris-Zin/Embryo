use super::*;
use serde_json::{Value, json};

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
        "Payment" | "Return / Credit Note" if doctype == "Sales Invoice" => {
            let (target, endpoint, args) = if action == "Payment" {
                (
                    "Payment Entry",
                    "erpnext.accounts.doctype.payment_entry.payment_entry.get_payment_entry",
                    json!({"dt": doctype, "dn": docname}),
                )
            } else {
                (
                    "Sales Invoice",
                    "erpnext.accounts.doctype.sales_invoice.sales_invoice.make_sales_return",
                    json!({"source_name": docname}),
                )
            };
            fetch_draft(app, state, desk, target, endpoint, args);
        }
        _ => show_alert(format!("{action} is available in web Desk"), "orange"),
    }
}

fn target_doc_for_map_docs(state: &PilotState, draft: &Value) -> Value {
    let mut target = draft.clone();
    if let Some((_, child)) = desk_writes::grid_fields(state, "items") {
        desk_writes::drop_untouched_starter_row(&mut target, "items", frappe_fields(&child));
    }
    target
}

pub(super) fn invoice_source(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doctype: &str,
    name: &str,
) {
    if desk.router.current()
        != &(Route::NewForm {
            doctype: "Sales Invoice".into(),
        })
        || name.trim().is_empty()
    {
        return;
    }
    let method = match doctype {
        "Sales Order" => "erpnext.selling.doctype.sales_order.sales_order.make_sales_invoice",
        "Quotation" => "erpnext.selling.doctype.quotation.quotation.make_sales_invoice",
        "Timesheet" => "erpnext.projects.doctype.timesheet.timesheet.make_sales_invoice",
        "Delivery Note" => "erpnext.stock.doctype.delivery_note.delivery_note.make_sales_invoice",
        _ => return,
    };
    let draft = state
        .frappe_current_document_payload
        .as_ref()
        .unwrap_or(&Value::Null);
    let target_doc = target_doc_for_map_docs(state, draft);
    fetch_draft(
        app,
        state,
        desk,
        "Sales Invoice",
        "frappe.model.mapper.map_docs",
        json!({"method": method, "source_names": json!([name.trim()]).to_string(), "target_doc": target_doc.to_string()}),
    );
}

fn fetch_draft(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    target: &'static str,
    endpoint: &'static str,
    args: Value,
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
        move || {
            client
                .post_method(endpoint, &args)
                .map_err(|error| friendly_message(error.as_ref()))
        },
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
                    Ok(response) if response["doctype"] == target => {
                        desk_writes::open_new_form(
                            &app,
                            state,
                            desk,
                            target.into(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn sales_invoice_state() -> PilotState {
        let mut state = PilotState::default();
        state.frappe_doctypes = vec!["Sales Invoice".into()];
        state.frappe_metadata.insert(
            "Sales Invoice".into(),
            json!({"docs": [
                {"name": "Sales Invoice", "doctype": "DocType", "fields": [
                    {"fieldname": "items", "fieldtype": "Table", "options": "Sales Invoice Item", "reqd": 1}
                ]},
                {"name": "Sales Invoice Item", "doctype": "DocType", "fields": [
                    {"fieldname": "item_code", "fieldtype": "Link", "options": "Item", "reqd": 1, "in_list_view": 1},
                    {"fieldname": "qty", "fieldtype": "Float", "reqd": 1, "in_list_view": 1},
                    {"fieldname": "rate", "fieldtype": "Currency", "in_list_view": 1},
                    {"fieldname": "amount", "fieldtype": "Currency", "in_list_view": 1, "read_only": 1}
                ]}
            ]}),
        );
        state
    }

    fn starter_row() -> Value {
        json!({
            "doctype": "Sales Invoice Item",
            "parentfield": "items",
            "parenttype": "Sales Invoice",
            "docstatus": 0,
            "__islocal": 1,
            "__unsaved": 1,
            "idx": 1
        })
    }

    fn invoice_with_items(items: Value) -> Value {
        json!({
            "doctype": "Sales Invoice",
            "docstatus": 0,
            "__islocal": 1,
            "items": items
        })
    }

    #[test]
    fn map_docs_target_drops_lone_untouched_items_starter() {
        let state = sales_invoice_state();
        let draft = invoice_with_items(json!([starter_row()]));

        let target = target_doc_for_map_docs(&state, &draft);

        assert_eq!(target["items"], json!([]));
        assert_eq!(draft["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn map_docs_target_keeps_partially_edited_items_row() {
        let state = sales_invoice_state();
        let mut row = starter_row();
        row["qty"] = json!(2);
        let draft = invoice_with_items(json!([row]));

        let target = target_doc_for_map_docs(&state, &draft);

        assert_eq!(target["items"].as_array().unwrap().len(), 1);
        assert_eq!(target["items"][0]["qty"], json!(2));
    }

    #[test]
    fn map_docs_target_keeps_saved_or_multiple_items_rows() {
        let state = sales_invoice_state();
        let mut saved = starter_row();
        saved.as_object_mut().unwrap().remove("__islocal");
        let saved_draft = invoice_with_items(json!([saved]));
        assert_eq!(
            target_doc_for_map_docs(&state, &saved_draft)["items"].as_array().unwrap().len(),
            1
        );

        let multiple_draft = invoice_with_items(json!([starter_row(), starter_row()]));
        assert_eq!(
            target_doc_for_map_docs(&state, &multiple_draft)["items"].as_array().unwrap().len(),
            2
        );
    }
}
