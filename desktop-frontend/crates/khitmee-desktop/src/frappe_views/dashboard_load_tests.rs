use super::*;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[path = "../frappe_core/slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

const DOCTYPE: &str = "Sales Invoice";

fn reply(route: &str) -> (&'static str, String) {
    let path = route.split_once(' ').map_or(route, |(_, path)| path);
    if path == "/app" {
        let boot = json!({"user": {"defaults": {"company": "Khit Co"}}, "current_fiscal_year": ["FY", "2026-04-01", "2027-03-31"]});
        return ("text/html", format!("<script>frappe.boot = {boot};</script>"));
    }
    let message = if path.contains("get_list") && path.contains("Number") {
        json!([
            card("Paid Invoices", 1, ""),
            card("Unpaid Invoices", 0, ""),
            card("Company Sales", 1, r#"[["Sales Invoice","company","=","frappe.defaults.get_user_default(\"Company\")"]]"#),
            card("Returns", 0, ""),
        ])
    } else if path.contains("get_list") && path.contains("Dashboard") {
        json!([chart("Monthly Sales", "Sum"), chart("Invoice Count", "Count"), chart("By Customer", "Group By")])
    } else if path.contains("getdoctype") {
        json!({"docs": [{"name": DOCTYPE, "doctype": "DocType", "fields": [
            {"fieldname": "grand_total", "fieldtype": "Currency", "options": "currency"},
            {"fieldname": "total_qty", "fieldtype": "Float"}]}]})
    } else if path.contains("number_card.get_result") {
        json!(1250.5)
    } else if path.contains("get_percentage_difference") {
        json!(12.5)
    } else if path.contains("dashboard_chart.get") {
        json!({"labels": ["Oct", "Nov", "Dec"], "datasets": [{"name": "Total", "values": [10.0, 25.0, 40.0]}]})
    } else if path.contains("frappe.client.get_list") {
        json!([{"name": "Khit Co", "default_currency": "MMK"}])
    } else {
        json!({})
    };
    ("application/json", json!({"message": message}).to_string())
}

fn card(name: &str, stats: i64, dynamic: &str) -> Value {
    json!({"name": name, "label": name, "document_type": DOCTYPE, "function": "Sum",
        "aggregate_function_based_on": "grand_total", "show_percentage_stats": stats,
        "stats_time_interval": "Monthly", "filters_json": "[[\"Sales Invoice\",\"docstatus\",\"=\",1]]",
        "dynamic_filters_json": dynamic})
}

fn chart(name: &str, kind: &str) -> Value {
    json!({"name": name, "chart_name": name, "chart_type": kind, "type": "Bar", "document_type": DOCTYPE,
        "value_based_on": "grand_total", "filters_json": "[]", "dynamic_filters_json": ""})
}

fn open_dashboard(server: &SlowDesk) -> (Duration, DashboardViewState) {
    let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
    client.system_defaults();
    let started = Instant::now();
    let state = DashboardViewState::load_from_erp(&client, DOCTYPE, Default::default()).unwrap();
    (started.elapsed(), state)
}

#[test]
fn dashboard_open_keeps_cards_charts_and_order() {
    let server = SlowDesk::new(Duration::ZERO, reply);
    let (_, state) = open_dashboard(&server);
    let cards = state.number_cards.iter()
        .map(|card| (card.label.as_str(), card.value.as_str(), card.trend.as_str(), card.accent_index))
        .collect::<Vec<_>>();
    assert_eq!(cards, [
        ("Paid Invoices", "MMK 1,251.00", "↑ 12.50 %", 0),
        ("Unpaid Invoices", "MMK 1,251.00", "", 1),
        ("Company Sales", "MMK 1,251.00", "↑ 12.50 %", 2),
        ("Returns", "MMK 1,251.00", "", 3),
    ]);
    assert_eq!(state.number_cards[2].filters, json!([["Sales Invoice", "docstatus", "=", 1], ["Sales Invoice", "company", "=", "Khit Co"]]));
    let charts = state.chart_cards.iter().map(|chart| chart.title.as_str()).collect::<Vec<_>>();
    assert_eq!(charts, ["Monthly Sales", "Invoice Count", "By Customer"]);
    assert!(state.chart_cards.iter().all(|chart| chart.subtitle == "Last synced just now" && !chart.points.is_empty()));
}

#[test]
fn named_dashboard_loads_permitted_cards_and_charts_in_configured_order() {
    let server = SlowDesk::new(Duration::ZERO, |route| {
        let path = route.split_once(' ').map_or(route, |(_, path)| path);
        if path == "/app" {
            let boot = json!({"user": {"defaults": {"company": "Khit Co"}}, "current_fiscal_year": ["FY", "2026-04-01", "2027-03-31"]});
            return ("text/html", format!("<script>frappe.boot = {boot};</script>"));
        }
        let message = if path.contains("get_permitted_cards") {
            json!([{"card": "Active Customers"}, {"card": "Annual Sales"}])
        } else if path.contains("get_permitted_charts") {
            json!([{"chart": "Sales Order Trends"}, {"chart": "Top Customers"}])
        } else if path.contains("get_list") && path.contains("Number") {
            json!([
                {
                    "name": "Annual Sales",
                    "label": "Annual Sales",
                    "document_type": "Sales Order",
                    "function": "Sum",
                    "aggregate_function_based_on": "base_net_total",
                    "filters_json": "[]",
                    "dynamic_filters_json": ""
                },
                {
                    "name": "Active Customers",
                    "label": "Active Customers",
                    "document_type": "Customer",
                    "function": "Count",
                    "filters_json": "[]",
                    "dynamic_filters_json": ""
                }
            ])
        } else if path.contains("get_list") && path.contains("Dashboard") {
            json!([
                {
                    "name": "Top Customers",
                    "chart_name": "Top Customers",
                    "chart_type": "Report",
                    "type": "Bar",
                    "document_type": "",
                    "filters_json": r#"{"periodicity":"Yearly"}"#,
                    "dynamic_filters_json": r#"{"company":"frappe.defaults.get_user_default(\"Company\")"}"#
                },
                {
                    "name": "Sales Order Trends",
                    "chart_name": "Sales Order Trends",
                    "chart_type": "Sum",
                    "type": "Bar",
                    "document_type": "Sales Order",
                    "value_based_on": "base_net_total",
                    "filters_json": "[]",
                    "dynamic_filters_json": ""
                }
            ])
        } else if path.contains("getdoctype") && path.contains("Sales") {
            json!({"docs": [{"name": "Sales Order", "doctype": "DocType", "fields": [
                {"fieldname": "base_net_total", "fieldtype": "Currency", "options": "currency"}
            ]}]})
        } else if path.contains("getdoctype") {
            json!({"docs": [{"name": "Customer", "doctype": "DocType", "fields": []}]})
        } else if path.contains("number_card.get_result") {
            json!(250.0)
        } else if path.contains("dashboard_chart.get") {
            json!({"labels": ["Jan", "Feb"], "datasets": [{"name": "Total", "values": [10.0, 20.0]}]})
        } else if path.contains("frappe.client.get_list") {
            json!([{"name": "Khit Co", "default_currency": "MMK"}])
        } else {
            json!({})
        };
        ("application/json", json!({"message": message}).to_string())
    });
    let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
    client.system_defaults();
    let state = DashboardViewState::load_named_from_erp(&client, "Selling", Default::default()).unwrap();
    assert!(state.named_dashboard);
    assert_eq!(state.dashboard_name, "Selling");
    assert_eq!(state.display_title(), "Selling Dashboard");
    assert_eq!(
        state.number_cards.iter().map(|c| (c.label.as_str(), c.value.as_str())).collect::<Vec<_>>(),
        [("Active Customers", "250"), ("Annual Sales", "MMK 250.00")]
    );
    assert_eq!(
        state.chart_cards.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(),
        ["Sales Order Trends", "Top Customers"]
    );
    assert!(server.routes().iter().any(|route| route.contains("get_permitted_cards")));
    assert!(server.routes().iter().any(|route| route.contains("get_permitted_charts")));
}

/// Same-machine before/after receipt for opening a DocType dashboard with
/// four number cards and three charts against a Desk with fixed latency.
/// `cargo test -p khitmee-desktop dashboard_open_latency_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn dashboard_open_latency_receipt() {
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        let server = SlowDesk::new(latency, reply);
        let mut times = Vec::new();
        let mut requests = 0;
        for _ in 0..5 {
            let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
            client.system_defaults();
            let before = server.routes().len();
            let started = Instant::now();
            DashboardViewState::load_from_erp(&client, DOCTYPE, Default::default()).unwrap();
            times.push(started.elapsed());
            requests = server.routes().len() - before;
        }
        times.sort();
        println!(
            "server latency {:>3} ms | dashboard open median {:>4} ms ({} requests) | peak in flight {}",
            latency.as_millis(),
            times[2].as_millis(),
            requests,
            server.peak.load(Ordering::SeqCst),
        );
    }
}
