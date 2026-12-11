use super::super::desktop_test_support::*;
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn party_item_rules_search_and_load_more_use_the_same_desk_result() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route != format!("POST /api/method/{RULES}") {
                return DeskReply::json(json!({"message": {}}));
            }
            let rows: Vec<_> = (1..=23).map(|n| json!({
                "name": format!("RULE-{n:02}"), "restrict_based_on": "Item",
                "based_on_value": format!("SKU-{n:02}"),
                "item_name": format!("{} {n:02}", if n % 2 == 0 { "Fresh" } else { "Frozen" })
            })).collect();
            DeskReply::json(json!({"message": rows}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Supplier".into(), name: "Supplier-A".into(),
        });
        let app = &fixture.app;
        crate::PILOT_STATE.with(|slot| *slot.borrow_mut() = Some(fixture.state.clone()));
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Supplier".into()];
            state.frappe_current_document = "Supplier-A".into();
            state.frappe_current_document_payload = Some(json!({"doctype": "Supplier", "name": "Supplier-A"}));
            state.frappe_boot = Some(json!({"user": {"can_read": ["Party Specific Item"]}}));
            state.frappe_metadata.insert("Supplier".into(), json!({"docs": [{
                "name": "Supplier", "doctype": "DocType", "fields": [
                    {"fieldname": "items_tab", "fieldtype": "Tab Break", "label": "Items"},
                    {"fieldname": "party_specific_items_html", "fieldtype": "HTML"}
                ]
            }]}));
            state.desk_loads.form_extras = Some(Default::default());
            super::super::super::form::load_party_item_panels(app, &mut state, "Items");
        }
        events.until("party restriction list", || rules(&fixture.state.borrow()).len() == 23);
        let panel = || app.get_frappe_form_panels().iter().find(|panel| panel.title == "Supplier Specific Items").unwrap();
        let visible = || panel().actions.iter().filter(|action| !action.document.is_empty())
            .map(|action| action.document.to_string()).collect::<Vec<_>>();
        assert_eq!(visible().len(), 10);
        assert!(panel().description.contains("Showing 10 of 23"));
        app.invoke_frappe_dashboard_create(RULE.into(), "more".into());
        assert_eq!(visible().len(), 20);
        assert!(panel().description.contains("Showing 20 of 23"));

        app.invoke_frappe_party_item_rule_search(" fReSh ".into());
        assert_eq!(visible(), (1..=10).map(|n| format!("SKU-{:02}", n * 2)).collect::<Vec<_>>());
        app.invoke_frappe_dashboard_create(RULE.into(), "more".into());
        assert_eq!(visible().last().unwrap(), "SKU-22");
        assert!(!panel().actions.iter().any(|action| action.field == "more"));

        app.invoke_frappe_party_item_rule_search("missing".into());
        assert!(visible().is_empty());
        assert!(panel().description.contains("No matching restrictions"));
        app.invoke_frappe_party_item_rule_search("".into());
        assert_eq!(visible().len(), 10);

        let requests = server.requests.lock().unwrap();
        let reads: Vec<_> = requests.iter().filter(|request| request.route == format!("POST /api/method/{RULES}")).collect();
        assert_eq!(reads.len(), 1);
        assert_eq!(serde_json::from_str::<Value>(&reads[0].body).unwrap(),
            json!({"party_type": "Supplier", "party": "Supplier-A"}));
        crate::PILOT_STATE.with(|slot| slot.borrow_mut().take());
    });
}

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
