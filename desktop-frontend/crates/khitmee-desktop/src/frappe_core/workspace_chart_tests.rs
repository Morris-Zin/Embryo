use super::desktop_test_support::*;
use super::*;
use khitmee_erp::workspace::{parse_workspace_page, WorkspaceChartSource};
use serde_json::{json, Value};

#[test]
fn workspace_chart_source_routes_to_list_or_report_with_chart_filters() {
    run_ui(|events| {
        const LIST: &str = "POST /api/method/frappe.desk.reportview.get";
        const REPORT: &str = "POST /api/method/frappe.desk.query_report.run";
        const META: &str = "POST /api/method/frappe.client.get";
        let server = DeskServer::new(|request| match request.route.as_str() {
            LIST => DeskReply::json(json!({"message": {"keys": ["name"], "values": [["TASK-1"]]}})),
            META => DeskReply::json(json!({"message": {
                "name": "Task Activity", "report_type": "Query Report", "ref_doctype": "ToDo",
                "filters": [
                    {"fieldname": "status", "fieldtype": "Data"},
                    {"fieldname": "owner", "fieldtype": "MultiSelectList"},
                    {"fieldname": "from_date", "fieldtype": "Date", "default": "2026-12-01", "mandatory": 1}
                ]
            }})),
            REPORT => DeskReply::json(json!({"message": {"result": [["TASK-1"]], "columns": ["Task:Data:100"]}})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let home = Route::Home { workspace: "Desk Fixture".into() };
        let fixture = DeskFixture::signed_in(&server.url, home.clone());
        let mut page = parse_workspace_page("Desk Fixture", &json!({
            "charts": {"items": [
                {"chart_name": "Tasks by Owner", "label": "Tasks by Owner"},
                {"chart_name": "Task Activity by Owner", "label": "Task Activity by Owner"}
            ]}
        }));
        let filters = json!({"status": "Open", "owner": ["Dz, Sam", "Mina"], "from_date": "2020-01-01"});
        page.charts[0].source = WorkspaceChartSource::from_doc(
            &json!({"document_type": "ToDo", "chart_type": "Report", "report_name": "Task Activity"}), &filters);
        page.charts[1].source = WorkspaceChartSource::from_doc(
            &json!({"chart_type": "Report", "report_name": "Task Activity"}), &filters);
        fixture.desk.borrow_mut().workspace.workspace.set_current_page(page);
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != LIST && request.route != REPORT));

        fixture.app.invoke_workspace_chart_clicked("Tasks by Owner".into(), true);
        assert_eq!(fixture.desk.borrow().router.current(), &Route::List { doctype: "ToDo".into() });
        events.until("chart source list", || server.requests.lock().unwrap().iter().any(|request| request.route == LIST));
        {
            let requests = server.requests.lock().unwrap();
            let list: Value = serde_json::from_str(&requests.iter().find(|request| request.route == LIST).unwrap().body).unwrap();
            assert_eq!(list["doctype"], "ToDo");
            assert_eq!(list["view"], "List");
            assert_eq!(list["filters"], json!([]));
        }

        fixture.app.invoke_workspace_chart_clicked("Task Activity by Owner".into(), true);
        assert_eq!(fixture.desk.borrow().router.current(), &Route::Report { name: "Task Activity".into() });
        events.until("chart source report", || fixture.desk.borrow().report.state().result.is_some());
        let requests = server.requests.lock().unwrap();
        let report = requests.iter().find(|request| request.route == REPORT).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&report.body).unwrap(), json!({
            "report_name": "Task Activity",
            "filters": {"status": "Open", "owner": ["Dz, Sam", "Mina"], "from_date": "2026-12-01"},
            "ignore_prepared_report": false, "are_default_filters": false
        }));
    });
}

#[test]
fn workspace_chart_filter_edits_save_the_user_config_and_refresh_report_data() {
    run_ui(|events| {
        const RUN: &str = "POST /api/method/frappe.desk.query_report.run";
        const SAVE: &str = "POST /api/method/frappe.desk.doctype.dashboard_settings.dashboard_settings.save_chart_config";
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/frappe.desk.form.load.getdoc" => DeskReply::json(json!({"docs": [{
                "name": "Activity", "chart_name": "Activity", "type": "Bar", "chart_type": "Report",
                "report_name": "Task Activity", "use_report_chart": 1,
                "x_field": "day", "y_axis": [{"y_field": "tasks"}]
            }]})),
            "POST /api/method/frappe.desk.query_report.get_script" => DeskReply::json(json!({"message": {"script": r#"
                frappe.query_reports['Task Activity'] = { filters: [
                    ...erpnext.sales_trends_filters.filters,
                    {fieldname: "status", fieldtype: "Data", label: "Status", reqd: 1},
                    {fieldname: "scope", fieldtype: "Data", hidden: 1}
                ] };
            "#}})),
            "GET /assets/erpnext/js/sales_trends_filters.js" => DeskReply::download(r#"
                erpnext.sales_trends_filters = { filters: [
                    {fieldname: "based_on", fieldtype: "Select", options: "Item\nCustomer",
                        default: "Item", dashboard_config: {read_only: 1}}
                ] };
            "#),
            route if route.starts_with("GET /api/method/frappe.desk.reportview.get_list?") => DeskReply::json(json!({
                "message": [{"chart_config": json!({"Activity": {"timespan": "Last Year", "filters": {"status": "Open", "scope": "Accounts", "obsolete": "inactive"}}}).to_string()}]
            })),
            RUN => DeskReply::json(json!({"message": {
                "chart": null,
                "columns": [
                    {"fieldname": "day", "label": "Day"},
                    {"fieldname": "tasks", "label": "Tasks", "fieldtype": "Int"}
                ],
                "result": [["Monday", 8], ["Tuesday", 3], ["Total", 11]], "add_total_row": 1,
            }})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Home { workspace: "Desk Fixture".into() });
        let mut page = parse_workspace_page("Desk Fixture", &json!({"charts": {"items": [{"chart_name": "Activity"}]}}));
        page.charts[0].effective_filters = json!({"status": "Draft"});
        page.charts[0].has_filter_dialog = true;
        fixture.desk.borrow_mut().workspace.workspace.set_current_page(page);
        fixture.app.invoke_workspace_chart_filters("Activity".into());
        events.until("chart filter dialog", || fixture.app.get_workspace_chart_filter_title() == "Set Filters for Activity");
        use slint::Model;
        let fields = fixture.app.get_workspace_chart_filter_fields();
        assert_eq!(fields.row_count(), 2);
        let status = fields.iter().find(|field| field.key == "status").unwrap();
        assert_eq!(status.value, "Open");
        let based_on = fields.iter().find(|field| field.key == "based_on").unwrap();
        assert_eq!(based_on.value, "Item");
        assert!(based_on.read_only);
        fixture.app.invoke_workspace_chart_filter_edit("based_on".into(), "Customer".into());
        fixture.app.invoke_workspace_chart_filter_edit("status".into(), "Closed".into());
        fixture.app.invoke_workspace_chart_filter_save();
        events.until("refreshed chart", || fixture.desk.borrow().workspace.workspace.current_page.as_ref()
            .is_some_and(|page| page.charts[0].series_values == [8.0, 3.0]));
        {
            let desk = fixture.desk.borrow();
            let chart = &desk.workspace.workspace.current_page.as_ref().unwrap().charts[0];
            assert_eq!(chart.series_labels, ["Monday", "Tuesday"]);
            assert_eq!(chart.series_name, "Tasks");
        }
        let requests = server.requests.lock().unwrap();
        let settings = requests.iter()
            .find(|request| request.route.starts_with("GET /api/method/frappe.desk.reportview.get_list?"))
            .unwrap();
        let url = reqwest::Url::parse(&format!("http://fixture{}", settings.route.strip_prefix("GET ").unwrap())).unwrap();
        let query: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query, [
            ("doctype", "Dashboard Settings"), ("filters", r#"{"name":"desk-regression@example.invalid"}"#),
            ("fields", r#"["*"]"#), ("limit", "20"),
        ].into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect());
        let save = requests.iter().position(|request| request.route == SAVE).unwrap();
        assert!(requests[..save].iter().any(|request| request.route == "GET /assets/erpnext/js/sales_trends_filters.js"));
        assert_eq!(serde_json::from_str::<Value>(&requests[save].body).unwrap(), json!({
            "reset": 0, "chart_name": "Activity", "config": {"timespan": "Last Year", "filters": {"status": "Closed", "scope": "Accounts", "based_on": "Item"}}
        }));
        assert_eq!(requests[save + 1].route, RUN);
        assert_eq!(serde_json::from_str::<Value>(&requests[save + 1].body).unwrap(), json!({
            "report_name": "Task Activity", "ignore_prepared_report": 1, "filters": {"status": "Closed", "scope": "Accounts", "based_on": "Item"}
        }));
        assert_eq!(fixture.desk.borrow().workspace.workspace.current_page.as_ref().unwrap().charts[0].effective_filters,
            json!({"status": "Closed", "scope": "Accounts", "based_on": "Item"}));
    });
}

#[test]
fn workspace_custom_chart_without_filter_definitions_opens_the_empty_dialog() {
    run_ui(|events| {
        const SOURCE: &str = "POST /api/method/frappe.desk.doctype.dashboard_chart_source.dashboard_chart_source.get_config";
        let server = DeskServer::new(|request| match request.route.as_str() {
            "POST /api/method/frappe.desk.form.load.getdoc" => DeskReply::json(json!({"docs": [{
                "name": "Activity", "chart_name": "Activity", "type": "Bar",
                "chart_type": "Custom", "source": "Task Activity"
            }]})),
            SOURCE => DeskReply::json(json!({"message": "frappe.dashboards.chart_sources['Task Activity'] = {method: 'fixture.activity'};"})),
            _ => DeskReply::json(json!({"message": []})),
        });
        let fixture = DeskFixture::signed_in(&server.url, Route::Home { workspace: "Desk Fixture".into() });
        let page = parse_workspace_page("Desk Fixture", &json!({"charts": {"items": [{"chart_name": "Activity"}]}}));
        fixture.desk.borrow_mut().workspace.workspace.set_current_page(page);
        fixture.app.invoke_workspace_chart_filters("Activity".into());
        events.until("chart filter dialog", || fixture.app.get_workspace_chart_filter_title() == "Set Filters for Activity");
        assert_eq!(fixture.app.get_workspace_chart_filter_error(), "No Filters Set");
        let requests = server.requests.lock().unwrap();
        let source = requests.iter().find(|request| request.route == SOURCE).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&source.body).unwrap(), json!({"name": "Task Activity"}));
    });
}
