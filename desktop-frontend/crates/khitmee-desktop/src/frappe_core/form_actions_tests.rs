use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};
use slint::platform::{Key, WindowEvent};
use slint::Model;
use std::sync::atomic::{AtomicBool, Ordering};

const TAG: &str = "POST /api/method/frappe.desk.doctype.tag.tag.add_tag";
const COMMENT: &str = "POST /api/method/frappe.desk.form.utils.add_comment";
const COMMENT_READ: &str = "GET /api/resource/Comment/COMMENT-42";
const COMMENT_DELETE: &str = "POST /api/method/frappe.client.delete";
const DOCINFO: &str = "POST /api/method/frappe.desk.form.load.getdoc";
const ASSIGN: &str = "POST /api/method/frappe.desk.form.assign_to.add";
const SAVE: &str = "POST /api/method/frappe.desk.form.save.savedocs";

#[test]
fn party_primary_links_search_select_and_clear_like_desk() {
    const DISPLAY: &str = "POST /api/method/frappe.contacts.doctype.address.address.get_address_display";
    const VALIDATE: &str = "/api/method/frappe.client.validate_link_and_fetch";
    run_ui(|events| {
        for (doctype, party, module) in [("Customer", "customer", "selling"), ("Supplier", "supplier", "buying")] {
            let server = DeskServer::new(move |request| {
                if let Some(path) = request.route.strip_prefix("GET /api/method/frappe.desk.search.search_link?") {
                    let url = reqwest::Url::parse(&format!("http://fixture/?{path}")).unwrap();
                    let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                    let target = args["doctype"].as_ref();
                    assert!(matches!(target, "Address" | "Contact"));
                    assert_eq!(args["reference_doctype"], doctype);
                    assert_eq!(args["link_fieldname"], format!("{party}_primary_{}", target.to_lowercase()));
                    assert_eq!(args["query"], format!("erpnext.{module}.doctype.{party}.{party}.get_{party}_primary"));
                    let mut filters = json!({"type": target});
                    filters[party] = json!("Party-1");
                    assert_eq!(serde_json::from_str::<Value>(&args["filters"]).unwrap(), filters);
                    return DeskReply::json(json!({"message": [{"value": format!("Primary {target}")}]}));
                }
                let message = if request.route.contains(VALIDATE) {
                    let encoded = request.route.split_once('?').map(|(_, query)| query).unwrap_or(&request.body);
                    let url = reqwest::Url::parse(&format!("http://fixture/?{encoded}")).unwrap();
                    let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                    let target = args["doctype"].as_ref();
                    assert_eq!(args["reference_doctype"], doctype);
                    assert_eq!(args["docname"], format!("Primary {target}"));
                    assert_eq!(args["txt"], args["docname"]);
                    assert_eq!(args["link_fieldname"], format!("{party}_primary_{}", target.to_lowercase()));
                    assert_eq!(args["query"], format!("erpnext.{module}.doctype.{party}.{party}.get_{party}_primary"));
                    let mut filters = json!({"type": target});
                    filters[party] = json!("Party-1");
                    assert_eq!(serde_json::from_str::<Value>(&args["filters"]).unwrap(), filters);
                    if target == "Contact" {
                        assert!(request.route.starts_with("POST "));
                        let fields = if party == "customer" {
                            r#"["mobile_no","email_id","first_name"]"#
                        } else {
                            r#"["mobile_no","email_id"]"#
                        };
                        assert_eq!(args["fields_to_fetch"], fields);
                        json!({"name": "Primary Contact", "mobile_no": "123", "email_id": "party@example.invalid", "first_name": "Sam"})
                    } else {
                        assert!(request.route.starts_with("GET "));
                        assert_eq!(args["fields_to_fetch"], "[]");
                        json!({"name": "Primary Address"})
                    }
                } else if request.route == DISPLAY {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(),
                        json!({"address_dict": "Primary Address"}));
                    json!("1 &amp; 2 Market Road<br>\n<strong>Yangon</strong>")
                } else {
                    json!({})
                };
                DeskReply::json(json!({"message": message}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: doctype.into(), name: "Party-1".into(),
            });
            let address = format!("{party}_primary_address");
            let contact = format!("{party}_primary_contact");
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = doctype.into();
                state.frappe_current_document = "Party-1".into();
                state.frappe_current_document_payload = Some(json!({"doctype": doctype, "name": "Party-1", "docstatus": 0}));
                let mut fields = vec![
                    json!({"fieldname": address, "fieldtype": "Link", "options": "Address"}),
                    json!({"fieldname": contact, "fieldtype": "Link", "options": "Contact"}),
                    json!({"fieldname": "mobile_no", "fieldtype": "Read Only", "fetch_from": format!("{contact}.mobile_no")}),
                    json!({"fieldname": "email_id", "fieldtype": "Read Only", "fetch_from": format!("{contact}.email_id")}),
                ];
                if party == "customer" {
                    fields.push(json!({"fieldname": "first_name", "fieldtype": "Read Only", "fetch_from": format!("{contact}.first_name")}));
                }
                state.frappe_metadata.insert(doctype.into(), json!({"docs": [{
                    "name": doctype, "doctype": "DocType", "fields": fields
                }]}));
            }
            let app = &fixture.app;
            for (key, target) in [(&address, "Address"), (&contact, "Contact")] {
                app.invoke_frappe_link_search(key.as_str().into(), target.into(), target.into(), "".into());
                events.until("primary link results", || !app.get_link_popup_loading());
                assert_eq!(app.get_link_popup_options().row_count(), 1);
                let selected = format!("Primary {target}");
                app.invoke_link_popup_option_selected(selected.as_str().into());
                events.until("primary link selection", || !app.get_frappe_form_busy());
                assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()[key], selected);
            }
            let doc = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            assert_eq!(doc()["primary_address"], "1 & 2 Market Road\nYangon");
            assert_eq!(doc()["mobile_no"], "123");
            assert_eq!(doc()["email_id"], "party@example.invalid");
            if party == "customer" {
                assert_eq!(doc()["first_name"], "Sam");
            }
            for key in [&address, &contact] {
                assert!(desk_writes::edit_transaction_header(
                    app, &fixture.state.borrow(), &fixture.desk.borrow(), key, "Link", "",
                ));
                events.until("primary link clearing", || !app.get_frappe_form_busy());
                assert_eq!(doc()[key], "");
            }
            assert_eq!(doc()["primary_address"], "");
            assert_eq!(doc()["mobile_no"], "");
            assert_eq!(doc()["email_id"], "");
            if party == "customer" {
                assert_eq!(doc()["first_name"], "");
            }
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.iter().filter(|request| request.route == DISPLAY).count(), 1);
            assert_eq!(requests.iter().filter(|request| request.route.contains(VALIDATE)).count(), 2);
        }
    });
}

#[test]
fn accepted_quantity_updates_received_quantities_before_repricing() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};

    const PRICE_LIST: &str = "POST /api/method/erpnext.stock.get_item_details.apply_price_list";
    const PRICING_RULE: &str =
        "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule";
    let server = DeskServer::new(|request| {
        let message = match request.route.as_str() {
            PRICE_LIST => json!({"children": []}),
            PRICING_RULE => json!([]),
            _ => panic!("Unexpected request: {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    for (doctype, update_stock, received, received_stock) in [
        ("Purchase Receipt", 0, 10.0, 20.0),
        ("Purchase Invoice", 1, 10.0, 20.0),
        ("Purchase Invoice", 0, 3.0, 6.0),
    ] {
        let doc = json!({
            "doctype": doctype, "update_stock": update_stock, "currency": "MMK",
            "conversion_rate": 1, "buying_price_list": "Standard Buying",
            "items": [{
                "doctype": format!("{doctype} Item"), "name": "row-1", "idx": 1,
                "item_code": "ITEM", "qty": 8, "rejected_qty": 2, "conversion_factor": 2,
                "received_qty": 3, "received_stock_qty": 6, "rate": 10,
            }],
        });
        let preview = apply_item_trigger(Some(&client), &doc, 0, "qty", &settings).unwrap();
        let mut requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for (request, route, context) in [
            (&requests[0], PRICE_LIST, "ctx"),
            (&requests[1], PRICING_RULE, "args"),
        ] {
            assert_eq!(request.route, route);
            let payload: Value = serde_json::from_str(&request.body).unwrap();
            assert_eq!(payload[context]["items"][0]["qty"].as_f64(), Some(8.0));
            let row = &payload["doc"]["items"][0];
            assert_eq!(row["received_qty"].as_f64(), Some(received));
            assert_eq!(row["received_stock_qty"].as_f64(), Some(received_stock));
        }
        requests.clear();
        let row = &preview["items"][0];
        assert_eq!(row["received_qty"].as_f64(), Some(received));
        assert_eq!(row["received_stock_qty"].as_f64(), Some(received_stock));
        assert_eq!(row["stock_qty"].as_f64(), Some(16.0));
        assert_eq!(preview["grand_total"].as_f64(), Some(80.0));
    }
}

#[test]
fn item_modal_stays_on_paid_row_when_a_preceding_promotion_is_replaced() {
    run_ui(|events| {
        const REMOVE: &str =
            "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.remove_pricing_rule_for_item";
        const PRICE_LIST: &str = "POST /api/method/erpnext.stock.get_item_details.apply_price_list";
        const PRICING: &str =
            "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule";
        let server = DeskServer::new(|request| {
            let message = match request.route.as_str() {
                REMOVE => json!({"remove_free_item": "GIFT"}),
                PRICE_LIST => json!({"children": []}),
                PRICING => json!([{"doctype": "Sales Order Item", "name": "paid",
                    "pricing_rules": "PROMO", "free_item_data": [{
                        "item_code": "GIFT", "qty": 2, "rate": 0, "is_free_item": 1, "pricing_rules": "PROMO",
                    }]}]),
                _ => json!({}),
            };
            DeskReply::json(json!({"message": message}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Sales Order".into(), name: "SO-1".into(),
        });
        let app = &fixture.app;
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Sales Order".into()];
            state.frappe_current_document = "SO-1".into();
            state.frappe_current_document_payload = Some(json!({
                "doctype": "Sales Order", "name": "SO-1", "conversion_rate": 1, "selling_price_list": "Selling",
                "items": [
                    {"doctype": "Sales Order Item", "name": "gift", "item_code": "GIFT",
                        "idx": 1, "qty": 1, "rate": 0, "is_free_item": 1, "pricing_rules": "PROMO"},
                    {"doctype": "Sales Order Item", "name": "paid", "item_code": "PAID",
                        "idx": 2, "qty": 5, "rate": 100, "conversion_factor": 1, "pricing_rules": "PROMO"}
                ],
            }));
            state.frappe_metadata.insert("Sales Order".into(), json!({"docs": [
                {"doctype": "DocType", "name": "Sales Order", "fields": [
                    {"fieldname": "items", "fieldtype": "Table", "options": "Sales Order Item"}
                ]},
                {"doctype": "DocType", "name": "Sales Order Item", "fields": [
                    {"fieldname": "qty", "fieldtype": "Float"},
                    {"fieldname": "rate", "fieldtype": "Currency"}
                ]}
            ]}));
        }
        app.set_frappe_show_primary_action(true);
        app.invoke_frappe_grid_open("items".into(), 1);
        assert!(app.get_child_modal_open());
        app.invoke_child_modal_field_edited("qty".into(), "10".into());
        events.until("promotion repricing", || !app.get_frappe_form_busy());
        assert_eq!(fixture.desk.borrow().write.state.child_row_modal.row_index, 0);
        app.invoke_child_modal_field_edited("rate".into(), "110".into());
        events.until("paid row rate edit", || !app.get_frappe_form_busy());
        let state = fixture.state.borrow();
        let items = &state.frappe_current_document_payload.as_ref().unwrap()["items"];
        assert_eq!(items[0]["name"], "paid");
        assert_eq!(items[0]["qty"].as_f64(), Some(10.0));
        assert_eq!(items[0]["rate"].as_f64(), Some(110.0));
        assert_eq!(items[1]["item_code"], "GIFT");
        assert_eq!(items[1]["qty"].as_f64(), Some(2.0));
        assert_eq!(items[1]["rate"].as_f64(), Some(0.0));
        let requests = server.requests.lock().unwrap();
        let pricing: Vec<_> = requests.iter()
            .filter(|request| [REMOVE, PRICE_LIST, PRICING].contains(&request.route.as_str()))
            .collect();
        assert_eq!(pricing.iter().map(|request| request.route.as_str()).collect::<Vec<_>>(),
            [REMOVE, PRICE_LIST, PRICING]);
        let remove: Value = serde_json::from_str(&pricing[0].body).unwrap();
        assert_eq!(remove["item_details"]["name"], "paid");
        for (request, key) in [(&pricing[1], "ctx"), (&pricing[2], "args")] {
            let request: Value = serde_json::from_str(&request.body).unwrap();
            assert_eq!(request[key]["items"][0]["name"], "paid");
            assert_eq!(request[key]["items"][0]["qty"], 10);
        }
    });
}

#[test]
fn address_edit_reconciles_header_and_item_taxes() {
    use super::transaction_totals::TransactionSettings;
    use super::transaction_triggers::apply_header_trigger;

    const DISPLAY: &str = "POST /api/method/frappe.contacts.doctype.address.address.get_address_display";
    const CATEGORY: &str = "POST /api/method/erpnext.accounts.party.get_address_tax_category";
    const ITEMS: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_info";
    const TEMPLATE: &str = "POST /api/method/erpnext.accounts.party.set_taxes";
    const TAXES: &str = "POST /api/method/erpnext.controllers.accounts_controller.get_taxes_and_charges";
    const MAP: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_map";
    const OLD: &str = "VAT 5";
    const NEW: &str = "VAT 10";

    for (category, template, item_response, expected_map, expected_tax) in [
        ("Alternate", Some(OLD), r#"{"VAT":15}"#, r#"{"VAT":15}"#, 15.0),
        ("Alternate", None, r#"{"VAT":15}"#, r#"{"VAT":15}"#, 15.0),
        ("Original", Some(NEW), "", r#"{"VAT":10}"#, 10.0),
        ("Alternate", Some(NEW), r#"{"VAT":5,"Levy":7}"#, r#"{"VAT":10,"Levy":7}"#, 17.0),
    ] {
        let mut doc = json!({
            "doctype": "Sales Order", "name": "SO-1", "company": "Co",
            "currency": "MMK", "conversion_rate": 1, "transaction_date": "2026-12-09",
            "customer": "Party", "customer_address": "Selected", "tax_category": "Original",
            "taxes_and_charges": OLD, "grand_total": 105,
            "taxes": [{"charge_type": "On Net Total", "account_head": "VAT", "rate": 5, "tax_amount": 5}],
            "items": [{
                "doctype": "Sales Order Item", "name": "row-1", "item_code": "Item",
                "qty": 1, "rate": 100, "base_net_rate": 100, "item_tax_template": "Item Tax",
                "item_tax_rate": r#"{"VAT":5}"#,
            }],
        });
        let mut category_doc = doc.clone();
        category_doc["tax_category"] = json!(category);
        category_doc["address_display"] = json!("Address<br>City");
        category_doc["__unsaved"] = json!(1);
        let server = DeskServer::new(move |request| {
            let args = serde_json::from_str::<Value>(&request.body).unwrap();
            let response = match request.route.as_str() {
                DISPLAY => {
                    assert_eq!(args, json!({"address_dict": "Selected"}));
                    json!("Address<br>City")
                }
                CATEGORY => {
                    assert_eq!(args, json!({"tax_category": "Original",
                        "billing_address": "Selected", "shipping_address": ""}));
                    json!(category)
                }
                ITEMS => {
                    assert_eq!(args, json!({"doc": category_doc, "tax_category": category,
                        "item_codes": [["Item", "row-1"]], "item_rates": {"row-1": 100},
                        "item_tax_templates": {"row-1": "Item Tax"}}));
                    json!({"row-1": {"item_tax_template": "Item Tax", "item_tax_rate": item_response}})
                }
                TEMPLATE => {
                    assert_eq!(args, json!({
                        "party": "Party", "party_type": "Customer", "posting_date": "2026-12-09",
                        "company": "Co", "customer_group": "", "supplier_group": "",
                        "tax_category": category, "billing_address": "Selected", "shipping_address": "",
                    }));
                    json!(template)
                }
                TAXES => {
                    assert_eq!(args, json!({"master_name": NEW, "master_doctype": "Sales Taxes and Charges Template"}));
                    json!([{"charge_type": "On Net Total", "account_head": "VAT", "rate": 10}])
                }
                MAP => {
                    assert_eq!(args, json!({
                        "doc": {"company": "Co", "taxes": [{"account_head": "VAT", "rate": 10}]},
                        "tax_template": "Item Tax", "as_json": true,
                    }));
                    json!(expected_map)
                }
                _ => panic!("Unexpected address tax request {}", request.route),
            };
            DeskReply::json(json!({"message": response}))
        });
        let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
        let boot = json!({"sysdefaults": {"add_taxes_from_item_tax_template": 1}});
        let settings = TransactionSettings {
            defaults: &Default::default(), boot: Some(&boot), metadata: None,
        };
        apply_header_trigger(&client, &mut doc, "customer_address", &settings).unwrap();
        assert_eq!(doc["tax_category"], category);
        assert_eq!(doc["taxes_and_charges"], template.unwrap_or(OLD));
        assert_eq!(doc["items"][0]["item_tax_rate"], expected_map);
        assert_eq!(doc["grand_total"].as_f64(), Some(100.0 + expected_tax));
        assert_eq!(doc["taxes"][0]["tax_amount"].as_f64(), Some(if template == Some(NEW) { 10.0 } else { 15.0 }));
        if expected_tax == 17.0 {
            assert_eq!(doc["taxes"][1]["account_head"], "Levy");
            assert_eq!(doc["taxes"][1]["tax_amount"].as_f64(), Some(7.0));
        }
        let mut routes = vec![DISPLAY, CATEGORY];
        if category != "Original" {
            routes.push(ITEMS);
        }
        routes.push(TEMPLATE);
        if template == Some(NEW) {
            routes.extend([TAXES, MAP]);
        }
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.iter().map(|request| request.route.as_str()).collect::<Vec<_>>(), routes);
    }
}

#[test]
fn rejected_quantity_updates_received_quantities_without_repricing() {
    run_ui(|_| {
        for doctype in ["Purchase Invoice", "Purchase Receipt"] {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: doctype.into(), name: "TX-1".into(),
            });
            let child = format!("{doctype} Item");
            let fields = ["qty", "rejected_qty", "conversion_factor", "received_qty", "received_stock_qty"]
                .map(|key| json!({"fieldname": key, "fieldtype": "Float", "precision": "2"}));
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = doctype.into();
                state.frappe_current_document = "TX-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": doctype, "name": "TX-1", "docstatus": 0,
                    "currency": "MMK", "conversion_rate": 1, "update_stock": 1,
                    "grand_total": 80, "net_total": 80, "bill_for_rejected_quantity_in_purchase_invoice": 1,
                    "items": [{
                        "doctype": child, "name": "row-1", "idx": 1, "item_code": "Item",
                        "qty": 8.004, "rejected_qty": 0, "conversion_factor": 2.004,
                        "received_qty": 8, "received_stock_qty": 16, "rate": 10, "amount": 80,
                    }],
                }));
                state.frappe_metadata.insert(doctype.into(), json!({"docs": [
                    {"doctype": "DocType", "name": doctype, "fields": [
                        {"fieldname": "items", "fieldtype": "Table", "options": child},
                    ]},
                    {"doctype": "DocType", "name": child, "fields": fields},
                ]}));
            }
            let app = &fixture.app;
            let before = server.requests.lock().unwrap().len();
            for (modal, input, rejected, received, received_stock) in [
                (false, "2.004", 2.0, 10.0, 20.0),
                (true, "3.004", 3.0, 11.0, 22.0),
            ] {
                app.set_frappe_show_primary_action(true);
                if modal {
                    app.invoke_frappe_grid_open("items".into(), 0);
                    assert!(app.get_child_modal_open());
                    app.invoke_child_modal_field_edited("rejected_qty".into(), input.into());
                } else {
                    app.invoke_frappe_grid_edit("items".into(), 0, "rejected_qty".into(), input.into());
                }
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                let item = &doc["items"][0];
                assert_eq!(item["qty"].as_f64(), Some(8.0));
                assert_eq!(item["rejected_qty"].as_f64(), Some(rejected));
                assert_eq!(item["received_qty"].as_f64(), Some(received));
                assert_eq!(item["received_stock_qty"].as_f64(), Some(received_stock));
                assert_eq!(item["amount"], 80);
                assert_eq!(doc["net_total"], 80);
                assert_eq!(doc["grand_total"], 80);
                if modal {
                    let desk = fixture.desk.borrow();
                    let fields = &desk.write.state.child_row_modal.fields;
                    let displayed = |key| fields.iter().find(|field| field.key == key).unwrap().value.as_str();
                    assert_eq!(displayed("rejected_qty"), input);
                    assert_eq!(displayed("received_qty").parse::<f64>().unwrap(), received);
                    assert_eq!(displayed("received_stock_qty").parse::<f64>().unwrap(), received_stock);
                }
            }
            assert_eq!(server.requests.lock().unwrap().len(), before);
        }
    });
}

#[test]
fn repeated_comment_submission_while_pending_posts_once() {
    use std::sync::mpsc;

    run_ui(|events| {
        let (post_started, wait_for_post) = mpsc::channel();
        let (release_post, wait_for_release) = mpsc::channel();
        let first_post = AtomicBool::new(true);
        let server = DeskServer::new(move |request| match request.route.as_str() {
            COMMENT => {
                if first_post.swap(false, Ordering::Relaxed) {
                    post_started.send(()).unwrap();
                    wait_for_release.recv_timeout(DESK_TEST_TIMEOUT).unwrap();
                }
                DeskReply::json(json!({"message": {"name": "COMMENT-42"}}))
            }
            "GET /api/resource/ToDo/Task%20%2F%2042" => {
                DeskReply::json(json!({"data": document()}))
            }
            _ => DeskReply::json(json!({"message": []})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        let text = "Checked the stock count";
        app.set_frappe_comment_draft(text.into());

        app.invoke_frappe_comment_submitted(text.into());
        wait_for_post.recv_timeout(DESK_TEST_TIMEOUT).unwrap();
        assert!(app.get_frappe_form_busy());
        app.invoke_frappe_comment_submitted(text.into());
        app.invoke_comment_panel_add_comment(text.into());
        release_post.send(()).unwrap();

        events.until("posted comment and refreshed form", || {
            app.get_frappe_banner_text() == "Comment posted"
                && fixture.state.borrow().desk_loads.form_enriched
        });
        assert!(app.get_frappe_comment_draft().is_empty());
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.iter().filter(|request| request.route == COMMENT).count(), 1);
    });
}

#[test]
fn sidebar_actions_write_the_active_document_and_show_feedback() {
    run_ui(|events| {
        let posted = AtomicBool::new(false);
        let comment = json!({"name": "COMMENT-42", "owner": USER, "content": "Checked the stock count",
                             "reference_doctype": DOCTYPE, "reference_name": NAME});
        let server = DeskServer::new(move |request| match request.route.as_str() {
            COMMENT => {
                posted.store(true, Ordering::Relaxed);
                DeskReply::json(json!({"message": {"name": "COMMENT-42"}}))
            }
            COMMENT_READ => DeskReply::json(json!({"data": comment})),
            COMMENT_DELETE => {
                posted.store(false, Ordering::Relaxed);
                DeskReply::json(json!({"message": {}}))
            }
            "POST /api/method/frappe.client.get_list" if request.body.contains("\"Comment\"") => {
                DeskReply::json(json!({"message": if posted.load(Ordering::Relaxed) {
                    vec![comment.clone()]
                } else {
                    Vec::new()
                }}))
            }
            DOCINFO => DeskReply::json(json!({"docs": [document()], "docinfo": {}})),
            "GET /api/resource/ToDo/Task%20%2F%2042" => {
                DeskReply::json(json!({"data": document()}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        apply_router_route(app, fixture.desk.borrow().router.current(), false, false);
        app.window()
            .set_size(slint::LogicalSize::new(1440.0, 1000.0));
        app.show().unwrap();
        {
            let mut state = fixture.state.borrow_mut();
            let user = &mut state.frappe_boot.as_mut().unwrap()["user"];
            user["name"] = json!(USER);
            user["can_delete"] = json!(["Comment"]);
        }
        super::super::form::refresh_frappe_form(app, &mut fixture.state.borrow_mut(), NAME);
        events.until("loaded form", || app.get_frappe_document_name() == NAME);

        assert!(visible_element(app, "Tag").is_none());
        click_element(app, "Add Tags");
        click_element(app, "Tag");
        for text in [" audit-count ".into(), Key::Return.into()] {
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text });
        }
        events.until("Tag added", || app.get_frappe_banner_text() == "Tag added");
        assert!(visible_element(app, "Tag").is_none());
        assert_eq!(
            app.get_frappe_form_tags().row_data(0).unwrap(),
            "audit-count"
        );

        click_element(app, "Assign To");
        events.until("assignment panel", || app.get_comment_panel_open());
        assert_eq!(app.get_comment_panel_tab(), 1);
        app.set_comment_panel_assign_user(USER.into());
        app.set_comment_panel_assign_desc("Review the count".into());
        click_element(app, "Add");
        let assignment_feedback = format!("Assigned to {USER}");
        events.until("assignment feedback", || {
            app.get_comment_panel_status() == assignment_feedback.as_str()
        });
        assert_eq!(app.get_frappe_banner_text(), assignment_feedback.as_str());
        app.set_comment_panel_open(false);

        app.set_frappe_comment_draft("Checked the stock count".into());
        click_element(app, "Comment");
        events.until("comment feedback", || {
            app.get_frappe_banner_text() == "Comment posted"
        });
        assert!(app.get_frappe_comment_draft().is_empty());
        assert_eq!(
            fixture.desk.borrow().write.state.collaboration.comments[0].name,
            "COMMENT-42"
        );

        events.until("posted comment action", || {
            visible_element(app, "Comment actions").is_some()
        });
        assert!(visible_element(app, "Delete comment").is_none());
        click_element(app, "Comment actions");
        click_element(app, "Delete comment");
        assert!(!server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.route == COMMENT_DELETE));
        click_element(app, "Yes");
        events.until("comment deletion", || {
            app.get_frappe_banner_text() == "Comment deleted"
        });
        events.until("deleted comment leaves the timeline", || {
            fixture.state.borrow().desk_loads.form_enriched
                && visible_element(app, "Comment actions").is_none()
        });
        assert!(visible_element(app, "Yes").is_none());

        let requests = server.requests.lock().unwrap();
        let write_routes = [TAG, DOCINFO, ASSIGN, COMMENT, COMMENT_READ, COMMENT_DELETE];
        let actions: Vec<_> = requests
            .iter()
            .filter(|request| write_routes.contains(&request.route.as_str()))
            .collect();
        assert_eq!(
            actions
                .iter()
                .map(|request| request.route.as_str())
                .collect::<Vec<_>>(),
            write_routes
        );
        assert!(actions[0].body.contains("tag=audit-count"));
        assert!(actions[0].body.contains("dt=ToDo&dn=Task+%2F+42"));
        assert_eq!(
            serde_json::from_str::<Value>(&actions[1].body).unwrap(),
            json!({"doctype": DOCTYPE, "name": NAME})
        );
        assert!(actions[2].body.contains("assign_to_me=1"));
        assert!(actions[2].body.contains("doctype=ToDo&name=Task+%2F+42"));
        assert!(actions[3]
            .body
            .contains("reference_doctype=ToDo&reference_name=Task+%2F+42"));
        assert!(actions[3].body.contains("Checked+the+stock+count"));
        assert_eq!(actions[5].body, "doctype=Comment&name=COMMENT-42");
    });
}

#[test]
fn save_reports_missing_payload_server_failure_and_success() {
    run_ui(|events| {
        let save_attempts = std::sync::atomic::AtomicUsize::new(0);
        let server = DeskServer::new(move |request| match request.route.as_str() {
            SAVE if save_attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 => {
                DeskReply::json(
                    json!({"exc_type": "ValidationError", "message": "Desk rejected count"}),
                )
                .status("417 Expectation Failed")
            }
            SAVE => DeskReply::json(json!({"docs": [document()]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        app.set_frappe_primary_action_text("Save".into());
        let save = || {
            super::super::form::save_frappe_form(
                app,
                &mut fixture.state.borrow_mut(),
                &mut fixture.desk.borrow_mut(),
            )
        };
        fixture.state.borrow_mut().frappe_form_dirty = true;
        fixture.state.borrow_mut().frappe_current_document_payload = None;
        save();
        events.until("missing payload feedback", || {
            app.get_frappe_banner_text().starts_with("Save failed:")
        });
        assert_eq!(
            app.get_frappe_banner_text(),
            "Save failed: Reload the document before saving."
        );
        assert!(!server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.route == SAVE));

        fixture.state.borrow_mut().frappe_current_document_payload = Some(document());
        app.set_frappe_banner_text("".into());
        save();
        events.until("server validation failure", || {
            app.get_frappe_banner_text().starts_with("Save failed:")
        });
        assert!(fixture.state.borrow().frappe_form_dirty);
        assert!(!app.get_frappe_form_busy());

        save();
        events.until("save confirmation", || {
            app.get_frappe_banner_text() == "Saved"
        });
        assert!(!fixture.state.borrow().frappe_form_dirty);
        let requests = server.requests.lock().unwrap();
        let saves: Vec<_> = requests
            .iter()
            .filter(|request| request.route == SAVE)
            .collect();
        assert_eq!(saves.len(), 2);
        for request in saves {
            assert!(request.body.contains("action=Save"));
            assert!(request.body.contains("%22__unsaved%22%3A1"));
            assert!(request.body.contains("Check+the+stock+count"));
        }
    });
}

#[test]
fn save_then_submit_clears_the_saved_strip() {
    run_ui(|events| {
        let mut submitted = document();
        submitted["docstatus"] = json!(1);
        let server = DeskServer::new(move |request| match request.route.as_str() {
            SAVE if request.body.contains("action=Submit") => {
                DeskReply::json(json!({"docs": [submitted.clone()]}))
            }
            SAVE => DeskReply::json(json!({"docs": [document()]})),
            DOCINFO => DeskReply::json(json!({"docs": [document()], "docinfo": {}})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_metadata.insert(
                DOCTYPE.into(),
                json!({"docs": [{"name": DOCTYPE, "doctype": "DocType", "is_submittable": 1, "fields": []}]}),
            );
            let user = &mut state.frappe_boot.as_mut().unwrap()["user"];
            user["can_write"] = json!([DOCTYPE]);
            user["can_submit"] = json!([DOCTYPE]);
            state.frappe_form_dirty = true;
            state.frappe_current_document_payload = Some(document());
        }
        app.set_frappe_primary_action_text("Save".into());
        let save = || {
            super::super::form::save_frappe_form(
                app,
                &mut fixture.state.borrow_mut(),
                &mut fixture.desk.borrow_mut(),
            )
        };

        save();
        events.until("draft save feedback", || app.get_frappe_banner_text() == "Saved");
        events.until("submit action after save", || {
            app.get_frappe_primary_action_text() == "Submit"
        });

        save();
        assert!(app.get_confirm_dialog_open());
        app.invoke_confirm_dialog_confirmed("submit".into());
        events.until("submitted document refresh", || {
            fixture
                .state
                .borrow()
                .frappe_current_document_payload
                .as_ref()
                .is_some_and(|doc| doc["docstatus"] == 1)
        });

        assert_ne!(app.get_frappe_banner_text(), "Saved");
        assert!(app.get_frappe_banner_text().is_empty());
        assert!(server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.route == SAVE && request.body.contains("action=Submit")));
    });
}

#[test]
fn transaction_shipping_rule_posts_draft_and_uses_returned_charges() {
    run_ui(|events| {
        const METHOD: &str = "POST /api/method/run_doc_method";
        let initial = json!({
            "doctype": "Sales Order", "name": "SO-1", "shipping_rule": "",
            "conversion_rate": 1, "items": [{"qty": 2, "rate": 50}],
            "taxes": [], "__unsaved": 1
        });
        let mut expected = initial.clone();
        expected["shipping_rule"] = "Priority".into();
        let mut returned = expected.clone();
        returned.as_object_mut().unwrap().remove("__unsaved");
        returned["taxes"] = json!([{
            "charge_type": "Actual", "account_head": "Freight", "tax_amount": 14
        }]);
        let server = DeskServer::new(move |request| {
            if request.route == METHOD {
                DeskReply::json(json!({"docs": [returned]}))
            } else {
                DeskReply::json(json!({}))
            }
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Sales Order".into(), name: "SO-1".into(),
        });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Sales Order".into()];
            state.frappe_current_document = "SO-1".into();
            state.frappe_current_document_payload = Some(initial);
        }
        let app = &fixture.app;
        let edit = |value| {
            assert!(desk_writes::edit_transaction_header(
                app, &fixture.state.borrow(), &fixture.desk.borrow(), "shipping_rule", "Link", value,
            ));
            events.until("shipping rule update", || !app.get_frappe_form_busy());
        };
        let draft = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        edit("Priority");
        let updated = draft();
        assert_eq!(updated["shipping_rule"], "Priority");
        assert_eq!(updated["taxes"][0]["account_head"], "Freight");
        assert_eq!(updated["grand_total"].as_f64(), Some(114.0));
        assert_eq!(updated["__unsaved"], 1);

        edit("");
        assert_eq!(draft()["shipping_rule"], "");
        assert_eq!(draft()["taxes"][0]["account_head"], "Freight");
        let requests = server.requests.lock().unwrap();
        let calls: Vec<_> = requests.iter().filter(|request| request.route == METHOD).collect();
        assert_eq!(calls.len(), 1);
        let url = reqwest::Url::parse(&format!("http://localhost/?{}", calls[0].body)).unwrap();
        let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(args.len(), 2);
        assert_eq!(args["method"], "apply_shipping_rule");
        assert_eq!(serde_json::from_str::<Value>(&args["docs"]).unwrap(), expected);
    });
}

#[test]
fn transaction_shipping_rule_rejection_clears_selection_and_keeps_taxes() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_shipping_rule;
    use khitmee_erp::sysdefaults::SysDefaults;

    let server = DeskServer::new(|request| {
        assert_eq!(request.route, "POST /api/method/run_doc_method");
        DeskReply::json(json!({"exc_type": "ValidationError", "message": "Country not allowed"}))
            .status("417 Expectation Failed")
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    let mut doc = json!({
        "doctype": "Sales Order", "shipping_rule": "International",
        "taxes": [{"charge_type": "Actual", "account_head": "VAT", "tax_amount": 5}],
        "grand_total": 105
    });
    let warning = apply_shipping_rule(&client, &mut doc, &settings).unwrap();
    assert!(warning.contains("Country not allowed"));
    assert_eq!(doc["shipping_rule"], "");
    assert_eq!(doc["taxes"][0]["account_head"], "VAT");
    assert_eq!(doc["grand_total"], 105);
}

#[test]
fn creating_a_delivery_note_from_a_sales_order_reserves_stock() {
    const ORDER: &str = "SO-00042";
    const MAPPER: &str = "POST /api/method/frappe.model.mapper.make_mapped_doc";

    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            MAPPER => DeskReply::json(json!({
                "exc_type": "ValidationError",
                "message": "stop after capturing the mapper request"
            }))
            .status("417 Expectation Failed"),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let store = crate::app_state::session_store(
            std::path::Path::new("fixture-state.json"),
            true,
        );
        let fixture = DeskFixture::new(
            &server.url,
            store,
            crate::frappe_core::Route::Form {
                doctype: "Sales Order".into(),
                name: ORDER.into(),
            },
        );
        sign_in_fixture(&server.url, &fixture.state, &fixture.desk);
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Sales Order".into()];
            state.frappe_active_doctype = 0;
            state.frappe_current_document = ORDER.into();
            state.frappe_current_document_payload = Some(json!({
                "doctype": "Sales Order",
                "name": ORDER,
                "customer": "Reserved Stock Customer",
                "docstatus": 1,
            }));
        }
        let app = &fixture.app;
        app.show().unwrap();

        app.invoke_frappe_action_selected("Delivery Note".into());

        events.until("delivery note mapper request", || {
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|request| request.route == MAPPER)
        });
        let requests = server.requests.lock().unwrap();
        let mappers: Vec<_> = requests
            .iter()
            .filter(|request| request.route == MAPPER)
            .collect();
        assert_eq!(mappers.len(), 1);
        let body: Value = serde_json::from_str(&mappers[0].body).unwrap();
        assert_eq!(
            body,
            json!({
                "method": "erpnext.selling.doctype.sales_order.sales_order.make_delivery_note",
                "source_name": ORDER,
                "args": r#"{"delivery_dates":[],"for_reserved_stock":true}"#,
                "selected_children": "{}",
            })
        );
    });
}

#[test]
fn party_refresh_contact_selection_and_clear_update_details() {
    use super::desk_writes::edit_transaction_header;
    use std::sync::mpsc;

    const VALIDATE: &str = "POST /api/method/frappe.client.validate_link_and_fetch";
    const DETAILS: &str = "POST /api/method/frappe.contacts.doctype.contact.contact.get_contact_details";
    let contact_fields = json!({
        "contact_display": "Contact Two", "contact_email": "new@example.test",
        "contact_mobile": "09123", "contact_phone": "01555",
        "contact_designation": "Buyer", "contact_department": "Purchasing",
    });
    run_ui(move |events| {
        for doctype in ["Sales Invoice", "Purchase Order", "Payment Entry"] {
            let expected = contact_fields.clone();
            let (request_arrived, wait_for_request) = mpsc::channel();
            let (send_reply, wait_for_release) = mpsc::channel();
            let server = DeskServer::new(move |request| match request.route.as_str() {
                VALIDATE => {
                    assert!(request.body.contains("docname=Contact+Two"));
                    DeskReply::json(json!({"message": {"name": "Contact Two"}}))
                }
                DETAILS => {
                    let payload: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(payload, json!({"contact": "Contact Two"}));
                    request_arrived.send(()).unwrap();
                    wait_for_release.recv_timeout(DESK_TEST_TIMEOUT).unwrap();
                    DeskReply::json(json!({"message": expected}))
                }
                _ => DeskReply::json(json!({})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: doctype.into(), name: "DOC-1".into(),
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec![doctype.into()];
                state.frappe_current_document = "DOC-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": doctype, "name": "DOC-1", "docstatus": 0,
                    "contact_person": "Contact One", "contact_email": "old@example.test",
                }));
                state.frappe_metadata.insert(doctype.into(), json!({
                    "docs": [{"name": doctype, "doctype": "DocType", "fields": []}],
                }));
            }
            let app = &fixture.app;
            fixture.desk.borrow_mut().write.state.link_popup.open_for("contact_person", "Contact Person", "Contact", "");
            app.invoke_link_popup_option_selected("Contact Two".into());
            let payload = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            let release_reply = send_reply;
            wait_for_request.recv_timeout(DESK_TEST_TIMEOUT)
                .unwrap_or_else(|error| panic!("{doctype} contact details request: {error}"));
            assert!(app.get_frappe_form_busy(), "{doctype}");
            assert_eq!(payload()["contact_person"], "Contact One");
            release_reply.send(()).unwrap();
            events.until(&format!("{doctype} contact trigger"), || !app.get_frappe_form_busy());
            assert_eq!(payload()["contact_person"], "Contact Two");
            for (key, value) in contact_fields.as_object().unwrap() {
                assert_eq!(payload()[key], *value);
            }
            assert!(edit_transaction_header(app, &fixture.state.borrow(), &fixture.desk.borrow(),
                "contact_person", "Link", ""));
            events.until("clear contact", || !app.get_frappe_form_busy());
            assert_eq!(payload()["contact_person"], "");
            for key in contact_fields.as_object().unwrap().keys() {
                assert_eq!(payload()[key], "");
            }
            let requests = server.requests.lock().unwrap();
            let routes: Vec<_> = requests.iter().filter_map(|request|
                [VALIDATE, DETAILS].contains(&request.route.as_str()).then_some(request.route.as_str())).collect();
            assert_eq!(routes, [VALIDATE, DETAILS]);
        }
    });
}

#[test]
fn tax_rounding_flag_uses_desk_settings_request_without_arguments() {
    use super::form::fetch_round_row_wise_tax;
    use khitmee_erp::ErpClient;

    let server = DeskServer::new(|request| {
        assert_eq!(request.route, "POST /api/method/erpnext.controllers.taxes_and_totals.get_rounding_tax_settings");
        assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({}));
        DeskReply::json(json!({"message": 1}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    assert_eq!(fetch_round_row_wise_tax(&client), Some(true));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[test]
fn transaction_inclusive_tax_edits_validate_references_and_refresh_totals_without_rpc() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({})));
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes[0] = "Purchase Order".into();
        state.frappe_current_document = "PO-1".into();
        state.desk_loads.form_extras = Some(Default::default());
        state.frappe_boot.as_mut().unwrap()["user"]["can_write"] = json!(["Purchase Order"]);
        state.frappe_metadata.insert("Purchase Order".into(), json!({"docs": [
            {"doctype": "DocType", "name": "Purchase Order", "fields": [
                {"fieldname": "taxes", "fieldtype": "Table", "options": "Purchase Taxes and Charges"}
            ]},
            {"doctype": "DocType", "name": "Purchase Taxes and Charges", "fields": [
                {"fieldname": "included_in_print_rate", "fieldtype": "Check"}
            ]}
        ]}));
        state.frappe_current_document_payload = Some(json!({
            "doctype": "Purchase Order", "name": "PO-1", "conversion_rate": 1,
            "items": [{"qty": 1, "rate": 110}],
            "taxes": [
                {"doctype": "Purchase Taxes and Charges", "idx": 1, "charge_type": "On Net Total",
                    "category": "Total", "add_deduct_tax": "Add", "rate": 10},
                {"doctype": "Purchase Taxes and Charges", "idx": 2, "charge_type": "Actual",
                    "category": "Total", "add_deduct_tax": "Add", "tax_amount": 5},
                {"doctype": "Purchase Taxes and Charges", "idx": 3, "charge_type": "On Previous Row Amount",
                    "category": "Total", "add_deduct_tax": "Add", "row_id": 1, "rate": 0},
                {"doctype": "Purchase Taxes and Charges", "idx": 4, "charge_type": "On Previous Row Total",
                    "category": "Total", "add_deduct_tax": "Add", "row_id": 2, "rate": 0},
                {"doctype": "Purchase Taxes and Charges", "idx": 5, "charge_type": "On Net Total",
                    "category": "Valuation", "add_deduct_tax": "Add", "rate": 0}
            ]
        }));
        super::super::form::render_frappe_form(app, &mut state, false);
        drop(state);
        let before = server.requests.lock().unwrap().len();

        let edit = |index| app.invoke_child_modal_field_edited("included_in_print_rate".into(), index);
        let draft = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        for (row, warning) in [
            (1, "Actual type tax cannot be included in Item rate in row 2"),
            (2, "rows 1 must also be included"),
            (3, "rows 1 - 2 must also be included"),
            (4, "Valuation type charges can not marked as Inclusive"),
        ] {
            app.invoke_frappe_grid_open("taxes".into(), row);
            edit("1".into());
            assert_eq!(draft()["taxes"][row as usize]["included_in_print_rate"], 0);
            assert!(app.get_frappe_message_open());
            assert!(app.get_frappe_message_text().contains(warning));
            app.set_frappe_message_open(false);
            let desk = fixture.desk.borrow();
            assert!(!desk.write.state.child_row_modal.fields[0].checked);
        }

        app.invoke_frappe_grid_open("taxes".into(), 0);
        edit("1".into());
        assert_eq!(draft()["net_total"].as_f64(), Some(100.0));
        assert_eq!(draft()["grand_total"].as_f64(), Some(115.0));
        app.invoke_frappe_grid_edit("taxes".into(), 2, "included_in_print_rate".into(), "1".into());
        assert_eq!(draft()["taxes"][2]["included_in_print_rate"], 1);
        edit("0".into());
        assert!(app.get_frappe_message_text().contains("rows 1 must also be included"));
        assert_eq!(draft()["taxes"][0]["included_in_print_rate"], 1);
        assert_eq!(draft()["grand_total"].as_f64(), Some(115.0));
        assert!(fixture.desk.borrow().write.state.child_row_modal.fields[0].checked);
        app.set_frappe_message_open(false);
        app.invoke_frappe_grid_edit("taxes".into(), 2, "included_in_print_rate".into(), "0".into());
        edit("0".into());
        assert_eq!(draft()["net_total"].as_f64(), Some(110.0));
        assert_eq!(draft()["grand_total"].as_f64(), Some(126.0));
        assert_eq!(server.requests.lock().unwrap().len(), before);
    });
}

#[test]
fn tax_category_prerequisite_rejection_clears_the_link_and_displays_desk_message() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Sales Invoice".into(), name: "SINV-1".into(),
        });
        fixture.state.borrow_mut().frappe_doctypes = vec!["Sales Invoice".into()];
        fixture.state.borrow_mut().frappe_current_document = "SINV-1".into();
        let initial = json!({"doctype": "Sales Invoice", "name": "SINV-1", "company": "K",
            "customer": "Customer A", "posting_date": "2026-12-09", "tax_category": "Retail", "taxes": []});
        let before = server.requests.lock().unwrap().len();
        for (field, label) in [("company", "Company"), ("customer", "Customer"), ("posting_date", "Posting Date")] {
            let mut doc = initial.clone();
            doc[field] = "".into();
            fixture.state.borrow_mut().frappe_current_document_payload = Some(doc);
            let app = &fixture.app;
            assert!(desk_writes::edit_transaction_header(
                app, &fixture.state.borrow(), &fixture.desk.borrow(), "tax_category", "Link", "New Category",
            ));
            events.until("tax category validation", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            assert_eq!(state.frappe_current_document_payload.as_ref().unwrap()["tax_category"], "");
            assert_eq!(app.get_frappe_message_title(), "Cannot apply taxes");
            assert_eq!(app.get_frappe_message_text().as_str(),
                format!("{label} is required to apply taxes. Set {label}, then select Tax Category again."));
            app.set_frappe_message_open(false);
        }
        assert_eq!(server.requests.lock().unwrap().len(), before);
    });
}

#[test]
fn quantity_edit_reapplies_selected_shipping_rule_with_updated_weight() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};

    let server = DeskServer::new(|request| {
        assert_eq!(request.route, "POST /api/method/run_doc_method");
        let url = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
        let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(args["method"], "apply_shipping_rule");
        let mut doc: Value = serde_json::from_str(&args["docs"]).unwrap();
        assert_eq!(doc["total_net_weight"].as_f64(), Some(12.0));
        assert_eq!(doc["items"][0]["total_weight"].as_f64(), Some(12.0));
        assert_eq!(doc["shipping_rule"], "Freight by weight");
        doc["taxes"] = json!([{"charge_type": "Actual", "account_head": "Freight", "tax_amount": 24}]);
        DeskReply::json(json!({"docs": [doc]}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let doc = json!({"doctype": "Sales Invoice", "name": "SINV-1", "conversion_rate": 1,
        "shipping_rule": "Freight by weight", "total_net_weight": 6,
        "items": [{"name": "row", "item_code": "ITEM", "qty": 2, "conversion_factor": 2,
            "rate": 20, "weight_per_unit": 3, "total_weight": 6, "so_detail": "mapped-row"}]});
    let settings = TransactionSettings { defaults: &SysDefaults::default(), boot: None, metadata: None };
    let updated = apply_item_trigger(Some(&client), &doc, 0, "qty", &settings).unwrap();
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    assert_eq!(updated["taxes"][0]["tax_amount"].as_f64(), Some(24.0));
    assert_eq!(updated["grand_total"].as_f64(), Some(64.0));
}

#[test]
fn quantity_edit_surfaces_shipping_rule_rejection_and_keeps_the_edited_row() {
    run_ui(|events| {
        const METHOD: &str = "POST /api/method/run_doc_method";
        let server = DeskServer::new(|request| {
            if request.route == METHOD {
                let url = reqwest::Url::parse(&format!("http://fixture/?{}", request.body)).unwrap();
                let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(args["method"], "apply_shipping_rule");
                let doc: Value = serde_json::from_str(&args["docs"]).unwrap();
                assert_eq!(doc["shipping_rule"], "Freight by weight");
                assert_eq!(doc["items"][0]["qty"].as_f64(), Some(2.0));
                assert_eq!(doc["items"][0]["total_weight"].as_f64(), Some(12.0));
                assert_eq!(doc["total_net_weight"].as_f64(), Some(12.0));
                return DeskReply::json(json!({"exc_type": "ValidationError", "message": "Weight exceeds limit"}))
                    .status("417 Expectation Failed");
            }
            DeskReply::json(json!({}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Sales Invoice".into(), name: "SINV-1".into(),
        });
        let app = &fixture.app;
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Sales Invoice".into();
            state.frappe_current_document = "SINV-1".into();
            state.frappe_current_document_payload = Some(json!({
                "doctype":"Sales Invoice", "name":"SINV-1", "docstatus":0, "conversion_rate":1,
                "shipping_rule":"Freight by weight", "total_net_weight":6,
                "items":[{"doctype":"Sales Invoice Item", "name":"row", "item_code":"ITEM", "qty":1,
                    "conversion_factor":2, "rate":20, "weight_per_unit":3, "total_weight":6, "so_detail":"mapped-row"}],
                "taxes":[{"charge_type":"Actual", "account_head":"Freight", "tax_amount":5}]
            }));
            state.frappe_metadata.insert("Sales Invoice".into(), json!({"docs": [
                {"doctype":"DocType", "name":"Sales Invoice", "fields":[
                    {"fieldname":"items", "fieldtype":"Table", "options":"Sales Invoice Item"}
                ]},
                {"doctype":"DocType", "name":"Sales Invoice Item", "fields":[{"fieldname":"qty", "fieldtype":"Float"}]}
            ]}));
        }
        app.set_frappe_show_primary_action(true);
        app.invoke_frappe_grid_edit("items".into(), 0, "qty".into(), "2".into());
        events.until("shipping rule response", || !app.get_frappe_form_busy());
        assert!(app.get_frappe_message_open());
        assert!(app.get_frappe_message_text().contains("Weight exceeds limit"));
        let state = fixture.state.borrow();
        let draft = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(draft["shipping_rule"], "");
        assert_eq!(draft["items"][0]["qty"].as_f64(), Some(2.0));
        assert_eq!(draft["taxes"][0]["account_head"], "Freight");
        assert!(state.frappe_form_dirty);
        assert_eq!(server.requests.lock().unwrap().iter().filter(|request| request.route == METHOD).count(), 1);
    });
}

#[test]
fn empty_item_tax_template_response_keeps_the_link_empty() {
    let server = DeskServer::new(|request| {
        assert_eq!(
            request.route,
            "POST /api/method/erpnext.stock.get_item_details.get_item_tax_template"
        );
        DeskReply::json(json!({}))
    });
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};
    use serde_json::Value;

    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let order = json!({
        "doctype": "Purchase Order", "company": "Khitmee", "conversion_rate": 1,
        "transaction_date": "2026-12-02",
        "items": [{"doctype": "Purchase Order Item", "item_code": "ITEM", "qty": 3,
                   "rate": 101, "price_list_rate": 125, "conversion_factor": 1}],
    });
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    let result = apply_item_trigger(Some(&client), &order, 0, "rate", &settings).unwrap();
    assert!(result["items"][0].get("item_tax_template").is_none());
    assert_eq!(result["grand_total"].as_f64(), Some(303.0));
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let args = serde_json::from_str::<Value>(&requests[0].body).unwrap();
    assert_eq!(
        args,
        json!({"ctx": {"item_code": "ITEM", "company": "Khitmee",
                                   "transaction_date": "2026-12-02", "base_net_rate": 101}})
    );
}

#[test]
fn qty_uses_desk_remove_price_list_and_pricing_rule_contract() {
    let remove = "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.remove_pricing_rule_for_item";
    let list = "POST /api/method/erpnext.stock.get_item_details.apply_price_list";
    let price =
        "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule";
    let server = DeskServer::new(move |request| {
        let row = json!({"doctype": "Sales Order Item", "name": "row-1"});
        let message = match request.route.as_str() {
            path if path == remove => json!({"pricing_rules": ""}),
            path if path == list => {
                let mut row = row;
                row["price_list_rate"] = json!(120);
                json!({"children": [row], "parent": {"price_list_currency": "USD", "plc_conversion_rate": 1}})
            }
            path if path == price => {
                json!([{
                    "doctype": row["doctype"], "name": row["name"],
                    "price_list_rate": 120, "discount_percentage": 10,
                }])
            }
            _ => panic!("Unexpected request: {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};
    use serde_json::Value;

    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let doc = json!({
        "doctype": "Sales Order", "company": "Khitmee", "currency": "USD",
        "conversion_rate": 1, "selling_price_list": "Standard Selling",
        "items": [{
            "doctype": "Sales Order Item", "name": "row-1", "item_code": "ITEM",
            "qty": 3, "price_list_rate": 100, "rate": 100, "conversion_factor": 2,
            "pricing_rules": "RULE-1", "parenttype": "Sales Order", "parent": "SO-1",
            "valuation_rate": 30, "weight_per_unit": 2,
        }],
        "taxes": [],
    });
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    let preview = apply_item_trigger(Some(&client), &doc, 0, "qty", &settings).unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|request| request.route.as_str())
            .collect::<Vec<_>>(),
        [remove, list, price]
    );
    let args = requests
        .iter()
        .map(|request| serde_json::from_str::<Value>(&request.body).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        args[0]["item_details"],
        json!({
            "doctype": "Sales Order Item", "name": "row-1", "item_code": "ITEM",
            "pricing_rules": "RULE-1", "parenttype": "Sales Order", "parent": "SO-1",
            "price_list_rate": 100,
        })
    );
    assert_eq!(args[1]["ctx"]["items"][0]["stock_qty"], 6);
    assert_eq!(args[2]["doc"]["grand_total"], 360);
    assert_eq!(preview["items"][0]["stock_uom_rate"].as_f64(), Some(54.0));
    assert_eq!(preview["items"][0]["total_weight"].as_f64(), Some(12.0));
    assert_eq!(preview["items"][0]["gross_profit"].as_f64(), Some(468.0));
    assert_eq!(preview["grand_total"].as_f64(), Some(324.0));
}

#[test]
fn transaction_triggers_stock_qty_updates_only_the_conversion_factor() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};

    let server = DeskServer::new(|request| panic!("Unexpected request {}", request.route));
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
        "grand_total": 300, "total_net_weight": 12,
        "items": [{"item_code": "ITEM", "qty": 3, "stock_qty": 9, "conversion_factor": 2,
                   "rate": 100, "stock_uom_rate": 50, "weight_per_unit": 2, "total_weight": 12}]});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    let mut expected = doc.clone();
    expected["items"][0]["conversion_factor"] = json!(3.0);
    assert_eq!(
        apply_item_trigger(Some(&client), &doc, 0, "stock_qty", &settings).unwrap(),
        expected
    );
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn blanket_order_pricing_fields_follow_desk_rate_change_events() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::sysdefaults::SysDefaults;

    let defaults = SysDefaults::default();
    let settings = TransactionSettings { defaults: &defaults, boot: None, metadata: None };
    let mut doc = json!({"doctype": "Sales Order", "conversion_rate": 1,
        "items": [{"doctype": "Sales Order Item", "parenttype": "Sales Order", "name": "row",
                   "qty": 1, "stock_qty": 2, "valuation_rate": 30,
                   "rate": 72, "price_list_rate": 100, "blanket_order_rate": 40,
                   "conversion_factor": 2, "discount_percentage": 10}]});

    let out = apply_item_trigger(None, &doc, 0, "discount_percentage", &settings).unwrap();
    let row = &out["items"][0];
    assert_eq!(row["rate"].as_f64(), Some(72.0));
    assert_eq!(row["discount_percentage"].as_f64(), Some(10.0));
    assert_eq!(row["discount_amount"].as_f64(), Some(8.0));
    assert_eq!(row["rate_with_margin"].as_f64(), Some(80.0));
    assert_eq!(row["gross_profit"].as_f64(), Some(84.0));
    assert_eq!(out["grand_total"].as_f64(), Some(72.0));

    doc["items"][0]["rate"] = json!(75);
    let out = apply_item_trigger(None, &doc, 0, "price_list_rate", &settings).unwrap();
    let row = &out["items"][0];
    assert_eq!(row["rate"].as_f64(), Some(72.0));
    assert_eq!(row["discount_percentage"].as_f64(), Some(0.0));
    assert_eq!(row["discount_amount"].as_f64(), Some(0.0));
    assert_eq!(row["rate_with_margin"].as_f64(), Some(0.0));
}

#[test]
fn transaction_triggers_rate_crosses_tax_threshold_and_updates_gross_profit() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};

    let server = DeskServer::new(|request| {
        let args: Value = serde_json::from_str(&request.body).unwrap();
        let message = match request.route.as_str() {
            "POST /api/method/erpnext.stock.get_item_details.get_item_tax_template" => {
                assert_eq!(
                    args,
                    json!({"ctx": {
                        "item_code": "ITEM", "company": "Khitmee", "base_net_rate": 240,
                        "item_tax_template": "Lower"
                    }})
                );
                json!("Higher")
            }
            "POST /api/method/erpnext.stock.get_item_details.get_item_tax_map" => {
                assert_eq!(args["tax_template"], "Higher");
                assert_eq!(args["as_json"], true);
                assert_eq!(args["doc"]["items"][0]["item_tax_template"], "Higher");
                json!(r#"{"VAT":10}"#)
            }
            _ => panic!("Unexpected request {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let doc = json!({"doctype": "Sales Order", "company": "Khitmee", "conversion_rate": 2,
        "items": [{"item_code": "ITEM", "qty": 2, "stock_qty": 4, "conversion_factor": 2,
                   "rate": 120.004, "valuation_rate": 50, "item_tax_template": "Lower",
                   "item_tax_rate": r#"{"VAT":5}"#}],
        "taxes": [{"idx": 1, "charge_type": "On Net Total", "account_head": "VAT", "rate": 5}]});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    let out = apply_item_trigger(Some(&client), &doc, 0, "rate", &settings).unwrap();
    let item = &out["items"][0];
    assert_eq!(item["item_tax_template"], "Higher");
    assert_eq!(item["item_tax_rate"], r#"{"VAT":10}"#);
    assert_eq!(item["rate"].as_f64(), Some(120.0));
    assert_eq!(item["stock_uom_rate"].as_f64(), Some(60.0));
    assert_eq!(item["gross_profit"].as_f64(), Some(760.0));
    assert_eq!(out["taxes"][0]["tax_amount"].as_f64(), Some(24.0));
    assert_eq!(out["grand_total"].as_f64(), Some(264.0));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[test]
fn party_refresh_addresses_use_desk_display_and_tax_requests() {
    use super::transaction_totals::TransactionSettings;
    use super::transaction_triggers::apply_header_trigger;

    const DISPLAY: &str = "POST /api/method/frappe.contacts.doctype.address.address.get_address_display";
    const CATEGORY: &str = "POST /api/method/erpnext.accounts.party.get_address_tax_category";
    const ITEM_TAXES: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_info";
    const SET_TAXES: &str = "POST /api/method/erpnext.accounts.party.set_taxes";
    const TAX_ROWS: &str = "POST /api/method/erpnext.controllers.accounts_controller.get_taxes_and_charges";
    const ITEM_MAP: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_map";
    for (doctype, address, display, party) in [
        ("Sales Order", "customer_address", "address_display", Some("Customer")),
        ("Sales Invoice", "shipping_address_name", "shipping_address", Some("Customer")),
        ("Purchase Order", "supplier_address", "address_display", Some("Supplier")),
        ("Sales Invoice", "company_address", "company_address_display", None),
        ("Delivery Note", "dispatch_address_name", "dispatch_address", None),
        ("Purchase Invoice", "dispatch_address", "dispatch_address_display", None),
    ] {
        let buying = party == Some("Supplier");
        let with_items = doctype == "Sales Order";
        let item = || json!({"name": "row-1", "item_code": "Item", "qty": 1, "rate": 100,
            "base_net_rate": 100, "item_tax_template": "Old VAT", "item_tax_rate": r#"{"VAT": 5}"#});
        let server = DeskServer::new(move |request| {
            let args: Value = serde_json::from_str(&request.body).unwrap();
            let message = match request.route.as_str() {
                DISPLAY => {
                    assert_eq!(args, json!({"address_dict": "New Address"}));
                    json!("One &amp; Two<br>Yangon")
                }
                CATEGORY => {
                    assert_eq!(args, json!({"tax_category": "Old", "billing_address": "New Address",
                        "shipping_address": if buying || address == "shipping_address_name" { "New Address" } else { "Ship To" }}));
                    json!("Local")
                }
                ITEM_TAXES => {
                    assert!(with_items);
                    assert_eq!(args, json!({
                        "doc": {
                            "doctype": "Sales Order", "company": "Co", "currency": "MMK", "transaction_date": "2026-12-09",
                            "customer": "Party", "customer_group": "Retail", "supplier_group": "Local Vendors",
                            "customer_address": "New Address", "shipping_address_name": "Ship To",
                            "address_display": "One &amp; Two<br>Yangon", "tax_category": "Local",
                            "taxes": [], "items": [item()], "conversion_rate": 1, "__unsaved": 1,
                        },
                        "tax_category": "Local", "item_codes": [["Item", "row-1"]],
                        "item_rates": {"row-1": 100}, "item_tax_templates": {"row-1": "Old VAT"},
                    }));
                    json!({"row-1": {"item_tax_template": "Item VAT", "item_tax_rate": r#"{"VAT": 25}"#}})
                }
                SET_TAXES => {
                    assert_eq!(args, json!({"party": "Party", "party_type": party, "posting_date": "2026-12-09",
                        "company": "Co", "customer_group": "Retail", "supplier_group": "Local Vendors",
                        "tax_category": "Local", "billing_address": "New Address",
                        "shipping_address": if buying { "" } else if address == "shipping_address_name" { "New Address" } else { "Ship To" }}));
                    json!("Local VAT")
                }
                TAX_ROWS => {
                    assert_eq!(args, json!({"master_name": "Local VAT", "master_doctype": if buying {
                        "Purchase Taxes and Charges Template"
                    } else { "Sales Taxes and Charges Template" }}));
                    json!([{"charge_type": "On Net Total", "account_head": "VAT", "rate": 10}])
                }
                ITEM_MAP => {
                    assert_eq!(args, json!({
                        "doc": {"company": "Co", "taxes": [{"account_head": "VAT", "rate": 10}]},
                        "tax_template": "Item VAT", "as_json": true,
                    }));
                    json!(r#"{"VAT": 25}"#)
                }
                _ => panic!("Unexpected request {}", request.route),
            };
            DeskReply::json(json!({"message": message}))
        });
        let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
        let mut doc = json!({"doctype": doctype, "company": "Co", "currency": "MMK", "transaction_date": "2026-12-09",
            "customer_group": "Retail", "supplier_group": "Local Vendors", "tax_category": "Old", "taxes": [],
            "conversion_rate": 1, "shipping_address_name": if buying { "" } else { "Ship To" }});
        if buying {
            doc["supplier"] = json!("Party");
        } else {
            doc["customer"] = json!("Party");
            doc["customer_address"] = json!("New Address");
        }
        doc[address] = json!("New Address");
        if with_items {
            doc["items"] = json!([item()]);
        }
        let settings = TransactionSettings { defaults: &Default::default(), boot: None, metadata: None };
        apply_header_trigger(&client, &mut doc, address, &settings).unwrap();
        assert_eq!(doc[display], if address == "company_address" { "One & TwoYangon" } else { "One &amp; Two<br>Yangon" });
        if party.is_some() {
            assert_eq!(doc["tax_category"], "Local");
            assert_eq!(doc["taxes_and_charges"], "Local VAT");
            assert_eq!(doc["taxes"][0]["account_head"], "VAT");
        } else {
            doc[address] = json!("");
            apply_header_trigger(&client, &mut doc, address, &settings).unwrap();
            assert_eq!(doc[display], "");
        }
        if with_items {
            assert_eq!(doc["items"][0]["item_tax_template"], "Item VAT");
            assert_eq!(doc["items"][0]["item_tax_rate"], r#"{"VAT": 25}"#);
            assert_eq!(doc["taxes"][0]["tax_amount"].as_f64(), Some(25.0));
            assert_eq!(doc["grand_total"].as_f64(), Some(125.0));
        }
        let requests = server.requests.lock().unwrap();
        let routes: Vec<_> = requests.iter().map(|request| request.route.as_str()).collect();
        let expected = match (with_items, party) {
            (true, _) => vec![DISPLAY, CATEGORY, ITEM_TAXES, SET_TAXES, TAX_ROWS, ITEM_MAP],
            (false, Some(_)) => vec![DISPLAY, CATEGORY, SET_TAXES, TAX_ROWS],
            (false, None) => vec![DISPLAY],
        };
        assert_eq!(routes, expected);
    }
}

#[test]
fn transaction_triggers_header_tax_template_refreshes_shared_and_item_specific_rates() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_header_trigger;
    use khitmee_erp::sysdefaults::SysDefaults;

    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    const TAXES: &str =
        "POST /api/method/erpnext.controllers.accounts_controller.get_taxes_and_charges";
    const MAP: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_map";
    let server = DeskServer::new(|request| {
        let args: Value = serde_json::from_str(&request.body).unwrap();
        let message = match request.route.as_str() {
            TAXES => {
                assert_eq!(
                    args,
                    json!({
                        "master_doctype": "Sales Taxes and Charges Template",
                        "master_name": "VAT 10"
                    })
                );
                json!([{"charge_type": "On Net Total", "account_head": "VAT", "rate": 10}])
            }
            MAP => {
                let template = args["tax_template"].as_str().unwrap();
                assert_eq!(
                    args,
                    json!({
                        "doc": {"company": "Khitmee", "taxes": [{"account_head": "VAT", "rate": 10}]},
                        "tax_template": template,
                        "as_json": true,
                    })
                );
                match template {
                    "" => json!(r#"{"VAT": 10}"#),
                    "Reduced" => json!(r#"{"VAT": 2}"#),
                    _ => panic!("Unexpected tax template {template}"),
                }
            }
            _ => panic!("Unexpected request {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let mut doc = json!({
        "doctype": "Sales Order", "company": "Khitmee", "conversion_rate": 1,
        "taxes_and_charges": "VAT 10",
        "items": [
            {"qty": 1, "rate": 100, "item_tax_rate": r#"{"VAT": 5}"#},
            {"qty": 1, "rate": 100, "item_tax_template": "Reduced", "item_tax_rate": r#"{"VAT": 2}"#},
            {"qty": 1, "rate": 100, "item_tax_template": "Reduced", "item_tax_rate": r#"{"VAT": 2}"#},
        ],
        "taxes": [{"charge_type": "On Net Total", "account_head": "VAT", "rate": 5}],
    });

    apply_header_trigger(
        &client,
        &mut doc,
        "taxes_and_charges",
        &settings,
    )
    .unwrap();

    assert_eq!(doc["items"][0]["item_tax_rate"], r#"{"VAT": 10}"#);
    assert_eq!(doc["items"][1]["item_tax_rate"], r#"{"VAT": 2}"#);
    assert_eq!(doc["items"][2]["item_tax_rate"], r#"{"VAT": 2}"#);
    assert_eq!(doc["taxes"][0]["tax_amount"].as_f64(), Some(14.0));
    assert_eq!(doc["grand_total"].as_f64(), Some(314.0));
    let requests = server.requests.lock().unwrap();
    let routes: Vec<_> = requests
        .iter()
        .map(|request| request.route.as_str())
        .collect();
    assert_eq!(routes, [TAXES, MAP, MAP]);
}

#[test]
fn transaction_triggers_header_price_list_resolves_the_tax_bracket_at_the_repriced_base_rate() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_header_trigger;
    use khitmee_erp::sysdefaults::SysDefaults;

    let boot = json!({
        "user": {"defaults": {"add_taxes_from_item_tax_template": "1"}},
        "docs": [{"doctype": ":Company", "name": "Khitmee", "cost_center": "Main - Co"}],
    });
    let meta = json!({"docs": [{
        "name": "Sales Taxes and Charges",
        "fields": [{"fieldname": "cost_center", "fieldtype": "Link", "default": ":Company"}],
    }]});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: Some(&boot),
        metadata: Some(&meta),
    };
    const PRICE: &str = "POST /api/method/erpnext.stock.get_item_details.apply_price_list";
    const TEMPLATE: &str =
        "POST /api/method/erpnext.stock.get_item_details.get_item_tax_template";
    const MAP: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_map";
    let server = DeskServer::new(|request| {
        let args: Value = serde_json::from_str(&request.body).unwrap();
        let message = match request.route.as_str() {
            PRICE => {
                assert_eq!(args["ctx"]["price_list"], "Retail");
                assert_eq!(args["ctx"]["items"][0]["child_docname"], "row-1");
                assert_eq!(args["doc"]["selling_price_list"], "Retail");
                assert_eq!(args["doc"]["plc_conversion_rate"], "");
                json!({
                    "parent": {"price_list_currency": "USD", "plc_conversion_rate": 1},
                    "children": [
                        {"doctype": "Sales Order Item", "name": "row-1", "price_list_rate": 120},
                        {"doctype": "Sales Order Item", "name": "row-2", "price_list_rate": 50}
                    ]
                })
            }
            TEMPLATE => {
                assert_eq!(
                    args,
                    json!({"ctx": {
                        "item_code": "ITEM", "company": "Khitmee", "base_net_rate": 240,
                        "item_tax_template": "Low", "tax_category": "Retail",
                        "transaction_date": "2026-12-02",
                    }})
                );
                json!("High")
            }
            MAP => {
                assert_eq!(args["tax_template"], "High");
                assert_eq!(args["as_json"], true);
                assert_eq!(args["doc"]["items"][0]["item_tax_template"], "High");
                assert_eq!(args["doc"]["items"][0]["base_net_rate"], 240);
                json!(r#"{"VAT": 15, "Special - Co": 10, "Exempt - Co": "N/A", "City - Co": 5}"#)
            }
            _ => panic!("Unexpected request {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let mut doc = json!({
        "doctype": "Sales Order", "name": "SO-1", "company": "Khitmee", "conversion_rate": 2,
        "selling_price_list": "Retail", "tax_category": "Retail", "transaction_date": "2026-12-02",
        "items": [
            {"doctype": "Sales Order Item", "name": "row-1", "item_code": "ITEM",
             "qty": 1, "conversion_factor": 1, "rate": 90, "price_list_rate": 90,
             "item_tax_template": "Low", "item_tax_rate": r#"{"VAT": 5}"#},
            {"doctype": "Sales Order Item", "name": "row-2", "item_code": "UNCHANGED",
             "qty": 1, "conversion_factor": 1, "rate": 50, "price_list_rate": 50,
             "item_tax_template": "Low", "item_tax_rate": r#"{"VAT": 5}"#},
        ],
        "taxes": [{"charge_type": "On Net Total", "account_head": "VAT", "rate": 5}],
    });

    apply_header_trigger(
        &client,
        &mut doc,
        "selling_price_list",
        &settings,
    )
    .unwrap();

    assert_eq!(doc["items"][0]["item_tax_template"], "High");
    assert_eq!(
        doc["items"][0]["item_tax_rate"],
        r#"{"VAT": 15, "Special - Co": 10, "Exempt - Co": "N/A", "City - Co": 5}"#
    );
    assert_eq!(doc["items"][1]["item_tax_template"], "Low");
    assert_eq!(doc["taxes"].as_array().unwrap().len(), 3);
    assert_eq!(doc["taxes"][0]["account_head"], "VAT");
    assert_eq!(doc["taxes"][0]["rate"].as_f64(), Some(5.0));
    assert_eq!(doc["taxes"][0]["tax_amount"].as_f64(), Some(20.5));
    let special = &doc["taxes"][1];
    assert_eq!(special["doctype"], "Sales Taxes and Charges");
    assert_eq!(special["parent"], "SO-1");
    assert_eq!(special["parentfield"], "taxes");
    assert_eq!(special["idx"], 2);
    assert_eq!(special["charge_type"], "On Net Total");
    assert_eq!(special["account_head"], "Special - Co");
    assert_eq!(special["description"], "Special");
    assert_eq!(special["cost_center"], "Main - Co");
    assert_eq!(special["rate"].as_f64(), Some(0.0));
    assert_eq!(special["set_by_item_tax_template"], true);
    assert_eq!(special["tax_amount"].as_f64(), Some(12.0));
    assert_eq!(doc["taxes"][2]["account_head"], "City - Co");
    assert_eq!(doc["taxes"][2]["tax_amount"].as_f64(), Some(6.0));
    assert_eq!(doc["total_taxes_and_charges"].as_f64(), Some(38.5));
    assert_eq!(doc["grand_total"].as_f64(), Some(208.5));
    let requests = server.requests.lock().unwrap();
    let routes: Vec<_> = requests
        .iter()
        .map(|request| request.route.as_str())
        .collect();
    assert_eq!(routes, [PRICE, TEMPLATE, MAP]);
}

#[test]
fn transaction_triggers_manual_rate_respects_disabled_item_template_taxes() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::sysdefaults::SysDefaults;

    const TEMPLATE: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_template";
    const MAP: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_tax_map";
    let server = DeskServer::new(|request| {
        let args: Value = serde_json::from_str(&request.body).unwrap();
        let message = match request.route.as_str() {
            TEMPLATE => {
                assert_eq!(
                    args,
                    json!({"ctx": {"item_code": "ITEM", "company": "Khitmee", "base_net_rate": 100}})
                );
                json!("Standard")
            }
            MAP => {
                assert_eq!(args["tax_template"], "Standard");
                assert_eq!(args["as_json"], true);
                assert_eq!(args["doc"]["items"][0]["item_tax_template"], "Standard");
                assert_eq!(args["doc"]["taxes"], json!([]));
                json!(r#"{"Special - Co": 10}"#)
            }
            _ => panic!("Unexpected request {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let boot = json!({"sysdefaults": {"add_taxes_from_item_tax_template": "0"}});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: Some(&boot),
        metadata: None,
    };
    let doc = json!({
        "doctype": "Purchase Order", "company": "Khitmee", "conversion_rate": 1,
        "items": [{"item_code": "ITEM", "qty": 2, "conversion_factor": 1, "rate": 100}],
        "taxes": [],
    });

    let doc = apply_item_trigger(Some(&client), &doc, 0, "rate", &settings).unwrap();

    assert_eq!(doc["items"][0]["item_tax_template"], "Standard");
    assert_eq!(doc["items"][0]["item_tax_rate"], r#"{"Special - Co": 10}"#);
    assert_eq!(doc["taxes"], json!([]));
    assert_eq!(doc["total_taxes_and_charges"].as_f64(), Some(0.0));
    assert_eq!(doc["grand_total"].as_f64(), Some(200.0));
    let requests = server.requests.lock().unwrap();
    let routes: Vec<_> = requests.iter().map(|request| request.route.as_str()).collect();
    assert_eq!(routes, [TEMPLATE, MAP]);
}

#[test]
fn serial_qty_uses_fractional_factor_and_reprices_unmapped_rows() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};

    let server = DeskServer::new(|request| {
        let args: Value = serde_json::from_str(&request.body).unwrap();
        let message = match request.route.as_str() {
            "POST /api/method/erpnext.stock.get_item_details.apply_price_list" => {
                assert_eq!(args["ctx"]["items"][0]["qty"], 4);
                assert_eq!(args["ctx"]["items"][0]["stock_qty"], 2);
                assert_eq!(args["ctx"]["items"][0]["conversion_factor"], 0.5);
                json!({"children": [{"doctype": "Sales Invoice Item", "name": "row-1", "price_list_rate": 100}]})
            }
            "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule" => {
                assert_eq!(args["args"]["items"][0]["qty"], 4);
                assert_eq!(args["doc"]["items"][0]["serial_no"], "S1\nS2");
                json!([{"doctype": "Sales Invoice Item", "name": "row-1", "discount_percentage": 10}])
            }
            _ => panic!("Unexpected request {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let settings = TransactionSettings { defaults: &SysDefaults::default(), boot: None, metadata: None };
    let doc = json!({"doctype": "Sales Invoice", "conversion_rate": 1, "selling_price_list": "Selling",
        "items": [{"doctype": "Sales Invoice Item", "name": "row-1", "item_code": "ITEM",
                   "serial_no": "S1,S2", "qty": 2, "stock_qty": 1, "conversion_factor": 0.5,
                   "rate": 100, "price_list_rate": 100}]});
    let mut out = apply_item_trigger(Some(&client), &doc, 0, "serial_no", &settings).unwrap();
    assert_eq!(out["items"][0]["qty"].as_f64(), Some(4.0));
    assert_eq!(out["items"][0]["stock_qty"].as_f64(), Some(2.0));
    assert_eq!(out["items"][0]["stock_uom_rate"].as_f64(), Some(180.0));
    assert_eq!(out["grand_total"].as_f64(), Some(360.0));

    out["items"][0]["serial_no"] = json!("");
    assert_eq!(apply_item_trigger(Some(&client), &out, 0, "serial_no", &settings).unwrap(), out);
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[test]
fn legacy_item_selection_clears_only_the_last_mapped_header_discount() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::select_item;
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};

    let server = DeskServer::new(|request| {
        assert_eq!(request.route, "POST /api/method/erpnext.stock.get_item_details.get_item_details");
        let args: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(args["ctx"]["item_code"], "NEW");
        assert_eq!(args["doc"]["coupon_code"], "COUPON");
        assert!(args["ctx"].get("coupon_code").is_none());
        assert!(args["ctx"].get("blanket_order").is_none());
        assert_eq!(args["doc"]["items"][0]["blanket_order"], "BLANKET");
        assert_eq!(args["doc"]["items"][0]["mapped_additional_discount_amount"], 0);
        DeskReply::json(json!({"message": {"price_list_rate": 100, "conversion_factor": 1}}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let settings = TransactionSettings { defaults: &SysDefaults::default(), boot: None, metadata: None };
    let mut doc = json!({"doctype": "Sales Order", "conversion_rate": 1, "coupon_code": "COUPON",
        "apply_discount_on": "Net Total", "discount_amount": 10,
        "items": [{"name": "row-1", "item_code": "NEW", "qty": 1, "blanket_order": "BLANKET",
                   "mapped_additional_discount_amount": 10,
                   "margin_type": "Amount", "margin_rate_or_amount": 15}]});
    let out = select_item(&client, doc.clone(), "items", 0, true, &settings).unwrap().unwrap();
    assert_eq!(out["discount_amount"].as_f64(), Some(0.0));
    assert_eq!(out["items"][0]["margin_type"], "Amount");
    assert_eq!(out["items"][0]["margin_rate_or_amount"].as_f64(), Some(15.0));
    assert_eq!(out["grand_total"].as_f64(), Some(115.0));

    doc["items"].as_array_mut().unwrap().push(json!({"item_code": "MAPPED", "qty": 1,
        "rate": 50, "conversion_factor": 1, "mapped_additional_discount_amount": 5}));
    let out = select_item(&client, doc, "items", 0, true, &settings).unwrap().unwrap();
    assert_eq!(out["discount_amount"].as_f64(), Some(5.0));
    assert_eq!(out["grand_total"].as_f64(), Some(160.0));
    assert_eq!(server.requests.lock().unwrap().len(), 2);
}

#[test]
fn transaction_triggers_editing_return_serials_preserves_quantities_without_repricing() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::apply_item_trigger;
    use khitmee_erp::sysdefaults::SysDefaults;

    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: None,
        metadata: None,
    };
    let server = DeskServer::new(|request| panic!("Unexpected request {}", request.route));
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let doc = json!({
        "doctype": "Sales Invoice", "is_return": 1, "conversion_rate": 1,
        "grand_total": -200,
        "items": [{
            "doctype": "Sales Invoice Item", "item_code": "ITEM", "serial_no": "S1,S2",
            "qty": -2, "stock_qty": -4, "conversion_factor": 2, "rate": 100, "amount": -200,
        }],
    });
    let mut expected = doc.clone();
    expected["items"][0]["serial_no"] = json!("S1\nS2");
    expected["items"][0]["use_serial_batch_fields"] = json!(1);

    let result = apply_item_trigger(
        Some(&client),
        &doc,
        0,
        "serial_no",
        &settings,
    )
    .unwrap();

    assert_eq!(result, expected);
    assert!(server.requests.lock().unwrap().is_empty());
}

#[test]
fn transaction_triggers_legacy_item_selection_updates_promotion_and_adds_template_tax() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::select_item;
    use khitmee_erp::sysdefaults::SysDefaults;

    const ITEM_DETAILS: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_details";
    let server = DeskServer::new(|request| {
        assert_eq!(request.route, ITEM_DETAILS);
        let args: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(args["ctx"]["item_code"], "ITEM");
        assert_eq!(args["ctx"]["child_docname"], "row-1");
        assert_eq!(args["doc"]["taxes"], json!([]));
        DeskReply::json(json!({"message": {
            "price_list_rate": 100, "conversion_factor": 1, "uom": "Nos",
            "item_tax_template": "Standard", "item_tax_rate": r#"{"Special - Co": 10}"#,
            "free_item_data": [{
                "item_code": "GIFT", "pricing_rules": "PROMO", "qty": 2, "rate": 0,
                "is_free_item": 1, "conversion_factor": 1,
            }],
        }}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let boot = json!({"sysdefaults": {"add_taxes_from_item_tax_template": 1}});
    let settings = TransactionSettings {
        defaults: &SysDefaults::default(),
        boot: Some(&boot),
        metadata: None,
    };
    let source = json!({
        "doctype": "Purchase Order", "name": "PO-1", "company": "Khitmee", "conversion_rate": 1,
        "items": [
            {"doctype": "Purchase Order Item", "name": "row-1", "item_code": "ITEM",
             "qty": 1, "expense_account": "Purchases"},
            {"doctype": "Purchase Order Item", "name": "row-2", "item_code": "GIFT",
             "qty": 1, "pricing_rules": "PROMO", "is_free_item": 1, "rate": 0},
        ],
        "taxes": [],
    });

    let doc = select_item(&client, source, "items", 0, true, &settings)
        .unwrap()
        .unwrap();

    assert_eq!(doc["items"][0]["item_tax_template"], "Standard");
    assert_eq!(doc["items"].as_array().unwrap().len(), 2);
    assert_eq!(doc["items"][1]["item_code"], "GIFT");
    assert_eq!(doc["items"][1]["qty"].as_f64(), Some(2.0));
    assert_eq!(doc["items"][1]["expense_account"], "Purchases");
    assert_eq!(doc["taxes"].as_array().unwrap().len(), 1);
    assert_eq!(doc["taxes"][0]["doctype"], "Purchase Taxes and Charges");
    assert_eq!(doc["taxes"][0]["category"], "Total");
    assert_eq!(doc["taxes"][0]["add_deduct_tax"], "Add");
    assert_eq!(doc["taxes"][0]["account_head"], "Special - Co");
    assert_eq!(doc["taxes"][0]["tax_amount"].as_f64(), Some(10.0));
    assert_eq!(doc["grand_total"].as_f64(), Some(110.0));
    assert_eq!(server.requests.lock().unwrap().len(), 1);
}

#[test]
fn mandatory_prompt_name_edits_reach_savedocs() {
    run_ui(|events| {
        const NAME: &str = "e2e-parity-prompt";
        let server = DeskServer::new(move |request| match request.route.as_str() {
            SAVE => DeskReply::json(json!({"docs": [{"doctype": DOCTYPE, "name": NAME}]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: DOCTYPE.into() });
        let app = &fixture.app;
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_current_document.clear();
            state.frappe_current_document_payload = Some(json!({
                "doctype": DOCTYPE, "name": "new-todo-1", "__islocal": 1
            }));
            state.frappe_metadata.insert(DOCTYPE.into(), json!({"docs": [{
                "name": DOCTYPE, "doctype": "DocType", "autoname": "Prompt", "fields": [
                    {"fieldtype": "Tab Break", "label": "General"},
                    {"fieldtype": "Data", "fieldname": "description", "label": "Description"}
                ]
            }]}));
            state.frappe_boot.as_mut().unwrap()["user"]["can_create"] = json!([DOCTYPE]);
            state.desk_loads.form_extras = Some(Default::default());
            super::super::form::render_frappe_form(app, &mut state, false);
        }

        assert_eq!(app.get_frappe_form_tabs().row_data(0).unwrap().label, "General");
        let field = app.get_frappe_form_fields().row_data(0).unwrap();
        assert_eq!(field.key, "__newname");
        assert_eq!(field.label, "Name");
        assert!(field.required && !field.read_only);

        let save = || super::super::form::save_frappe_form(
            app,
            &mut fixture.state.borrow_mut(),
            &mut fixture.desk.borrow_mut(),
        );
        save();
        assert_eq!(app.get_frappe_message_title(), "Missing Fields");
        assert!(app.get_frappe_message_text().contains("Name is required."));
        assert!(!server.requests.lock().unwrap().iter().any(|request| request.route == SAVE));

        app.set_frappe_message_open(false);
        super::super::form::edit_frappe_form_field(
            app, &mut fixture.state.borrow_mut(), field.key.as_str(), field.fieldtype.as_str(), NAME,
        );
        save();
        events.until("named document saved", || app.get_frappe_banner_text() == "Saved");
        let requests = server.requests.lock().unwrap();
        let request = requests.iter().find(|request| request.route == SAVE).unwrap();
        assert!(request.body.contains("%22__newname%22%3A%22e2e-parity-prompt%22"));
    });
}

#[test]
fn save_blocks_missing_mandatory_fields_before_any_savedocs_call() {
    run_ui(|events| {
        let server = DeskServer::new(move |request| match request.route.as_str() {
            SAVE => DeskReply::json(json!({"docs": [document()]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        let mut doc = document();
        doc["status"] = json!("Open");
        doc["track_batch"] = json!(1);
        doc["description"] = json!("");
        doc["items"] = json!([
            {"doctype":"ToDo Item","idx":1,"item_name":"","batch_no":""},
            {"doctype":"ToDo Item","idx":2,"item_name":"Count","batch_no":"B-1"}
        ]);
        fixture.state.borrow_mut().frappe_metadata.insert(DOCTYPE.into(), json!({"docs": [
            {"name": DOCTYPE, "doctype": "DocType", "fields": [
                {"fieldtype":"Data","fieldname":"description","label":"Description","reqd":1},
                {"fieldtype":"Data","fieldname":"reason","label":"Reason","mandatory_depends_on":"eval:doc.status=='Open'"},
                {"fieldtype":"Table","fieldname":"items","label":"Items","options":"ToDo Item"}
            ]},
            {"name":"ToDo Item","doctype":"DocType","istable":1,"fields":[
                {"fieldtype":"Data","fieldname":"item_name","label":"Item Name","reqd":1},
                {"fieldtype":"Data","fieldname":"batch_no","label":"Batch No","mandatory_depends_on":"eval:['ToDo'].includes(parent.doctype) && parent.track_batch==1"}
            ]}
        ]}));
        fixture.state.borrow_mut().frappe_current_document_payload = Some(doc.clone());
        fixture.state.borrow_mut().frappe_form_dirty = true;
        app.set_frappe_primary_action_text("Save".into());

        super::super::form::save_frappe_form(app, &mut fixture.state.borrow_mut(), &mut fixture.desk.borrow_mut());

        assert!(app.get_frappe_message_open());
        assert_eq!(app.get_frappe_message_title(), "Missing Fields");
        let message = app.get_frappe_message_text().to_string();
        assert!(message.contains("Description is required."));
        assert!(message.contains("Reason is required."));
        assert!(message.contains("In Items, Item Name is required in row 1."));
        assert!(message.contains("In Items, Batch No is required in row 1."));
        assert!(app.get_frappe_form_save_failed());
        assert!(!server.requests.lock().unwrap().iter().any(|request| request.route == SAVE));

        app.set_frappe_message_open(false);
        doc["description"] = json!("Check the stock count");
        doc["reason"] = json!("Recount");
        doc["items"][0]["item_name"] = json!("Count");
        doc["items"][0]["batch_no"] = json!("B-0");
        fixture.state.borrow_mut().frappe_current_document_payload = Some(doc);
        super::super::form::save_frappe_form(app, &mut fixture.state.borrow_mut(), &mut fixture.desk.borrow_mut());
        events.until("successful save", || app.get_frappe_banner_text() == "Saved");
        assert!(server.requests.lock().unwrap().iter().any(|request| request.route == SAVE));
    });
}

#[test]
fn promotions_add_update_and_remove_matching_free_rows_in_desk_flows() {
    use crate::frappe_core::transaction_totals::TransactionSettings;
    use crate::frappe_core::transaction_triggers::{apply_item_trigger, select_item};
    use khitmee_erp::{sysdefaults::SysDefaults, ErpClient};

    let server = DeskServer::new(|request| {
        let args: Value = serde_json::from_str(&request.body).unwrap();
        let promo = |qty| json!({
            "item_code": "GIFT", "qty": qty, "rate": 0, "conversion_factor": 1,
            "pricing_rules": "PROMO", "is_free_item": 1,
        });
        let message = match request.route.as_str() {
            "POST /api/method/erpnext.stock.get_item_details.get_item_details" => {
                assert_eq!(args["ctx"]["item_code"], "ITEM");
                assert_eq!(args["ctx"]["qty"], 5);
                json!({"price_list_rate": 100, "conversion_factor": 1, "pricing_rules": "PROMO",
                       "free_item_data": [promo(1)]})
            }
            "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.remove_pricing_rule_for_item" => {
                assert_eq!(args["pricing_rules"], "PROMO");
                assert_eq!(args["item_details"]["name"], "paid");
                assert_eq!(args["item_code"], "ITEM");
                json!({"remove_free_item": "GIFT"})
            }
            "POST /api/method/erpnext.stock.get_item_details.apply_price_list" => {
                assert_eq!(args["ctx"]["items"][0]["name"], "paid");
                assert_eq!(args["doc"]["items"].as_array().unwrap().len(), 2);
                json!({"children": [{"doctype": "Sales Order Item", "name": "paid", "price_list_rate": 100}]})
            }
            "POST /api/method/erpnext.accounts.doctype.pricing_rule.pricing_rule.apply_pricing_rule" => {
                let qty = args["args"]["items"][0]["stock_qty"].as_i64().unwrap();
                assert_eq!(args["doc"]["grand_total"].as_i64(), Some(qty * 100));
                let mut row = json!({"doctype": "Sales Order Item", "name": "paid", "pricing_rules": ""});
                if qty >= 5 {
                    row["pricing_rules"] = json!("PROMO");
                    row["free_item_data"] = json!([promo(2)]);
                }
                json!([row])
            }
            _ => panic!("Unexpected request {}", request.route),
        };
        DeskReply::json(json!({"message": message}))
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
    let settings = TransactionSettings { defaults: &SysDefaults::default(), boot: None, metadata: None };
    let doc = json!({"doctype": "Sales Order", "conversion_rate": 1, "selling_price_list": "Selling",
        "items": [{"doctype": "Sales Order Item", "name": "paid", "item_code": "ITEM",
                   "qty": 5, "income_account": "Sales", "valuation_rate": 20}
        ]});
    let mut doc = select_item(&client, doc, "items", 0, true, &settings).unwrap().unwrap();
    assert_eq!(doc["items"][1]["item_code"], "GIFT");
    assert_eq!(doc["items"][1]["qty"].as_f64(), Some(1.0));
    assert_eq!(doc["items"][1]["income_account"], "Sales");
    assert_eq!(doc["grand_total"].as_f64(), Some(500.0));

    doc["items"].as_array_mut().unwrap().insert(0, json!({
        "item_code": "GIFT", "qty": 1, "is_free_item": 1, "pricing_rules": "OTHER",
        "name": "other-gift", "rate": 0,
    }));
    doc["items"].as_array_mut().unwrap().swap(1, 2);
    doc["items"][2]["qty"] = json!(10);
    doc = apply_item_trigger(Some(&client), &doc, 2, "qty", &settings).unwrap();
    assert_eq!(doc["items"].as_array().unwrap().len(), 3);
    assert_eq!(doc["items"][1]["gross_profit"].as_f64(), Some(800.0));
    assert_eq!(doc["items"][0]["pricing_rules"], "OTHER");
    assert_eq!(doc["items"][2]["pricing_rules"], "PROMO");
    assert_eq!(doc["items"][2]["qty"].as_f64(), Some(2.0));

    doc["items"][1]["qty"] = json!(4);
    doc = apply_item_trigger(Some(&client), &doc, 1, "qty", &settings).unwrap();
    assert_eq!(doc["items"].as_array().unwrap().len(), 2);
    assert_eq!(doc["items"][0]["pricing_rules"], "OTHER");
    assert_eq!(doc["grand_total"].as_f64(), Some(400.0));
    assert_eq!(server.requests.lock().unwrap().len(), 7);
}

#[test]
fn mapping_picker_imports_opportunities_and_sales_orders_into_the_target_draft() {
    run_ui(|events| {
        for (target, source, endpoint, fields, filters) in [
            ("Quotation", "Opportunity", "erpnext.crm.doctype.opportunity.opportunity.make_quotation",
                json!(["party_name", "opportunity_type"]), json!([
                    ["Opportunity", "status", "not in", ["Lost", "Closed"]],
                    ["Opportunity", "company", "=", "Test Co"],
                    ["Opportunity", "party_name", "=", "Buyer"],
                    ["Opportunity", "opportunity_type", "=", "Sales"],
                ])),
            ("Material Request", "Sales Order", "erpnext.selling.doctype.sales_order.sales_order.make_material_request",
                json!(["customer", "delivery_date"]), json!([
                    ["Sales Order", "docstatus", "=", 1],
                    ["Sales Order", "status", "not in", ["Closed", "On Hold"]],
                    ["Sales Order", "per_delivered", "<", 99.99],
                    ["Sales Order", "company", "=", "Test Co"],
                    ["Sales Order", "customer", "=", "Buyer"],
                ])),
        ] {
            let server = DeskServer::new(move |request| {
                if let Some(path) = request.route.strip_prefix("GET /api/method/frappe.desk.search.search_widget") {
                    let url = reqwest::Url::parse(&format!("http://localhost/{path}")).unwrap();
                    let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                    assert_eq!(args["doctype"], source);
                    assert_eq!(serde_json::from_str::<Value>(&args["filter_fields"]).unwrap(), fields);
                    assert_eq!(serde_json::from_str::<Value>(&args["filters"]).unwrap(), filters);
                    return DeskReply::json(json!({"message": [{"name": "SRC-1"}]}));
                }
                if request.route == "POST /api/method/frappe.model.mapper.map_docs" {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args["method"], endpoint);
                    assert_eq!(args["source_names"], r#"["SRC-1"]"#);
                    let mut doc: Value = serde_json::from_str(args["target_doc"].as_str().unwrap()).unwrap();
                    assert_eq!(doc["doctype"], target);
                    doc["items"] = json!([{"item_code": "Imported"}]);
                    return DeskReply::json(json!({"message": doc}));
                }
                DeskReply::json(json!({"message": {}}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: target.into() });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = target.into();
                state.frappe_boot = Some(json!({"user": {"can_read": [source]}}));
                state.frappe_metadata.insert(target.into(), json!({"docs": [{"name": target, "fields": []}]}));
                state.frappe_current_document.clear();
                state.frappe_current_document_payload = Some(json!({"doctype": target,
                    "name": "new-target-1", "docstatus": 0, "__islocal": 1, "company": "Test Co",
                    "customer": "Buyer", "quotation_to": "Customer", "party_name": "Buyer", "order_type": "Sales"}));
            }
            let app = &fixture.app;
            app.invoke_frappe_source_event("open".into(), source.into(), "".into());
            events.until_with_timers("eligible source", || app.get_frappe_source_rows().row_count() == 1);
            app.invoke_frappe_source_event("check".into(), "SRC-1".into(), "1".into());
            app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
            events.until_with_timers("imported item", || fixture.state.borrow().frappe_current_document_payload
                .as_ref().is_some_and(|doc| doc["items"][0]["item_code"] == "Imported"));
            assert!(fixture.state.borrow().frappe_form_dirty);
        }
    });
}

#[test]
fn mapping_picker_link_setter_searches_its_doctype_and_filters_the_sources() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route == "POST /api/method/frappe.desk.search.search_link" {
                let args: Value = serde_json::from_str(&request.body).unwrap();
                assert_eq!(args["doctype"], "Lead");
                assert_eq!(args["txt"], "Pros");
                return DeskReply::json(json!({"message": [{"value": "Prospect 1"}]}));
            }
            if request.route.starts_with("GET /api/method/frappe.desk.search.search_widget") {
                let url = reqwest::Url::parse(&format!("http://localhost{}", request.route.strip_prefix("GET ").unwrap())).unwrap();
                let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                let filters: Value = serde_json::from_str(&args["filters"]).unwrap();
                let filtered = filters.as_array().unwrap().contains(&json!(["Opportunity", "party_name", "=", "Prospect 1"]));
                let custom = filters.as_array().unwrap().contains(&json!(["Opportunity", "probability", ">=", 50.0]));
                let name = if custom && filtered { "CUSTOM" } else if filtered { "MATCH" } else { "UNFILTERED" };
                return DeskReply::json(json!({"message": [{"name": name}]}));
            }
            DeskReply::json(json!({"message": {}}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Quotation".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_boot = Some(json!({"user": {"can_read": ["Opportunity"]}}));
            state.frappe_metadata.insert("Opportunity".into(), json!({"docs": [{"name": "Opportunity", "fields": [
                {"fieldname": "probability", "label": "Probability", "fieldtype": "Percent"}
            ]}]}));
            state.frappe_current_document_payload = Some(json!({"doctype": "Quotation", "docstatus": 0,
                "quotation_to": "Lead"}));
        }
        let app = &fixture.app;
        app.invoke_frappe_source_event("open".into(), "Opportunity".into(), "".into());
        events.until_with_timers("unfiltered opportunities", || app.get_frappe_source_rows().row_count() == 1);
        let party = app.get_frappe_source_fields().row_data(0).unwrap();
        assert_eq!(party.fieldtype, "Link");
        assert_eq!(party.options, "Lead");
        app.invoke_frappe_source_event("link".into(), "party_name".into(), "Pros".into());
        events.until_with_timers("lead result", || app.get_link_popup_options().row_count() == 1);
        app.invoke_link_popup_option_selected("Prospect 1".into());
        events.until_with_timers("filtered opportunities", || app.get_frappe_source_rows().row_data(0)
            .is_some_and(|row| row.key == "MATCH"));
        assert_eq!(app.get_frappe_source_fields().row_data(0).unwrap().value, "Prospect 1");
        app.invoke_frappe_source_event("filter-group".into(), "".into(), "".into());
        assert!(app.get_frappe_source_filter_fields().iter().any(|field| field == "Probability"));
        app.invoke_frappe_source_event("filter-column".into(), "".into(), "Probability".into());
        app.invoke_frappe_source_event("filter-operator".into(), "".into(), ">=".into());
        app.invoke_frappe_source_event("filter-value".into(), "".into(), "50".into());
        app.invoke_frappe_source_event("filter-add".into(), "".into(), "".into());
        events.until_with_timers("custom source filter", || app.get_frappe_source_rows().row_data(0)
            .is_some_and(|row| row.key == "CUSTOM"));
        app.invoke_frappe_source_event("filter-remove".into(), "0".into(), "".into());
        events.until_with_timers("removed custom filter", || app.get_frappe_source_rows().row_data(0)
            .is_some_and(|row| row.key == "MATCH"));
    });
}

#[test]
fn mapping_picker_fetches_bom_and_timesheet_rows_with_dialog_arguments() {
    run_ui(|events| {
        for (target, action, inputs, args, endpoint, response, table, child, expected) in [
            ("Material Request", "Bill of Materials", vec![("bom", "BOM-1"), ("warehouse", "Stores"), ("qty", "2")],
                json!({"bom": "BOM-1", "company": "Test Co", "warehouse": "Stores", "qty": 2.0, "fetch_exploded": 1}),
                "POST /api/method/erpnext.manufacturing.doctype.bom.bom.get_bom_items",
                json!([{"item_code": "PART", "qty": 4, "stock_uom": "Nos"}]), "items", "Material Request Item",
                json!({"item_code": "PART", "qty": 4, "uom": "Nos", "warehouse": "Stores", "conversion_factor": 1})),
            ("Sales Invoice", "Timesheet", vec![("from_time", "2026-01-01"), ("to_time", "2026-01-05"), ("item_code", "SERVICE")],
                json!({"from_time": "2026-01-01", "to_time": "2026-01-05", "project": "PROJ-1", "item_code": "SERVICE"}),
                "POST /api/method/erpnext.projects.doctype.timesheet.timesheet.get_projectwise_timesheet_data",
                json!([{"time_sheet": "TS-1", "name": "LOG-1", "billing_hours": 3, "billing_amount": 25, "currency": "USD"}]),
                "timesheets", "Sales Invoice Timesheet", json!({"time_sheet": "TS-1", "timesheet_detail": "LOG-1", "billing_hours": 3, "billing_amount": 50.0})),
        ] {
            let server = DeskServer::new(move |request| {
                if request.route == endpoint {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), args);
                    return DeskReply::json(json!({"message": response}));
                }
                if request.route == "POST /api/method/erpnext.setup.utils.get_exchange_rate" {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"from_currency": "USD", "to_currency": "EUR"}));
                    return DeskReply::json(json!({"message": 2}));
                }
                if request.route == "POST /api/method/run_doc_method" {
                    let args = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                    let args: std::collections::HashMap<_, _> = args.query_pairs().collect();
                    assert_eq!(args["method"], "process_item_selection");
                    assert_eq!(serde_json::from_str::<Value>(&args["args"]).unwrap(),
                        json!({"item_idx": 1, "reset_item_details": true, "parentfield": "items"}));
                    let mut doc: Value = serde_json::from_str(&args["docs"]).unwrap();
                    assert_eq!(doc["items"][0]["item_code"], "SERVICE");
                    assert_eq!(doc["items"][0]["qty"], json!(3.0));
                    doc["items"][0]["uom"] = json!("Hour");
                    doc["items"][0]["rate"] = json!(20.0);
                    doc["grand_total"] = json!(60.0);
                    return DeskReply::json(json!({"docs": [doc]}));
                }
                DeskReply::json(json!({"message": {}}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: target.into(), name: "DRAFT-1".into() });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = target.into();
                state.frappe_current_document = "DRAFT-1".into();
                state.frappe_metadata.insert(target.into(), json!({"docs": [
                    {"name": target, "fields": [{"fieldname": table, "fieldtype": "Table", "options": child}]},
                    {"name": child, "fields": []},
                ]}));
                state.frappe_current_document_payload = Some(json!({"doctype": target, "name": "DRAFT-1", "docstatus": 0,
                    "company": "Test Co", "project": "PROJ-1", "currency": "EUR", "timesheets": [{"time_sheet": "Old"}]}));
            }
            let app = &fixture.app;
            app.invoke_frappe_source_event("open".into(), action.into(), "".into());
            for (key, value) in inputs {
                app.invoke_frappe_source_event("filter".into(), key.into(), value.into());
            }
            app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
            events.until(action, || fixture.state.borrow().frappe_form_dirty);
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["name"], "DRAFT-1");
            let rows = doc[table].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            for (key, value) in expected.as_object().unwrap() {
                assert_eq!(&rows[0][key], value, "{action}: {key}");
            }
            if table == "timesheets" {
                assert_eq!(doc["total_billing_amount"], json!(50.0));
                assert_eq!(doc["total_billing_hours"], json!(3.0));
                assert_eq!(doc["items"][0]["uom"], "Hour");
                assert_eq!(doc["items"][0]["rate"], json!(20.0));
                assert_eq!(doc["grand_total"], json!(60.0));
            }
        }
    });
}

#[test]
fn mapping_picker_imports_a_product_bundle_into_a_saved_material_request() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            let Some(path) = request.route.strip_prefix("GET /api/method/erpnext.stock.doctype.packed_item.packed_item.get_items_from_product_bundle") else {
                return DeskReply::json(json!({"message": {}}));
            };
            let url = reqwest::Url::parse(&format!("http://localhost/{path}")).unwrap();
            let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
            let row: Value = serde_json::from_str(&args["row"]).unwrap();
            assert_eq!(row, json!({"item_code": "BUNDLE-1", "quantity": 2.0, "parent": "MR-1",
                "parenttype": "Material Request", "doctype": "Material Request", "company": "Test Co",
                "transaction_date": "2026-01-02", "price_list": "Standard Buying"}));
            DeskReply::json(json!({"message": [{"item_code": "COMPONENT", "uom": "Nos", "qty": 6}]}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Material Request".into(), name: "MR-1".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Material Request".into();
            state.frappe_current_document = "MR-1".into();
            state.frappe_metadata.insert("Material Request".into(), json!({"docs": [
                {"doctype": "DocType", "name": "Material Request", "fields": [
                    {"fieldname": "items", "fieldtype": "Table", "options": "Material Request Item"},
                ]},
                {"doctype": "DocType", "name": "Material Request Item", "fields": []},
            ]}));
            state.frappe_current_document_payload = Some(json!({"doctype": "Material Request", "name": "MR-1",
                "docstatus": 0, "company": "Test Co", "transaction_date": "2026-01-02", "material_request_type": "Purchase", "schedule_date": "2026-01-09",
                "buying_price_list": "Standard Buying",
                "items": [{"item_code": ""}, {"item_code": "EXISTING", "qty": 4, "idx": 2}]}));
        }
        let app = &fixture.app;
        app.invoke_frappe_source_event("open".into(), "Product Bundle".into(), "".into());
        assert_eq!(app.get_frappe_source_fields().row_data(0).unwrap().options, "Product Bundle");
        app.invoke_frappe_source_event("filter".into(), "product_bundle".into(), "BUNDLE-1".into());
        app.invoke_frappe_source_event("filter".into(), "quantity".into(), "2".into());
        app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
        events.until("bundle components", || fixture.state.borrow().frappe_form_dirty);
        let state = fixture.state.borrow();
        assert_eq!(state.frappe_current_document, "MR-1");
        let rows = state.frappe_current_document_payload.as_ref().unwrap()["items"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["item_code"], "EXISTING");
        assert_eq!(rows[0]["qty"], 4);
        assert_eq!(rows[1]["item_code"], "COMPONENT");
        assert_eq!(rows[1]["qty"], 6);
        assert_eq!(rows[1]["doctype"], "Material Request Item");
        assert_eq!(rows[1]["idx"], 2);
        assert_eq!(rows[1]["schedule_date"], "2026-01-09");
        assert_eq!(state.frappe_current_document_payload.as_ref().unwrap()["__unsaved"], 1);
        assert!(!app.get_frappe_source_direct());
    });
}

#[test]
fn mapping_picker_searches_filters_pages_and_imports_selected_sources() {
    run_ui(|events| {
        const SEARCH: &str = "GET /api/method/frappe.desk.search.search_widget";
        const MAP: &str = "POST /api/method/frappe.model.mapper.map_docs";
        let server = DeskServer::new(|request| match request.route.as_str() {
            route if route.starts_with(SEARCH) => {
                let path = route.strip_prefix("GET ").unwrap();
                let query = reqwest::Url::parse(&format!("http://localhost{path}")).unwrap();
                let args: std::collections::HashMap<_, _> = query.query_pairs().collect();
                assert_eq!(args["doctype"], "Quotation");
                assert_eq!(args["as_dict"], "1");
                assert_eq!(args["query_filters_as_dict"], "true");
                assert_eq!(args["filter_fields"], r#"["party_name"]"#);
                let party = if args["txt"] == "" { "Buyer" } else { "New Buyer" };
                assert_eq!(serde_json::from_str::<Value>(&args["filters"]).unwrap(), json!([
                    ["Quotation", "company", "=", "Test Company"],
                    ["Quotation", "docstatus", "=", 1],
                    ["Quotation", "status", "not in", ["Lost", "Ordered"]],
                    ["Quotation", "party_name", "=", party],
                ]));
                let length = args["page_length"].parse::<usize>().unwrap();
                assert!([25, 45].contains(&length));
                let rows = (0..length).map(|i| json!({"name": format!("Q-{}{i:02}", args["txt"]),
                    "party_name": party})).collect::<Vec<_>>();
                DeskReply::json(json!({"message": rows}))
            }
            MAP => {
                let args: Value = serde_json::from_str(&request.body).unwrap();
                assert_eq!(args["method"], "erpnext.selling.doctype.quotation.quotation.make_sales_order");
                assert_eq!(args["source_names"], r#"["Q-00","Q-new25"]"#);
                let target: Value = serde_json::from_str(args["target_doc"].as_str().unwrap()).unwrap();
                assert_eq!(target["company"], "Test Company");
                DeskReply::json(json!({"message": {"doctype": "Sales Order",
                    "name": "new-sales-order-1", "docstatus": 0, "__islocal": 1,
                    "company": "Test Company", "items": [{"item_code": "Mapped Item"}]}}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Sales Order".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Sales Order".into();
            state.frappe_metadata.insert("Sales Order".into(), json!({"docs": [
                {"name": "Sales Order", "doctype": "DocType", "fields": []}
            ]}));
            state.frappe_current_document.clear();
            state.frappe_current_document_payload = Some(json!({"doctype": "Sales Order",
                "name": "new-sales-order-1", "docstatus": 0, "company": "Test Company", "customer": "Buyer"}));
        }
        let app = &fixture.app;
        app.invoke_frappe_source_event("open".into(), "Quotation".into(), "".into());
        events.until_with_timers("initial 20 sources", || app.get_frappe_source_rows().row_count() == 20);
        assert!(app.get_frappe_source_more());
        assert_eq!(app.get_frappe_source_fields().row_data(0).unwrap().value, "Buyer");
        app.invoke_frappe_source_event("check".into(), "Q-00".into(), "1".into());
        app.invoke_frappe_source_event("filter".into(), "party_name".into(), "New Buyer".into());
        app.invoke_frappe_source_event("search".into(), "".into(), "new".into());
        events.until_with_timers("filtered page and retained selection", || app.get_frappe_source_rows().row_count() == 21);
        assert!(app.get_frappe_source_rows().row_data(0).unwrap().checked);
        app.invoke_frappe_source_event("more".into(), "".into(), "".into());
        events.until_with_timers("40 filtered rows plus checked source", || app.get_frappe_source_rows().row_count() == 41);
        app.invoke_frappe_source_event("check".into(), "Q-new25".into(), "1".into());
        app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
        events.until_with_timers("mapped draft is displayed", || {
            fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["items"][0]["item_code"] == "Mapped Item")
        });
        assert!(fixture.state.borrow().frappe_form_dirty);
    });
}


#[test]
fn mapping_picker_imports_only_selected_child_rows() {
    run_ui(|events| {
        const CHILDREN: &str = "POST /api/method/frappe.client.get_list";
        const MAP: &str = "POST /api/method/frappe.model.mapper.map_docs";
        let server = DeskServer::new(|request| match request.route.as_str() {
            route if route.starts_with("GET /api/method/frappe.desk.search.search_widget") => {
                let url = reqwest::Url::parse(&format!("http://fixture/?{}", route.split_once('?').unwrap().1)).unwrap();
                let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
                let limit = query["page_length"].parse::<usize>().unwrap();
                let names = if query["filters"].contains("New Buyer") {
                    vec![json!({"name": "Q-filtered"})]
                } else if query["filter_fields"] != r#"["name"]"# || query["txt"] == "filtered" {
                    vec![json!({"name": "Q-1"}), json!({"name": "Q-2"})]
                } else {
                    (1..=limit).map(|index| json!({"name": format!("Q-{index}")})).collect()
                };
                DeskReply::json(json!({"message": names}))
            }
            CHILDREN if request.body.contains("Quotation Item") => {
                let args: Value = serde_json::from_str(&request.body).unwrap();
                let filters: Value = serde_json::from_str(args["filters"].as_str().unwrap()).unwrap();
                let names = filters[1][2].as_array().unwrap();
                assert_eq!(filters[0], json!(["parentfield", "=", "items"]));
                let mut rows = vec![json!({"name": "ROW-1", "parent": "Q-1", "item_code": "Item 1", "qty": 7})];
                if names == &[json!("Q-filtered")] {
                    rows = vec![json!({"name": "ROW-filtered", "parent": "Q-filtered", "item_code": "Filtered", "qty": 1})];
                }
                if names.len() >= 25 {
                    rows.push(json!({"name": "ROW-2", "parent": "Q-1", "item_code": "Item 2", "qty": 4}));
                }
                if names.contains(&json!("Q-30")) {
                    assert_eq!(names.len(), 45);
                    assert_eq!(args["limit_page_length"], 45);
                    rows.push(json!({"name": "ROW-30", "parent": "Q-30", "item_code": "Item 30", "qty": 2}));
                }
                DeskReply::json(json!({"message": rows}))
            }
            MAP => DeskReply::json(json!({"message": {"doctype": "Sales Order",
                "name": "new-sales-order-1", "docstatus": 0, "__islocal": 1,
                "items": [{"item_code": "Item 2", "qty": 4}, {"item_code": "Item 30", "qty": 2}]}})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Sales Order".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Sales Order".into();
            state.frappe_metadata.insert("Sales Order".into(), json!({"docs": [
                {"name": "Sales Order", "doctype": "DocType", "fields": []}
            ]}));
            state.frappe_current_document.clear();
            state.frappe_current_document_payload = Some(json!({"doctype": "Sales Order",
                "name": "new-sales-order-1", "docstatus": 0, "company": "Test Company", "customer": "Buyer"}));
        }
        let app = &fixture.app;
        app.invoke_frappe_source_event("open".into(), "Quotation".into(), "".into());
        events.until_with_timers("parent choices", || app.get_frappe_source_rows().row_count() == 2);
        assert_eq!(app.get_frappe_source_child_type(), "Quotation Item");
        app.invoke_frappe_source_event("children".into(), "".into(), "1".into());
        events.until_with_timers("item choices", || app.get_frappe_source_rows().row_data(1)
            .is_some_and(|row| row.key == "ROW-2" && row.label.contains("Item 2")));
        app.invoke_frappe_source_event("check".into(), "ROW-2".into(), "1".into());
        assert!(app.get_frappe_source_more());
        app.invoke_frappe_source_event("more".into(), "".into(), "".into());
        events.until_with_timers("child on the next parent page", || app.get_frappe_source_rows().iter()
            .any(|row| row.key == "ROW-30"));
        assert!(app.get_frappe_source_rows().iter().any(|row| row.key == "ROW-2" && row.checked));
        app.invoke_frappe_source_event("check".into(), "ROW-30".into(), "1".into());
        app.invoke_frappe_source_event("search".into(), "".into(), "filtered".into());
        events.until_with_timers("filtered child list", || !app.get_frappe_source_more());
        app.invoke_frappe_source_event("filter".into(), "party_name".into(), "New Buyer".into());
        events.until_with_timers("updated parent filter", || app.get_frappe_source_rows().iter()
            .any(|row| row.key == "ROW-filtered"));
        assert!(app.get_frappe_source_rows().iter().any(|row| row.key == "ROW-30" && row.checked));
        app.invoke_frappe_source_event("submit".into(), "".into(), "".into());
        events.until_with_timers("both selected rows mapped", || {
            fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["items"] == json!([{"item_code": "Item 2", "qty": 4}, {"item_code": "Item 30", "qty": 2}]))
        });
        let requests = server.requests.lock().unwrap();
        let child = requests.iter().find(|request| {
            request.route == CHILDREN && request.body.contains("Quotation Item")
        }).unwrap();
        let query = &requests.iter().find(|request| request.route.contains("filter_fields=%5B%22name%22%5D"))
            .expect("child mode searches parents by name").route;
        assert!(query.contains("doctype=Quotation"));
        assert_eq!(serde_json::from_str::<Value>(&child.body).unwrap(), json!({
            "doctype": "Quotation Item", "parent": "Quotation",
            "filters": json!([["parentfield", "=", "items"], ["parent", "in",
                (1..=25).map(|index| format!("Q-{index}")).collect::<Vec<_>>(),
            ]]).to_string(),
            "fields": r#"["name","parent","item_code","item_name","qty","rate","amount"]"#,
            "order_by": "parent", "limit_page_length": 25,
        }));
        let mapper = requests.iter().find(|request| request.route == MAP).unwrap();
        let payload: Value = serde_json::from_str(&mapper.body).unwrap();
        assert_eq!(payload["source_names"], r#"["Q-1","Q-30"]"#);
        assert_eq!(serde_json::from_str::<Value>(payload["args"].as_str().unwrap()).unwrap(), json!({
            "party_name": "New Buyer", "allow_child_item_selection": 1,
            "filtered_children": ["ROW-2", "ROW-30"], "search_term": "filtered",
        }));
    });
}

#[test]
fn item_connections_create_transactions_with_the_triggered_item_row() {
    run_ui(|events| {
        const RUN: &str = "POST /api/method/run_doc_method";
        for (target, uom) in [("Sales Order", "Case"), ("Purchase Order", "Box")] {
            let server = DeskServer::new(move |request| {
                if request.route != RUN {
                    return DeskReply::json(json!({"message": {}}));
                }
                let url = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                let fields: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
                let args: Value = serde_json::from_str(&fields["args"]).unwrap();
                let mut doc: Value = serde_json::from_str(&fields["docs"]).unwrap();
                assert_eq!(fields["method"], "process_item_selection");
                assert_eq!(args, json!({"item_idx":1, "parentfield":"items", "reset_item_details":true}));
                assert_eq!(doc["doctype"], target);
                let rows = doc["items"].as_array().unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0]["doctype"], format!("{target} Item"));
                assert_eq!(rows[0]["item_code"], "ITEM-A");
                assert_eq!(rows[0]["item_name"], "Sample Item");
                assert_eq!(rows[0]["description"], "Sample item description");
                assert_eq!(rows[0]["uom"], uom);
                assert_eq!(rows[0]["qty"].as_f64(), Some(1.0));
                doc["items"][0]["rate"] = json!(55);
                DeskReply::json(json!({"docs":[doc]}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Item".into(), name: "ITEM-A".into(),
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Item".into(), target.into()];
                state.frappe_current_document = "ITEM-A".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Item", "name":"ITEM-A", "item_name":"Sample Item",
                    "description":"Sample item description", "sales_uom":"Case", "purchase_uom":"Box",
                    "stock_uom":"Each",
                }));
                let child = format!("{target} Item");
                state.frappe_metadata.insert(target.into(), json!({"docs":[
                    {"name":target, "doctype":"DocType", "fields":[
                        {"fieldname":"items", "fieldtype":"Table", "options":child, "reqd":1},
                    ]},
                    {"name":child, "doctype":"DocType", "fields":[
                        {"fieldname":"qty", "fieldtype":"Float"},
                    ]},
                ]}));
            }
            fixture.app.invoke_frappe_dashboard_create(target.into(), "item_code".into());
            events.until("item transaction draft", || fixture.state.borrow().frappe_current_document_payload
                .as_ref().is_some_and(|doc| doc["doctype"] == target && doc["items"][0]["rate"] == 55));
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert!(state.frappe_form_dirty && state.frappe_current_document.is_empty());
            assert_eq!(doc["items"][0]["uom"], uom);
            assert_eq!(server.requests.lock().unwrap().iter().filter(|request| request.route == RUN).count(), 1);
        }
    });
}

#[test]
fn item_uom_changes_update_conversion_rows_like_desk() {
    const FACTOR: &str = "POST /api/method/erpnext.stock.doctype.item.item.get_uom_conv_factor";
    const VALIDATE: &str = "POST /api/method/frappe.client.validate_link_and_fetch";
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            FACTOR => {
                let args: Value = serde_json::from_str(&request.body).unwrap();
                let factor = match args["uom"].as_str() {
                    Some("Box") => json!(12),
                    Some("Pack") => json!(6),
                    Some("Case") => json!(24),
                    _ => Value::Null,
                };
                DeskReply::json(json!({"message": factor}))
            }
            VALIDATE => DeskReply::json(json!({"message": {"name": "Each"}})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Item".into(), name: "SKU-1".into(),
        });
        let app = &fixture.app;
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Item".into()];
            state.frappe_current_document = "SKU-1".into();
            state.frappe_current_document_payload = Some(json!({
                "doctype": "Item", "name": "SKU-1", "stock_uom": "Nos",
                "uoms": [{"doctype": "UOM Conversion Detail", "name": "factor-1",
                          "uom": "Pair", "conversion_factor": 2}],
            }));
            state.frappe_metadata.insert("Item".into(), json!({"docs": [
                {"doctype": "DocType", "name": "Item", "fields": [
                    {"fieldname": "stock_uom", "fieldtype": "Link", "options": "UOM"},
                    {"fieldname": "uoms", "fieldtype": "Table", "options": "UOM Conversion Detail"},
                ]},
                {"doctype": "DocType", "name": "UOM Conversion Detail", "fields": [
                    {"fieldname": "uom", "fieldtype": "Link", "options": "UOM"},
                    {"fieldname": "conversion_factor", "fieldtype": "Float"},
                ]},
            ]}));
            state.frappe_boot = Some(json!({"user": {"name": "Administrator", "can_write": ["Item"]}}));
            state.desk_loads.form_extras = Some(Default::default());
            super::super::form::repaint_frappe_form(app, &mut state);
        }
        let factor = || fixture.state.borrow().frappe_current_document_payload
            .as_ref().unwrap()["uoms"][0]["conversion_factor"].clone();
        app.invoke_frappe_grid_edit("uoms".into(), 0, "uom".into(), "Box".into());
        events.until("inline UOM conversion factor", || factor() == 12);
        app.invoke_frappe_grid_open("uoms".into(), 0);
        assert!(app.get_child_modal_open());
        app.invoke_child_modal_field_edited("uom".into(), "Pack".into());
        app.invoke_child_modal_field_committed("uom".into(), "Pack".into());
        app.invoke_child_modal_field_edited("uom".into(), "Case".into());
        events.until("modal UOM conversion factor", || factor() == 6);
        assert_eq!(app.get_child_modal_fields().iter().find(|field| field.key == "uom").unwrap().value, "Case");
        app.invoke_child_modal_field_committed("uom".into(), "Case".into());
        app.invoke_child_modal_field_edited("uom".into(), "Unknown".into());
        app.invoke_child_modal_field_committed("uom".into(), "Unknown".into());
        events.until("unknown conversion lookup finished", || !app.get_frappe_form_busy());
        assert_eq!(factor(), 6);
        assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["uoms"][0]["uom"],
            "Unknown");
        assert_eq!(app.get_child_modal_fields().iter().find(|field| field.key == "uom").unwrap().value, "Unknown");
        app.invoke_child_modal_closed();
        desk_writes::choose_form_link(
            app, &fixture.state.borrow(), &fixture.desk.borrow(),
            "stock_uom".into(), "UOM".into(), "Each".into(),
        );
        events.until("stock UOM and converted rows updated", || {
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            doc["stock_uom"] == "Each" && doc["uoms"] == json!([])
        });
        let requests = server.requests.lock().unwrap();
        let lookups: Vec<Value> = requests.iter().filter(|request| request.route == FACTOR)
            .map(|request| serde_json::from_str(&request.body).unwrap()).collect();
        assert_eq!(lookups, [
            json!({"uom": "Box", "stock_uom": "Nos"}),
            json!({"uom": "Pack", "stock_uom": "Nos"}),
            json!({"uom": "Case", "stock_uom": "Nos"}),
            json!({"uom": "Unknown", "stock_uom": "Nos"}),
        ]);
        assert!(requests.iter().any(|request| request.route == VALIDATE
            && request.body.contains("docname=Each")));
    });
}

#[test]
fn item_setup_duplicate_and_asset_changes_follow_desk() {
    run_ui(|events| {
        const SERIES: &str = "POST /api/method/erpnext.stock.doctype.item.item.get_asset_naming_series";
        let server = DeskServer::new(|request| {
            if request.route == SERIES {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({}));
                return DeskReply::json(json!({"message": "ACC-ASS-.YYYY.-\nASSET-"}));
            }
            DeskReply::json(json!({"message": {}}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "Item".into(), name: "ORIGINAL".into(),
        });
        let app = &fixture.app;
        let mut fields = vec![
            json!({"fieldname":"item_code", "fieldtype":"Data", "label":"Item Code"}),
            json!({"fieldname":"item_name", "fieldtype":"Data", "label":"Item Name"}),
            json!({"fieldname":"description", "fieldtype":"Text"}),
            json!({"fieldname":"asset_naming_series", "fieldtype":"Select", "depends_on":"is_fixed_asset"}),
            json!({"fieldname":"serial_no_series", "fieldtype":"Data"}),
        ];
        for key in ["is_fixed_asset", "auto_create_assets", "is_stock_item", "has_serial_no",
                    "has_batch_no", "create_new_batch", "disabled"] {
            fields.push(json!({"fieldname":key, "fieldtype":"Check"}));
        }
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec!["Item".into()];
            state.frappe_metadata.insert("Item".into(), json!({"docs": [{
                "name":"Item", "doctype":"DocType", "autoname":"field:item_code", "fields":fields,
            }]}));
            state.frappe_boot = Some(json!({"user": {"name":"Administrator",
                "defaults":{"enable_serial_and_batch_no_for_item":"1"}}}));
            state.frappe_current_document = "ORIGINAL".into();
            state.frappe_current_document_payload = Some(json!({
                "doctype":"Item", "name":"ORIGINAL", "item_code":"ORIGINAL",
                "item_name":"ORIGINAL", "description":"ORIGINAL", "docstatus":0,
                "is_stock_item":1, "has_serial_no":1, "has_batch_no":1, "create_new_batch":1,
                "uoms":[{"doctype":"UOM Conversion Detail", "name":"old-row", "uom":"Case",
                    "conversion_factor":12}],
                "__onload":{"stock_exists":true,"asset_exists":true},
            }));
            state.desk_loads.form_extras = Some(Default::default());
            super::super::form::repaint_frappe_form(app, &mut state);
        }
        for key in ["is_stock_item", "is_fixed_asset"] {
            assert!(app.get_frappe_form_fields().iter().any(|field| field.key == key && field.read_only));
        }
        app.invoke_frappe_action_selected("Duplicate".into());
        events.until("duplicate has editable Item Code", || app.get_frappe_form_fields().iter()
            .any(|field| field.key == "item_code" && !field.read_only));
        let draft = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        assert!(draft()["item_name"].is_null());
        assert!(draft()["description"].is_null());
        assert!(draft()["__onload"].is_null());
        assert_eq!(draft()["uoms"][0]["conversion_factor"], 12);
        assert_ne!(draft()["uoms"][0]["name"], "old-row");
        assert!(app.get_frappe_form_fields().iter().any(|field| field.key == "serial_no_series"));

        for typed in ["C", "CO", "COP", "COPY"] {
            assert!(edit_frappe_form_field(app, &mut fixture.state.borrow_mut(), "item_code", "Data", typed));
        }
        assert_eq!(draft()["item_name"], "COPY");
        assert!(edit_frappe_form_field(app, &mut fixture.state.borrow_mut(), "item_name", "Data", "Custom"));
        assert!(edit_frappe_form_field(app, &mut fixture.state.borrow_mut(), "item_code", "Data", "COPY-2"));
        assert_eq!(draft()["item_name"], "Custom");

        let asset = |value| {
            assert!(desk_writes::edit_transaction_header(app, &fixture.state.borrow(),
                &fixture.desk.borrow(), "is_fixed_asset", "Check", value));
            events.until("asset naming series", || !app.get_frappe_form_busy());
        };
        asset("1");
        assert_eq!(draft()["is_stock_item"], 0);
        for key in ["has_serial_no", "has_batch_no", "create_new_batch"] {
            assert_eq!(draft()[key], 0);
        }
        assert!(edit_frappe_form_field(app, &mut fixture.state.borrow_mut(), "auto_create_assets", "Check", "1"));
        super::super::form::repaint_frappe_form(app, &mut fixture.state.borrow_mut());
        let series = app.get_frappe_form_fields().iter()
            .find(|field| field.key == "asset_naming_series").unwrap();
        assert!(series.required);
        assert_eq!(series.select_options.iter().map(|option| option.to_string()).collect::<Vec<_>>(),
            ["ACC-ASS-.YYYY.-", "ASSET-"]);
        asset("0");
        assert_eq!(draft()["is_stock_item"], 1);
        for key in ["has_serial_no", "has_batch_no", "create_new_batch"] {
            assert!(edit_frappe_form_field(app, &mut fixture.state.borrow_mut(), key, "Check", "1"));
        }
        assert!(edit_frappe_form_field(app, &mut fixture.state.borrow_mut(), "is_stock_item", "Check", "0"));
        for key in ["has_serial_no", "has_batch_no", "create_new_batch"] {
            assert_eq!(draft()[key], 0);
        }
        assert_eq!(server.requests.lock().unwrap().iter().filter(|request| request.route == SERIES).count(), 2);

        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_current_document_payload.as_mut().unwrap()["is_fixed_asset"] = json!(1);
            state.frappe_current_document_payload.as_mut().unwrap()["auto_create_assets"] = json!(0);
        }
        app.invoke_frappe_action_selected("Duplicate".into());
        events.until("asset series in the duplicated draft", || {
            server.requests.lock().unwrap().iter().filter(|request| request.route == SERIES).count() == 3
                && fixture.state.borrow().desk_loads.form_enriched
        });
        assert!(edit_frappe_form_field(app, &mut fixture.state.borrow_mut(), "auto_create_assets", "Check", "1"));
        super::super::form::repaint_frappe_form(app, &mut fixture.state.borrow_mut());
        let series = app.get_frappe_form_fields().iter().find(|field| field.key == "asset_naming_series").unwrap();
        assert!(series.required);
        assert_eq!(series.select_options.iter().map(|option| option.to_string()).collect::<Vec<_>>(),
            ["ACC-ASS-.YYYY.-", "ASSET-"]);
    });
}

#[test]
fn item_child_links_fetch_only_committed_values_and_keep_the_latest_commit() {
    run_ui(|events| {
        const CUSTOMER: &str = "GET /api/method/frappe.desk.form.load.getdoc";
        const ATTRIBUTE: &str = "POST /api/method/frappe.client.validate_link_and_fetch";
        let server = DeskServer::new(|request| {
            if request.route.starts_with(CUSTOMER) {
                let query = request.route.split_once('?').unwrap().1;
                let url = reqwest::Url::parse(&format!("http://fixture/?{query}")).unwrap();
                let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(args["doctype"], "Customer");
                let name = args["name"].as_ref();
                assert!(matches!(name, "Buyer" | "Buyer 2"));
                return DeskReply::json(json!({"docs": [{"name": name, "customer_group": format!("Group for {name}")}]}));
            }
            if request.route == ATTRIBUTE {
                let url = reqwest::Url::parse(&format!("http://fixture/?{}", request.body)).unwrap();
                let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(args["doctype"], "Item Attribute");
                assert_eq!(args["docname"], "Size");
                assert_eq!(args["reference_doctype"], "Item Variant Attribute");
                assert_eq!(serde_json::from_str::<Value>(&args["fields_to_fetch"]).unwrap(),
                    json!(["numeric_values", "from_range", "to_range", "increment", "disabled"]));
                return DeskReply::json(json!({"message": {"name":"Size", "numeric_values":1, "from_range":1, "to_range":4, "increment":1}}));
            }
            DeskReply::json(json!({}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Item".into() });
        let doc = json!({
            "doctype":"Item", "__islocal":1,
            "customer_items":[{"doctype":"Item Customer Detail","name":"customer-row","customer_name":""}],
            "attributes":[{"doctype":"Item Variant Attribute","name":"attribute-row","attribute":""}],
        });
        let app = &fixture.app;
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Item".into();
            state.frappe_current_document_payload = Some(doc.clone());
        }
        for (table, field, target, values) in [
            ("customer_items", "customer_name", "Customer", &["Buyer", "Buyer 2"][..]),
            ("attributes", "attribute", "Item Attribute", &["Size"][..]),
        ] {
            let metadata = json!({"fields":[{"fieldname":field,"fieldtype":"Link","options":target}]});
            let child_doctype = doc[table][0]["doctype"].as_str().unwrap();
            assert!(fixture.desk.borrow_mut().write.open_child_row_modal(
                &doc, table, table, child_doctype, 0, Some(&metadata), false, None,
            ));
            app.invoke_child_modal_field_edited(field.into(), "partial".into());
            assert!(!app.get_frappe_form_busy());
            for value in values {
                app.invoke_child_modal_field_edited(field.into(), (*value).into());
                app.invoke_child_modal_field_committed(field.into(), (*value).into());
            }
            events.until("committed Item link defaults", || !app.get_frappe_form_busy());
        }
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["customer_items"][0]["customer_name"], "Buyer 2");
        assert_eq!(doc["customer_items"][0]["customer_group"], "Group for Buyer 2");
        assert_eq!(doc["attributes"][0]["numeric_values"], 1);
        assert_eq!(doc["attributes"][0]["to_range"], 4);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.iter().filter(|request| request.route.starts_with(CUSTOMER)).count(), 2);
        assert_eq!(requests.iter().filter(|request| request.route == ATTRIBUTE).count(), 1);
    });
}

#[test]
fn quick_entry_attach_field_stays_editable_outside_stock_selector() {
    run_ui(|events| {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};

        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(&server.url, Route::Home { workspace: "Home".into() });
        let app = &fixture.app;
        app.window().set_size(slint::LogicalSize::new(1024.0, 768.0));
        {
            let mut desk = fixture.desk.borrow_mut();
            let meta = json!({
                "name": "Asset File",
                "quick_entry": 1,
                "fields": [
                    {"fieldname": "title", "label": "Title", "fieldtype": "Data", "reqd": 1},
                    {"fieldname": "attachment", "label": "Attachment", "fieldtype": "Attach", "allow_in_quick_entry": 1}
                ]
            });
            assert!(desk.write.try_open_quick_entry("Asset File", &meta));
            sync_write_dialogs_to_ui(app, &desk);
        }
        app.show().unwrap();
        events.until_with_timers("quick entry attachment editor", || {
            ElementHandle::find_by_accessible_label(app, "Attachment").any(|element| {
                element.accessible_role() == Some(AccessibleRole::TextInput)
                    && element.computed_opacity() > 0.0
                    && element.size().width > 0.0
                    && element.size().height > 0.0
            })
        });
        assert!(visible_element(app, "Attach Attachment").is_none());
        let field_input = ElementHandle::find_by_accessible_label(app, "Attachment")
            .find(|element| element.accessible_role() == Some(AccessibleRole::TextInput))
            .expect("attachment text input");
        let input = field_input
            .visit_descendants(|element| {
                if element.type_name().is_some_and(|type_name| type_name == "TextInput") {
                    std::ops::ControlFlow::Break(element)
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            })
            .unwrap_or(field_input);
        let origin = input.absolute_position();
        let size = input.size();
        let position = slint::LogicalPosition::new(origin.x + size.width / 2.0, origin.y + size.height / 2.0);
        let button = slint::platform::PointerEventButton::Left;
        app.window().dispatch_event(WindowEvent::PointerMoved { position });
        app.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        app.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        let path = "/private/files/asset.csv";
        app.window().dispatch_event(WindowEvent::KeyPressed { text: path.into() });
        let desk = fixture.desk.borrow();
        let quick_entry = &desk.write.state.quick_entry;
        assert_eq!(quick_entry.fields.iter().find(|field| field.key == "attachment").unwrap().value, path);
        assert_eq!(quick_entry.draft_doc["attachment"], path);
    });
}
