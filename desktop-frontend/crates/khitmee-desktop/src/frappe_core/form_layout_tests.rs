use super::desktop_test_support::*;
use super::*;
use serde_json::json;
use slint::Model;

fn form_with_child_grid(state: &mut PilotState) {
    state.frappe_doctypes[0] = "ToDo".into();
    state.frappe_current_document = NAME.into();
    state.desk_loads.form_extras = Some(Default::default());
    state.frappe_boot.as_mut().unwrap()["user"]["can_write"] = json!(["ToDo"]);
    state.frappe_metadata.insert("ToDo".into(), json!({"docs": [
        {"doctype": "DocType", "name": "ToDo", "fields": [
            {"fieldname": "items", "label": "Items", "fieldtype": "Table", "options": "ToDo Item"}
        ]},
        {"doctype": "DocType", "name": "ToDo Item", "fields": [
            {"fieldname": "item_code", "label": "Item Code", "fieldtype": "Data", "in_list_view": 1},
            {"fieldname": "qty", "label": "Qty", "fieldtype": "Float", "in_list_view": 1}
        ]}
    ]}));
    state.frappe_current_document_payload = Some(json!({
        "doctype": "ToDo",
        "name": NAME,
        "docstatus": 0,
        "items": [{"item_code": "SKU-1", "qty": 2}]
    }));
}

#[test]
fn child_grid_business_columns_clear_fixed_control_tracks_when_scaled() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        app.window().set_size(slint::LogicalSize::new(1280.0, 900.0));
        {
            let mut state = fixture.state.borrow_mut();
            form_with_child_grid(&mut state);
            super::super::form::render_frappe_form(app, &mut state, false);
        }
        app.show().unwrap();
        for width in [1024.0, 1280.0] {
            app.window().set_size(slint::LogicalSize::new(width, 768.0));
            events.until_with_timers("child grid layout", || {
                visible_element(app, "Select Items row 1").is_some()
                    && visible_element(app, "No.").is_some()
                    && visible_element(app, "Edit Item Code row 1").is_some()
                    && visible_element(app, "Edit Qty row 1").is_some()
                    && visible_element(app, "Edit Items row 1").is_some()
            });

            let checkbox = visible_element(app, "Select Items row 1").unwrap();
            let row_number = visible_element(app, "No.").unwrap();
            let first_column = visible_element(app, "Edit Item Code row 1").unwrap();
            let last_column = visible_element(app, "Edit Qty row 1").unwrap();
            let row_edit = visible_element(app, "Edit Items row 1").unwrap();

            let control_width = first_column.absolute_position().x - checkbox.absolute_position().x;
            assert!(
                control_width >= 68.0,
                "at {width}px first business column starts {control_width}px after checkbox; fixed selector/reorder tracks need 68px"
            );
            assert!(
                row_number.absolute_position().x >= checkbox.absolute_position().x + checkbox.size().width,
                "at {width}px row-number header overlaps selector checkbox"
            );
            assert!(
                row_number.size().width >= 20.0,
                "at {width}px row-number header text width shrank to {}px",
                row_number.size().width
            );
            assert!(
                last_column.absolute_position().x + last_column.size().width <= row_edit.absolute_position().x + 0.5,
                "at {width}px trailing business column overlaps row edit button"
            );
        }
    });
}

#[test]
fn form_dashboard_columns_and_heatmap_fit_responsive_track_at_1024() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        app.window().set_size(slint::LogicalSize::new(1024.0, 768.0));
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes[0] = "ToDo".into();
            state.frappe_current_document = NAME.into();
            let mut extras = super::super::form::FormExtras::default();
            extras.connection_activity = Some(json!({"timeline_data": {}}));
            state.desk_loads.form_extras = Some(extras);
            state.frappe_boot.as_mut().unwrap()["user"]["can_read"] =
                json!(["ToDo", "Sales Order", "Delivery Note", "Sales Invoice"]);
            state.frappe_boot.as_mut().unwrap()["user"]["can_create"] =
                json!(["Sales Order", "Delivery Note", "Sales Invoice"]);
            state.frappe_metadata.insert(
                "ToDo".into(),
                json!({"docs": [{
                    "doctype": "DocType",
                    "name": "ToDo",
                    "fields": [{"fieldname": "description", "label": "Description", "fieldtype": "Data"}],
                    "__dashboard": {
                        "heatmap": 1,
                        "fieldname": "todo",
                        "transactions": [
                            {"label": "Orders", "items": ["Sales Order"]},
                            {"label": "Fulfillment", "items": ["Delivery Note"]},
                            {"label": "Billing", "items": ["Sales Invoice"]}
                        ]
                    }
                }]}),
            );
            state.frappe_current_document_payload = Some(json!({
                "doctype": "ToDo",
                "name": NAME,
                "docstatus": 0,
                "description": "Dashboard layout check"
            }));
            super::super::form::render_frappe_form(app, &mut state, false);
        }
        app.show().unwrap();
        events.until_with_timers("form dashboard layout", || {
            visible_element(app, "Billing").is_some()
                && visible_element(app, "Sales Invoice").is_some()
                && visible_element(app, "Create Sales Invoice").is_some()
                && visible_element(app, "Activity").is_some()
        });

        let main_right = 1024.0 - 278.0 - 10.0;
        let billing_header = visible_element(app, "Billing").unwrap();
        let third_col_link = visible_element(app, "Sales Invoice").unwrap();
        let third_col_create = visible_element(app, "Create Sales Invoice").unwrap();
        assert!(
            billing_header.absolute_position().x + billing_header.size().width <= main_right + 0.5,
            "third dashboard column header overflows main content track"
        );
        assert!(
            third_col_link.absolute_position().x + third_col_link.size().width <= main_right + 0.5,
            "third dashboard column link overflows main content track"
        );
        assert!(
            third_col_create.absolute_position().x + third_col_create.size().width <= main_right + 0.5,
            "third dashboard column create action overflows main content track"
        );
        let months = app.get_frappe_heatmap_months();
        assert!(months.row_count() > 0, "expected heatmap month labels");
        let last_month = months.row_data(months.row_count() - 1).unwrap().label;
        let month_el = i_slint_backend_testing::ElementHandle::find_by_accessible_label(app, last_month.as_str())
            .filter(|el| el.size().width > 0.0 && el.size().height > 0.0)
            .max_by(|a, b| a.absolute_position().x.total_cmp(&b.absolute_position().x))
            .expect("visible last heatmap month label");
        assert!(
            month_el.absolute_position().x + month_el.size().width <= main_right + 0.5,
            "heatmap month label overflows main content track"
        );
    });
}
