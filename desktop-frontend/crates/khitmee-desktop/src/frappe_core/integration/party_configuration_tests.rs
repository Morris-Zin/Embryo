use super::super::desktop_test_support::*;
use super::*;

#[test]
fn internal_supplier_and_customer_loyalty_follow_desk_and_parties_link() {
    run_ui(|events| {
        const LINK: &str = "POST /api/method/erpnext.accounts.doctype.party_link.party_link.create_party_link";
        let server = DeskServer::new(|request| {
            if request.route == LINK {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                    "primary_role":"Supplier", "primary_party":"Supp", "secondary_party":"Cust",
                }));
            }
            DeskReply::json(json!({"message":null}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Supplier".into(), name: "Supp".into(),
        });
        let app = &fixture.app;
        let field = json!({"fieldname":"represents_company", "fieldtype":"Link"});
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Supplier".into()];
            state.frappe_current_document = "Supp".into();
            state.frappe_boot = Some(json!({"user":{"can_create":["Party Link"],
                "defaults":{"enable_common_party_accounting":"1"}}}));
            state.frappe_current_document_payload = Some(json!({"doctype":"Supplier", "name":"Supp",
                "is_internal_supplier":1, "represents_company":"Co", "companies":[{"company":"Other"}],
            }));
            assert!(super::super::form::frappe_field_required(&field, state.frappe_current_document_payload.as_ref().unwrap()));
            assert!(edit_frappe_form_field(app, &mut state, "is_internal_supplier", "Check", "0"));
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["represents_company"], "");
            assert_eq!(doc["companies"], json!([]));
            assert!(!super::super::form::frappe_field_required(&field, doc));
        }
        app.invoke_frappe_action_selected("Link with Customer".into());
        assert!(app.get_quick_entry_open());
        app.invoke_quick_entry_field_edited("customer".into(), "Cust".into());
        app.invoke_quick_entry_save_clicked();
        events.until("common party link created", || !app.get_quick_entry_open());
        assert_eq!(server.requests.lock().unwrap().iter().filter(|request| request.route == LINK).count(), 1);
        assert_eq!(fixture.state.borrow().frappe_current_document, "Supp");

        let mut state = fixture.state.borrow_mut();
        state.frappe_current_document_payload = Some(json!({"doctype":"Customer", "name":"Cust",
            "is_internal_customer":1, "represents_company":"Co", "loyalty_program":"Old", "loyalty_program_tier":"Gold",
        }));
        assert!(super::super::form::frappe_field_required(&field, state.frappe_current_document_payload.as_ref().unwrap()));
        assert!(edit_frappe_form_field(app, &mut state, "is_internal_customer", "Check", "0"));
        assert!(edit_frappe_form_field(app, &mut state, "loyalty_program", "Link", "New"));
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["represents_company"], "Co");
        assert!(doc["loyalty_program_tier"].is_null());
        assert!(!super::super::form::frappe_field_required(&field, doc));
    });
}
