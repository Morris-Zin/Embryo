use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};

#[test]
fn item_prices_panel_reads_prices_and_seeds_a_new_price() {
    const PRICES: &str = "POST /api/method/erpnext.stock.doctype.item.item.get_item_prices";
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route == PRICES {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"item_code": "SKU-1"}));
                return DeskReply::json(json!({"message": {"has_more": true, "prices": [
                    {"name": "Price-1", "price_list": "Retail", "selling": 1, "price_list_rate": 210,
                     "currency": "MMK", "customer": "Buyer", "valid_upto": "2026-12-30"}
                ]}}));
            }
            DeskReply::json(json!({}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Item".into(), name: "SKU-1".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Item".into();
            state.frappe_current_document = "SKU-1".into();
            state.frappe_current_document_payload = Some(json!({"doctype": "Item", "name": "SKU-1",
                "docstatus": 0, "is_sales_item": 1, "stock_uom": "Box"}));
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
        app.invoke_frappe_dashboard_create("Item Price".into(), "item_code".into());
        let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        assert_eq!(doc["doctype"], "Item Price");
        assert_eq!(doc["item_code"], "SKU-1");
        assert_eq!(doc["uom"], "Box");
        assert_eq!(server.requests.lock().unwrap().iter().filter(|call| call.route == PRICES).count(), 1);
    });
}
