use super::desktop_test_support::{DeskReply, DeskServer};
use crate::frappe_report::ReportController;
use khitmee_erp::{report::ReportBuilderRequest, ErpClient};
use serde_json::{json, Value};

#[test]
fn report_builder_saves_restores_and_overrides_grouping_from_a_shared_url() {
    use super::desktop_test_support::{run_ui, DeskFixture, DOCTYPE};
    use super::navigate_and_load;
    use crate::frappe_core::router::RouteTables;
    use crate::Route;

    run_ui(|events| {
        const RUN: &str = "POST /api/method/frappe.desk.reportview.get";
        const SAVE: &str = "POST /api/method/frappe.model.utils.user_settings.save";
        let settings = std::sync::Arc::new(std::sync::Mutex::new(json!({
            "Report": {"column_widths": {"status": 175}}, "List": {"sort_by": "modified"}
        })));
        let stored = settings.clone();
        let server = DeskServer::new(move |request| {
            if request.route.starts_with("GET /api/method/frappe.model.utils.user_settings.get?") {
                return DeskReply::json(json!({"message": stored.lock().unwrap().to_string()}));
            }
            match request.route.as_str() {
                SAVE => {
                    let body: Value = serde_json::from_str(&request.body).unwrap();
                    let update: Value = serde_json::from_str(body["user_settings"].as_str().unwrap()).unwrap();
                    stored.lock().unwrap()["Report"] = update["Report"].clone();
                    DeskReply::json(json!({"message": update}))
                }
                RUN => {
                    let body: Value = serde_json::from_str(&request.body).unwrap();
                    let data = if body["group_by"].is_string() {
                        json!({"keys": ["status", "_aggregate_column"], "values": [["Open", 2]]})
                    } else {
                        json!({"keys": ["name"], "values": [["Task 1"]]})
                    };
                    DeskReply::json(json!({"message": data}))
                }
                _ => DeskReply::json(json!({"message": {}})),
            }
        });
        let plain = "/app/todo/view/report";
        let mut tables = RouteTables::new();
        tables.insert_doctype(DOCTYPE);
        let route = |path: &str| Route::parse_with_tables(path, &tables).unwrap();
        let fixture = DeskFixture::signed_in(&server.url, route(plain));
        fixture.state.borrow_mut().frappe_metadata.get_mut(DOCTYPE).unwrap()["docs"][0]["fields"] = json!([
            {"fieldname": "status", "fieldtype": "Select", "label": "Status", "options": "Open\nClosed", "in_standard_filter": 1},
            {"fieldname": "score", "fieldtype": "Int", "label": "Score"}
        ]);
        let open = |path: &str| {
            navigate_and_load(&fixture.app, &mut fixture.state.borrow_mut(),
                &mut fixture.desk.borrow_mut(), route(path));
            events.until("report results", || !fixture.app.get_report_is_loading());
            assert_eq!(fixture.app.get_report_error_message().as_str(), "");
        };

        open(plain);
        use slint::Model;
        let field = fixture.app.get_report_builder_grouping().fields.iter()
            .position(|label| label == "Status").unwrap() as i32;
        fixture.app.invoke_report_builder_group_chosen(field, 0, -1);
        events.until("saved report group", || !fixture.app.get_report_is_loading());
        assert_eq!(settings.lock().unwrap()["Report"], json!({
            "column_widths": {"status": 175},
            "group_by": {"group_by": "`tabToDo`.`status`", "aggregate_on": null, "aggregate_function": "count"}
        }));

        open(plain);
        assert_eq!(fixture.app.get_report_builder_grouping().field, field);
        assert_eq!(fixture.app.get_report_builder_grouping().function, 0);

        open("/app/todo/view/report?status=Open&_group_by=%5B%22status%22%2C%22score%22%2C%22sum%22%5D");
        assert_eq!(fixture.app.get_report_builder_grouping().function, 1);
        assert!(fixture.app.get_shell_desk_path().contains("_group_by="));

        fixture.app.invoke_report_builder_group_chosen(-1, 0, -1);
        events.until("cleared report group", || !fixture.app.get_report_is_loading());
        assert_eq!(settings.lock().unwrap()["Report"]["group_by"], Value::Null);
        assert_eq!(settings.lock().unwrap()["Report"]["column_widths"]["status"], 175);
        assert_eq!(fixture.app.get_shell_desk_path(), "/app/todo/view/report?status=Open&_group_by=");

        fixture.app.invoke_report_filter_accepted("status".into(), "Closed".into());
        events.until("changed report filter", || !fixture.app.get_report_is_loading());
        assert_eq!(fixture.app.get_shell_desk_path(), "/app/todo/view/report?status=Closed&_group_by=");

        fixture.app.invoke_report_clear_filters_clicked();
        events.until("cleared report filters", || !fixture.app.get_report_is_loading());
        let cleared_link = fixture.app.get_shell_desk_path();
        assert_eq!(cleared_link, "/app/todo/view/report?_group_by=");

        fixture.app.invoke_report_filter_accepted("status".into(), "Open".into());
        events.until("added report filter", || !fixture.app.get_report_is_loading());
        let link = fixture.app.get_shell_desk_path();
        assert_eq!(link, "/app/todo/view/report?status=Open&_group_by=");
        assert_eq!(fixture.desk.borrow().router.current().format(), link.as_str());
        open(link.as_str());

        {
            let mut settings = settings.lock().unwrap();
            settings["Report"]["filters"] = json!([[DOCTYPE, "status", "=", "Closed"]]);
            settings["Report"]["group_by"] = json!({
                "group_by": "`tabToDo`.`status`", "aggregate_on": null, "aggregate_function": "count",
            });
        }
        open(cleared_link.as_str());
        assert_eq!(fixture.app.get_report_builder_grouping().field, -1);
        assert_eq!(fixture.app.get_report_builder_filter_count(), 0);
        assert_eq!(fixture.app.get_report_row_count(), 1);

        open(plain);
        assert_eq!(fixture.app.get_report_builder_grouping().field, field);
        assert_eq!(fixture.app.get_report_builder_filter_count(), 1);

        open("/app/todo/view/report?name=Task+%2B+1");
        assert_eq!(fixture.app.get_report_builder_filter_count(), 1);
        for literal in [r#"["A"]"#, r#"["like","B"]"#] {
            settings.lock().unwrap()["Report"]["filters"] = json!([[DOCTYPE, "name", "=", literal]]);
            open(plain);
            let shared = fixture.app.get_shell_desk_path();
            assert_eq!(fixture.desk.borrow().router.current().format(), shared.as_str());
            settings.lock().unwrap()["Report"]["filters"] = json!([]);
            open(shared.as_str());
            assert_eq!(fixture.app.get_report_builder_filter_count(), 1);
            assert_eq!(fixture.app.get_shell_desk_path(), shared);
        }

        let requests = server.requests.lock().unwrap();
        let bodies = |route| requests.iter().filter(|request| request.route == route)
            .map(|request| serde_json::from_str::<Value>(&request.body).unwrap()).collect::<Vec<_>>();
        let runs = bodies(RUN);
        assert_eq!(runs[..9].iter().map(|body| body["aggregate_function"].as_str()).collect::<Vec<_>>(),
            [None, Some("count"), Some("count"), Some("sum"), None, None, None, None, None]);
        assert_eq!(runs[3]["aggregate_on_field"], "score");
        assert_eq!(runs[3]["filters"], json!([[DOCTYPE, "status", "=", "Open"]]));
        assert_eq!(runs[5]["filters"], json!([[DOCTYPE, "status", "=", "Closed"]]));
        assert_eq!(runs[6]["filters"], json!([]));
        assert_eq!(runs[8]["filters"], json!([[DOCTYPE, "status", "=", "Open"]]));
        assert!(runs[9].get("group_by").is_none());
        assert_eq!(runs[9]["filters"], json!([]));
        assert_eq!(runs[10]["aggregate_function"], "count");
        assert_eq!(runs[10]["filters"], json!([[DOCTYPE, "status", "=", "Closed"]]));
        assert_eq!(runs[11]["filters"], json!([[DOCTYPE, "name", "=", "Task + 1"]]));
        for (pair, literal) in runs[12..].chunks_exact(2).zip([r#"["A"]"#, r#"["like","B"]"#]) {
            let predicate = json!([[DOCTYPE, "name", "=", literal]]);
            assert_eq!(pair[0]["filters"], predicate);
            assert_eq!(pair[1]["filters"], predicate);
        }
        assert_eq!(runs.len(), 16);
        let saves = bodies(SAVE);
        assert_eq!(saves.len(), 3);
        assert!(saves.iter().all(|body| body["doctype"] == DOCTYPE));
        assert_eq!(settings.lock().unwrap()["List"]["sort_by"], "modified");
    });
}

#[test]
fn report_builder_group_sends_desk_aggregates_and_rebuilds_columns() {
    const RUN: &str = "POST /api/method/frappe.desk.reportview.get";
    let server = DeskServer::new(|request| {
        let body = serde_json::from_str::<Value>(&request.body).unwrap();
        match (request.route.as_str(), body["aggregate_function"].as_str()) {
            (RUN, Some("avg")) => DeskReply::json(json!({"message": {
                "keys": ["status", "_aggregate_column"], "values": [["Open", 2.5]]
            }})),
            (RUN, Some(_)) => DeskReply::json(json!({"message": {
                "keys": ["status", "_aggregate_column"], "values": [["Open", 2]]
            }})),
            (RUN, None) => DeskReply::json(json!({"message": {
                "keys": ["name", "status"], "values": [["Task 1", "Open"]]
            }})),
            _ => DeskReply::json(json!({"message": "Logged In"})),
        }
    });
    let client = ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
    let mut report = ReportController::new("USD");
    let mut request = ReportBuilderRequest::new("ToDo", vec!["name".into(), "status".into()]);
    request.page_length = 20;
    report.configure_report_builder(request);
    report.set_builder_columns(vec!["name".into(), "status".into()], json!({"fields": [
        {"fieldname": "status", "label": "Status", "fieldtype": "Select"},
        {"fieldname": "priority_score", "label": "Priority Score", "fieldtype": "Int"}
    ]}), &Value::Null, None);

    let controls = report.builder_group_controls();
    use slint::Model;
    let status = controls.fields.iter().position(|label| label == "Status").unwrap() as i32;
    assert!(!report.set_builder_group(status, 1, -1));
    for (index, function, field, label, kind) in [
        (0, "count", "name", "Count", "Int"),
        (1, "sum", "priority_score", "Sum of Priority Score", "Int"),
        (2, "avg", "priority_score", "Average of Priority Score", "Float"),
    ] {
        assert!(report.set_builder_group(status, index, 0));
        report.run_active_report(&client, false).unwrap();
        let requests = server.requests.lock().unwrap();
        let request = requests.last().unwrap();
        assert_eq!(request.route, RUN);
        assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
            "doctype": "ToDo", "fields": ["`tabToDo`.`status`"], "filters": [],
            "view": "Report", "start": 0, "page_length": 20, "with_link_titles": 1,
            "with_comment_count": false, "group_by": "`tabToDo`.`status`",
            "aggregate_on_doctype": "ToDo", "aggregate_on_field": field,
            "aggregate_function": function, "order_by": "_aggregate_column desc"
        }));
        let columns = &report.state().result.as_ref().unwrap().columns;
        assert_eq!((&*columns[0].label, &*columns[1].label, &*columns[1].fieldtype), ("Status", label, kind));
    }
    assert!(report.set_builder_group(-1, 0, -1));
    report.run_active_report(&client, false).unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.iter().filter(|request| request.route == RUN).count(), 4);
    let body: Value = serde_json::from_str(&requests.last().unwrap().body).unwrap();
    assert_eq!(body["fields"], json!(["`tabToDo`.`name`", "`tabToDo`.`status`"]));
    assert!(body.get("group_by").is_none());
}

#[test]
fn report_builder_child_group_formats_currency_and_filters_the_child_doctype() {
    const RUN: &str = "POST /api/method/frappe.desk.reportview.get";
    const ROOT: &str = "Journal Entry";
    const CHILD: &str = "Journal Entry Account";
    const ALIAS: &str = "Journal Entry Account:account_currency";
    let server = DeskServer::new(|request| match request.route.as_str() {
        RUN => {
            let body = serde_json::from_str::<Value>(&request.body).unwrap();
            let mut values = vec![json!(["EUR", "Row 1", 12.5])];
            if body["filters"].as_array().unwrap().len() == 1 {
                values.push(json!(["USD", "Row 2", 3]));
            }
            DeskReply::json(json!({"message": {
                "keys": [ALIAS, "Journal Entry Account:name", "_aggregate_column"],
                "values": values
            }}))
        }
        _ => DeskReply::json(json!({"message": "Logged In"})),
    });
    let client = ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
    let mut report = ReportController::new("USD");
    report.configure_report_builder(ReportBuilderRequest::new(ROOT, vec!["name".into()]));
    report.set_builder_columns(vec!["name".into()], json!({"fields": [
        {"fieldname": "accounts", "fieldtype": "Table", "options": CHILD}
    ]}), &json!({"docs": [{"name": CHILD, "fields": [
        {"fieldname": "account_currency", "label": "Account Currency", "fieldtype": "Link", "options": "Currency"},
        {"fieldname": "debit_in_account_currency", "label": "Debit", "fieldtype": "Currency", "options": "account_currency"}
    ]}]}), Some(&json!({
        "filters": [[ROOT, "account_currency", "=", "USD"]],
        "group_by": {
            "group_by": "`tabJournal Entry Account`.`account_currency`",
            "aggregate_on": "`tabJournal Entry Account`.`debit_in_account_currency`",
            "aggregate_function": "sum"
        }
    })));

    report.run_active_report(&client, false).unwrap();
    let before = report.project_view();
    assert_eq!(before.row_count, 2);
    assert_eq!(before.columns[0].filter_value, "");
    assert!(before.cells.iter().any(|cell| cell.row_index == 0 && cell.column_index == 1
        && cell.text.contains("EUR")));

    report.set_filter_value(ALIAS, " EUR ");
    report.run_active_report(&client, false).unwrap();
    let filtered = report.project_view();
    assert_eq!(filtered.row_count, 1);
    assert_eq!(filtered.columns[0].filter_value, "EUR");

    report.set_filter_value(ALIAS, "");
    report.run_active_report(&client, false).unwrap();
    assert_eq!(report.project_view().row_count, 2);

    let requests = server.requests.lock().unwrap();
    let bodies = requests.iter().filter(|request| request.route == RUN)
        .map(|request| serde_json::from_str::<Value>(&request.body).unwrap())
        .collect::<Vec<_>>();
    for body in &bodies {
        assert_eq!(body["group_by"], "`tabJournal Entry Account`.`account_currency`");
        assert_eq!(body["aggregate_on_doctype"], CHILD);
        assert_eq!(body["aggregate_on_field"], "debit_in_account_currency");
    }
    assert_eq!(
        bodies.iter().map(|body| &body["filters"]).collect::<Vec<_>>(),
        [
            &json!([[ROOT, "account_currency", "=", "USD"]]),
            &json!([[ROOT, "account_currency", "=", "USD"], [CHILD, "account_currency", "like", "%EUR%"]]),
            &json!([[ROOT, "account_currency", "=", "USD"]]),
        ]
    );
}

#[test]
fn report_builder_child_currency_group_uses_default_currency_for_parent_aggregate() {
    const ROOT: &str = "Sales Invoice";
    const CHILD: &str = "Sales Invoice Item";
    const RUN: &str = "POST /api/method/frappe.desk.reportview.get";
    let server = DeskServer::new(|request| match request.route.as_str() {
        RUN => DeskReply::json(json!({"message": {
            "keys": ["Sales Invoice Item:currency", "_aggregate_column"],
            "values": [["EUR", 12.5]]
        }})),
        _ => DeskReply::json(json!({"message": "Logged In"})),
    });
    let client = ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
    let mut report = ReportController::new("USD");
    report.configure_report_builder(ReportBuilderRequest::new(ROOT, vec!["name".into()]));
    report.set_builder_columns(vec!["name".into()], json!({"fields": [
        {"fieldname": "items", "fieldtype": "Table", "options": CHILD},
        {"fieldname": "currency", "fieldtype": "Link", "options": "Currency"},
        {"fieldname": "grand_total", "fieldtype": "Currency", "options": "currency"}
    ]}), &json!({"docs": [{"name": CHILD, "fields": [
        {"fieldname": "currency", "fieldtype": "Link", "options": "Currency"}
    ]}]}), Some(&json!({"group_by": {
        "group_by": "`tabSales Invoice Item`.`currency`",
        "aggregate_on": "`tabSales Invoice`.`grand_total`",
        "aggregate_function": "sum"
    }})));

    report.run_active_report(&client, false).unwrap();
    let requests = server.requests.lock().unwrap();
    let request = requests.iter().find(|request| request.route == RUN).unwrap();
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body["group_by"], "`tabSales Invoice Item`.`currency`");
    assert_eq!(body["aggregate_on_doctype"], ROOT);
    assert_eq!(body["aggregate_on_field"], "grand_total");

    let view = report.project_view();
    let cell = view.cells.iter().find(|cell| cell.row_index == 0 && cell.column_index == 1).unwrap();
    let expected = crate::format::format_currency(12.5, Some("USD"), &crate::format::site_sysdefaults());
    assert_eq!(cell.text.as_str(), expected);
}
