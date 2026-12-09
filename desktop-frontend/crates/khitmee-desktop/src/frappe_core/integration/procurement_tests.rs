use super::*;
use super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, run_ui};
use serde_json::{Value, json};

#[test]
fn procurement_sales_order_creates_purchase_order_for_checked_pending_items() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/erpnext.selling.doctype.sales_order.sales_order.make_purchase_order" => {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"source_name": "SO-1", "selected_items": [
                    {"name": "LINE-1", "item_code": "PART", "item_name": "Part", "pending_qty": 4.0, "uom": "Nos", "supplier": "Vendor", "idx": 1, "__checked": 1}
                ]}));
                DeskReply::json(json!({"message": [{"doctype": "Purchase Order", "name": "new-purchase-order-1",
                    "docstatus": 0, "__islocal": 1, "supplier": "Vendor"}]}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = source_form(&server, "Sales Order", "SO-1", json!({"docstatus": 1, "status": "To Deliver and Bill", "items": [
            {"name": "LINE-1", "item_code": "PART", "item_name": "Part", "stock_qty": 10, "ordered_qty": 2, "conversion_factor": 2, "uom": "Nos"},
            {"name": "LINE-2", "item_code": "OTHER", "item_name": "Other", "stock_qty": 4, "ordered_qty": 1, "conversion_factor": 1},
            {"name": "DONE", "item_code": "DONE", "stock_qty": 2, "ordered_qty": 2, "conversion_factor": 1},
        ]}));
        let app = &fixture.app;
        app.invoke_frappe_action_selected("Purchase Order".into());
        assert!(app.get_procurement_dialog_open());
        assert_eq!(app.get_procurement_dialog_fields().row_count(), 5);
        app.invoke_procurement_event("edit".into(), "check:1".into(), "0".into());
        app.invoke_procurement_event("edit".into(), "bulk".into(), "Vendor".into());
        app.invoke_procurement_event("submit".into(), "".into(), "".into());
        events.until("mapped Purchase Order", || fixture.state.borrow().frappe_current_document_payload.as_ref()
            .is_some_and(|doc| doc["doctype"] == "Purchase Order" && doc["supplier"] == "Vendor"));
    });
}

#[test]
fn procurement_material_request_maps_with_single_default_supplier() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/erpnext.stock.doctype.material_request.material_request.get_item_default_suppliers" => {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"source_name": "MR-1", "filtered_children": []}));
                DeskReply::json(json!({"message": [{"material_request_item": "LINE-1", "supplier": "Vendor"}]}))
            }
            "POST /api/method/frappe.model.mapper.make_mapped_doc" => {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"source_name": "MR-1",
                    "method": "erpnext.stock.doctype.material_request.material_request.make_purchase_order",
                    "args": r#"{"supplier":"Vendor"}"#, "selected_children": "{}"}));
                DeskReply::json(json!({"message": {"doctype": "Purchase Order", "name": "new-purchase-order-1",
                    "docstatus": 0, "__islocal": 1, "supplier": "Vendor"}}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = source_form(&server, "Material Request", "MR-1", json!({"docstatus": 1,
            "material_request_type": "Purchase", "status": "Pending"}));
        fixture.app.invoke_frappe_action_selected("Purchase Order".into());
        events.until("mapped Purchase Order", || fixture.state.borrow().frappe_current_document_payload.as_ref()
            .is_some_and(|doc| doc["doctype"] == "Purchase Order" && doc["supplier"] == "Vendor"));
        assert!(!fixture.app.get_procurement_dialog_open());
    });
}

fn source_form(server: &DeskServer, source: &str, name: &str, mut doc: Value) -> DeskFixture {
    let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: source.into(), name: name.into() });
    {
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes = vec![source.into(), "Purchase Order".into()];
        state.frappe_current_document = name.into();
        for doctype in [source, "Purchase Order"] {
            state.frappe_metadata.insert(doctype.into(), json!({"docs": [{"doctype": "DocType", "name": doctype, "fields": []}]}));
        }
        state.frappe_boot = Some(json!({"user": {"can_create": ["Purchase Order"]}}));
        doc["doctype"] = json!(source);
        doc["name"] = json!(name);
        state.frappe_current_document_payload = Some(doc);
        state.desk_loads.form_extras = Some(Default::default());
        crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
    }
    fixture
}
