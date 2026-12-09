use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};

#[test]
fn tax_charge_type_validates_references_and_resets_web_fields_without_rpc() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let cases = [
            (1, "", json!("1"), "", "", 0, 0, "Please select Charge Type first"),
            (1, "Actual", json!("1"), "Actual", "", 5, 19,
                "Can refer row only if the charge type is 'On Previous Row Amount' or 'Previous Row Total'"),
            (1, "On Net Total", json!("1"), "On Net Total", "", 5, 19,
                "Can refer row only if the charge type is 'On Previous Row Amount' or 'Previous Row Total'"),
            (1, "On Paid Amount", json!("1"), "On Paid Amount", "", 5, 19,
                "Can refer row only if the charge type is 'On Previous Row Amount' or 'Previous Row Total'"),
            (1, "On Previous Row Total", json!("1"), "", "1", 5, 19,
                "Cannot select charge type as 'On Previous Row Amount' or 'On Previous Row Total' for first row"),
            (2, "On Previous Row Amount", json!(2), "On Previous Row Amount", "", 5, 19,
                "Cannot refer row number greater than or equal to current row number for this Charge type"),
            (2, "On Previous Row Total", json!("1"), "On Previous Row Total", "1", 5, 19, ""),
            (1, "On Previous Row Amount", json!(""), "On Previous Row Amount", "", 5, 19, ""),
            (1, "On Item Quantity", json!("1"), "On Item Quantity", "1", 5, 19, ""),
            (1, "Actual", json!(""), "Actual", "", 5, 19, ""),
        ];
        for (case, (idx, charge_type, row_id, expected_type, expected_id, rate, amount, warning)) in
            cases.into_iter().enumerate()
        {
            let (doctype, child) = if case % 2 == 0 {
                ("Sales Invoice", "Sales Taxes and Charges")
            } else {
                ("Purchase Order", "Purchase Taxes and Charges")
            };
            let fixture = DeskFixture::signed_in(
                &server.url,
                Route::Form {
                    doctype: doctype.into(),
                    name: "TX-1".into(),
                },
            );
            let tax = json!({
                "doctype": child, "name": "tax-1", "idx": idx, "charge_type": "On Net Total",
                "account_head": "VAT - Output - AC", "row_id": row_id, "rate": 5, "tax_amount": 19,
            });
            let mut taxes = vec![Value::Null; idx - 1];
            taxes.push(tax);
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec![doctype.into()];
                state.frappe_current_document = "TX-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": doctype, "name": "TX-1", "docstatus": 0, "taxes": taxes,
                }));
                state.frappe_metadata.insert(
                    doctype.into(),
                    json!({"docs": [
                        {"doctype": "DocType", "name": doctype, "fields": [
                            {"fieldname": "taxes", "fieldtype": "Table", "options": child},
                        ]},
                        {"doctype": "DocType", "name": child, "fields": [
                            {"fieldname": "charge_type", "fieldtype": "Select"},
                            {"fieldname": "rate", "fieldtype": "Float"},
                            {"fieldname": "tax_amount", "fieldtype": "Currency"},
                        ]},
                    ]}),
                );
            }
            let app = &fixture.app;
            let row = (idx - 1) as i32;
            app.set_frappe_show_primary_action(true);
            let request_count = server.requests.lock().unwrap().len();
            if case % 2 == 0 {
                app.invoke_frappe_grid_edit(
                    "taxes".into(),
                    row,
                    "charge_type".into(),
                    charge_type.into(),
                );
            } else {
                app.invoke_frappe_grid_open("taxes".into(), row);
                app.invoke_child_modal_field_edited("charge_type".into(), charge_type.into());
            }
            let state = fixture.state.borrow();
            let tax = &state.frappe_current_document_payload.as_ref().unwrap()["taxes"][idx - 1];
            assert_eq!(tax["charge_type"], expected_type, "case {case}");
            assert_eq!(tax["row_id"], expected_id, "case {case}");
            assert_eq!(tax["rate"].as_f64(), Some(rate as f64), "case {case}");
            assert_eq!(
                tax["tax_amount"].as_f64(),
                Some(amount as f64),
                "case {case}"
            );
            assert_eq!(tax["description"], "VAT - Output", "case {case}");
            assert_eq!(
                app.get_frappe_message_open(),
                !warning.is_empty(),
                "case {case}"
            );
            assert_eq!(app.get_frappe_message_text(), warning, "case {case}");
            if !warning.is_empty() {
                assert_eq!(app.get_frappe_message_title(), "Error", "case {case}");
            }
            if case % 2 == 1 && warning.is_empty() {
                let desk = fixture.desk.borrow();
                let fields = &desk.write.state.child_row_modal.fields;
                let rate = fields.iter().find(|field| field.key == "rate").unwrap();
                let amount = fields
                    .iter()
                    .find(|field| field.key == "tax_amount")
                    .unwrap();
                assert_eq!(rate.required, expected_type != "Actual");
                assert_eq!(rate.read_only, expected_type == "Actual");
                assert_eq!(amount.required, expected_type == "Actual");
                assert_eq!(amount.read_only, expected_type != "Actual");
            }
            let requests = server.requests.lock().unwrap();
            assert_eq!(
                requests.len(),
                request_count,
                "case {case}: {:?}",
                &requests[request_count..]
            );
        }
    });
}
