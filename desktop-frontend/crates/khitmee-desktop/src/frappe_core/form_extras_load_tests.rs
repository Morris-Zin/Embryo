use super::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[path = "slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

const NAME: &str = "CUST-0001";
const TRANSACTIONS: [(&str, &[&str]); 7] = [
    ("Pre Sales", &["Opportunity", "Quotation"]),
    ("Orders", &["Sales Order", "Delivery Note", "Sales Invoice"]),
    ("Payments", &["Payment Entry", "Bank Account", "Dunning"]),
    ("Support", &["Issue", "Maintenance Visit", "Installation Note", "Warranty Claim"]),
    ("Projects", &["Project"]),
    ("Pricing", &["Pricing Rule"]),
    ("Subscriptions", &["Subscription"]),
];
const PARTY_FIELDS: [(&str, &str); 5] = [
    ("Payment Entry", "party"), ("Quotation", "party_name"), ("Opportunity", "party_name"),
    ("Bank Account", "party"), ("Subscription", "party"),
];

fn targets() -> impl Iterator<Item = &'static str> {
    TRANSACTIONS.iter().flat_map(|(_, items)| items.iter().copied())
}

fn customer_meta() -> Value {
    let transactions = TRANSACTIONS.iter().map(|(label, items)| {
        let fieldnames = items.iter()
            .filter_map(|item| PARTY_FIELDS.iter().find(|(target, _)| target == item))
            .map(|(target, field)| (target.to_string(), json!(field)))
            .collect::<serde_json::Map<_, _>>();
        json!({"label": label, "items": items, "fieldnames": fieldnames})
    }).collect::<Vec<_>>();
    json!({
        "name": "Customer", "doctype": "DocType", "image_field": "image",
        "__dashboard": {"fieldname": "customer", "heatmap": 1, "transactions": transactions},
        "fields": [
            {"fieldname": "customer_name", "fieldtype": "Data"},
            {"fieldname": "customer_group", "fieldtype": "Link", "options": "Customer Group"},
            {"fieldname": "territory", "fieldtype": "Link", "options": "Territory"},
            {"fieldname": "default_currency", "fieldtype": "Link", "options": "Currency"},
            {"fieldname": "image", "fieldtype": "Attach Image"},
            {"fieldname": "address_html", "fieldtype": "HTML"},
            {"fieldname": "contact_html", "fieldtype": "HTML"},
            {"fieldname": "credit_limits", "fieldtype": "Table", "options": "Customer Credit Limit"},
        ],
    })
}

fn metadata() -> Value {
    json!({"docs": [customer_meta(), {
        "name": "Customer Credit Limit", "doctype": "DocType", "istable": 1,
        "fields": [{"fieldname": "credit_limit", "fieldtype": "Currency", "options": "default_currency"}],
    }]})
}

fn document() -> Value {
    json!({
        "name": NAME, "doctype": "Customer", "customer_name": "Aung Traders", "customer_group": "CG-RETAIL",
        "territory": "TER-YGN", "default_currency": "USD", "image": "/files/aung.png",
        "credit_limits": [{"name": "CL-1", "credit_limit": 500}],
    })
}

fn boot() -> Value {
    let mut can_read = targets().collect::<Vec<_>>();
    can_read.push("Customer");
    json!({"user": {"can_read": can_read}, "link_title_doctypes": ["Customer Group", "Territory"], "sysdefaults": {}})
}

fn title_field(doctype: &str) -> &'static str {
    if doctype.ends_with("Customer Group") { "customer_group_name" } else { "territory_name" }
}

fn reply(route: &str, body: Option<&Value>) -> (&'static str, String) {
    let path = route.split_once(' ').map_or(route, |(_, path)| path);
    if path.starts_with("/files/") {
        return ("image/png", "avatar-bytes".into());
    }
    if path.starts_with("/api/resource/Currency/") {
        return ("application/json", json!({"data": {"name": "USD", "symbol": "$"}}).to_string());
    }
    let message = if path.contains("getdoctype") {
        let doctype = if path.ends_with("Customer Group") { "Customer Group" } else { "Territory" };
        json!({"docs": [{"name": doctype, "doctype": "DocType", "show_title_field_in_link": 1, "title_field": title_field(path)}]})
    } else if path.contains("reportview.get_count") {
        json!(body.map_or(3, |body| body["doctype"].as_str().unwrap_or_default().len()))
    } else if path.contains("reportview.get") {
        let title = if path.ends_with("Customer Group") { "Retail" } else { "Yangon" };
        json!({"keys": [title_field(path)], "values": [[title]]})
    } else if path.contains("get_open_count") {
        json!({"count": {"external_links_found": []}, "timeline_data": {"1764547200": 2}})
    } else if path.contains("form.load.getdoc") {
        json!({"docs": [{"name": NAME, "__onload": {"addr_list": [{"name": "ADDR-1"}], "contact_list": []}}]})
    } else {
        json!({})
    };
    ("application/json", json!({"message": message}).to_string())
}

fn route_only_reply(route: &str) -> (&'static str, String) {
    reply(route, None)
}

fn body_aware_desk() -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let route = line.trim_end().trim_end_matches(" HTTP/1.1").to_owned();
                let mut length = 0;
                while { line.clear(); reader.read_line(&mut line).unwrap() > 2 } {
                    if let Some((_, value)) = line.trim_end().split_once(':').filter(|(key, _)| key.eq_ignore_ascii_case("content-length")) {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice::<Value>(&body).ok();
                let route = match body.as_ref().and_then(|body| body["doctype"].as_str()) {
                    Some(doctype) if route.contains("getdoctype") || route.ends_with("reportview.get") => format!("{route} {doctype}"),
                    _ => route,
                };
                let (content_type, reply) = reply(&route, body.as_ref());
                let _ = write!(&stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{reply}", reply.len());
            });
        }
    });
    url
}

fn load(url: &str) -> (Duration, FormExtras, HashMap<String, String>) {
    let client = ErpClient::from_session_sid(url, "fixture-sid").unwrap();
    let (metadata, meta, document, boot) = (metadata(), customer_meta(), document(), boot());
    let started = Instant::now();
    let (extras, currencies) = load_form_extras(&client, "Customer", &metadata, &meta, &document, Some(&boot), &[], FormExtras::default());
    (started.elapsed(), extras, currencies)
}

#[test]
fn customer_form_extras_keep_counts_titles_onload_avatar_and_currency() {
    let (_, extras, currencies) = load(&body_aware_desk());
    let field = |target: &str| PARTY_FIELDS.iter().find(|(party, _)| *party == target).map_or("customer", |(_, field)| *field);
    let expected = targets().map(|target| ((target.to_owned(), field(target).to_owned()), target.len() as i64)).collect::<HashMap<_, _>>();
    assert_eq!(extras.connection_counts, expected);
    assert_eq!(extras.connection_activity, Some(json!({"count": {"external_links_found": []}, "timeline_data": {"1764547200": 2}})));
    assert_eq!(extras.link_titles.get("customer_group"), Some(&("CG-RETAIL".to_owned(), "Retail".to_owned())));
    assert_eq!(extras.link_titles.get("territory"), Some(&("TER-YGN".to_owned(), "Yangon".to_owned())));
    assert_eq!(extras.link_titles.len(), 2);
    assert_eq!(extras.onload, Some(json!({"addr_list": [{"name": "ADDR-1"}], "contact_list": []})));
    assert_eq!(extras.avatar_bytes, b"avatar-bytes");
    assert_eq!(extras.received_sales_order_items, None);
    assert!(!extras.can_unreconcile);
    assert_eq!(currencies, HashMap::from([("USD".to_owned(), "$".to_owned())]));
}

/// Same-machine before/after receipt for a Customer form's side panels and dashboard counts
/// against a Desk that answers every request after a fixed server-side delay.
/// `cargo test -p khitmee-desktop customer_form_extras_latency_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn customer_form_extras_latency_receipt() {
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        let server = SlowDesk::new(latency, route_only_reply);
        let mut times = Vec::new();
        let mut requests = 0;
        for _ in 0..5 {
            let before = server.routes().len();
            let (elapsed, extras, _) = load(&server.url);
            assert_eq!(extras.connection_counts.len(), targets().count());
            times.push(elapsed);
            requests = server.routes().len() - before;
        }
        times.sort();
        println!(
            "server latency {:>3} ms | form extras median {:>4} ms ({} requests) | peak in flight {}",
            latency.as_millis(),
            times[2].as_millis(),
            requests,
            server.peak.load(Ordering::SeqCst),
        );
    }
}
