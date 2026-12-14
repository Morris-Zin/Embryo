use super::desktop_test_support::*;
use super::*;
use serde_json::json;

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
