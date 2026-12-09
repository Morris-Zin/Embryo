use super::desktop_test_support::*;
use super::*;
use crate::frappe_core::{transaction_defaults, transaction_totals::TransactionSettings, transaction_triggers};
use khitmee_erp::sysdefaults::SysDefaults;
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
        transaction_triggers::update_document_item_tax_map(&client, &mut doc, &settings)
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
                "tax_category": "Retail", "currency": "USD", "conversion_rate": 1, "taxes": [],
                "customer": "Customer A", "transaction_date": "2026-12-09",
                "items": [
                    {"name": "row-1", "item_code": "ITEM", "qty": 1, "rate": 100, "base_net_rate": 100, "item_tax_template": "Old A", "item_tax_rate": "{\"VAT\": 1}"},
                    {"name": "row-2", "item_code": "ITEM", "qty": 1, "rate": 80, "base_net_rate": 80, "item_tax_template": "Old B"},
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
                state.frappe_boot = Some(json!({
                    "user": {"defaults": {"add_taxes_from_item_tax_template": "1"}},
                    "docs": [{ "doctype": ":Company", "name": "New Company", "default_currency": "USD" }],
                }));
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
            assert_eq!(doc["items"][2]["item_tax_template"], original["items"][2]["item_tax_template"]);
            assert_eq!(doc["items"][2]["item_tax_rate"], original["items"][2]["item_tax_rate"]);
            assert_eq!(doc["items"][3]["item_tax_template"], original["items"][3]["item_tax_template"]);
            assert_eq!(doc["items"][4]["item_tax_template"], original["items"][4]["item_tax_template"]);
            assert_eq!(doc["grand_total"].as_f64(), Some(189.4));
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

#[test]
fn tax_category_applies_desk_rule_payload_and_keeps_refreshed_item_taxes() {
    const RULE: &str = "POST /api/method/erpnext.accounts.party.set_taxes";
    const TEMPLATE: &str =
        "POST /api/method/erpnext.controllers.accounts_controller.get_taxes_and_charges";
    const ITEM_TAX_MAP: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_map";
    let server = DeskServer::new(|request| {
        let Ok(args) = serde_json::from_str::<Value>(&request.body) else {
            return DeskReply::json(json!({}));
        };
        let message = match request.route.as_str() {
            ITEM_TAX_INFO => {
                assert_eq!(args["tax_category"], "Wholesale");
                assert_eq!(args["item_codes"], json!([["ITEM", "row-1"]]));
                assert_eq!(args["item_rates"], json!({"row-1": 100}));
                assert_eq!(args["item_tax_templates"], json!({"row-1": "Retail VAT"}));
                json!({"row-1": {"item_tax_template": "Wholesale VAT", "item_tax_rate": r#"{"VAT":7,"Excise":2}"#}})
            }
            RULE => {
                assert_eq!(args, json!({
                    "party": "Customer A", "party_type": "Customer", "company": "K",
                    "posting_date": "2026-12-09", "customer_group": "Retail",
                    "supplier_group": "", "tax_category": "Wholesale",
                    "billing_address": "Billing", "shipping_address": "Shipping",
                }));
                json!("Wholesale template")
            }
            TEMPLATE => {
                assert_eq!(args, json!({
                    "master_doctype": "Sales Taxes and Charges Template",
                    "master_name": "Wholesale template"
                }));
                json!([{"charge_type": "On Net Total", "account_head": "VAT", "rate": 10}])
            }
            ITEM_TAX_MAP => {
                assert_eq!(args["tax_template"], "Wholesale VAT");
                json!(r#"{"VAT":7,"Excise":2}"#)
            }
            _ => json!({}),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let boot = json!({"sysdefaults": {"add_taxes_from_item_tax_template": 1}});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(), boot: Some(&boot), metadata: None,
    };
    let mut doc = json!({
        "doctype": "Sales Order", "name": "SO-1", "company": "K", "customer": "Customer A",
        "conversion_rate": 1, "customer_group": "Retail", "transaction_date": "2026-12-09",
        "tax_category": "Wholesale", "taxes_and_charges": "Retail template",
        "customer_address": "Billing", "shipping_address_name": "Shipping",
        "items": [{"name": "row-1", "item_code": "ITEM", "qty": 1, "rate": 100,
            "base_net_rate": 100, "item_tax_template": "Retail VAT"}]
    });
    transaction_triggers::apply_header_trigger(&client, &mut doc, "tax_category", &settings).unwrap();

    assert_eq!(doc["taxes_and_charges"], "Wholesale template");
    assert_eq!(doc["items"][0]["item_tax_template"], "Wholesale VAT");
    assert_eq!(doc["taxes"][0]["tax_amount"].as_f64(), Some(7.0));
    assert_eq!(doc["taxes"][1]["account_head"], "Excise");
    assert_eq!(doc["grand_total"].as_f64(), Some(109.0));
    assert_eq!(
        server.requests.lock().unwrap().iter().map(|request| request.route.as_str()).collect::<Vec<_>>(),
        [ITEM_TAX_INFO, RULE, TEMPLATE, ITEM_TAX_MAP]
    );
}

#[test]
fn company_defaults_keep_item_tax_accounts_and_reprice_saved_and_local_drafts() {
    const DEFAULT_TAX: &str =
        "POST /api/method/erpnext.controllers.accounts_controller.get_default_taxes_and_charges";
    const PRICING: &str =
        "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule";
    let server = DeskServer::new(|request| {
        let Ok(args) = serde_json::from_str::<Value>(&request.body) else {
            return DeskReply::json(json!({}));
        };
        let message = match request.route.as_str() {
            ITEM_TAX_INFO => {
                assert_eq!(args["doc"]["company"], "New Company");
                assert_eq!(args["item_codes"], json!([["ITEM", "row-1"]]));
                json!({"row-1": {"item_tax_template": "New Item Tax", "item_tax_rate": r#"{"Extra":5}"#}})
            }
            DEFAULT_TAX => {
                assert_eq!(args, json!({
                    "master_doctype": "Sales Taxes and Charges Template",
                    "tax_template": "Old Taxes", "company": "New Company"
                }));
                json!({"taxes_and_charges": "New Taxes", "taxes": [
                    {"charge_type": "On Net Total", "account_head": "VAT", "rate": 10}
                ]})
            }
            PRICING => {
                assert_eq!(args["args"]["company"], "New Company");
                assert_eq!(args["args"]["items"][0]["item_code"], "ITEM");
                assert_eq!(args["doc"]["taxes"][1]["account_head"], "Extra");
                json!([{"doctype": "Sales Order Item", "name": "row-1", "price_list_rate": 120}])
            }
            _ => json!({}),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let boot = json!({"sysdefaults": {"add_taxes_from_item_tax_template": 1}, "docs": [
        {"doctype": ":Company", "name": "New Company", "default_currency": "USD"}
    ]});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(), boot: Some(&boot), metadata: None,
    };
    for local in [0, 1] {
        let mut doc = json!({
            "doctype": "Sales Order", "name": "SO-1", "__islocal": local, "company": "New Company",
            "currency": "USD", "conversion_rate": 1, "taxes_and_charges": "Old Taxes",
            "items": [{"doctype": "Sales Order Item", "name": "row-1", "item_code": "ITEM",
                "qty": 1, "rate": 100, "base_net_rate": 100}],
        });
        if local == 1 {
            transaction_defaults::apply_trigger(&client, &boot, &mut doc, "company", Some(&settings))
                .unwrap();
        } else {
            transaction_triggers::apply_header_trigger(&client, &mut doc, "company", &settings)
                .unwrap();
        }
        assert_eq!(doc["taxes_and_charges"], "New Taxes");
        let (rate, extra_tax, total) = if local == 1 { (100.0, 5.0, 115.0) } else { (120.0, 6.0, 138.0) };
        assert_eq!(doc["items"][0]["rate"].as_f64(), Some(rate));
        assert_eq!(doc["taxes"][1]["tax_amount"].as_f64(), Some(extra_tax));
        assert_eq!(doc["grand_total"].as_f64(), Some(total));
    }
    assert_eq!(
        server.requests.lock().unwrap().iter().map(|request| request.route.as_str()).collect::<Vec<_>>(),
        [ITEM_TAX_INFO, DEFAULT_TAX, PRICING, ITEM_TAX_INFO, DEFAULT_TAX]
    );
}

#[test]
fn company_refreshes_purchase_defaults_and_keeps_item_tax_and_product_discount() {
    const SHIPPING: &str = "POST /api/method/erpnext.accounts.custom.address.get_shipping_address";
    const ACCOUNT: &str = "POST /api/method/erpnext.accounts.party.get_party_account";
    const CURRENCY: &str = "POST /api/method/frappe.client.get_value";
    const TAXES: &str =
        "POST /api/method/erpnext.controllers.accounts_controller.get_default_taxes_and_charges";
    const PRICING: &str =
        "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule";
    let server = DeskServer::new(|request| {
        let args: Value = serde_json::from_str(&request.body).unwrap();
        let message = match request.route.as_str() {
            SHIPPING => {
                assert_eq!(args, json!({"company": "New Company", "address": ""}));
                json!(["New Warehouse", "New warehouse address"])
            }
            ACCOUNT => {
                assert_eq!(args, json!({"company": "New Company", "party_type": "Supplier", "party": "Supplier A"}));
                json!("New Payable")
            }
            CURRENCY => {
                assert_eq!(args, json!({"doctype": "Supplier", "filters": {"name": "Supplier A"}, "fieldname": "default_currency"}));
                json!({"default_currency": "USD"})
            }
            ITEM_TAX_INFO => {
                assert_eq!(args["doc"]["shipping_address"], "New Warehouse");
                assert_eq!(args["doc"]["credit_to"], "New Payable");
                json!({"paid": {"item_tax_template": "Item Excise", "item_tax_rate": r#"{"Excise":2}"#}})
            }
            TAXES => {
                assert_eq!(args, json!({"master_doctype": "Purchase Taxes and Charges Template",
                    "tax_template": "", "company": "New Company"}));
                json!({"taxes_and_charges": "Default VAT", "taxes": [
                    {"charge_type": "On Net Total", "account_head": "VAT", "rate": 10}
                ]})
            }
            PRICING => {
                assert_eq!(args["doc"]["taxes"][0]["account_head"], "VAT");
                assert_eq!(args["doc"]["taxes"][1]["account_head"], "Excise");
                json!([{"doctype": "Purchase Invoice Item", "name": "paid",
                    "free_item_data": [{"item_code": "FREE", "qty": 3, "pricing_rules": "Promo"}]}])
            }
            _ => panic!("Unexpected request: {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let boot = json!({"sysdefaults": {"add_taxes_from_item_tax_template": 1}, "docs": [
        {"doctype": ":Company", "name": "New Company", "default_currency": "USD"}
    ]});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(), boot: Some(&boot), metadata: None,
    };
    let mut doc = json!({
        "doctype": "Purchase Invoice", "name": "PINV-1", "company": "New Company",
        "supplier": "Supplier A", "credit_to": "Old Payable", "shipping_address": "",
        "taxes": [], "currency": "USD", "conversion_rate": 1,
        "items": [
            {"doctype": "Purchase Invoice Item", "name": "paid", "item_code": "ITEM", "qty": 1, "rate": 100},
            {"doctype": "Purchase Invoice Item", "name": "free", "item_code": "FREE", "qty": 1,
                "rate": 0, "is_free_item": 1, "pricing_rules": "Promo"}
        ]
    });
    transaction_triggers::apply_header_trigger(&client, &mut doc, "company", &settings).unwrap();
    assert_eq!(doc["shipping_address_display"], "New warehouse address");
    assert_eq!(doc["credit_to"], "New Payable");
    assert_eq!(doc["taxes_and_charges"], "Default VAT");
    assert_eq!(doc["items"][1]["qty"].as_f64(), Some(3.0));
    assert_eq!(doc["grand_total"].as_f64(), Some(112.0));
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests.iter().map(|request| request.route.as_str()).collect::<Vec<_>>(),
        [SHIPPING, ACCOUNT, CURRENCY, ITEM_TAX_INFO, TAXES, PRICING]
    );
}
