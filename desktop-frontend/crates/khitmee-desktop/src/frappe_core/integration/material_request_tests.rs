use super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
use super::desk_writes;
use crate::frappe_core::{form::refresh_frappe_form, Route};
use serde_json::{json, Value};
use slint::Model;

const DETAILS: &str = "POST /api/method/erpnext.stock.get_item_details.get_item_details";

fn metadata() -> Value {
    json!({"docs": [
        {"doctype": "DocType", "name": "Material Request", "fields": [
            {"fieldname": "transaction_date", "fieldtype": "Date"},
            {"fieldname": "schedule_date", "fieldtype": "Date"},
            {"fieldname": "material_request_type", "fieldtype": "Select"},
            {"fieldname": "customer", "fieldtype": "Link", "options": "Customer", "label": "Customer"},
            {"fieldname": "buying_price_list", "fieldtype": "Link", "options": "Price List"},
            {"fieldname": "company", "fieldtype": "Link", "options": "Company"},
            {"fieldname": "letter_head", "fieldtype": "Link", "options": "Letter Head"},
            {"fieldname": "set_warehouse", "fieldtype": "Link", "options": "Warehouse", "label": "Set Target Warehouse"},
            {"fieldname": "set_from_warehouse", "fieldtype": "Link", "options": "Warehouse"},
            {"fieldname": "items", "fieldtype": "Table", "options": "Material Request Item"}
        ]},
        {"doctype": "DocType", "name": "Material Request Item", "fields": [
            {"fieldname": "item_code", "fieldtype": "Link", "options": "Item"},
            {"fieldname": "qty", "fieldtype": "Float"},
            {"fieldname": "rate", "fieldtype": "Currency"},
            {"fieldname": "warehouse", "fieldtype": "Link", "options": "Warehouse", "label": "Target Warehouse", "in_list_view": 1},
            {"fieldname": "from_warehouse", "fieldtype": "Link", "options": "Warehouse"},
            {"fieldname": "conversion_factor", "fieldtype": "Float"},
            {"fieldname": "schedule_date", "fieldtype": "Date"}
        ]}
    ]})
}

fn install(fixture: &DeskFixture, doc: Value) {
    {
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes = vec!["Material Request".into()];
        state.frappe_active_doctype = 0;
        state.frappe_current_document = doc["name"].as_str().unwrap_or_default().to_owned();
        state.frappe_current_document_payload = Some(doc);
        state.frappe_boot = Some(json!({"user": {"name": "Administrator", "defaults": {"currency": ["MMK"], "buying_price_list": ["Standard Buying"]}}}));
        state.frappe_metadata.insert("Material Request".into(), metadata());
        state.desk_loads.form_extras = Some(Default::default());
    }
    fixture.app.set_frappe_show_primary_action(true);
}

fn fixture(server: &DeskServer, doc: Value) -> DeskFixture {
    let fixture = DeskFixture::signed_in(&server.url, Route::Form {
        doctype: "Material Request".into(),
        name: "MR-1".into(),
    });
    install(&fixture, doc);
    fixture
}

fn base_doc(rows: Value) -> Value {
    json!({
        "doctype": "Material Request",
        "name": "MR-1",
        "docstatus": 0,
        "company": "Test Co",
        "material_request_type": "Purchase",
        "buying_price_list": "Standard Buying",
        "items": rows
    })
}

#[test]
fn material_request_item_selection_posts_desk_context_and_applies_details() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            DETAILS => DeskReply::json(json!({"message": {
                "actual_qty": 5,
                "projected_qty": 7,
                "min_order_qty": 2,
                "item_name": "Fetched Item",
                "stock_uom": "Nos",
                "uom": "Nos",
                "conversion_factor": 1,
                "stock_qty": 2,
                "description": "Fetched description",
                "manufacturer": "Maker",
                "manufacturer_part_no": "MP-1",
                "warehouse": "Replenishment",
                "rate": 12,
                "amount": 24,
                "price_list_rate": 12,
                "custom_unknown": "copied"
            }})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = fixture(&server, base_doc(json!([
            {
                "doctype": "Material Request Item", "name": "row-1", "qty": 2, "rate": 7,
                "warehouse": "Stores", "from_warehouse": "Source", "stock_qty": 4,
                "conversion_factor": 2, "uom": "Box", "project": "Project A",
                "description": "Old description"
            }
        ])));
        fixture.app.invoke_frappe_grid_edit("items".into(), 0, "item_code".into(), "SKU-1".into());
        events.until("material request item details", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["items"][0]["item_name"] == "Fetched Item"));

        let requests = server.requests.lock().unwrap();
        let writes = requests.iter().filter(|request| request.route == DETAILS).collect::<Vec<_>>();
        assert_eq!(writes.len(), 1);
        assert_eq!(serde_json::from_str::<Value>(&writes[0].body).unwrap(), json!({
            "ctx": {
                "item_code": "SKU-1",
                "from_warehouse": "Source",
                "warehouse": "Stores",
                "doctype": "Material Request",
                "buying_price_list": "Standard Buying",
                "name": "MR-1",
                "qty": 2,
                "stock_qty": 4,
                "company": "Test Co",
                "conversion_rate": 1,
                "material_request_type": "Purchase",
                "plc_conversion_rate": 1,
                "rate": 0,
                "uom": "",
                "conversion_factor": 2,
                "project": "Project A",
                "currency": "MMK"
            },
            "overwrite_warehouse": true
        }));
        drop(requests);

        let state = fixture.state.borrow();
        let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
        assert_eq!(row["stock_uom"], "Nos");
        assert_eq!(row["uom"], "Nos");
        assert_eq!(row["conversion_factor"].as_f64(), Some(1.0));
        assert_eq!(row["stock_qty"].as_f64(), Some(2.0));
        assert_eq!(row["warehouse"], "Stores");
        assert_eq!(row["description"], "Fetched description");
        assert_eq!(row["manufacturer"], "Maker");
        assert_eq!(row["custom_unknown"], "copied");
        assert_eq!(row["price_list_rate"].as_f64(), Some(12.0));
        assert_eq!(row["rate"].as_f64(), Some(12.0));
        assert_eq!(row["amount"].as_f64(), Some(24.0));
    });
}

#[test]
fn material_request_item_replacement_recalculates_amount_when_price_list_rate_is_unchanged() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            DETAILS => DeskReply::json(json!({"message": {
                "item_name": "Replacement", "rate": 5, "price_list_rate": 5
            }})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = fixture(&server, base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "item_code": "SKU-1", "qty": 2,
                "rate": 7, "amount": 14, "price_list_rate": 5, "uom": "Nos"}
        ])));
        fixture.app.invoke_frappe_grid_edit("items".into(), 0, "item_code".into(), "SKU-2".into());
        events.until("replacement item details", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["items"][0]["item_name"] == "Replacement"));

        let state = fixture.state.borrow();
        let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
        assert_eq!(row["rate"].as_f64(), Some(5.0));
        assert_eq!(row["amount"].as_f64(), Some(10.0));
    });
}

#[test]
fn material_request_qty_posts_details_without_overwrite_and_warns_below_minimum() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            DETAILS => DeskReply::json(json!({"message": {"min_order_qty": 5, "price_list_rate": 10}})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = fixture(&server, base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "item_code": "SKU-1", "qty": 1,
                "rate": 10, "amount": 10, "uom": "Nos", "min_order_qty": 5}
        ])));
        fixture.app.invoke_frappe_grid_edit("items".into(), 0, "qty".into(), "3".into());
        events.until("minimum order warning", || fixture.app.get_frappe_message_open());

        assert_eq!(fixture.app.get_frappe_message_title(), "Message");
        assert_eq!(fixture.app.get_frappe_message_text(),
            "Warning: Material Requested Qty is less than Minimum Order Qty");
        let requests = server.requests.lock().unwrap();
        let writes = requests.iter().filter(|request| request.route == DETAILS).collect::<Vec<_>>();
        assert_eq!(writes.len(), 1);
        let body = serde_json::from_str::<Value>(&writes[0].body).unwrap();
        assert_eq!(body["overwrite_warehouse"], false);
        assert_eq!(body["ctx"]["qty"].as_f64(), Some(3.0));
        assert_eq!(body["ctx"]["rate"].as_f64(), Some(10.0));
        assert_eq!(body["ctx"]["uom"], "Nos");
        drop(requests);

        let state = fixture.state.borrow();
        let row = &state.frappe_current_document_payload.as_ref().unwrap()["items"][0];
        assert_eq!(row["qty"].as_f64(), Some(3.0));
        assert_eq!(row["rate"].as_f64(), Some(10.0));
        assert_eq!(row["amount"].as_f64(), Some(30.0));
    });
}

#[test]
fn material_request_rate_calculates_amount_without_generic_item_rpc() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = fixture(&server, base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "item_code": "SKU-1", "qty": 2, "rate": 4}
        ])));
        fixture.app.invoke_frappe_grid_edit("items".into(), 0, "rate".into(), "5".into());
        events.until("material request amount", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["items"][0]["amount"].as_f64() == Some(10.0)));
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != DETAILS));
    });
}

#[test]
fn material_request_row_schedule_date_copies_to_all_rows_when_header_is_empty() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = fixture(&server, base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "item_code": "SKU-1"},
            {"doctype": "Material Request Item", "name": "row-2", "item_code": "SKU-2"}
        ])));
        fixture.app.invoke_frappe_grid_edit("items".into(), 0, "schedule_date".into(), "2027-01-10".into());
        events.until("material request row schedule propagation", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["items"][1]["schedule_date"] == "2027-01-10"));
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != DETAILS));
    });
}

#[test]
fn material_request_header_schedule_date_copies_to_all_rows() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = fixture(&server, base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "schedule_date": "2026-12-01"},
            {"doctype": "Material Request Item", "name": "row-2"}
        ])));
        assert!(desk_writes::edit_transaction_header(
            &fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(), "schedule_date", "Date", "2027-02-01"
        ));
        events.until("material request header schedule propagation", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["items"][0]["schedule_date"] == "2027-02-01"
                && doc["items"][1]["schedule_date"] == "2027-02-01"));
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != DETAILS));
    });
}

#[test]
fn material_request_source_warehouse_propagates_to_rows_for_transfers() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let mut doc = base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "item_code": "SKU-1", "from_warehouse": "Old"},
            {"doctype": "Material Request Item", "name": "row-2", "item_code": "SKU-2"}
        ]));
        doc["material_request_type"] = json!("Material Transfer");
        let fixture = fixture(&server, doc);

        assert!(desk_writes::edit_transaction_header(
            &fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(), "set_from_warehouse", "Link", "Source"
        ));
        events.until("material request source warehouse propagation", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["items"][0]["from_warehouse"] == "Source"
                && doc["items"][1]["from_warehouse"] == "Source"));
        let requests = server.requests.lock().unwrap();
        let writes = requests.iter().filter(|request| request.route == DETAILS).collect::<Vec<_>>();
        assert_eq!(writes.len(), 2);
        assert!(writes.iter().all(|request| serde_json::from_str::<Value>(&request.body)
            .is_ok_and(|body| body["overwrite_warehouse"] == false)));
    });
}

#[test]
fn material_request_type_change_clears_only_the_source_warehouse_header() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let mut doc = base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "from_warehouse": "Source"}
        ]));
        doc["material_request_type"] = json!("Material Transfer");
        doc["set_from_warehouse"] = json!("Source");
        let fixture = fixture(&server, doc);

        assert!(desk_writes::edit_transaction_header(
            &fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(), "material_request_type", "Select", "Purchase"
        ));
        events.until("material request type clears source warehouse", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["set_from_warehouse"] == ""));
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["items"][0]["from_warehouse"], "Source");
    });
}

#[test]
fn material_request_added_row_inherits_only_the_header_schedule_date() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let mut doc = base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "schedule_date": "2026-12-01"}
        ]));
        doc["schedule_date"] = json!("2027-03-01");
        let fixture = fixture(&server, doc);
        fixture.app.invoke_frappe_grid_add("items".into());
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["items"].as_array().unwrap().len(), 2);
        assert_eq!(doc["items"][1]["schedule_date"], "2027-03-01");
        assert_eq!(doc["items"][0]["schedule_date"], "2026-12-01");
    });
}

#[test]
fn material_request_added_row_copies_first_row_schedule_date_when_header_is_empty() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let mut doc = base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "schedule_date": "2026-12-01"}
        ]));
        doc["schedule_date"] = json!("");
        let fixture = fixture(&server, doc);
        fixture.app.invoke_frappe_grid_add("items".into());
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["items"][1]["schedule_date"], "2026-12-01");
    });
}

#[test]
fn material_request_type_controls_customer_required_and_warehouse_labels() {
    run_ui(|_| {
        for (request_type, set_label, row_label, customer_required) in [
            ("Purchase", "Set Warehouse", "Warehouse", false),
            ("Material Transfer", "Set Target Warehouse", "Target Warehouse", false),
            ("Material Issue", "Set From Warehouse", "From Warehouse", false),
            ("Customer Provided", "Set Warehouse", "Warehouse", true),
        ] {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
            let mut doc = base_doc(json!([
                {"doctype": "Material Request Item", "name": "row-1", "item_code": "SKU-1"}
            ]));
            doc["material_request_type"] = json!(request_type);
            let fixture = fixture(&server, doc);
            crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut fixture.state.borrow_mut());

            let fields = fixture.app.get_frappe_form_fields();
            let set_warehouse = fields.iter().find(|field| field.key == "set_warehouse").unwrap();
            assert_eq!(set_warehouse.label, set_label, "{request_type}");
            let customer = fields.iter().find(|field| field.key == "customer").unwrap();
            assert_eq!(customer.required, customer_required, "{request_type}");
            let columns = fixture.app.get_frappe_child_columns();
            assert!(columns.iter().any(|column| column.label == row_label), "{request_type}: {columns:?}");

            fixture.app.invoke_frappe_grid_open("items".into(), 0);
            let modal = fixture.app.get_child_modal_fields();
            assert_eq!(modal.iter().find(|field| field.key == "warehouse").unwrap().label, row_label, "{request_type}");
            fixture.app.invoke_child_modal_closed();
        }
    });
}

#[test]
fn material_request_type_edit_refreshes_warehouse_labels() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = fixture(&server, base_doc(json!([
            {"doctype": "Material Request Item", "name": "row-1", "item_code": "SKU-1"}
        ])));
        crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut fixture.state.borrow_mut());
        assert!(desk_writes::edit_transaction_header(
            &fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(), "material_request_type", "Select", "Material Issue"
        ));
        events.until("material request labels", || fixture.app.get_frappe_form_fields().iter()
            .any(|field| field.key == "set_warehouse" && field.label == "Set From Warehouse"));
        assert!(fixture.app.get_frappe_child_columns().iter().any(|column| column.label == "From Warehouse"));
    });
}

#[test]
fn material_request_load_applies_permitted_default_buying_price_list() {
    run_ui(|events| {
        let mut saved = base_doc(json!([]));
        saved.as_object_mut().unwrap().remove("buying_price_list");
        let server_doc = saved.clone();
        let server = DeskServer::new(move |request| {
            if request.route.starts_with("GET /api/method/frappe.client.has_permission?") {
                DeskReply::json(json!({"message": {"has_permission": true}}))
            } else if request.route.starts_with("GET /api/resource/Material%20Request/") {
                DeskReply::json(json!({"data": server_doc}))
            } else {
                DeskReply::json(json!({"message": {}}))
            }
        });
        let fixture = fixture(&server, saved);
        refresh_frappe_form(&fixture.app, &mut fixture.state.borrow_mut(), "MR-1");
        events.until("default buying price list", || {
            let state = fixture.state.borrow();
            state.frappe_form_dirty && state.frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["buying_price_list"] == "Standard Buying")
        });
        assert!(server.requests.lock().unwrap().iter().any(|request| request.route ==
            "GET /api/method/frappe.client.has_permission?doctype=Price+List&docname=Standard+Buying&perm_type=read"));
    });
}

#[test]
fn material_request_company_change_fetches_the_default_letter_head() {
    run_ui(|events| {
        const LETTER: &str = "GET /api/method/frappe.client.get_value?doctype=Company&fieldname=default_letter_head&filters=Other";
        let server = DeskServer::new(|request| DeskReply::json(json!({"message": match request.route.as_str() {
            LETTER => json!({"default_letter_head": "Other Letterhead"}),
            _ if request.route.contains("validate_link_and_fetch") => json!({"name": "Other"}),
            _ => json!({}),
        }})));
        let fixture = fixture(&server, base_doc(json!([])));
        desk_writes::choose_form_link(&fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(),
            "company".into(), "Company".into(), "Other".into());
        events.until("material request letter head", || fixture.state.borrow().frappe_current_document_payload
            .as_ref().is_some_and(|doc| doc["letter_head"] == "Other Letterhead"));
        assert_eq!(server.requests.lock().unwrap().iter().filter(|request| request.route == LETTER).count(), 1);
    });
}
