use super::desktop_test_support::{DeskReply, DeskServer};
use crate::frappe_report::ReportController;
use khitmee_erp::{report::ReportBuilderRequest, ErpClient};
use serde_json::{json, Value};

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
