use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};

fn tax_form(url: &str, doctype: &str, child: &str, taxes: Value) -> DeskFixture {
    let fixture = DeskFixture::signed_in(
        url,
        Route::Form {
            doctype: doctype.into(),
            name: "TX-1".into(),
        },
    );
    {
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes = vec![doctype.into()];
        state.frappe_current_document = "TX-1".into();
        state.frappe_current_document_payload = Some(json!({
            "doctype": doctype, "name": "TX-1", "docstatus": 0, "taxes": taxes,
            "conversion_rate": 1, "items": [{"qty": 1, "rate": 100, "conversion_factor": 1}],
        }));
        state.frappe_metadata.insert(
            doctype.into(),
            json!({"docs": [
                {"doctype": "DocType", "name": doctype, "fields": [
                    {"fieldname": "taxes", "fieldtype": "Table", "options": child},
                ]},
                {"doctype": "DocType", "name": child, "fields": [
                    {"fieldname": "account_head", "fieldtype": "Link", "options": "Account"},
                    {"fieldname": "charge_type", "fieldtype": "Select"},
                    {"fieldname": "rate", "fieldtype": "Float"},
                    {"fieldname": "row_id", "fieldtype": "Data"},
                    {"fieldname": "tax_amount", "fieldtype": "Currency"},
                ]},
            ]}),
        );
    }
    fixture.app.set_frappe_show_primary_action(true);
    fixture
}

#[test]
fn tax_rows_account_head_uses_web_rate_lookup_and_charge_type_warning() {
    run_ui(|events| {
        const LOOKUP: &str = "GET /api/method/erpnext.controllers.accounts_controller.get_tax_rate";
        let server = DeskServer::new(|request| {
            let message = match request.route.split_once('?').map(|(_, query)| query) {
                Some("account_head=Output+Tax+-+AC") => {
                    json!({"tax_rate": 7.5, "account_name": "Output Tax"})
                }
                Some("account_head=Input+Tax+-+AC") => {
                    json!({"tax_rate": null, "account_name": "Input Tax"})
                }
                _ => json!({}),
            };
            DeskReply::json(json!({"message": message}))
        });
        for (doctype, child) in [
            ("Sales Order", "Sales Taxes and Charges"),
            ("Purchase Invoice", "Purchase Taxes and Charges"),
        ] {
            let fixture = tax_form(
                &server.url,
                doctype,
                child,
                json!([
                    {"doctype": child, "name": "tax-1", "idx": 1, "charge_type": ""},
                    {"doctype": child, "name": "tax-2", "idx": 2, "charge_type": "On Net Total", "description": "Old"},
                    {"doctype": child, "name": "tax-3", "idx": 3, "charge_type": "Actual", "rate": 3, "tax_amount": 11},
                    {"doctype": child, "name": "tax-4", "idx": 4, "charge_type": "On Net Total", "rate": 9},
                ]),
            );
            let app = &fixture.app;
            let row = |index: usize| {
                fixture
                    .state
                    .borrow()
                    .frappe_current_document_payload
                    .as_ref()
                    .unwrap()["taxes"][index]
                    .clone()
            };
            server.requests.lock().unwrap().clear();
            app.invoke_frappe_grid_edit(
                "taxes".into(),
                0,
                "account_head".into(),
                "Output Tax - AC".into(),
            );
            assert_eq!(row(0)["account_head"], "");
            assert_eq!(
                app.get_frappe_message_text(),
                "Please select Charge Type first"
            );
            assert!(app.get_frappe_message_open());
            assert!(server.requests.lock().unwrap().is_empty());
            app.set_frappe_message_open(false);

            app.invoke_frappe_grid_edit(
                "taxes".into(),
                1,
                "account_head".into(),
                "Output Tax - AC".into(),
            );
            events.until("account lookup", || !app.get_frappe_form_busy());
            assert_eq!(
                row(1)["description"],
                "Output Tax",
                "{:?}",
                server.requests.lock().unwrap()
            );
            assert_eq!(row(1)["rate"].as_f64(), Some(7.5));
            assert_eq!(row(1)["tax_amount"].as_f64(), Some(7.5));

            app.invoke_frappe_grid_open("taxes".into(), 2);
            app.invoke_child_modal_field_edited("account_head".into(), "Output".into());
            assert_eq!(row(2)["account_head"], "Output");
            assert!(!app.get_frappe_form_busy());
            assert_eq!(server.requests.lock().unwrap().len(), 1);
            app.invoke_child_modal_field_accepted("account_head".into(), "Output Tax - AC".into());
            events.until("actual account lookup", || !app.get_frappe_form_busy());
            assert_eq!(row(2)["description"], "Output Tax");
            assert_eq!(row(2)["rate"].as_f64(), Some(3.0));
            assert_eq!(row(2)["tax_amount"].as_f64(), Some(11.0));

            app.invoke_frappe_grid_edit(
                "taxes".into(),
                3,
                "account_head".into(),
                "Input Tax - AC".into(),
            );
            events.until("unrated account lookup", || !app.get_frappe_form_busy());
            assert_eq!(row(3)["description"], "Input Tax");
            assert_eq!(row(3)["rate"].as_f64(), Some(0.0));

            let requests = server.requests.lock().unwrap();
            let lookups: Vec<_> = requests
                .iter()
                .filter(|request| request.route.starts_with(LOOKUP))
                .map(|request| {
                    (
                        request.route.strip_prefix(LOOKUP).unwrap(),
                        request.body.as_str(),
                    )
                })
                .collect();
            assert_eq!(
                lookups,
                [
                    ("?account_head=Output+Tax+-+AC", ""),
                    ("?account_head=Output+Tax+-+AC", ""),
                    ("?account_head=Input+Tax+-+AC", "")
                ]
            );
        }
    });
}

#[test]
fn tax_account_typed_in_row_modal_is_looked_up_on_focus_loss_or_close() {
    run_ui(|events| {
        let server = DeskServer::new(|_| {
            DeskReply::json(json!({"message": {"tax_rate": 5, "account_name": "Output Tax"}}))
        });
        let child = "Sales Taxes and Charges";
        let fixture = tax_form(
            &server.url,
            "Sales Order",
            child,
            json!([
                {"doctype": child, "name": "tax-1", "idx": 1, "charge_type": "On Net Total", "rate": 9, "description": "Old"},
                {"doctype": child, "name": "tax-2", "idx": 2, "charge_type": "On Net Total", "rate": 9, "description": "Old"},
            ]),
        );
        let app = &fixture.app;
        let row = |index: usize| {
            fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["taxes"][index].clone()
        };
        let lookups = || {
            server.requests.lock().unwrap().iter()
                .filter(|request| request.route.contains("accounts_controller.get_tax_rate"))
                .count()
        };

        app.invoke_frappe_grid_open("taxes".into(), 0);
        app.invoke_child_modal_field_committed("account_head".into(), "Old".into());
        assert_eq!(lookups(), 0);
        app.invoke_child_modal_field_edited("account_head".into(), "Output Tax - AC".into());
        app.invoke_child_modal_field_committed("account_head".into(), "Output Tax - AC".into());
        events.until("focus-loss lookup", || !app.get_frappe_form_busy());
        assert_eq!(lookups(), 1);
        assert_eq!(row(0)["description"], "Output Tax");
        assert_eq!(row(0)["rate"].as_f64(), Some(5.0));
        app.invoke_child_modal_field_committed("account_head".into(), "Output Tax - AC".into());
        assert_eq!(lookups(), 1);

        app.invoke_frappe_grid_open("taxes".into(), 1);
        app.invoke_child_modal_field_edited("account_head".into(), "Output Tax - AC".into());
        app.invoke_child_modal_closed();
        events.until("close lookup", || !app.get_frappe_form_busy());
        assert_eq!(lookups(), 2);
        assert_eq!(row(1)["description"], "Output Tax");
        assert_eq!(row(1)["rate"].as_f64(), Some(5.0));
    });
}

#[test]
fn deleting_a_tax_row_with_a_typed_account_drops_its_pending_lookup() {
    run_ui(|_events| {
        let server = DeskServer::new(|_| {
            DeskReply::json(json!({"message": {"tax_rate": 5, "account_name": "Output Tax"}}))
        });
        let child = "Sales Taxes and Charges";
        let fixture = tax_form(
            &server.url,
            "Sales Order",
            child,
            json!([
                {"doctype": child, "name": "tax-1", "idx": 1, "charge_type": "On Net Total", "rate": 9},
                {"doctype": child, "name": "tax-2", "idx": 2, "charge_type": "On Net Total", "rate": 9},
            ]),
        );
        let app = &fixture.app;
        app.invoke_frappe_grid_open("taxes".into(), 1);
        app.invoke_child_modal_field_edited("account_head".into(), "Output Tax - AC".into());
        app.invoke_child_modal_delete_row_clicked();
        app.invoke_child_modal_field_committed("account_head".into(), "Output Tax - AC".into());
        app.invoke_child_modal_closed();
        assert!(!app.get_frappe_form_busy());
        assert!(!server.requests.lock().unwrap().iter()
            .any(|request| request.route.contains("accounts_controller.get_tax_rate")));
        let taxes = fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["taxes"].clone();
        assert_eq!(taxes.as_array().map(Vec::len), Some(1));
    });
}

#[test]
fn tax_account_typed_while_lookup_is_busy_is_refreshed_after_close() {
    run_ui(|events| {
        const LOOKUP: &str = "GET /api/method/erpnext.controllers.accounts_controller.get_tax_rate";
        let server = DeskServer::new(|request| {
            let message = match request.route.split_once('?').map(|(_, query)| query) {
                Some("account_head=Account+A") => json!({"tax_rate": 5, "account_name": "Tax A"}),
                Some("account_head=Account+B") => json!({"tax_rate": 12, "account_name": "Tax B"}),
                _ => json!({}),
            };
            DeskReply::json(json!({"message": message}))
        });
        let child = "Sales Taxes and Charges";
        let fixture = tax_form(&server.url, "Sales Order", child, json!([
            {"doctype": child, "name": "tax-1", "idx": 1, "charge_type": "On Net Total", "rate": 9},
        ]));
        let app = &fixture.app;

        app.invoke_frappe_grid_open("taxes".into(), 0);
        app.invoke_child_modal_field_edited("account_head".into(), "Account A".into());
        app.invoke_child_modal_field_accepted("account_head".into(), "Account A".into());
        assert!(app.get_frappe_form_busy());
        app.invoke_child_modal_field_edited("account_head".into(), "Account B".into());
        app.invoke_child_modal_closed();
        events.until("both tax account lookups", || !app.get_frappe_form_busy());

        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        let tax = &doc["taxes"][0];
        assert_eq!(tax["account_head"], "Account B");
        assert_eq!(tax["description"], "Tax B");
        assert_eq!(tax["rate"].as_f64(), Some(12.0));
        assert_eq!(tax["tax_amount"].as_f64(), Some(12.0));
        assert_eq!(doc["grand_total"].as_f64(), Some(112.0));
        let requests = server.requests.lock().unwrap();
        let lookups: Vec<_> = requests.iter().filter_map(|request| {
            Some((request.route.strip_prefix(LOOKUP)?, request.body.as_str()))
        }).collect();
        assert_eq!(lookups, [("?account_head=Account+A", ""), ("?account_head=Account+B", "")]);
    });
}
