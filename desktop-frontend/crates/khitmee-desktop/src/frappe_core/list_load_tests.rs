use super::*;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[path = "slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

const DOCTYPE: &str = "Sales Invoice";
const PAGE: usize = 20;

fn reply(route: &str) -> (&'static str, String) {
    let path = route.split_once(' ').map_or(route, |(_, path)| path);
    if path == "/app" {
        let boot = json!({"link_title_doctypes": ["Customer"], "sysdefaults": {}, "user": {"can_read": [DOCTYPE]}});
        return ("text/html", format!("<script>frappe.boot = {boot};</script>"));
    }
    if path.starts_with("/assets/") {
        return ("image/svg+xml", "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".into());
    }
    let message = if path.contains("getdoctype") && path.ends_with("Customer") {
        json!({"docs": [{"name": "Customer", "doctype": "DocType", "title_field": "customer_name",
            "show_title_field_in_link": 1, "fields": [{"fieldname": "customer_name", "fieldtype": "Data"}]}]})
    } else if path.contains("getdoctype") {
        json!({"docs": [invoice_meta()]})
    } else if path.contains("get_list_settings") {
        json!({})
    } else if path.contains("get_user_settings") {
        json!("{}")
    } else if path.contains("reportview.get_count") {
        json!(240)
    } else if path.contains("reportview.get") && path.ends_with("Customer") {
        let values = (0..7).map(|index| json!([format!("CUST-{index:03}"), format!("Customer {index}")])).collect::<Vec<_>>();
        json!({"keys": ["name", "customer_name"], "values": values})
    } else if path.contains("reportview.get") {
        return ("application/json", json!({"message": list_payload()}).to_string());
    } else {
        json!({})
    };
    ("application/json", json!({"message": message}).to_string())
}

fn invoice_meta() -> serde_json::Value {
    json!({
        "name": DOCTYPE, "doctype": "DocType", "title_field": "customer", "sort_field": "creation", "sort_order": "DESC",
        "fields": [
            {"fieldname": "customer", "label": "Customer", "fieldtype": "Link", "options": "Customer", "in_list_view": 1},
            {"fieldname": "posting_date", "label": "Date", "fieldtype": "Date", "in_list_view": 1},
            {"fieldname": "grand_total", "label": "Grand Total", "fieldtype": "Currency", "options": "currency", "in_list_view": 1},
            {"fieldname": "currency", "label": "Currency", "fieldtype": "Link", "options": "Currency"},
            {"fieldname": "status", "label": "Status", "fieldtype": "Select", "options": "Draft\nPaid\nUnpaid", "in_list_view": 1}
        ]
    })
}

fn list_payload() -> serde_json::Value {
    let keys = ["name", "customer", "posting_date", "grand_total", "status", "owner", "creation", "modified",
        "modified_by", "_user_tags", "_assign", "_liked_by", "docstatus", "idx", "currency"];
    let values = (0..PAGE).map(|index| {
        json!([format!("SINV-{index:05}"), format!("CUST-{:03}", index % 7), "2026-12-01", 1500.0, "Paid",
            "Administrator", "2026-12-01 10:00:00", "2026-12-01 10:00:00", "Administrator", null, null, null, 1, index, "MMK"])
    }).collect::<Vec<_>>();
    json!({"keys": keys, "values": values})
}

fn list_request() -> ListRequest {
    ListRequest {
        doctype: DOCTYPE.into(),
        route_filters: None,
        filters: HashMap::new(),
        preferences: None,
        default_page_size: PAGE,
    }
}

fn open_list(server: &SlowDesk, warm: Option<&LoadedBrowserRoute>) -> (Duration, LoadedBrowserRoute) {
    let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
    let request = list_request();
    let request = match warm.map(|route| &route.data) {
        Some(BrowserData::List(list)) => ListRequest { preferences: Some(list.preferences.clone()), ..request },
        _ => request,
    };
    let known_paths = warm.map(|route| route.sprites.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
    let started = Instant::now();
    let loaded = load_browser_route(
        &client,
        DOCTYPE,
        warm.map(|route| route.metadata.clone()),
        warm.and_then(|route| route.boot.clone()),
        BrowserRouteRequest { screen: 5, list: &request, expanded: None, include_disabled: false, known_paths: &known_paths },
    ).unwrap();
    (started.elapsed(), loaded)
}

fn loaded_list(route: &LoadedBrowserRoute) -> &LoadedList {
    match &route.data {
        BrowserData::List(list) => list,
        _ => panic!("expected a list route"),
    }
}

#[test]
fn list_open_keeps_rows_titles_and_count() {
    let server = SlowDesk::new(Duration::ZERO, reply);
    let (_, cold) = open_list(&server, None);
    let list = loaded_list(&cold);
    assert_eq!(list.values.len(), PAGE);
    assert_eq!(list.total_count, Some(240));
    assert!(cold.boot.is_some());
    assert_eq!(cold.sprites.len(), 3);
    assert_eq!(list.link_titles.get(&("customer".to_owned(), "CUST-003".to_owned())).map(String::as_str), Some("Customer 3"));
}

/// Same-machine before/after receipt for list opening against a Desk that
/// answers every request after a fixed server-side delay.
/// `cargo test -p khitmee-desktop list_open_latency_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn list_open_latency_receipt() {
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        let cold_server = SlowDesk::new(latency, reply);
        let mut cold_times = Vec::new();
        let mut warm_times = Vec::new();
        let mut cold_requests = 0;
        let mut warm_requests = 0;
        for _ in 0..5 {
            let before = cold_server.routes().len();
            let (elapsed, cold) = open_list(&cold_server, None);
            cold_times.push(elapsed);
            cold_requests = cold_server.routes().len() - before;
            let before = cold_server.routes().len();
            let (elapsed, _) = open_list(&cold_server, Some(&cold));
            warm_times.push(elapsed);
            warm_requests = cold_server.routes().len() - before;
        }
        cold_times.sort();
        warm_times.sort();
        println!(
            "server latency {:>3} ms | first open median {:>4} ms ({} requests) | revisit median {:>4} ms ({} requests) | peak in flight {}",
            latency.as_millis(),
            cold_times[2].as_millis(),
            cold_requests,
            warm_times[2].as_millis(),
            warm_requests,
            cold_server.peak.load(Ordering::SeqCst),
        );
    }
}
