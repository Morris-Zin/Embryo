use super::*;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[path = "slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

const DOCTYPE: &str = "Sales Invoice";

fn reply(route: &str) -> (&'static str, String) {
    let path = route.split_once(' ').map_or(route, |(_, path)| path);
    if path == "/app" {
        let boot = json!({"sysdefaults": {"currency": "MMK"}, "user": {"name": "Administrator"}});
        return ("text/html", format!("<script>frappe.boot = {boot};</script>"));
    }
    if path.starts_with("/api/resource/") {
        let name = path.rsplit('/').next().unwrap_or_default();
        return ("application/json", json!({"data": invoice(name)}).to_string());
    }
    let message = if path.contains("getdoctype") {
        json!({"docs": [invoice_meta()]})
    } else if path.contains("get_dimensions") {
        json!([[{"fieldname": "region", "document_type": "Region"}, {"fieldname": "project", "document_type": "Project"}],
            {"Test Co": {"region": "North"}}])
    } else if path.contains("frappe.client.get_value") {
        json!({"default_currency": "MMK"})
    } else if path.contains("get_rounding_tax_settings") {
        json!(1)
    } else {
        json!({})
    };
    ("application/json", json!({"message": message}).to_string())
}

fn bad_metadata_reply(route: &str) -> (&'static str, String) {
    if route.contains("getdoctype") {
        return ("application/json", json!({"message": {"docs": []}}).to_string());
    }
    reply(route)
}

fn invoice_meta() -> serde_json::Value {
    json!({
        "name": DOCTYPE, "doctype": "DocType", "__js": "erpnext.selling.SellingController.extend({})",
        "fields": [
            {"fieldname": "customer", "label": "Customer", "fieldtype": "Link", "options": "Customer"},
            {"fieldname": "company", "label": "Company", "fieldtype": "Link", "options": "Company"},
            {"fieldname": "grand_total", "label": "Grand Total", "fieldtype": "Currency"}
        ]
    })
}

fn invoice(name: &str) -> serde_json::Value {
    json!({"doctype": DOCTYPE, "name": name, "docstatus": 0, "company": "Test Co", "customer": "CUST-001",
        "grand_total": 1500.0, "creation": "2026-12-01 10:00:00", "modified": "2026-12-01 10:00:00",
        "owner": "Administrator", "__last_sync_on": "2026-12-01T10:00:00.000Z"})
}

fn request(name: &str, warm: Option<&LoadedForm>) -> FormLoadRequest {
    FormLoadRequest {
        target: DOCTYPE.into(),
        name: name.into(),
        pending: None,
        loaded: None,
        metadata: warm.map(|form| form.metadata.clone()),
        boot: warm.and_then(|form| form.boot.clone()).map(|mut boot| {
            boot["sysdefaults"]["round_row_wise_tax"] = json!(warm.and_then(|form| form.round_row_wise_tax));
            boot
        }),
        dimensions: None,
        dirty: false,
        refresh_journal: false,
        hide_empty: None,
        defaults: Default::default(),
    }
}

fn open_form(server: &SlowDesk, name: &str, warm: Option<&LoadedForm>) -> (Duration, Result<Option<LoadedForm>, String>) {
    let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
    let request = request(name, warm);
    let started = Instant::now();
    let loaded = load_form(&client, request);
    (started.elapsed(), loaded)
}

fn sorted_routes(server: &SlowDesk, from: usize) -> Vec<String> {
    let mut routes = server.routes()[from..].to_vec();
    routes.sort();
    routes
}

#[test]
fn form_open_keeps_document_metadata_and_extras() {
    let server = SlowDesk::new(Duration::ZERO, reply);
    let (_, cold) = open_form(&server, "SINV-00001", None);
    let cold = cold.unwrap().unwrap();
    assert_eq!(cold.name, "SINV-00001");
    assert_eq!(cold.document, invoice("SINV-00001"));
    assert!(frappe_root_meta(&cold.metadata, DOCTYPE).is_some());
    assert!(!cold.stale_metadata);
    assert_eq!(cold.boot.as_ref().map(|boot| boot["sysdefaults"]["currency"].clone()), Some(json!("MMK")));
    assert_eq!(cold.round_row_wise_tax, Some(true));
    assert_eq!(cold.journal_refresh, (false, None));
    assert_eq!(cold.extras.company_currency, Some(("Test Co".to_owned(), "MMK".to_owned())));
    assert!(cold.extras.hide_empty_read_only_fields);
    assert!(cold.extras.revaluation_action.is_none());
    let reference = SlowDesk::new(Duration::ZERO, reply);
    let reference = ErpClient::from_session_sid(&reference.url, "fixture-sid").unwrap();
    assert!(cold.extras.dimensions.is_some());
    assert!(cold.extras.dimensions == super::super::integration::accounting_dimensions::load(&reference, DOCTYPE));
    assert_eq!(sorted_routes(&server, 0), [
        "GET /api/resource/Sales%20Invoice/SINV-00001",
        "GET /app",
        "POST /api/method/erpnext.accounts.doctype.accounting_dimension.accounting_dimension.get_dimensions",
        "POST /api/method/erpnext.controllers.taxes_and_totals.get_rounding_tax_settings",
        "POST /api/method/frappe.client.get_value",
        "POST /api/method/frappe.desk.form.load.getdoctype Sales Invoice",
    ]);

    let before = server.routes().len();
    let (_, warm) = open_form(&server, "SINV-00002", Some(&cold));
    let warm = warm.unwrap().unwrap();
    assert_eq!(warm.document, invoice("SINV-00002"));
    assert_eq!(warm.round_row_wise_tax, None);
    assert_eq!(warm.extras.company_currency, cold.extras.company_currency);
    assert_eq!(sorted_routes(&server, before), [
        "GET /api/resource/Sales%20Invoice/SINV-00002",
        "POST /api/method/erpnext.accounts.doctype.accounting_dimension.accounting_dimension.get_dimensions",
        "POST /api/method/frappe.client.get_value",
    ]);
}

#[test]
fn form_open_reports_missing_metadata_before_document() {
    let server = SlowDesk::new(Duration::ZERO, bad_metadata_reply);
    let (_, result) = open_form(&server, "SINV-00001", None);
    assert_eq!(result.err(), Some(format!("Could not load {DOCTYPE} metadata.")));
}

/// Same-machine before/after receipt for opening a saved document against a
/// Desk that answers every request after a fixed server-side delay.
/// `cargo test -p khitmee-desktop form_open_latency_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn form_open_latency_receipt() {
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        let server = SlowDesk::new(latency, reply);
        let mut cold_times = Vec::new();
        let mut warm_times = Vec::new();
        let mut cold_requests = 0;
        let mut warm_requests = 0;
        for _ in 0..5 {
            let before = server.routes().len();
            let (elapsed, cold) = open_form(&server, "SINV-00001", None);
            let cold = cold.unwrap().unwrap();
            cold_times.push(elapsed);
            cold_requests = server.routes().len() - before;
            let before = server.routes().len();
            let (elapsed, warm) = open_form(&server, "SINV-00002", Some(&cold));
            warm.unwrap().unwrap();
            warm_times.push(elapsed);
            warm_requests = server.routes().len() - before;
        }
        cold_times.sort();
        warm_times.sort();
        println!(
            "server latency {:>3} ms | first open median {:>4} ms ({} requests) | next document median {:>4} ms ({} requests) | peak in flight {}",
            latency.as_millis(),
            cold_times[2].as_millis(),
            cold_requests,
            warm_times[2].as_millis(),
            warm_requests,
            server.peak.load(Ordering::SeqCst),
        );
    }
}
