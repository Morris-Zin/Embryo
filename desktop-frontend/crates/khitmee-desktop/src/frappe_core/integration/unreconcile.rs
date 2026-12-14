use super::*;
use serde_json::{json, Value};

pub(in crate::frappe_core) const LABEL: &str = "UnReconcile";
const HAS_REFERENCES: &str = "erpnext.accounts.doctype.unreconcile_payment.unreconcile_payment.doc_has_references";
const LINKED: &str = "erpnext.accounts.doctype.unreconcile_payment.unreconcile_payment.get_linked_payments_for_doc";
const CREATE: &str = "erpnext.accounts.doctype.unreconcile_payment.unreconcile_payment.create_unreconcile_doc_for_selection";

pub(in crate::frappe_core) fn eligible(doc: &Value) -> bool {
    doc["docstatus"] == 1 && match doc["doctype"].as_str() {
        Some("Sales Invoice" | "Purchase Invoice" | "Payment Entry") => true,
        Some("Journal Entry") => matches!(doc["voucher_type"].as_str(), Some("Journal Entry" | "Bank Entry" | "Cash Entry")),
        _ => false,
    }
}

pub(in crate::frappe_core) fn has_references(client: &ErpClient, doc: &Value) -> bool {
    eligible(doc) && client.post_method(HAS_REFERENCES, &json!({"doctype": doc["doctype"], "docname": doc["name"]}))
        .is_ok_and(|count| count.as_f64().is_some_and(|count| count != 0.0))
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| eligible(doc)) else { return };
    if !app.get_frappe_form_grouped_actions().iter().any(|action| action == LABEL) { return; }
    let Some(client) = state.erp_client.clone() else { return };
    let args = json!({"company": doc["company"], "doctype": doc["doctype"], "docname": doc["name"]});
    spawn_form_operation(app, desk, move || client.post_method(LINKED, &args), |app, _, _, result| match result {
        Ok(Value::Array(rows)) => {
            app.set_unreconcile_rows(slint_model(rows.iter().map(allocation_row).collect()));
            app.set_unreconcile_open(true);
        }
        Ok(_) => (),
        Err(error) => payment_reconciliation::message(app, &friendly_message(error.as_ref())),
    });
}

fn allocation_row(row: &Value) -> crate::UnreconcileRow {
    let text = |key: &str| row[key].as_str().unwrap_or_default();
    let currency = row["account_currency"].as_str().or_else(|| row["currency"].as_str());
    let amount = crate::frappe_report::format::value_as_f64(&row["allocated_amount"]).unwrap_or_default();
    crate::UnreconcileRow {
        company: text("company").into(),
        voucher_type: text("reference_doctype").into(),
        voucher_no: text("reference_name").into(),
        amount: crate::format::format_currency(amount, currency, &crate::format::site_sysdefaults()).into(),
        checked: false,
    }
}

fn selection(doc: &Value, row: crate::UnreconcileRow) -> Value {
    let current = (doc["doctype"].as_str().unwrap_or_default(), doc["name"].as_str().unwrap_or_default());
    let reference = (row.voucher_type.as_str(), row.voucher_no.as_str());
    let (voucher, against) = if matches!(current.0, "Sales Invoice" | "Purchase Invoice") {
        (reference, current)
    } else {
        (current, reference)
    };
    json!({"company": row.company.as_str(), "voucher_type": voucher.0, "voucher_no": voucher.1,
        "against_voucher_type": against.0, "against_voucher_no": against.1})
}

fn submit(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| eligible(doc)) else { return };
    let selections: Vec<_> = app.get_unreconcile_rows().iter().filter(|row| row.checked)
        .map(|row| selection(doc, row)).collect();
    if selections.is_empty() {
        return payment_reconciliation::message(app, "No Selection");
    }
    let Some(client) = state.erp_client.clone() else { return };
    let doctype = active_frappe_doctype(state).to_owned();
    let name = state.frappe_current_document.clone();
    if spawn_form_write(app, desk, move || {
        let response = client.post_method(CREATE, &json!({"selections": selections}))
            .map_err(|error| friendly_message(error.as_ref()))?;
        Ok(((doctype, name.clone()), (name, response)))
    }, |app, state, _, result| match result {
        Ok((name, response)) => {
            super::super::form::refresh_frappe_form(app, state, &name);
            let messages = response["_server_messages"].as_str()
                .and_then(|messages| serde_json::from_str::<Vec<String>>(messages).ok()).unwrap_or_default();
            let text = messages.iter().filter_map(|message| {
                let message = serde_json::from_str::<Value>(message).ok()?;
                Some(super::super::boot::frappe_html_description_text(message["message"].as_str()?))
            }).collect::<Vec<_>>().join("\n");
            if !text.is_empty() { payment_reconciliation::message(app, &text); }
        }
        Err(error) => payment_reconciliation::message(app, &error),
    }) {
        close(app);
    }
}

pub(super) fn close(app: &AppWindow) {
    app.set_unreconcile_rows(Default::default());
    app.set_unreconcile_all_checked(false);
    app.set_unreconcile_open(false);
}

pub(super) fn bind(app: &AppWindow) {
    let weak = app.as_weak();
    app.on_unreconcile_event(move |action, index| {
        let Some(app) = weak.upgrade().filter(|app| app.get_unreconcile_open()) else { return };
        with_desk_state(|state, desk| match action.as_str() {
            "close" => close(&app),
            "submit" => submit(&app, state, desk),
            "toggle" => {
                let rows = app.get_unreconcile_rows();
                if index == -1 {
                    let checked = !app.get_unreconcile_all_checked();
                    for (index, mut row) in rows.iter().enumerate() {
                        row.checked = checked;
                        rows.set_row_data(index, row);
                    }
                } else if let Some(mut row) = rows.row_data(index as usize) {
                    row.checked = !row.checked;
                    rows.set_row_data(index as usize, row);
                }
                app.set_unreconcile_all_checked(rows.iter().all(|row| row.checked));
            }
            _ => (),
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, run_ui};
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    #[test]
    fn desktop_accounting_parity_unreconcile_checks_references_and_submits_only_selected_allocations() {
        run_ui(|events| {
            for (doctype, reference, voucher, against) in [
                ("Sales Invoice", "Payment Entry", "Payment Entry", "Sales Invoice"),
                ("Payment Entry", "Sales Order", "Payment Entry", "Sales Order"),
                ("Journal Entry", "Purchase Order", "Journal Entry", "Purchase Order"),
            ] {
                let unlinked = Arc::new(AtomicBool::new(false));
                let written = Arc::clone(&unlinked);
                let server = DeskServer::new(move |request| {
                    let method = request.route.strip_prefix("POST /api/method/").unwrap_or_default();
                    let unlinked = written.load(Ordering::Relaxed);
                    if request.route.starts_with("GET /api/resource/") && request.route.ends_with("/DOC-1") {
                        return DeskReply::json(json!({"data": {"name": "DOC-1", "doctype": doctype,
                            "docstatus": 1, "company": "Example", "voucher_type": "Bank Entry",
                            "outstanding_amount": if unlinked { 85 } else { 0 }}}));
                    }
                    match method {
                        HAS_REFERENCES => DeskReply::json(json!({"message": if unlinked { 0 } else { 2 }})),
                        LINKED => DeskReply::json(json!({"message": [
                            {"company": "Example", "reference_doctype": reference, "reference_name": "REF-1", "allocated_amount": 85, "account_currency": "USD"},
                            {"company": "Example", "reference_doctype": reference, "reference_name": "REF-2", "allocated_amount": 15, "currency": "USD"}
                        ]})),
                        CREATE => {
                            written.store(true, Ordering::Relaxed);
                            let notices = json!([json!({"message":"Payment allocation unlinked"}).to_string()]);
                            DeskReply::json(json!({"_server_messages": notices.to_string()}))
                        }
                        _ => DeskReply::json(json!({"message": {}})),
                    }
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: doctype.into(), name: "DOC-1".into() });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into()];
                    state.frappe_metadata.insert(doctype.into(), json!({"docs": [{"doctype":"DocType", "name":doctype, "fields":[]}]}));
                    for (kind, status, subtype) in [("Sales Order", 1, ""), (doctype, 0, ""), ("Journal Entry", 1, "Credit Note")] {
                        let doc = json!({"doctype": kind, "name":"DOC-1", "docstatus": status, "voucher_type": subtype});
                        assert!(!has_references(state.erp_client.as_ref().unwrap(), &doc));
                    }
                    super::super::super::form::refresh_frappe_form(app, &mut state, "DOC-1");
                }
                let visible = || app.get_frappe_form_grouped_actions().iter().any(|action| action == LABEL);
                events.until(LABEL, visible);
                app.invoke_frappe_action_selected(LABEL.into());
                events.until("allocation dialog", || app.get_unreconcile_open());
                let first = app.get_unreconcile_rows().row_data(0).unwrap();
                assert_eq!((first.company.as_str(), first.voucher_type.as_str(), first.voucher_no.as_str()), ("Example", reference, "REF-1"));
                assert!(first.amount.contains("85"));
                app.invoke_unreconcile_event("submit".into(), -1);
                assert_eq!(app.get_frappe_message_text(), "No Selection");
                assert!(app.get_unreconcile_open());
                assert!(!unlinked.load(Ordering::Relaxed));
                app.set_frappe_message_open(false);
                app.invoke_unreconcile_event("toggle".into(), -1);
                assert!(app.get_unreconcile_rows().iter().all(|row| row.checked));
                app.invoke_unreconcile_event("toggle".into(), 1);
                app.invoke_unreconcile_event("submit".into(), -1);
                events.until("unlinked voucher", || fixture.state.borrow().frappe_current_document_payload
                    .as_ref().is_some_and(|doc| doc["outstanding_amount"] == 85) && !visible());
                assert!(!app.get_unreconcile_open());
                assert_eq!(app.get_frappe_message_text(), "Payment allocation unlinked");
                let requests = server.requests.lock().unwrap();
                let calls: Vec<_> = requests.iter().filter_map(|request| {
                    let method = request.route.strip_prefix("POST /api/method/")?;
                    [HAS_REFERENCES, LINKED, CREATE].contains(&method)
                        .then(|| (method, serde_json::from_str::<Value>(&request.body).unwrap()))
                }).collect();
                let (voucher_no, against_no) = if doctype == "Sales Invoice" { ("REF-1", "DOC-1") } else { ("DOC-1", "REF-1") };
                assert_eq!(&calls[..3], &[
                    (HAS_REFERENCES, json!({"doctype": doctype, "docname": "DOC-1"})),
                    (LINKED, json!({"company": "Example", "doctype": doctype, "docname": "DOC-1"})),
                    (CREATE, json!({"selections": [{"company":"Example", "voucher_type":voucher, "voucher_no":voucher_no,
                        "against_voucher_type":against, "against_voucher_no":against_no}]})),
                ]);
            }
        });
    }
}
