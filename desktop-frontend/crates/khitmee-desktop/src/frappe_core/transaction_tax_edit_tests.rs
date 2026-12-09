use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};

fn tax_form(url: &str) -> DeskFixture {
    let fixture = DeskFixture::signed_in(
        url,
        Route::Form {
            doctype: "Sales Order".into(),
            name: "SO-1".into(),
        },
    );
    let mut state = fixture.state.borrow_mut();
    state.frappe_doctypes[0] = "Sales Order".into();
    state.frappe_current_document = "SO-1".into();
    state.desk_loads.form_extras = Some(Default::default());
    state.frappe_boot.as_mut().unwrap()["user"]["can_write"] = json!(["Sales Order"]);
    state.frappe_metadata.insert(
        "Sales Order".into(),
        json!({"docs": [
            {"doctype": "DocType", "name": "Sales Order", "fields": [
                {"fieldname": "taxes", "fieldtype": "Table", "options": "Sales Taxes and Charges"}
            ]},
            {"doctype": "DocType", "name": "Sales Taxes and Charges", "fields": [
                {"fieldname": "rate", "fieldtype": "Float", "in_list_view": 1},
                {"fieldname": "tax_amount", "fieldtype": "Currency", "in_list_view": 1},
                {"fieldname": "row_id", "fieldtype": "Int", "in_list_view": 1}
            ]}
        ]}),
    );
    state.frappe_current_document_payload = Some(json!({
        "doctype": "Sales Order", "name": "SO-1", "conversion_rate": 1,
        "items": [{"qty": 1, "rate": 100}],
        "taxes": [
            {"doctype": "Sales Taxes and Charges", "idx": 1, "account_head": "VAT - K",
                "charge_type": "On Net Total", "rate": 10},
            {"doctype": "Sales Taxes and Charges", "idx": 2, "account_head": "Fees - K",
                "charge_type": "Actual", "tax_amount": 5},
            {"doctype": "Sales Taxes and Charges", "idx": 3, "account_head": "Other - K",
                "charge_type": "On Previous Row Amount", "row_id": 2, "rate": 10}
        ]
    }));
    super::super::form::render_frappe_form(&fixture.app, &mut state, true);
    drop(state);
    fixture
}

fn tax_draft(fixture: &DeskFixture) -> Value {
    fixture
        .state
        .borrow()
        .frappe_current_document_payload
        .clone()
        .unwrap()
}

#[test]
fn transaction_tax_edits_recalculate_rates_amounts_and_references_without_rpc() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({})));
        let fixture = tax_form(&server.url);
        let app = &fixture.app;
        let before = server.requests.lock().unwrap().len();

        app.invoke_frappe_grid_edit("taxes".into(), 0, "rate".into(), "20".into());
        assert_eq!(tax_draft(&fixture)["grand_total"].as_f64(), Some(125.5));
        assert_eq!(tax_draft(&fixture)["taxes"][0]["description"], "VAT");

        app.invoke_frappe_grid_open("taxes".into(), 1);
        app.invoke_child_modal_field_edited("tax_amount".into(), "8".into());
        assert_eq!(tax_draft(&fixture)["grand_total"].as_f64(), Some(128.8));
        app.invoke_child_modal_field_edited("tax_amount".into(), "8.".into());
        let typed = slint::Model::iter(&app.get_child_modal_fields())
            .find(|field| field.key == "tax_amount").map(|field| field.value.to_string());
        assert_eq!(typed.as_deref(), Some("8."));
        app.invoke_child_modal_field_edited("tax_amount".into(), "8".into());

        app.invoke_frappe_grid_edit("taxes".into(), 2, "row_id".into(), "1".into());
        assert_eq!(tax_draft(&fixture)["grand_total"].as_f64(), Some(130.0));
        assert_eq!(server.requests.lock().unwrap().len(), before);
    });
}

#[test]
fn transaction_tax_edits_apply_desk_validation_before_calculation() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({})));
        let fixture = tax_form(&server.url);
        let app = &fixture.app;
        let before = server.requests.lock().unwrap().len();
        app.invoke_frappe_grid_edit("taxes".into(), 0, "rate".into(), "20".into());
        app.invoke_frappe_grid_edit("taxes".into(), 2, "row_id".into(), "3".into());
        assert_eq!(tax_draft(&fixture)["taxes"][2]["row_id"], "");
        assert_eq!(tax_draft(&fixture)["grand_total"].as_f64(), Some(125.5));
        assert!(app.get_frappe_message_open());
        assert!(app
            .get_frappe_message_text()
            .contains("Cannot refer row number"));

        fixture
            .state
            .borrow_mut()
            .frappe_current_document_payload
            .as_mut()
            .unwrap()["taxes"][1]["charge_type"] = json!("");
        app.invoke_frappe_grid_open("taxes".into(), 1);
        app.invoke_child_modal_field_edited("tax_amount".into(), "8".into());
        let draft = tax_draft(&fixture);
        assert_eq!(draft["taxes"][1]["tax_amount"].as_f64(), Some(0.0));
        assert_eq!(draft["taxes"][1]["rate"].as_f64(), Some(0.0));
        let shown = slint::Model::iter(&app.get_child_modal_fields())
            .find(|field| field.key == "tax_amount").map(|field| field.value.to_string());
        assert_ne!(shown.as_deref(), Some("8"));
        assert!(app
            .get_frappe_message_text()
            .contains("Please select Charge Type first"));
        assert_eq!(server.requests.lock().unwrap().len(), before);
    });
}

#[test]
fn transaction_tax_edits_recalculate_after_grid_and_dialog_remove_without_rpc() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({})));
        let fixture = tax_form(&server.url);
        let app = &fixture.app;
        let before = server.requests.lock().unwrap().len();

        app.invoke_frappe_grid_select("taxes".into(), 2, true);
        app.invoke_frappe_grid_delete_selected("taxes".into());
        assert_eq!(tax_draft(&fixture)["grand_total"].as_f64(), Some(115.0));

        app.invoke_frappe_grid_open("taxes".into(), 1);
        app.invoke_child_modal_delete_row_clicked();
        let draft = tax_draft(&fixture);
        assert_eq!(draft["taxes"].as_array().unwrap().len(), 1);
        assert_eq!(draft["grand_total"].as_f64(), Some(110.0));
        assert_eq!(server.requests.lock().unwrap().len(), before);
    });
}
