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
