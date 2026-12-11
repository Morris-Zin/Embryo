use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};
use std::collections::HashMap;

const GROUP: &str = "POST /api/method/run_doc_method";
const SAVE: &str = "POST /api/method/frappe.desk.form.save.savedocs";

fn form_args(body: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://fixture/?{body}")).unwrap()
        .query_pairs().into_owned().collect()
}

fn master_fixture(url: &str, doc: &Value) -> DeskFixture {
    let doctype = doc["doctype"].as_str().unwrap();
    let name = doc["name"].as_str().unwrap();
    let fixture = DeskFixture::signed_in(url, Route::Form { doctype: doctype.into(), name: name.into() });
    let mut state = fixture.state.borrow_mut();
    state.frappe_doctypes[0] = doctype.into();
    state.frappe_current_document = name.into();
    state.frappe_current_document_payload = Some(doc.clone());
    state.frappe_boot = Some(json!({"user": {"can_read": [doctype], "can_write": [doctype]}}));
    state.frappe_metadata.insert(doctype.into(), json!({"docs": [
        {"doctype": "DocType", "name": doctype, "fields": []}
    ]}));
    drop(state);
    fixture
}

#[test]
fn party_master_group_actions_sync_the_current_document() {
    run_ui(|events| {
        for (doctype, group, method) in [
            ("Customer", "customer_group", "get_customer_group_details"),
            ("Supplier", "supplier_group", "get_supplier_group_details"),
        ] {
            let server = DeskServer::new(move |request| {
                if request.route != GROUP {
                    return DeskReply::json(json!({}));
                }
                let args = form_args(&request.body);
                assert_eq!(args.len(), 2);
                assert_eq!(args["method"], method);
                let mut doc: Value = serde_json::from_str(&args["docs"]).unwrap();
                assert_eq!(doc["name"], "Party-1");
                assert_eq!(doc["doctype"], doctype);
                assert_eq!(doc["modified"], "2026-12-09 09:00:00");
                assert!(matches!(doc[group].as_str(), Some("Original" | "Replacement")));
                doc["payment_terms"] = json!(format!("Terms for {}", doc[group].as_str().unwrap()));
                doc["accounts"] = json!([{"company": "Company A", "account": "Group Account"}]);
                if doctype == "Customer" {
                    doc["credit_limits"] = json!([{"company": "Company A", "credit_limit": 123}]);
                    doc["default_price_list"] = json!("Retail");
                    doc["modified"] = json!("2026-12-09 09:01:00");
                }
                DeskReply::json(json!({"docs": [doc]}))
            });
            let mut doc = json!({"name": "Party-1", "doctype": doctype, "docstatus": 0,
                "modified": "2026-12-09 09:00:00", "accounts": [{"account": "Previous"}]});
            doc[group] = json!("Original");
            let fixture = master_fixture(&server.url, &doc);
            let app = &fixture.app;
            app.invoke_frappe_action_selected(format!("Get {doctype} Group Details").into());
            events.until("get group details", || !app.get_frappe_form_busy());
            let current = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            assert_eq!(current()["payment_terms"], "Terms for Original");
            assert_eq!(current()["accounts"][0]["account"], "Group Account");
            assert_eq!(fixture.state.borrow().frappe_form_dirty, doctype == "Supplier");
            if doctype == "Supplier" {
                assert!(desk_writes::edit_transaction_header(app, &fixture.state.borrow(),
                    &fixture.desk.borrow(), group, "Link", "Replacement"));
                events.until("supplier group edit", || !app.get_frappe_form_busy());
                assert_eq!(current()[group], "Replacement");
                assert_eq!(current()["payment_terms"], "Terms for Replacement");
            } else {
                assert_eq!(current()["modified"], "2026-12-09 09:01:00");
                assert_eq!(current()["credit_limits"][0]["credit_limit"], 123);
                assert_eq!(current()["default_price_list"], "Retail");
            }
            let calls = server.requests.lock().unwrap();
            assert_eq!(calls.iter().filter(|call| call.route == GROUP).count(),
                if doctype == "Supplier" { 2 } else { 1 });
            assert!(!calls.iter().any(|call| call.route == SAVE));
        }
    });
}

#[test]
fn customer_credit_limit_prompt_saves_company_row_and_keeps_previous_state_on_error() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route != SAVE {
                return DeskReply::json(json!({}));
            }
            let args = form_args(&request.body);
            assert_eq!(args["action"], "Save");
            let mut doc: Value = serde_json::from_str(&args["doc"]).unwrap();
            assert_eq!(doc["name"], "Buyer");
            assert_eq!(doc["__unsaved"], 1);
            assert_eq!(doc["credit_limits"][0]["company"], "Company A");
            let amount = if doc["credit_limits"].as_array().unwrap().len() == 2 {
                assert_eq!(doc["credit_limits"][0]["credit_limit"].as_f64(), Some(500.0));
                let added = &doc["credit_limits"][1];
                assert_eq!(added["company"], "Company B");
                assert_eq!(added["parentfield"], "credit_limits");
                assert_eq!(added["doctype"], "Customer Credit Limit");
                added["credit_limit"].as_f64().unwrap()
            } else {
                doc["credit_limits"][0]["credit_limit"].as_f64().unwrap()
            };
            if amount == 1800.0 {
                doc.as_object_mut().unwrap().remove("__unsaved");
                DeskReply::json(json!({"docs": [doc]}))
            } else {
                assert_eq!(amount, 900.0);
                DeskReply::json(json!({"message": "Invalid credit limit"})).status("417 Expectation Failed")
            }
        });
        let fixture = master_fixture(&server.url, &json!({"name": "Buyer", "doctype": "Customer",
            "docstatus": 0, "credit_limits": [{"company": "Company A", "credit_limit": 500}]}));
        let mut extras = super::super::form::FormExtras::default();
        extras.customer_companies = Some(json!(["Company A", "Company B"]));
        fixture.state.borrow_mut().desk_loads.form_extras = Some(extras);
        let app = &fixture.app;
        let open = || app.invoke_frappe_dashboard_create("Customer".into(), "credit_limits".into());
        let amount = || app.get_customer_credit_fields().row_data(1).unwrap().value;
        let limits = || fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["credit_limits"].clone();
        open();
        assert!(app.get_customer_credit_open());
        assert_eq!(amount(), "500");
        for invalid in ["500x", "NaN", "Infinity", "-inf", "1e999"] {
            app.invoke_customer_credit_edited("credit_limit".into(), invalid.into());
            app.invoke_customer_credit_save();
            assert!(app.get_customer_credit_open());
            assert_eq!(amount(), invalid);
            assert_eq!(app.get_customer_credit_error(), "Enter a valid credit limit.");
            assert_eq!(limits(), json!([{"company": "Company A", "credit_limit": 500}]));
            assert!(!server.requests.lock().unwrap().iter().any(|req| req.route == SAVE));
        }
        app.invoke_customer_credit_edited("credit_limit".into(), "900".into());
        app.invoke_customer_credit_save();
        events.until("failed credit limit save", || !app.get_frappe_form_busy());
        assert_eq!(limits(), json!([{"company": "Company A", "credit_limit": 500}]));
        assert!(!fixture.state.borrow().frappe_form_dirty);

        open();
        app.invoke_customer_credit_edited("company".into(), "Company B".into());
        assert_eq!(amount(), "0");
        app.invoke_customer_credit_edited("credit_limit".into(), "900".into());
        app.invoke_customer_credit_save();
        events.until("failed new credit limit save", || !app.get_frappe_form_busy());
        assert_eq!(limits().as_array().unwrap().len(), 1);
        assert!(!fixture.state.borrow().frappe_form_dirty);

        open();
        app.invoke_customer_credit_edited("company".into(), "Company B".into());
        app.invoke_customer_credit_edited("credit_limit".into(), " 1,800 ".into());
        app.invoke_customer_credit_save();
        events.until("saved credit limit", || !app.get_frappe_form_busy());
        assert_eq!(limits()[1]["credit_limit"].as_f64(), Some(1800.0));
        assert!(!fixture.state.borrow().frappe_form_dirty);
        assert_eq!(app.get_frappe_banner_text(), "Credit limit updated");
        assert_eq!(server.requests.lock().unwrap().iter().filter(|req| req.route == SAVE).count(), 3);
    });
}
