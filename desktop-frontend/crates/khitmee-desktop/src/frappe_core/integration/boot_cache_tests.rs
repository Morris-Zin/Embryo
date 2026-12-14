use super::*;
use serde_json::json;
use std::time::{Duration, Instant};

#[path = "../slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

const USER: &str = "cashier@example.com";

fn boot() -> serde_json::Value {
    let docs = (0..4000)
        .map(|index| json!({"doctype": ":Company", "name": format!("Company {index}"), "default_currency": "MMK"}))
        .collect::<Vec<_>>();
    json!({"user": {"name": USER, "can_read": ["Sales Invoice"]}, "server_date": "2026-12-11",
        "workspaces": {"pages": [{"name": "Home", "title": "Home", "public": 1}]}, "docs": docs})
}

fn reply(route: &str) -> (&'static str, String) {
    let path = route.split_once(' ').map_or(route, |(_, path)| path);
    match path {
        "/app" => ("text/html", format!(
            "<script>frappe.csrf_token = \"csrf-1\";</script><script>frappe.boot = {};</script>", boot(),
        )),
        "/api/method/frappe.auth.get_logged_user" => ("application/json", json!({"message": USER}).to_string()),
        "/api/method/frappe.client.get_value" => ("application/json", json!({"message": {
            "number_format": "#,###.##", "date_format": "dd-mm-yyyy", "currency": "MMK",
        }}).to_string()),
        _ => ("application/json", json!({"message": {}}).to_string()),
    }
}

fn restore(server: &SlowDesk, sid: &str, defer_defaults: bool, path: &std::path::Path) -> (Duration, AuthenticatedSession) {
    let started = Instant::now();
    let user = crate::app_state::validate_sid(&server.url, sid).unwrap();
    let client = ErpClient::from_session_sid(&server.url, sid).unwrap().with_verified_username(&user);
    let info = SessionInfo { user, base_url: server.url.clone(), full_name: None, authenticated: true };
    let path = path.to_owned();
    let session = AuthenticatedSession::load_with_cache(client, info, defer_defaults, move |_| Some(path.clone()));
    (started.elapsed(), session)
}

fn app_requests(server: &SlowDesk) -> usize {
    server.routes().iter().filter(|route| route.as_str() == "GET /app").count()
}

#[test]
fn restore_reuses_the_boot_and_csrf_of_the_same_session_only() {
    let server = SlowDesk::new(Duration::ZERO, reply);
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("boot.json");

    let (_, cold) = restore(&server, "sid-1", true, &path);
    assert!(!cold.cached_boot);
    assert_eq!(cold.boot, Some(boot()));
    assert_eq!(app_requests(&server), 1);

    let (_, warm) = restore(&server, "sid-1", true, &path);
    assert!(warm.cached_boot);
    assert_eq!(warm.boot, cold.boot);
    assert_eq!(warm.client.csrf_token().as_deref(), Some("csrf-1"));
    assert_eq!(app_requests(&server), 1);

    let (_, other_session) = restore(&server, "sid-2", true, &path);
    assert!(!other_session.cached_boot);
    assert_eq!(other_session.boot, Some(boot()));
    assert_eq!(app_requests(&server), 2);

    let other_user = ErpClient::from_session_sid(&server.url, "sid-2").unwrap().with_verified_username("other@example.com");
    assert_eq!(super::super::route_cache::cached_boot(&other_user, Some(path.clone())), None);
    assert_eq!(other_user.csrf_token(), None);
}

/// Sign-in restore until the shell has its Desk boot (Home renders from its cached page at that point).
/// `cargo test -p khitmee-desktop boot_restore_latency_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn boot_restore_latency_receipt() {
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        for defer_defaults in [true, false] {
            let server = SlowDesk::new(latency, reply);
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("boot.json");
            restore(&server, "sid-1", defer_defaults, &path);
            let mut times = Vec::new();
            let mut requests = 0;
            for _ in 0..5 {
                let before = server.routes().len();
                let (elapsed, session) = restore(&server, "sid-1", defer_defaults, &path);
                assert_eq!(session.boot, Some(boot()));
                times.push(elapsed);
                requests = server.routes().len() - before;
            }
            times.sort();
            println!(
                "server latency {:>3} ms | {} | relaunch to boot median {:>4} ms ({} requests)",
                latency.as_millis(),
                if defer_defaults { "Home route" } else { "other route" },
                times[2].as_millis(),
                requests,
            );
        }
    }
}

#[test]
fn revalidated_boot_survives_form_round_row_wise_tax_overlay() {
    let stale = json!({"user": {"name": USER}, "sysdefaults": {"currency": "MMK"}});
    let mut current = stale.clone();
    current["sysdefaults"]["round_row_wise_tax"] = json!(1);
    assert!(boot_matches_ignoring_form_overlay(&current, &stale));
    let fresh = json!({"user": {"name": USER}, "sysdefaults": {"currency": "USD"}});
    let installed = carry_form_overlay(&current, fresh);
    assert_eq!(installed["sysdefaults"]["currency"], "USD");
    assert_eq!(installed["sysdefaults"]["round_row_wise_tax"], json!(1));
    let replaced = json!({"user": {"name": "other@example.com"}, "sysdefaults": {"currency": "MMK"}});
    assert!(!boot_matches_ignoring_form_overlay(&replaced, &stale));
}

#[test]
fn switching_named_dashboards_drops_the_previous_chart_choices() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
    let mut views = FrappeViewsController::new("Sales Invoice", today);
    adopt_named_dashboard_identity(&mut views, "Selling");
    views.dashboard.chart_choices.insert("Sales Trends".to_owned(), Default::default());
    adopt_named_dashboard_identity(&mut views, "Selling");
    assert!(views.dashboard.chart_choices.contains_key("Sales Trends"));
    adopt_named_dashboard_identity(&mut views, "Accounts");
    assert!(views.dashboard.chart_choices.is_empty());
    assert_eq!(views.dashboard.dashboard_name, "Accounts");
}
