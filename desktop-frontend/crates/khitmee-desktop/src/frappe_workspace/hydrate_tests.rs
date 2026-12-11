use super::controller::{WorkspaceController, WorkspaceWidget};
use khitmee_erp::workspace::{WorkspaceChart, WorkspaceNumberCard, WorkspacePage, WorkspaceShortcut};
use khitmee_erp::ErpClient;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[path = "../frappe_core/slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

fn reply(route: &str) -> (&'static str, String) {
    let path = route.split_once(' ').map_or(route, |(_, path)| path);
    if path == "/app" {
        let boot = json!({"sysdefaults": {"currency": "USD"}, "user": {"defaults": {"company": "Fixture Co"}}, "server_date": "2026-12-11"});
        return ("text/html", format!("<script>frappe.boot = {boot};</script>"));
    }
    if path.starts_with("/api/resource/Company/") {
        return ("application/json", json!({"data": {"name": "Fixture Co", "default_currency": "MMK"}}).to_string());
    }
    if path.starts_with("/api/resource/Currency/") {
        return ("application/json", json!({"data": {"name": "MMK", "symbol": "Ks", "symbol_on_right": 1}}).to_string());
    }
    let message = if path.ends_with("form.load.getdoc") {
        json!({"docs": [{
            "name": "Widget", "function": "Sum", "document_type": "Sales Invoice", "aggregate_function_based_on": "grand_total",
            "color": "#29CD42", "show_percentage_stats": 1, "stats_time_interval": "Monthly", "filters_json": "[]",
            "type": "Bar", "chart_type": "Count", "dynamic_filters_json": "{}"
        }]})
    } else if path.contains("getdoctype") {
        json!({"docs": [{"name": "Sales Invoice", "fields": [{"fieldname": "grand_total", "fieldtype": "Currency", "options": "currency"}]}]})
    } else if path.ends_with("number_card.get_result") {
        json!(1_234_567.0)
    } else if path.ends_with("get_percentage_difference") {
        json!(12.4)
    } else if path.ends_with("reportview.get_count") {
        json!(42)
    } else if path.contains("reportview.get_list") {
        json!([])
    } else if path.ends_with("dashboard_chart.get") {
        json!({"labels": ["Oct", "Nov", "Dec"], "datasets": [{"name": "Invoices", "values": [3.0, 5.0, 8.0]}]})
    } else {
        json!({})
    };
    ("application/json", json!({"message": message}).to_string())
}

fn page() -> WorkspacePage {
    let shortcuts = (0..8).map(|index| WorkspaceShortcut {
        label: format!("Shortcut {index}"),
        link_to: "Sales Invoice".into(),
        shortcut_type: "DocType".into(),
        color: String::new(),
        stats_filter: format!(r#"{{"status": "S{index}"}}"#),
        format: String::new(),
        count_text: String::new(),
        doc_view: String::new(),
    }).collect();
    let number_cards = (0..4).map(|index| WorkspaceNumberCard {
        name: format!("Card {index}"),
        label: format!("Card {index}"),
        document_type: "Sales Invoice".into(),
        function: String::new(),
        value_text: String::new(),
        color: String::new(),
        filters_json: String::new(),
        display_value: String::new(),
        display_tooltip: String::new(),
        comparison: String::new(),
    }).collect();
    let charts = (0..2).map(|index| WorkspaceChart {
        chart_name: format!("Chart {index}"),
        label: format!("Chart {index}"),
        chart_type: String::new(),
        summary_text: String::new(),
        series_values: Vec::new(),
        series_labels: Vec::new(),
        series_name: String::new(),
        source: None,
        effective_filters: serde_json::Value::Null,
        has_filter_dialog: false,
    }).collect();
    WorkspacePage {
        name: "Home".into(),
        title: "Home".into(),
        shortcuts,
        number_cards,
        link_cards: Vec::new(),
        charts,
        content: Vec::new(),
    }
}

fn hydrate(server: &SlowDesk, publish: Option<&(dyn Fn(WorkspaceWidget) + Sync)>) -> (Duration, WorkspacePage) {
    let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
    let mut page = page();
    let started = Instant::now();
    WorkspaceController::hydrate_workspace_page(&client, "Administrator", &mut page, publish);
    (started.elapsed(), page)
}

#[test]
fn workspace_hydration_fills_every_widget() {
    let server = SlowDesk::new(Duration::ZERO, reply);
    let published = Mutex::new(Vec::new());
    let publish = |widget: WorkspaceWidget| {
        published.lock().unwrap().push(match widget {
            WorkspaceWidget::NumberCard(index, _) => format!("card {index}"),
            WorkspaceWidget::ShortcutCount(index, _) => format!("shortcut {index}"),
            WorkspaceWidget::Chart(index, _) => format!("chart {index}"),
        });
    };
    let (_, page) = hydrate(&server, Some(&publish));
    assert!(page.shortcuts.iter().all(|shortcut| shortcut.count_text == "42"));
    for card in &page.number_cards {
        assert_eq!(card.value_text, "1234567");
        assert_eq!(card.function, "Sum");
        assert_eq!(card.color, "#29CD42");
        assert_eq!(card.filters_json, "[]");
        assert_eq!(card.display_value, "MMK 1.23 M");
        assert_eq!(card.display_tooltip, "MMK 1,234,567.00");
        assert_eq!(card.comparison, "12% since last month");
    }
    for chart in &page.charts {
        assert_eq!(chart.chart_type, "Bar");
        assert_eq!(chart.series_values, vec![3.0, 5.0, 8.0]);
        assert_eq!(chart.series_labels, vec!["Oct", "Nov", "Dec"]);
        assert_eq!(chart.summary_text, "Last synced just now");
    }
    let mut published = published.into_inner().unwrap();
    published.sort();
    let mut expected: Vec<_> = (0..4).map(|index| format!("card {index}"))
        .chain((0..2).map(|index| format!("chart {index}")))
        .chain((0..8).map(|index| format!("shortcut {index}")))
        .collect();
    expected.sort();
    assert_eq!(published, expected);
    let count = |needle: &str| server.routes().iter().filter(|route| route.contains(needle)).count();
    assert_eq!(count("GET /app"), 1);
    assert_eq!(count("/api/resource/Company/"), 1);
    assert_eq!(count("/api/resource/Currency/"), 1);
    assert_eq!(server.routes().iter().filter(|route| route.ends_with("form.load.getdoc")).count(), 6);
    assert_eq!(count("getdoctype"), 2);
    assert_eq!(count("number_card.get_result"), 4);
    assert_eq!(count("get_percentage_difference"), 4);
    assert_eq!(count("reportview.get_count"), 8);
    assert_eq!(count("reportview.get_list"), 1);
    assert_eq!(count("dashboard_chart.get"), 2);
    assert!(server.peak.load(Ordering::SeqCst) <= 6);
}

/// Same-machine before/after receipt for hydrating a Home workspace with
/// 8 shortcut counts, 4 number cards and 2 charts.
/// `cargo test -p khitmee-desktop workspace_hydration_latency_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn workspace_hydration_latency_receipt() {
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        let server = SlowDesk::new(latency, reply);
        let mut times = Vec::new();
        let mut requests = 0;
        for _ in 0..5 {
            let before = server.routes().len();
            let (elapsed, _) = hydrate(&server, None);
            times.push(elapsed);
            requests = server.routes().len() - before;
        }
        times.sort();
        println!(
            "server latency {:>3} ms | hydration median {:>4} ms ({} requests) | peak in flight {}",
            latency.as_millis(),
            times[2].as_millis(),
            requests,
            server.peak.load(Ordering::SeqCst),
        );
    }
}
