use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};

#[test]
fn item_stock_levels_page_and_add_stock_entry_draft_like_desk() {
    const DATA: &str = "POST /api/method/erpnext.stock.dashboard.item_dashboard.get_data";
    const ENTRY: &str = "POST /api/method/erpnext.stock.dashboard.item_dashboard.make_stock_entry";
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            match request.route.as_str() {
                DATA => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    let start = args["start"].as_i64().unwrap();
                    assert_eq!(args, json!({"item_code": "SKU", "start": start, "sort_by": "projected_qty", "sort_order": "asc"}));
                    let rows = (start..21).map(|n| json!({"warehouse": format!("Warehouse {n}"),
                        "actual_qty": 6, "projected_qty": 9, "valuation_rate": 8})).collect::<Vec<_>>();
                    DeskReply::json(json!({"message": rows}))
                }
                ENTRY => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args, json!({"item_code": "SKU", "source_warehouse": "",
                        "target_warehouse": "Warehouse 20", "qty": 2.0, "rate": 8.0}));
                    DeskReply::json(json!({"message": {"doctype": "Stock Entry", "name": "new-stock-entry-1",
                        "__islocal": 1, "docstatus": 0, "stock_entry_type": "Material Receipt",
                        "items": [{"item_code": "SKU", "qty": 2, "t_warehouse": "Warehouse 20"}]}}))
                }
                _ => DeskReply::json(json!({})),
            }
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Item".into(), name: "SKU".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Item".into();
            state.frappe_current_document = "SKU".into();
            state.frappe_current_document_payload = Some(json!({"doctype": "Item", "name": "SKU", "is_stock_item": 1}));
            state.frappe_boot = Some(json!({"user": {"can_read": ["Item"], "can_write": ["Stock Entry"]}}));
            state.desk_loads.form_extras = Some(Default::default());
        }
        let app = &fixture.app;
        assert!(spawn_form_operation(app, &fixture.desk.borrow(), || (), |_, _, _, _| {}));
        item_stock::load_panel(app, &fixture.state.borrow(), &fixture.desk.borrow(), 0);
        events.until("stock levels requested while the form was busy", || {
            fixture.state.borrow().desk_loads.form_extras.as_ref().unwrap().item_stock_loaded
        });
        assert_eq!(fixture.state.borrow().desk_loads.form_extras.as_ref().unwrap().item_stock_rows.len(), 20);
        app.invoke_frappe_dashboard_create("Stock Entry".into(), "item_stock_more".into());
        events.until("more stock levels", || !app.get_frappe_form_busy());
        assert_eq!(fixture.state.borrow().desk_loads.form_extras.as_ref().unwrap().item_stock_rows.len(), 21);
        app.invoke_frappe_dashboard_create("Stock Entry".into(), "item_stock_move:Warehouse 20".into());
        assert!(app.get_item_stock_dialog_open());
        item_stock::select_target(app, "Warehouse 1".into());
        app.invoke_item_stock_dialog_edit("target".into(), "Unverified Warehouse".into());
        app.invoke_item_stock_dialog_edit("qty".into(), "2".into());
        app.invoke_item_stock_dialog_save();
        assert_eq!(app.get_item_stock_dialog_error(), "Select a Target Warehouse");
        assert!(!server.requests.lock().unwrap().iter().any(|req| req.route == ENTRY));
        app.set_item_stock_dialog_open(false);
        app.invoke_frappe_dashboard_create("Stock Entry".into(), "item_stock_add:Warehouse 20".into());
        assert!(app.get_item_stock_dialog_open());
        app.invoke_item_stock_dialog_search("target".into());
        assert!(!app.get_link_popup_open());
        item_stock::select_target(app, "Warehouse 1".into());
        assert_eq!(app.get_item_stock_selected_target(), "Warehouse 20");
        app.invoke_item_stock_dialog_save();
        assert!(app.get_item_stock_dialog_error().contains("greater than zero"));
        app.invoke_item_stock_dialog_edit("qty".into(), "2".into());
        app.invoke_item_stock_dialog_save();
        events.until("new Stock Entry draft", || !app.get_frappe_form_busy());
        let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        assert_eq!(doc["stock_entry_type"], "Material Receipt");
        assert_eq!(doc["items"][0]["qty"], 2);
        assert_eq!(doc["items"][0]["t_warehouse"], "Warehouse 20");
        assert_eq!(server.requests.lock().unwrap().iter().filter(|req| req.route == ENTRY).count(), 1);
    });
}
