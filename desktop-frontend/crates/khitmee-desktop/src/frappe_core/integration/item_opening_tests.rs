use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn item_opening_stock_uses_item_defaults_and_reloads() {
    const GETDOC: &str = "POST /api/method/frappe.desk.form.load.getdoc";
    const OPENING: &str = "POST /api/method/erpnext.stock.doctype.item.item.make_opening_stock_entry";
    run_ui(|events| {
        let doc = json!({"doctype": "Item", "name": "SKU", "is_stock_item": 1, "valuation_rate": 5,
            "item_defaults": [{"company": "A", "default_warehouse": "Store A"},
                              {"company": "B", "default_warehouse": "Store B"}]});
        let server_doc = doc.clone();
        let created = AtomicBool::new(false);
        let server = DeskServer::new(move |request| {
            match request.route.as_str() {
                GETDOC => {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"doctype":"Item", "name":"SKU"}));
                    let mut loaded = server_doc.clone();
                    loaded["__onload"] = json!({"stock_exists": created.load(Ordering::SeqCst), "current_valuation_method": "FIFO"});
                    DeskReply::json(json!({"docs": [loaded]}))
                }
                OPENING => {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                        "item_code": "SKU", "company": "B", "warehouse": "Store B", "qty": 3.0, "valuation_rate": 5.0
                    }));
                    created.store(true, Ordering::SeqCst);
                    DeskReply::json(json!({"message": "MAT-RECO-1"}))
                }
                "GET /api/resource/Item/SKU" => DeskReply::json(json!({"data": server_doc})),
                _ => DeskReply::json(json!({})),
            }
        });
        let fixture = item_fixture(&server.url, doc);
        let app = &fixture.app;
        app.invoke_frappe_action_selected("Set Opening Stock".into());
        events.until("opening stock defaults", || !app.get_frappe_form_busy());
        assert!(app.get_item_opening_stock_open());
        app.invoke_item_opening_stock_edited("company".into(), "B".into());
        assert_eq!(app.get_item_opening_stock_fields().row_data(1).unwrap().value, "Store B");
        app.invoke_item_opening_stock_edited("qty".into(), "3".into());
        app.invoke_item_opening_stock_edited("valuation_rate".into(), "5O".into());
        app.invoke_item_opening_stock_save();
        assert!(app.get_item_opening_stock_open());
        assert_eq!(app.get_item_opening_stock_error(), "Enter a valid valuation rate.");
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != OPENING));
        app.invoke_item_opening_stock_edited("valuation_rate".into(), "5".into());
        app.invoke_item_opening_stock_save();
        events.until("opening stock reload", || !app.get_frappe_form_busy());
        assert!(!app.get_item_opening_stock_open());
        let requests = server.requests.lock().unwrap();
        let methods = requests.iter().map(|req| req.route.as_str()).collect::<Vec<_>>();
        assert!(methods.windows(3).any(|routes| routes == [GETDOC, OPENING, GETDOC]));
        assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["__onload"]["stock_exists"], true);
    });
}

#[test]
fn item_valuation_confirmation_restores_fifo_or_keeps_moving_average() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({})));
        let fixture = item_fixture(&server.url, json!({"doctype": "Item", "name": "SKU", "is_stock_item": 1,
            "valuation_method": "FIFO", "__onload": {"stock_exists": true, "current_valuation_method": "FIFO"}}));
        let app = &fixture.app;
        let edit = || desk_writes::edit_transaction_header(app, &fixture.state.borrow(), &fixture.desk.borrow(),
            "valuation_method", "Select", "Moving Average");
        let doc = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        assert!(edit());
        assert!(app.get_item_valuation_cancel_value() == "FIFO");
        app.invoke_item_valuation_decided(false);
        assert_eq!(doc()["valuation_method"], "FIFO");
        assert!(!fixture.state.borrow().frappe_form_dirty);
        assert!(edit());
        app.invoke_item_valuation_decided(true);
        assert_eq!(doc()["valuation_method"], "Moving Average");
        assert!(fixture.state.borrow().frappe_form_dirty);
        assert!(server.requests.lock().unwrap().iter().all(|request| {
            !request.route.ends_with("frappe.desk.form.load.getdoc")
                && !request.route.ends_with("frappe.desk.form.save.savedocs")
        }));
    });
}

fn item_fixture(url: &str, doc: Value) -> DeskFixture {
    let fixture = DeskFixture::signed_in(url, Route::Form { doctype: "Item".into(), name: "SKU".into() });
    let mut state = fixture.state.borrow_mut();
    state.frappe_doctypes[0] = "Item".into();
    state.frappe_current_document = "SKU".into();
    state.frappe_current_document_payload = Some(doc);
    state.frappe_boot = Some(json!({"user": {
        "can_read": ["Item"], "can_create": ["Stock Entry"], "can_write": ["Item", "Stock Entry"]
    }}));
    state.frappe_metadata.insert("Item".into(), json!({"docs": [
        {"doctype": "DocType", "name": "Item", "fields": []}
    ]}));
    state.desk_loads.form_extras = Some(Default::default());
    drop(state);
    fixture
}
