use super::desktop_test_support::*;
use super::*;
use serde_json::json;

fn assigned_group_field() -> crate::FrappeGroupByField {
    crate::FrappeGroupByField {
        key: "assigned_to".into(),
        label: "Assigned To".into(),
        fieldtype: "".into(),
    }
}

fn set_group_fields(app: &AppWindow) {
    app.set_frappe_group_fields(slint::ModelRc::new(slint::VecModel::from(vec![assigned_group_field()])));
}

#[test]
fn group_counts_are_lazy_and_use_desk_count_args_without_their_own_filter() {
    run_ui(|events| {
        const COUNT: &str = "POST /api/method/frappe.desk.listview.get_group_by_count";
        let server = DeskServer::new(|request| match request.route.as_str() {
            COUNT => DeskReply::json(json!({"message": [
                {"name": "other-user@example.invalid", "count": 2},
                {"name": USER, "count": 3},
                {"name": "Administrator", "count": 9},
                {"name": "Guest", "count": 8},
                {"name": "nobody@example.invalid", "count": 0}
            ]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
        set_group_fields(&fixture.app);
        fixture.state.borrow_mut().frappe_list_saved_filters = Some(vec![
            json!([DOCTYPE, "_assign", "like", format!("%{USER}%")]),
            json!([DOCTYPE, "status", "=", "Open"]),
        ]);

        assert!(!server.requests.lock().unwrap().iter().any(|request| request.route == COUNT));
        fixture.app.invoke_frappe_group_opened("assigned_to".into());
        events.until("group-by counts", || fixture.app.get_frappe_group_options().row_data(1).is_some());

        let request_body = server.requests.lock().unwrap().iter()
            .find(|request| request.route == COUNT)
            .map(|request| request.body.clone())
            .expect("lazy count request");
        let body: serde_json::Value = serde_json::from_str(&request_body).unwrap();
        assert_eq!(body["doctype"], json!(DOCTYPE));
        assert_eq!(body["field"], json!("assigned_to"));
        let current_filters: serde_json::Value = serde_json::from_str(body["current_filters"].as_str().unwrap()).unwrap();
        assert_eq!(current_filters, json!([[DOCTYPE, "status", "=", "Open"]]));

        let first = fixture.app.get_frappe_group_options().row_data(0).unwrap();
        assert_eq!(first.label.as_str(), "Me");
        assert_eq!(first.value.as_str(), USER);
        assert_eq!(first.count.as_str(), "3");
        assert!(first.selected);
        let second = fixture.app.get_frappe_group_options().row_data(1).unwrap();
        assert_eq!(second.label.as_str(), "other-user@example.invalid");
        assert!(!second.selected);
    });
}

#[test]
fn choosing_a_group_option_replaces_the_assignment_filter_and_reselecting_clears_it() {
    run_ui(|_events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
        set_group_fields(&fixture.app);
        fixture.state.borrow_mut().frappe_list_saved_filters = Some(vec![
            json!([DOCTYPE, "_assign", "like", format!("%{USER}%")]),
            json!([DOCTYPE, "status", "=", "Open"]),
        ]);

        fixture.app.invoke_frappe_group_option_selected("assigned_to".into(), "other-user@example.invalid".into());
        let filters = fixture.state.borrow().frappe_list_route_filters.clone().unwrap();
        assert_eq!(filters, vec![
            json!([DOCTYPE, "status", "=", "Open"]),
            json!([DOCTYPE, "_assign", "like", "%other-user@example.invalid%"]),
        ]);

        fixture.app.invoke_frappe_group_option_selected("assigned_to".into(), "other-user@example.invalid".into());
        let filters = fixture.state.borrow().frappe_list_route_filters.clone().unwrap();
        assert_eq!(filters, vec![json!([DOCTYPE, "status", "=", "Open"])]);
    });
}
