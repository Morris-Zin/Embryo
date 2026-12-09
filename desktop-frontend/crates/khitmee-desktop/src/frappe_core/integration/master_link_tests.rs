use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};

#[test]
fn item_reorder_and_customer_detail_apply_the_web_triggers() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if let Some(path) = request.route.strip_prefix("GET /api/method/frappe.desk.form.load.getdoc?") {
                let url = reqwest::Url::parse(&format!("http://fixture/?{path}")).unwrap();
                let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(args["doctype"], "Customer");
                assert_eq!(args["name"], "Buyer");
                return DeskReply::json(json!({"docs": [{"doctype": "Customer", "name": "Buyer", "customer_group": "Retail"}]}));
            }
            DeskReply::json(json!({}))
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Item".into(), name: "SKU".into() });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "Item".into();
            state.frappe_current_document = "SKU".into();
            state.frappe_current_document_payload = Some(json!({
                "doctype": "Item", "name": "SKU", "default_material_request_type": "Material Transfer",
                "restrict_to_companies": 1, "allowed_companies": [{"company": "A"}]
            }));
            state.frappe_metadata.insert("Item".into(), json!({"docs": [
                {"doctype": "DocType", "name": "Item", "fields": [
                    {"fieldname": "reorder_levels", "fieldtype": "Table", "options": "Item Reorder"},
                    {"fieldname": "customer_items", "fieldtype": "Table", "options": "Item Customer Detail"},
                ]},
                {"doctype": "DocType", "name": "Item Reorder", "fields": [
                    {"fieldname": "material_request_type", "fieldtype": "Select", "default": "Purchase"}
                ]},
                {"doctype": "DocType", "name": "Item Customer Detail", "fields": [
                    {"fieldname": "customer_name", "fieldtype": "Link", "options": "Customer"},
                    {"fieldname": "customer_group", "fieldtype": "Link", "options": "Customer Group", "default": "Default Group"},
                ]},
            ]}));
        }
        let app = &fixture.app;
        let doc = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        app.set_frappe_show_primary_action(true);
        app.invoke_frappe_grid_add("reorder_levels".into());
        assert_eq!(doc()["reorder_levels"][0]["material_request_type"], "Transfer");
        app.invoke_frappe_grid_add("customer_items".into());
        assert_eq!(doc()["customer_items"][0]["customer_group"], "");
        app.invoke_frappe_grid_edit("customer_items".into(), 0, "customer_name".into(), "Buyer".into());
        events.until("Customer detail group", || !app.get_frappe_form_busy());
        assert_eq!(doc()["customer_items"][0]["customer_group"], "Retail");
        app.set_frappe_show_primary_action(true);
        app.invoke_frappe_grid_open("customer_items".into(), 0);
        app.invoke_child_modal_field_edited("customer_group".into(), "Whole".into());
        app.invoke_child_modal_field_edited("customer_group".into(), "Wholesale".into());
        assert_eq!(doc()["customer_items"][0]["customer_group"], "Retail");
        assert!(!app.get_frappe_form_busy());
        app.invoke_child_modal_field_committed("customer_group".into(), "Wholesale".into());
        events.until("Customer detail group restored", || !app.get_frappe_form_busy());
        assert_eq!(doc()["customer_items"][0]["customer_group"], "Retail");
        assert!(desk_writes::edit_transaction_header(app, &fixture.state.borrow(), &fixture.desk.borrow(),
            "restrict_to_companies", "Check", "0"));
        events.until("cleared allowed companies", || !app.get_frappe_form_busy());
        assert_eq!(doc()["allowed_companies"], json!([]));
        assert_eq!(server.requests.lock().unwrap().iter().filter(|req| req.route.starts_with("GET /api/method/frappe.desk.form.load.getdoc?")).count(), 2);
    });
}

#[test]
fn master_links_use_item_default_company_and_party_filters() {
    use super::link_queries::FormLink;
    let boot = json!({"sysdefaults": {"link_field_results_limit": 15}});
    for (doctype, table, field, target, method, filters) in [
        ("Item", "item_defaults", "expense_account", "Account", Some("erpnext.controllers.queries.get_expense_account"), json!({"company": "Row Co"})),
        ("Item", "item_defaults", "default_provisional_account", "Account", None, json!({"company": "Row Co", "root_type": ["in", ["Liability", "Asset"]], "is_group": 0})),
        ("Item", "reorder_levels", "warehouse_group", "Warehouse", Some("erpnext.stock.doctype.warehouse.warehouse.get_warehouses_for_reorder"), json!({"warehouse": "Store"})),
        ("Item", "taxes", "tax_type", "Account", None, json!([["Account", "account_type", "in", "Tax, Chargeable, Income Account, Expense Account"], ["Account", "docstatus", "!=", 2]])),
        ("Customer", "", "customer_group", "Customer Group", None, json!({"is_group": 0})),
        ("Customer", "", "default_price_list", "Price List", None, json!({"selling": 1})),
        ("Supplier", "", "default_price_list", "Price List", None, json!({"buying": 1})),
        ("Supplier", "portal_users", "user", "User", None, json!({"ignore_user_type": true})),
        ("Supplier", "allowed_companies", "company", "Company", Some("erpnext.stock.doctype.company_restriction.company_restriction.company_query"), Value::Null),
    ] {
        let row = json!({"company": "Row Co", "warehouse": "Store"});
        let doc = json!({"doctype": doctype, "company": "Parent Co"});
        let reference = if table.is_empty() { doctype } else { "Child" };
        let request = FormLink { doc: &doc, row: &row, boot: &boot, doctype, table, reference, field, target,
            fields: &[], parent_fields: &[], ignore_user_permissions: None }.request("probe").unwrap();
        assert_eq!(request["query"].as_str(), method, "{doctype}.{table}.{field}");
        assert_eq!(request["filters"], filters, "{doctype}.{table}.{field}");
        assert_eq!(request["reference_doctype"], reference);
        assert_eq!(request["link_fieldname"], field);
        assert_eq!(request["page_length"], 15);
    }
}
