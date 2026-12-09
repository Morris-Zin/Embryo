use super::desktop_test_support::*;
use super::*;
use serde_json::json;

fn group_field(key: &str, label: &str, fieldtype: &str) -> crate::FrappeGroupByField {
    crate::FrappeGroupByField {
        key: key.into(),
        label: label.into(),
        fieldtype: fieldtype.into(),
    }
}

fn assigned_group_field() -> crate::FrappeGroupByField {
    group_field("assigned_to", "Assigned To", "")
}

fn set_group_fields(app: &AppWindow, fields: Vec<crate::FrappeGroupByField>) {
    app.set_frappe_group_fields(slint::ModelRc::new(slint::VecModel::from(fields)));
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
        fixture.app.window().set_size(slint::LogicalSize::new(1180.0, 760.0));
        fixture.app.show().unwrap();
        set_group_fields(&fixture.app, vec![assigned_group_field()]);
        fixture.state.borrow_mut().frappe_list_saved_filters = Some(vec![
            json!([DOCTYPE, "_assign", "like", format!("%{USER}%")]),
            json!([DOCTYPE, "status", "=", "Open", true]),
            json!([DOCTYPE, "description", "=", "_assign"]),
        ]);

        assert!(!server.requests.lock().unwrap().iter().any(|request| request.route == COUNT));
        click_element(&fixture.app, "Assigned To");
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
fn group_search_matches_labels_and_names_without_refetching_counts() {
    run_ui(|events| {
        const COUNT: &str = "POST /api/method/frappe.desk.listview.get_group_by_count";
        let server = DeskServer::new(|request| match request.route.as_str() {
            COUNT => DeskReply::json(json!({"message": [
                {"name": "CUST-001", "title": "North Wind", "count": 4},
                {"name": "CUST-002", "title": "South Coast", "count": 2}
            ]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
        fixture.app.window().set_size(slint::LogicalSize::new(1180.0, 760.0));
        fixture.app.show().unwrap();
        set_group_fields(&fixture.app, vec![group_field("customer", "Customer", "Link")]);
        fixture.state.borrow_mut().frappe_list_saved_filters =
            Some(vec![json!([DOCTYPE, "status", "=", "Open"])]);
        click_element(&fixture.app, "Customer");
        events.until("customer counts", || fixture.app.get_frappe_group_options().row_count() == 2);

        for (search, expected) in [
            ("  NORTH  ", Some("CUST-001")),
            ("002", Some("CUST-002")),
            ("missing", None),
        ] {
            fixture.app.invoke_frappe_group_search_edited(search.into());
            let options = fixture.app.get_frappe_group_options();
            assert_eq!(options.row_count(), usize::from(expected.is_some()));
            assert_eq!(options.row_data(0).map(|row| row.value.to_string()).as_deref(), expected);
        }
        fixture.app.invoke_frappe_group_search_edited("".into());
        assert_eq!(fixture.app.get_frappe_group_options().row_count(), 2);

        let requests = server.requests.lock().unwrap();
        let bodies = requests.iter().filter(|request| request.route == COUNT)
            .map(|request| serde_json::from_str::<serde_json::Value>(&request.body).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(bodies, vec![json!({
            "doctype": DOCTYPE,
            "field": "customer",
            "current_filters": json!([[DOCTYPE, "status", "=", "Open"]]).to_string(),
        })]);
    });
}

#[test]
fn choosing_a_group_option_replaces_the_assignment_filter_and_reselecting_clears_it() {
    run_ui(|_events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
        set_group_fields(&fixture.app, vec![assigned_group_field()]);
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

#[test]
fn configured_field_counts_exclude_their_own_filter_and_select_with_equals() {
    run_ui(|events| {
        const COUNT: &str = "POST /api/method/frappe.desk.listview.get_group_by_count";
        let server = DeskServer::new(|request| match request.route.as_str() {
            COUNT => DeskReply::json(json!({"message": [
                {"name": "Closed", "count": 2},
                {"name": "Open", "count": 4},
                {"name": null, "count": 0}
            ]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
        set_group_fields(&fixture.app, vec![group_field("status", "Status", "Select")]);
        fixture.state.borrow_mut().frappe_list_saved_filters = Some(vec![
            json!([DOCTYPE, "status", "=", "Open"]),
            json!([DOCTYPE, "owner", "=", "other-user@example.invalid"]),
        ]);

        fixture.app.invoke_frappe_group_opened("status".into());
        events.until("configured group-by counts", || fixture.app.get_frappe_group_options().row_data(1).is_some());

        let request_body = server.requests.lock().unwrap().iter()
            .find(|request| request.route == COUNT)
            .map(|request| request.body.clone())
            .expect("lazy configured count request");
        let body: serde_json::Value = serde_json::from_str(&request_body).unwrap();
        assert_eq!(body["field"], json!("status"));
        let current_filters: serde_json::Value = serde_json::from_str(body["current_filters"].as_str().unwrap()).unwrap();
        assert_eq!(current_filters, json!([[DOCTYPE, "owner", "=", "other-user@example.invalid"]]));

        let first = fixture.app.get_frappe_group_options().row_data(0).unwrap();
        assert_eq!(first.value.as_str(), "Open");
        assert!(first.selected);
        assert_eq!(first.count.as_str(), "4");
        assert_eq!(fixture.app.get_frappe_group_options().row_data(1).unwrap().value.as_str(), "Closed");

        fixture.app.invoke_frappe_group_option_selected("status".into(), "Closed".into());
        let filters = fixture.state.borrow().frappe_list_route_filters.clone().unwrap();
        assert_eq!(filters, vec![
            json!([DOCTYPE, "owner", "=", "other-user@example.invalid"]),
            json!([DOCTYPE, "status", "=", "Closed"]),
        ]);
    });
}

#[test]
fn owner_group_selection_uses_equals() {
    run_ui(|_events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
        set_group_fields(&fixture.app, vec![group_field("owner", "Created By", "")]);
        fixture.state.borrow_mut().frappe_list_saved_filters = Some(vec![
            json!([DOCTYPE, "status", "=", "Open"]),
        ]);

        fixture.app.invoke_frappe_group_option_selected("owner".into(), "other-user@example.invalid".into());
        let filters = fixture.state.borrow().frappe_list_route_filters.clone().unwrap();
        assert_eq!(filters, vec![
            json!([DOCTYPE, "status", "=", "Open"]),
            json!([DOCTYPE, "owner", "=", "other-user@example.invalid"]),
        ]);
    });
}

#[test]
fn group_options_only_toggle_off_matching_positive_filters() {
    run_ui(|events| {
        const COUNT: &str = "POST /api/method/frappe.desk.listview.get_group_by_count";
        let server = DeskServer::new(|request| match request.route.as_str() {
            COUNT => DeskReply::json(json!({"message": [
                {"name": USER, "count": 3}, {"name": null, "count": 1}
            ]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        for (group, filter, operator, value, expected) in [
            ("owner", "owner", "!=", USER, json!([DOCTYPE, "owner", "=", USER])),
            ("owner", "owner", "is", "set", json!([DOCTYPE, "owner", "=", USER])),
            ("assigned_to", "_assign", "not like", USER, json!([DOCTYPE, "_assign", "like", format!("%{USER}%")])),
        ] {
            let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
            fixture.app.window().set_size(slint::LogicalSize::new(1180.0, 760.0));
            fixture.app.show().unwrap();
            set_group_fields(&fixture.app, vec![group_field(group, group, "")]);
            fixture.state.borrow_mut().frappe_list_saved_filters = Some(vec![
                json!([DOCTYPE, filter, operator, value]),
                json!([DOCTYPE, "status", "=", "Open"]),
            ]);
            click_element(&fixture.app, group);
            events.until("group options", || fixture.app.get_frappe_group_options().row_count() == 2);
            assert!(fixture.app.get_frappe_group_options().iter().all(|option| !option.selected));
            visible_element(&fixture.app, "Me")
                .expect("the positive owner or assignment option")
                .invoke_accessible_default_action();
            assert_eq!(fixture.state.borrow().frappe_list_route_filters.as_ref().unwrap(), &vec![
                json!([DOCTYPE, "status", "=", "Open"]),
                expected,
            ]);
            events.until("list refreshed", || !fixture.app.get_frappe_list_loading());
        }
        let requests = server.requests.lock().unwrap();
        let args = requests.iter().filter(|request| request.route == COUNT)
            .map(|request| serde_json::from_str::<serde_json::Value>(&request.body).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(args, ["owner", "owner", "assigned_to"].map(|field| json!({
            "doctype": DOCTYPE, "field": field,
            "current_filters": json!([[DOCTYPE, "status", "=", "Open"]]).to_string(),
        })));
    });
}

#[test]
fn tag_counts_use_sidebar_stats_lazily_and_tag_selection_uses_like() {
    run_ui(|events| {
        const STATS: &str = "GET /api/method/frappe.desk.reportview.get_sidebar_stats";
        const COUNT: &str = "POST /api/method/frappe.desk.listview.get_group_by_count";
        let server = DeskServer::new(|request| {
            if request.route.starts_with(STATS) {
                DeskReply::json(json!({"message": {"stats": {"_user_tags": [
                    ["urgent", 2],
                    ["No Tags", 0]
                ]}}}))
            } else {
                DeskReply::json(json!({"message": {}}))
            }
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::List { doctype: DOCTYPE.into() });
        set_group_fields(&fixture.app, vec![group_field("tags", "Tags", "")]);
        fixture.state.borrow_mut().frappe_list_saved_filters = Some(vec![
            json!([DOCTYPE, "status", "=", "Open"]),
            json!([DOCTYPE, "_user_tags", "like", "%old-tag%"]),
        ]);

        assert!(!server.requests.lock().unwrap().iter().any(|request| request.route.starts_with(STATS)));
        fixture.app.invoke_frappe_group_opened("tags".into());
        events.until("tag stats", || fixture.app.get_frappe_group_options().row_data(0).is_some());

        assert!(!server.requests.lock().unwrap().iter().any(|request| request.route == COUNT));
        let route = server.requests.lock().unwrap().iter()
            .find(|request| request.route.starts_with(STATS))
            .map(|request| request.route.clone())
            .expect("lazy tag stats request");
        let path = route.strip_prefix("GET ").unwrap();
        let url = reqwest::Url::parse(&format!("http://fixture{path}")).unwrap();
        let query = url.query_pairs().collect::<std::collections::HashMap<_, _>>();
        assert_eq!(query.get("stats").map(|value| value.as_ref()), Some("[\"_user_tags\"]"));
        assert_eq!(query.get("doctype").map(|value| value.as_ref()), Some(DOCTYPE));
        let filters: serde_json::Value = serde_json::from_str(query.get("filters").unwrap()).unwrap();
        assert_eq!(filters, json!([
            [DOCTYPE, "status", "=", "Open"],
            [DOCTYPE, "_user_tags", "like", "%old-tag%"]
        ]));

        assert_eq!(fixture.app.get_frappe_group_options().row_data(0).unwrap().value.as_str(), "urgent");
        assert!(fixture.app.get_frappe_group_options().row_data(1).is_none());

        fixture.app.invoke_frappe_group_option_selected("tags".into(), "urgent".into());
        let filters = fixture.state.borrow().frappe_list_route_filters.clone().unwrap();
        assert_eq!(filters, vec![
            json!([DOCTYPE, "status", "=", "Open"]),
            json!([DOCTYPE, "_user_tags", "like", "%urgent%"]),
        ]);

        fixture.app.invoke_frappe_group_option_selected("tags".into(), "urgent".into());
        let filters = fixture.state.borrow().frappe_list_route_filters.clone().unwrap();
        assert!(filters.iter().any(|row| row == &json!([DOCTYPE, "_user_tags", "like", "%urgent%"])));
    });
}

#[test]
fn group_field_editor_saves_the_root_setting_and_restores_the_chosen_fields() {
    run_ui(|events| {
        const SAVE: &str = "POST /api/method/frappe.model.utils.user_settings.save";
        let settings = std::sync::Arc::new(std::sync::Mutex::new(json!({
            "group_by_fields": ["owner"], "List": {"sort_by": "modified"}
        })));
        let stored = settings.clone();
        let server = DeskServer::new(move |request| {
            if request.route.starts_with("GET /api/method/frappe.model.utils.user_settings.get?") {
                return DeskReply::json(json!({"message": stored.lock().unwrap().to_string()}));
            }
            if request.route == SAVE {
                let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
                let changes: serde_json::Value = serde_json::from_str(body["user_settings"].as_str().unwrap()).unwrap();
                stored.lock().unwrap()["group_by_fields"] = changes["group_by_fields"].clone();
                return DeskReply::json(json!({"message": changes}));
            }
            DeskReply::json(json!({"message": {}}))
        });
        let route = Route::List { doctype: DOCTYPE.into() };
        let fixture = DeskFixture::signed_in(&server.url, route.clone());
        fixture.state.borrow_mut().frappe_metadata.get_mut(DOCTYPE).unwrap()["docs"][0]["fields"] = json!([
            {"fieldname": "status", "label": "Status", "fieldtype": "Select"},
            {"fieldname": "notes", "label": "Notes", "fieldtype": "Text"}
        ]);
        fixture.app.window().set_size(slint::LogicalSize::new(1180.0, 760.0));
        fixture.app.show().unwrap();
        let groups = || fixture.app.get_frappe_group_fields().iter()
            .map(|field| field.key.to_string()).collect::<Vec<_>>();
        let load = || {
            fixture.state.borrow_mut().frappe_list_preferences_doctype.clear();
            refresh_frappe_list(&fixture.app, &mut fixture.state.borrow_mut());
            events.until("list fields", || !fixture.app.get_frappe_list_loading());
        };
        load();
        assert_eq!(groups(), ["owner"]);
        fixture.app.invoke_frappe_head_action("Customize Quick Filters".into());
        assert!(fixture.app.get_frappe_group_editor_open());
        fixture.app.invoke_frappe_group_editor_search("  sta ".into());
        let filtered = fixture.app.get_frappe_group_editor_matches();
        assert_eq!(filtered.row_count(), 1);
        assert_eq!(filtered.row_data(0).unwrap().key.as_str(), "status");
        fixture.app.invoke_frappe_group_editor_toggle("status".into(), true);
        fixture.app.invoke_frappe_group_editor_search("".into());
        assert!(fixture.app.get_frappe_group_editor_matches().iter().all(|field| field.key != "notes"));
        fixture.app.invoke_frappe_group_editor_toggle("owner".into(), false);
        click_element(&fixture.app, "Save");
        events.until("field preferences saved", || !fixture.app.get_frappe_group_editor_open());
        assert_eq!(groups(), ["status"]);
        load();
        assert_eq!(groups(), ["status"]);

        fixture.app.invoke_frappe_head_action("Customize Quick Filters".into());
        fixture.app.invoke_frappe_group_editor_toggle("status".into(), false);
        click_element(&fixture.app, "Save");
        events.until("empty field preferences saved", || !fixture.app.get_frappe_group_editor_open());
        load();
        assert!(groups().is_empty());

        let requests = server.requests.lock().unwrap();
        let bodies = requests.iter().filter(|request| request.route == SAVE)
            .map(|request| serde_json::from_str::<serde_json::Value>(&request.body).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(bodies, [json!(["status"]), json!([])].map(|fields| json!({
            "doctype": DOCTYPE, "user_settings": json!({"group_by_fields": fields}).to_string()
        })));
        assert_eq!(settings.lock().unwrap()["List"]["sort_by"], "modified");
    });
}
