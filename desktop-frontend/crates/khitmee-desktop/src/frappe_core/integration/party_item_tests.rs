use super::super::desktop_test_support::*;
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn party_item_rules_insert_and_delete_using_desk_payloads() {
    run_ui(|events| {
        let exists = AtomicBool::new(false);
        let server = DeskServer::new(move |request| {
            let args: Value = serde_json::from_str(&request.body).unwrap_or_default();
            let message = match request.route.as_str() {
                "POST /api/method/frappe.client.insert" => {
                    assert_eq!(args, json!({"doc":{"doctype":"Party Specific Item", "party_type":"Customer",
                        "party":"Cust-A", "restrict_based_on":"Brand", "based_on_value":"Fresh"}}));
                    assert!(!exists.swap(true, Ordering::SeqCst));
                    json!({"name":"RULE-A"})
                }
                "POST /api/method/frappe.client.delete" => {
                    assert_eq!(args, json!({"doctype":"Party Specific Item", "name":"RULE-A"}));
                    assert!(exists.swap(false, Ordering::SeqCst));
                    Value::Null
                }
                _ if request.route.ends_with(".get_party_specific_items") => {
                    assert_eq!(args, json!({"party_type":"Customer", "party":"Cust-A"}));
                    if exists.load(Ordering::SeqCst) {
                        json!([{"name":"RULE-A", "restrict_based_on":"Brand", "based_on_value":"Fresh"}])
                    } else {
                        json!([])
                    }
                }
                _ => Value::Null,
            };
            DeskReply::json(json!({"message":message}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype:"Customer".into(), name:"Cust-A".into(),
        });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Customer".into()];
            state.frappe_boot = Some(json!({"user":{"can_create":["Party Specific Item"],
                "can_delete":["Party Specific Item"]}}));
            state.frappe_current_document = "Cust-A".into();
            state.frappe_current_document_payload = Some(json!({"doctype":"Customer", "name":"Cust-A"}));
            state.desk_loads.form_extras = Some(Default::default());
        }
        let app = &fixture.app;
        app.invoke_frappe_dashboard_create("Party Specific Item".into(), "party".into());
        assert!(app.get_quick_entry_open());
        app.invoke_quick_entry_field_edited("restrict_based_on".into(), "Brand".into());
        app.invoke_quick_entry_field_edited("based_on_value".into(), "Fresh".into());
        app.invoke_quick_entry_save_clicked();
        events.until("updated rules", || !app.get_quick_entry_open());
        assert_eq!(rules(&fixture.state.borrow())[0]["name"], "RULE-A");
        app.invoke_frappe_dashboard_create("Party Specific Item".into(), "remove:RULE-A".into());
        assert!(app.get_confirm_dialog_open());
        app.invoke_confirm_dialog_confirmed("Delete".into());
        events.until("removed restriction", || !app.get_confirm_dialog_open());
        assert!(rules(&fixture.state.borrow()).is_empty());
        assert_eq!(fixture.state.borrow().frappe_current_document, "Cust-A");
    });
}
