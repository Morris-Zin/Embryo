use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};

#[test]
fn item_prices_panel_reads_prices_and_seeds_a_new_price() {
    const PRICES: &str = "POST /api/method/erpnext.stock.doctype.item.item.get_item_prices";
    run_ui(|events| {
        let item = json!({"doctype": "Item", "name": "SKU-1", "docstatus": 0, "is_sales_item": 1, "stock_uom": "Box"});
        let server_item = item.clone();
        let server = DeskServer::new(move |request| {
            if request.route == PRICES {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"item_code": "SKU-1"}));
                return DeskReply::json(json!({"message": {"has_more": true, "prices": [
                    {"name": "Price-1", "price_list": "Retail", "selling": 1, "price_list_rate": 210,
                     "currency": "MMK", "customer": "Buyer", "valid_upto": "2026-12-30"}
                ]}}));
            }
            if request.route == "GET /api/resource/Item/SKU-1" {
                return DeskReply::json(json!({"data": server_item}));
            }
            DeskReply::json(json!({}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Item".into(), name: "SKU-1".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Item".into();
            state.frappe_current_document = "SKU-1".into();
            state.frappe_current_document_payload = Some(item);
            state.frappe_boot = Some(json!({"user": {"can_read": ["Item", "Item Price"], "can_create": ["Item Price"]}}));
            state.frappe_metadata.insert("Item".into(), json!({"docs": [{"doctype": "DocType",
                "name": "Item", "fields": [
                    {"fieldname": "pricing_tab", "fieldtype": "Tab Break", "label": "Prices"},
                    {"fieldname": "prices_html", "fieldtype": "HTML"}
                ]
            }]}));
            state.desk_loads.form_extras = Some(Default::default());
        }
        let app = &fixture.app;
        item_prices::load_panel(app, &mut fixture.state.borrow_mut(), &fixture.desk.borrow(), "Prices");
        events.until("Item Prices", || !app.get_frappe_form_busy());
        let panels = app.get_frappe_form_panels();
        let heading = panels.iter().find(|panel| panel.kind == "item-prices").unwrap();
        assert_eq!(heading.actions.iter().map(|action| action.label.to_string()).collect::<Vec<_>>(),
            vec!["Add Price", "View All Prices"]);
        let price = panels.iter().find(|panel| panel.title == "Retail").unwrap();
        assert!(price.description.contains("210"));
        assert!(price.description.contains("Box"));
        assert_eq!(price.actions.row_data(0).unwrap().document, "Price-1");
        assert_eq!(price.actions.row_data(1).unwrap().document, "Buyer");
        let read_count = || server.requests.lock().unwrap().iter().filter(|call| call.route == PRICES).count();
        app.invoke_frappe_action_selected("Reload".into());
        events.until("prices on the reloaded active tab", || {
            read_count() == 2 && !app.get_frappe_form_busy()
                && app.get_frappe_form_panels().iter().any(|panel| panel.title == "Retail")
        });
        app.invoke_frappe_dashboard_create("Item Price".into(), "item_code".into());
        let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        assert_eq!(doc["doctype"], "Item Price");
        assert_eq!(doc["item_code"], "SKU-1");
        assert_eq!(doc["uom"], "Box");
        assert_eq!(read_count(), 2);
    });
}

#[test]
fn item_price_links_fetch_the_script_fields() {
    const VALIDATE: &str = "POST /api/method/frappe.client.validate_link_and_fetch";
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route != VALIDATE {
                return DeskReply::json(json!({}));
            }
            let url = reqwest::Url::parse(&format!("http://fixture/?{}", request.body)).unwrap();
            let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(args["reference_doctype"], "Item Price");
            let fields = serde_json::from_str::<Value>(&args["fields_to_fetch"]).unwrap();
            let message = match args["doctype"].as_ref() {
                "Item" => {
                    assert_eq!(args["docname"], "SKU-1");
                    assert_eq!(fields, json!(["stock_uom", "item_name", "description"]));
                    json!({"name": "SKU-1", "stock_uom": "Box", "item_name": "Tea", "description": "Black tea"})
                }
                "Price List" => {
                    assert_eq!(args["docname"], "Retail");
                    assert_eq!(fields, json!(["currency", "buying", "selling"]));
                    json!({"name": "Retail", "currency": "MMK", "buying": 0, "selling": 1})
                }
                doctype => panic!("Unexpected Item Price Link {doctype}"),
            };
            DeskReply::json(json!({"message": message}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Item Price".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Item Price".into();
            state.frappe_current_document.clear();
            state.frappe_current_document_payload = Some(json!({"doctype": "Item Price", "name": "new-item-price-1", "__islocal": 1}));
            state.frappe_metadata.insert("Item Price".into(), json!({"docs": [
                {"doctype": "DocType", "name": "Item Price", "fields": [
                    {"fieldname": "uom", "fieldtype": "Link", "fetch_from": "item_code.stock_uom"},
                    {"fieldname": "currency", "fieldtype": "Link", "fetch_from": "price_list.currency"}
                ]}
            ]}));
        }
        let app = &fixture.app;
        for (field, target, value) in [("item_code", "Item", "SKU-1"), ("price_list", "Price List", "Retail")] {
            desk_writes::choose_form_link(app, &fixture.state.borrow(), &fixture.desk.borrow(),
                field.into(), target.into(), value.into());
            events.until("Item Price link fetch", || !app.get_frappe_form_busy());
        }
        let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        assert_eq!(doc["item_name"], "Tea");
        assert_eq!(doc["item_description"], "Black tea");
        assert_eq!(doc["uom"], "Box");
        assert_eq!(doc["currency"], "MMK");
        assert_eq!(doc["buying"], 0);
        assert_eq!(doc["selling"], 1);
    });
}
