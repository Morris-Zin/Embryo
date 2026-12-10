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

#[test]
fn procurement_material_request_splits_selected_items_by_supplier_and_quantity() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/erpnext.stock.doctype.material_request.material_request.get_item_default_suppliers" => {
                DeskReply::json(json!({"message": [{"material_request_item": "LINE-1", "item_code": "PART", "pending_qty": 4, "supplier": "A"},
                    {"material_request_item": "LINE-2", "item_code": "OTHER", "pending_qty": 1, "supplier": "B"}]}))
            }
            "POST /api/method/erpnext.stock.doctype.material_request.material_request.make_purchase_orders_by_supplier" => {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"source_name": "MR-1", "item_suppliers": [
                    {"material_request_item": "LINE-1", "item_code": "PART", "pending_qty": 4, "supplier": "A", "qty": 2.0, "idx": 1, "__checked": 1},
                    {"material_request_item": "LINE-2", "item_code": "OTHER", "pending_qty": 1, "supplier": "B", "qty": 1.0, "idx": 2, "__checked": 1}
                ]}));
                DeskReply::json(json!({"message": ["PO-1", "PO-2"]}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = source_form(&server, "Material Request", "MR-1", json!({"docstatus": 1, "material_request_type": "Subcontracting"}));
        let app = &fixture.app;
        app.invoke_frappe_action_selected("Subcontracted Purchase Order".into());
        events.until("supplier split", || app.get_procurement_dialog_open());
        app.invoke_procurement_event("edit".into(), "qty:0".into(), "2".into());
        app.invoke_procurement_event("submit".into(), "".into(), "".into());
        events.until("created orders", || !app.get_procurement_dialog_open());
        assert_eq!(fixture.state.borrow().frappe_current_document, "MR-1");
        assert_eq!(app.get_created_order_names().iter().collect::<Vec<_>>(), vec!["PO-1", "PO-2"]);
        app.invoke_created_order_picked("PO-2".into());
        assert_eq!(fixture.desk.borrow().router.current(), &Route::Form { doctype: "Purchase Order".into(), name: "PO-2".into() });
    });
}

#[test]
fn procurement_split_invalidates_cached_reads_after_leaving_the_form() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/erpnext.stock.doctype.material_request.material_request.get_item_default_suppliers" => {
                DeskReply::json(json!({"message": [{"material_request_item": "LINE-1",
                    "item_code": "PART", "pending_qty": 3, "supplier": "Vendor"},
                    {"material_request_item": "LINE-2", "item_code": "OTHER", "pending_qty": 1, "supplier": "Other Vendor"}
                ]}))
            }
            "POST /api/method/erpnext.stock.doctype.material_request.material_request.make_purchase_orders_by_supplier" => {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                    "source_name": "MR-1", "item_suppliers": [{"material_request_item": "LINE-1",
                        "item_code": "PART", "pending_qty": 3, "supplier": "Vendor", "qty": 3.0,
                        "idx": 1, "__checked": 1}]
                }));
                DeskReply::json(json!({"message": ["PO-1"]}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = source_form(&server, "Material Request", "MR-1", json!({"docstatus": 1,
            "material_request_type": "Subcontracting"}));
        let app = &fixture.app;
        app.invoke_frappe_action_selected("Subcontracted Purchase Order".into());
        events.until("supplier split", || app.get_procurement_dialog_open());
        app.invoke_procurement_event("edit".into(), "check:1".into(), "0".into());
        let before = fixture.state.borrow().desk_loads.write_revision;
        app.invoke_procurement_event("submit".into(), "".into(), "".into());
        assert!(app.get_procurement_dialog_busy());
        let destination = Route::Home { workspace: "Desk Fixture".into() };
        navigate_route(app, &mut fixture.state.borrow_mut(), &mut fixture.desk.borrow_mut(), destination.clone());
        events.until("write cache invalidation", || fixture.state.borrow().desk_loads.write_revision != before);
        assert_eq!(fixture.desk.borrow().router.current(), &destination);
        assert!(!app.get_procurement_dialog_open());
    });
}

#[test]
fn procurement_internal_order_uses_received_quantities_and_the_counterpart_mapper() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/erpnext.accounts.doctype.sales_invoice.sales_invoice.get_received_items" => {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"reference_name": "SO-1",
                    "doctype": "Purchase Order", "reference_fieldname": "sales_order_item"}));
                DeskReply::json(json!({"message": {"LINE-1": 1}}))
            }
            "POST /api/method/frappe.model.mapper.make_mapped_doc" => {
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"source_name": "SO-1",
                    "method": "erpnext.selling.doctype.sales_order.sales_order.make_inter_company_purchase_order",
                    "args": "", "selected_children": "{}"}));
                DeskReply::json(json!({"message": {"doctype": "Purchase Order", "name": "new-purchase-order-1",
                    "docstatus": 0, "__islocal": 1, "company": "Counterpart"}}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = source_form(&server, "Sales Order", "SO-1", json!({"docstatus": 1, "is_internal_customer": 1,
            "company": "Source", "represents_company": "Counterpart", "items": [{"name": "LINE-1", "stock_qty": 2, "conversion_factor": 1}]}));
        let app = &fixture.app;
        assert_eq!(app.get_frappe_form_create_actions().row_count(), 0);
        {
            let mut state = fixture.state.borrow_mut();
            let received = procurement::received_items(state.erp_client.as_ref().unwrap(),
                state.frappe_current_document_payload.as_ref().unwrap(), state.frappe_boot.as_ref());
            state.desk_loads.form_extras.as_mut().unwrap().received_sales_order_items = received;
            crate::frappe_core::form::repaint_frappe_form(app, &mut state);
        }
        assert!(app.get_frappe_form_create_actions().iter().any(|label| label == "Inter Company Purchase Order"));
        app.invoke_frappe_action_selected("Inter Company Purchase Order".into());
        events.until("inter-company Purchase Order", || fixture.state.borrow().frappe_current_document_payload.as_ref()
            .is_some_and(|doc| doc["doctype"] == "Purchase Order" && doc["company"] == "Counterpart"));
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
