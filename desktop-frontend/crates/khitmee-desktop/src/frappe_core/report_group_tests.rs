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
