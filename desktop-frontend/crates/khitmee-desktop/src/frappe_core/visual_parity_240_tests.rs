use super::desktop_test_support::*;
use super::*;
use i_slint_backend_testing::ElementHandle;
use serde_json::json;

fn is_visible(element: &ElementHandle) -> bool {
    element.computed_opacity() > 0.0 && element.size().width > 0.0 && element.size().height > 0.0
}

fn red_edge_pixels(element: &ElementHandle, width: u32, height: u32) -> usize {
    let pixels = render_headless_frame(width, height);
    let origin = element.absolute_position();
    let size = element.size();
    let left = origin.x.floor() as i32;
    let right = (origin.x + size.width).ceil() as i32 - 1;
    let top = origin.y.floor() as i32;
    let bottom = (origin.y + size.height).ceil() as i32 - 1;
    let mut red = 0usize;
    for inset in 0..2 {
        let ys = [top + inset, bottom - inset];
        let xs = [left + inset, right - inset];
        for y in ys {
            if y < 0 || y >= height as i32 {
                continue;
            }
            for x in left.max(0)..=right.min(width as i32 - 1) {
                let px = pixels[(y as u32 * width + x as u32) as usize];
                if i32::from(px.r) > i32::from(px.g) + 35 && i32::from(px.r) > i32::from(px.b) + 35 {
                    red += 1;
                }
            }
        }
        for x in xs {
            if x < 0 || x >= width as i32 {
                continue;
            }
            for y in top.max(0)..=bottom.min(height as i32 - 1) {
                let px = pixels[(y as u32 * width + x as u32) as usize];
                if i32::from(px.r) > i32::from(px.g) + 35 && i32::from(px.r) > i32::from(px.b) + 35 {
                    red += 1;
                }
            }
        }
    }
    red
}

#[test]
fn workspace_page_owns_its_head_without_legacy_shell_bar() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(
            &server.url,
            Route::Home { workspace: "Accounting".into() },
        );
        let app = &fixture.app;
        app.window().set_size(slint::LogicalSize::new(1600.0, 1000.0));
        app.set_shell_breadcrumb("Accounting".into());
        app.set_shell_desk_path("/app/accounting".into());
        app.show().unwrap();
        events.until_with_timers("workspace page head", || {
            ElementHandle::find_by_element_type_name(app, "PageTitle").any(|element| is_visible(&element))
        });

        let titles = ElementHandle::find_by_element_type_name(app, "PageTitle")
            .filter(is_visible)
            .collect::<Vec<_>>();
        assert_eq!(titles.len(), 1, "workspace should render exactly one page title");
        assert!(
            titles[0].absolute_position().y < 48.0,
            "workspace page title should occupy the top head row"
        );
        assert!(
            titles[0].absolute_position().x >= app.get_content_left(),
            "workspace page title starts in the content area"
        );
        let top_shell_buttons = ElementHandle::find_by_element_type_name(app, "ShellBarButton")
            .filter(|element| is_visible(element) && element.absolute_position().y < 48.0)
            .count();
        assert_eq!(
            top_shell_buttons, 0,
            "workspace pages must suppress the legacy shell bar controls"
        );
    });
}

#[test]
fn changing_list_doctype_discards_the_in_session_page_size_preference() {
    run_ui(|_events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(
            &server.url,
            Route::List { doctype: "Sales Invoice".into() },
        );
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_list_preferences_doctype = "Sales Invoice".into();
            state.frappe_page_size = 100;
            state.frappe_limit = 100;
        }
        navigate_route(
            &fixture.app,
            &mut fixture.state.borrow_mut(),
            &mut fixture.desk.borrow_mut(),
            Route::List { doctype: "Customer".into() },
        );
        assert_eq!(fixture.state.borrow().frappe_list_preferences_doctype, "");
    });
}

fn use_system_settings_form(state: &mut PilotState) {
    state.frappe_doctypes[0] = "System Settings".into();
    state.frappe_active_doctype = 0;
    state.frappe_current_document = "System Settings".into();
    state.frappe_metadata.insert(
        "System Settings".into(),
        json!({"docs": [{
            "doctype": "DocType",
            "name": "System Settings",
            "issingle": 1,
            "fields": [
                {"fieldname": "language", "label": "Language", "fieldtype": "Link", "options": "Language", "reqd": 1}
            ]
        }]}),
    );
    state.frappe_current_document_payload = Some(json!({
        "doctype": "System Settings",
        "name": "System Settings",
        "docstatus": 0,
        "language": ""
    }));
    state.frappe_boot.as_mut().unwrap()["user"]["can_write"] = json!(["System Settings"]);
    state.desk_loads.form_extras = Some(Default::default());
}

#[test]
fn single_doctype_form_chrome_and_required_outline_match_desk() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(&server.url, Route::Form {
            doctype: "System Settings".into(),
            name: "System Settings".into(),
        });
        let app = &fixture.app;
        let width = 1280u32;
        let height = 900u32;
        app.window().set_size(slint::LogicalSize::new(width as f32, height as f32));
        {
            let mut state = fixture.state.borrow_mut();
            use_system_settings_form(&mut state);
            super::super::form::render_frappe_form(app, &mut state, false);
        }
        app.show().unwrap();
        events.until_with_timers("single doctype form", || {
            ElementHandle::find_by_element_type_name(app, "FormLineInput")
                .any(|element| is_visible(&element) && element.accessible_label().as_deref() == Some("Language"))
        });

        assert!(app.get_frappe_form_single());
        assert!(visible_element(app, "Previous document").is_none());
        assert!(visible_element(app, "Next document").is_none());
        let visible_titles = ElementHandle::find_by_accessible_label(app, "System Settings")
            .filter(|element| is_visible(element) && element.absolute_position().y < 48.0)
            .count();
        assert_eq!(visible_titles, 1, "the single doctype name should appear exactly once in the form head");

        let input = ElementHandle::find_by_element_type_name(app, "FormLineInput")
            .find(|element| is_visible(&element) && element.accessible_label().as_deref() == Some("Language"))
            .expect("visible Language input");
        assert_eq!(
            red_edge_pixels(&input, width, height), 0,
            "an existing single document must not show a required-empty outline before a failed save"
        );

        app.set_frappe_form_save_failed(true);
        events.until_with_timers("required outline repaint", || {
            red_edge_pixels(&input, width, height) > 0
        });
    });
}

#[test]
fn fresh_numeric_grid_rows_show_zero_while_saved_nulls_stay_blank() {
    let metadata_payload = json!({"docs": [
        {"doctype": "DocType", "name": "ToDo", "fields": [
            {"fieldname": "items", "label": "Items", "fieldtype": "Table", "options": "ToDo Item"}
        ]},
        {"doctype": "DocType", "name": "ToDo Item", "fields": [
            {"fieldname": "qty", "label": "Qty", "fieldtype": "Float", "in_list_view": 1, "precision": "3"}
        ]}
    ]});
    let table = json!({"fieldname": "items", "label": "Items", "fieldtype": "Table", "options": "ToDo Item"});
    let document = json!({
        "doctype": "ToDo",
        "items": [
            {"item_code": "fresh-explicit", "qty": 0.0, "__islocal": 1},
            {"item_code": "fresh-missing", "__islocal": 1},
            {"item_code": "saved-null", "qty": null}
        ]
    });
    let mut tables = Vec::new();
    let mut columns = Vec::new();
    let mut cells = Vec::new();
    let mut rows = Vec::new();
    super::super::form::append_frappe_child_table(
        &table,
        0.0,
        0.0,
        870.0,
        &metadata_payload,
        &document,
        &mut tables,
        &mut columns,
        &mut cells,
        &mut rows,
        &std::collections::HashMap::new(),
        &crate::SysDefaults::default(),
        |_, _| (String::new(), String::new()),
        false,
    );

    let qty_text = |row_index| {
        cells.iter()
            .find(|cell| cell.row_index == row_index && cell.field_key == "qty")
            .map(|cell| cell.text.to_string())
            .expect("qty grid cell")
    };
    assert_eq!(qty_text(0), "0");
    assert_eq!(qty_text(1), "0");
    assert_eq!(qty_text(2), "");
}
