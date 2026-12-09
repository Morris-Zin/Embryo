use super::desktop_test_support::*;
use super::*;
use crate::frappe_core::{transaction_totals::TransactionSettings, transaction_triggers};
use serde_json::{json, Value};

const ITEM_TAX_INFO: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_info";

#[test]
fn transaction_item_tax_map_skips_blank_items_and_linked_returns() {
    let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
    let client = ErpClient::from_session_sid(&server.url, SID).unwrap();
    let request_count = server.requests.lock().unwrap().len();
    let settings = TransactionSettings {
        defaults: &Default::default(),
        boot: None,
        metadata: None,
    };
    for original in [
        json!({"doctype": "Sales Invoice", "items": [{"name": "row-1", "item_code": ""}]}),
        json!({"doctype": "Sales Invoice", "is_return": 1, "return_against": "SI-1",
            "items": [{"name": "row-1", "item_code": "ITEM", "item_tax_template": "Keep"}]}),
    ] {
        let mut doc = original.clone();
        transaction_triggers::apply_header_trigger(&client, &mut doc, "tax_category", &settings)
            .unwrap();
        assert_eq!(doc, original);
    }
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        request_count,
        "{:?}",
        &requests[request_count..]
    );
}

#[test]
fn transaction_item_tax_map_refreshes_duplicate_item_codes_on_company_and_category_edits() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            let message = match request.route.as_str() {
                "POST /api/method/frappe.client.validate_link_and_fetch" => {
                    json!({"name": "New Company"})
                }
                ITEM_TAX_INFO => json!({
                    "row-1": {"item_tax_template": "Standard", "item_tax_rate": "{\"VAT\": 7, \"Exempt\": \"N/A\"}"},
                    "row-2": {"item_tax_template": "Reduced", "item_tax_rate": "{\"VAT\": 3}"},
                    "row-3": {"item_tax_rate": "{}"},
                }),
                _ => json!({}),
            };
            DeskReply::json(json!({"message": message}))
        });
        for (doctype, key, input) in [
            ("Purchase Receipt", "company", "New Company"),
            ("Quotation", "tax_category", "Wholesale"),
            ("Sales Order", "tax_category", ""),
        ] {
            let fixture = DeskFixture::signed_in(
                &server.url,
                Route::Form {
                    doctype: doctype.into(),
                    name: "TX-1".into(),
                },
            );
            let original = json!({
                "doctype": doctype, "name": "TX-1", "docstatus": 0, "company": "Old Company",
                "tax_category": "Retail", "currency": "USD", "taxes": [],
                "items": [
                    {"name": "row-1", "item_code": "ITEM", "base_net_rate": 100, "item_tax_template": "Old A", "item_tax_rate": "{\"VAT\": 1}"},
                    {"name": "row-2", "item_code": "ITEM", "base_net_rate": 80, "item_tax_template": "Old B"},
                    {"name": "row-3", "item_code": "OTHER", "item_tax_template": "Keep", "item_tax_rate": "{\"VAT\": 2}"},
                    {"name": "row-4", "item_code": "", "base_net_rate": 30, "item_tax_template": "Ignored"},
                    {"name": "row-5", "item_code": "NEW", "base_net_rate": null},
                ],
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec![doctype.into()];
                state.frappe_current_document = "TX-1".into();
                state.frappe_current_document_payload = Some(original.clone());
                state.frappe_boot = Some(json!({"user": {"defaults": {
                    "add_taxes_from_item_tax_template": "1",
                }}}));
            }
            server.requests.lock().unwrap().clear();
            let app = &fixture.app;
            if key == "company" {
                desk_writes::choose_form_link(
                    app,
                    &fixture.state.borrow(),
                    &fixture.desk.borrow(),
                    key.into(),
                    "Company".into(),
                    input.into(),
                );
            } else {
                assert!(desk_writes::edit_transaction_header(
                    app,
                    &fixture.state.borrow(),
                    &fixture.desk.borrow(),
                    key,
                    "Link",
                    input,
                ));
            }
            events.until("item tax map", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc[key], input);
            assert_eq!(doc["items"][0]["item_tax_template"], "Standard");
            assert_eq!(
                doc["items"][0]["item_tax_rate"],
                "{\"VAT\": 7, \"Exempt\": \"N/A\"}"
            );
            assert_eq!(doc["items"][1]["item_tax_template"], "Reduced");
            assert_eq!(doc["items"][1]["item_tax_rate"], "{\"VAT\": 3}");
            assert_eq!(doc["items"][2], original["items"][2]);
            assert_eq!(doc["items"][3], original["items"][3]);
            assert_eq!(doc["items"][4], original["items"][4]);
            assert_eq!(doc["taxes"].as_array().unwrap().len(), 1);
            assert_eq!(doc["taxes"][0]["account_head"], "VAT");
            assert_eq!(doc["taxes"][0]["set_by_item_tax_template"], true);

            let requests = server.requests.lock().unwrap();
            let calls: Vec<Value> = requests
                .iter()
                .filter(|request| request.route == ITEM_TAX_INFO)
                .map(|request| serde_json::from_str(&request.body).unwrap())
                .collect();
            let mut changed = original;
            changed[key] = input.into();
            changed["__unsaved"] = 1.into();
            assert_eq!(
                calls,
                [json!({
                    "doc": changed, "tax_category": changed["tax_category"],
                    "item_codes": [["ITEM", "row-1"], ["ITEM", "row-2"], ["OTHER", "row-3"], ["NEW", "row-5"]],
                    "item_rates": {"row-1": 100, "row-2": 80, "row-5": null},
                    "item_tax_templates": {"row-1": "Old A", "row-2": "Old B", "row-3": "Keep"},
                })]
            );
        }
    });
}
