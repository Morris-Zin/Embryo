use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::response::Response;
use axum::routing::any;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use khitmee_core::DirectLedgerEngine;
use khitmee_profit::DirectProfitEngine;
use khitmee_proto::StockLockProtocol;
use khitmee_read::DirectReadEngine;
use serde_json::{Value, json};
use sqlx::mysql::MySqlPoolOptions;

use crate::config::EdgeConfig;
use crate::metrics::EdgeMetrics;
use crate::router::{AppState, build_router, extract_frappe_params, parse_submit_sale};

struct CountingAllocator;

static ALLOCATION_TRACKING: AtomicUsize = AtomicUsize::new(0);
static ALLOCATION_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOCATION_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && ALLOCATION_TRACKING.load(Ordering::Relaxed) == 1 {
            ALLOCATION_COUNT.fetch_add(1, Ordering::Relaxed);
            ALLOCATION_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[global_allocator]
static GLOBAL_ALLOCATOR: CountingAllocator = CountingAllocator;

fn measure_allocations(iterations: usize, mut f: impl FnMut()) -> (usize, usize) {
    for _ in 0..64 {
        f();
    }
    ALLOCATION_COUNT.store(0, Ordering::Relaxed);
    ALLOCATION_BYTES.store(0, Ordering::Relaxed);
    ALLOCATION_TRACKING.store(1, Ordering::Relaxed);
    for _ in 0..iterations {
        f();
    }
    ALLOCATION_TRACKING.store(0, Ordering::Relaxed);
    (
        ALLOCATION_COUNT.swap(0, Ordering::Relaxed),
        ALLOCATION_BYTES.swap(0, Ordering::Relaxed),
    )
}

#[test]
#[ignore = "performance receipt; run explicitly"]
fn parameter_parser_allocation_receipt() {
    let iterations = std::env::var("EDGE_BENCH_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000);
    let uri: Uri = "/api/method/khitmee_ops.api.vouchers.submit_sale?warehouse=Shop+1+-+KMD"
        .parse()
        .unwrap();
    let mut form_headers = HeaderMap::new();
    form_headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    let form_body = Bytes::from(
        "client_voucher_id=KV-2026-000123&warehouse=Shop+1+-+KMD&customer=KM-CUST-0001&price_list=Standard+Selling&payment_mode=Cash&items=%5B%7B%22item_code%22%3A%22KM-00001%22%2C%22qty%22%3A2%2C%22uom%22%3A%22Nos%22%7D%2C%7B%22item_code%22%3A%22KM-00002%22%2C%22qty%22%3A1%7D%5D",
    );
    let (form_extract_count, form_extract_bytes) = measure_allocations(iterations, || {
        let params = extract_frappe_params(&uri, &form_headers, &form_body);
        std::hint::black_box(&params);
    });
    let (form_count, form_bytes) = measure_allocations(iterations, || {
        let params = extract_frappe_params(&uri, &form_headers, &form_body);
        let parsed = parse_submit_sale(&params);
        std::hint::black_box(&parsed);
    });

    let mut json_headers = HeaderMap::new();
    json_headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let json_body = Bytes::from(
        r#"{"client_voucher_id":"KV-2026-000123","warehouse":"Shop 1 - KMD","customer":"KM-CUST-0001","price_list":"Standard Selling","payment_mode":"Cash","items":[{"item_code":"KM-00001","qty":2,"uom":"Nos"},{"item_code":"KM-00002","qty":1}]}"#,
    );
    let (json_extract_count, json_extract_bytes) = measure_allocations(iterations, || {
        let params = extract_frappe_params(&uri, &json_headers, &json_body);
        std::hint::black_box(&params);
    });
    let (json_count, json_bytes) = measure_allocations(iterations, || {
        let params = extract_frappe_params(&uri, &json_headers, &json_body);
        let parsed = parse_submit_sale(&params);
        std::hint::black_box(&parsed);
    });

    println!(
        "edge_parser_allocation_receipt={}",
        json!({
            "iterations": iterations,
            "form_submit_sale": {
                "extract_allocations_per_iteration": form_extract_count as f64 / iterations as f64,
                "extract_allocated_bytes_per_iteration": form_extract_bytes as f64 / iterations as f64,
                "full_parse_allocations_per_iteration": form_count as f64 / iterations as f64,
                "full_parse_allocated_bytes_per_iteration": form_bytes as f64 / iterations as f64,
            },
            "json_submit_sale": {
                "extract_allocations_per_iteration": json_extract_count as f64 / iterations as f64,
                "extract_allocated_bytes_per_iteration": json_extract_bytes as f64 / iterations as f64,
                "full_parse_allocations_per_iteration": json_count as f64 / iterations as f64,
                "full_parse_allocated_bytes_per_iteration": json_bytes as f64 / iterations as f64,
            }
        })
    );
}

#[test]
#[ignore = "differential receipt; run explicitly"]
fn parameter_parser_semantics_receipt() {
    let cases: Vec<(&str, &str, Option<&str>, Vec<u8>)> = vec![
        (
            "query_decoding",
            "/api/method/x?dup=first&dup=last&bad=%ff%xx%25+&plus=a+b&encoded=%E2%82%AC",
            None,
            Vec::new(),
        ),
        (
            "form_decoding",
            "/api/method/x?query=first&shared=query",
            Some("application/x-www-form-urlencoded"),
            b"shared=body&plus=a+b&bad=%ff%xx%25+&empty=&novalue".to_vec(),
        ),
        (
            "uppercase_content_type",
            "/api/method/x",
            Some("APPLICATION/X-WWW-FORM-URLENCODED; CHARSET=UTF-8"),
            b"a=b+c".to_vec(),
        ),
        (
            "json_body",
            "/api/method/x?shared=query",
            Some("application/json"),
            br#"{"shared":"body","nested":{"a":1},"flag":true,"number":2.5}"#.to_vec(),
        ),
        (
            "heuristic_json_without_content_type",
            "/api/method/x",
            None,
            br#"{"heuristic":true}"#.to_vec(),
        ),
        (
            "empty_content_type_form",
            "/api/method/x",
            None,
            b"x=a+b".to_vec(),
        ),
        (
            "invalid_json",
            "/api/method/x?query=kept",
            Some("application/json"),
            b"{bad".to_vec(),
        ),
        (
            "invalid_utf8_form",
            "/api/method/x?query=kept",
            Some("application/x-www-form-urlencoded"),
            vec![b'a', b'=', 0xff],
        ),
    ];
    let mut output = serde_json::Map::new();
    for (name, uri, content_type, body) in cases {
        let uri: Uri = uri.parse().unwrap();
        let mut headers = HeaderMap::new();
        if let Some(content_type) = content_type {
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_str(content_type).unwrap(),
            );
        }
        let params = extract_frappe_params(&uri, &headers, &Bytes::from(body));
        output.insert(name.to_string(), Value::Object(params));
    }
    println!(
        "edge_parser_semantics_receipt={}",
        Value::Object(output)
    );
}

fn bench_state(oracle_url: String) -> AppState {
    let pool = MySqlPoolOptions::new()
        .connect_lazy("mysql://u:p@127.0.0.1:3306/db")
        .unwrap();
    let cfg = Arc::new(EdgeConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        edge_socket: None,
        site_name: "bench-loadtest.localhost".to_string(),
        db_name: "db".to_string(),
        db_url: "mysql://u:p@127.0.0.1:3306/db".to_string(),
        db_socket: None,
        redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
        oracle_url,
        sites_dir: std::path::PathBuf::from("."),
        db_pool_max: 4,
        db_scan_pool_max: 1,
        db_maintenance_pool_max: 3,
        stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
        ignore_csrf: false,
        scheduler_enabled: false,
        scheduler_only: false,
        scheduler_interval_secs: 60,
        parity_internal_enabled: false,
        parity_token: None,
        max_body_bytes: 1024 * 1024,
        search_only: false,
        oracle_report_permits: 1,
        oracle_report_queue: 1,
        oracle_report_queue_timeout_secs: 30,
        oracle_stock_write_permits: 1,
        oracle_stock_write_queue: 8,
        oracle_stock_write_queue_timeout_secs: 30,
        stock_coordination_ms: 0,
        oracle_admission_retry_after_secs: 5,
    });
    AppState {
        oracle_admission: Arc::new(crate::oracle_admission::OracleAdmission::from_config(&cfg)),
        config: cfg,
        pool: pool.clone(),
        scan_pool: pool.clone(),
        ledger: Arc::new(DirectLedgerEngine::new(
            pool.clone(),
            StockLockProtocol::Legacy,
        )),
        read: Arc::new(DirectReadEngine::new(pool.clone())),
        profit: Arc::new(DirectProfitEngine::new(pool)),
        http_client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .tcp_nodelay(true)
            .pool_max_idle_per_host(8)
            .build()
            .unwrap(),
        metrics: Arc::new(EdgeMetrics::default()),
        db_transport: "tcp",
    }
}

fn latency_summary(mut samples_ms: Vec<f64>) -> Value {
    samples_ms.sort_by(f64::total_cmp);
    let len = samples_ms.len();
    let pick = |p: f64| samples_ms[((len - 1) as f64 * p).round() as usize];
    json!({
        "mean_ms": samples_ms.iter().sum::<f64>() / len as f64,
        "p50_ms": pick(0.50),
        "p95_ms": pick(0.95),
        "min_ms": samples_ms[0],
        "max_ms": samples_ms[len - 1],
    })
}

fn fragmented_reqwest_body(body: &Bytes, chunk_size: usize) -> reqwest::Body {
    reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::with_capacity(
        std::io::Cursor::new(body.clone()),
        chunk_size,
    ))
}

async fn measure_proxy_case(
    client: &reqwest::Client,
    edge_base: &str,
    method: Method,
    path: &str,
    body: Bytes,
    fragment_chunk_size: Option<usize>,
    iterations: usize,
) -> Value {
    let build_request = |i: usize| {
        let mut builder = client
            .request(method.clone(), format!("{edge_base}{path}"))
            .header(
                http::header::COOKIE,
                "sid=0123456789abcdef0123456789abcdef; system_user=yes; full_name=Cashier",
            )
            .header("x-frappe-site-name", "bench-loadtest.localhost")
            .header("x-frappe-csrf-token", "0123456789abcdef0123456789abcdef")
            .header("x-k6-request-id", format!("bench-{i}"))
            .header("x-k6-endpoint-class", "proxy")
            .header(http::header::ACCEPT, "application/json");
        if !body.is_empty() {
            builder = builder.header(http::header::CONTENT_TYPE, "application/json");
            builder = if let Some(chunk_size) = fragment_chunk_size {
                builder
                    .header(http::header::CONTENT_LENGTH, body.len().to_string())
                    .body(fragmented_reqwest_body(&body, chunk_size))
            } else {
                builder.body(body.clone())
            };
        }
        builder.build().unwrap()
    };

    for i in 0..32 {
        let resp = client.execute(build_request(i)).await.unwrap();
        std::hint::black_box(resp.bytes().await.unwrap());
    }
    let mut samples = Vec::with_capacity(iterations);
    for i in 0..iterations {
        let request = build_request(i);
        let started = Instant::now();
        let resp = client.execute(request).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.bytes().await.unwrap();
        std::hint::black_box(bytes);
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    latency_summary(samples)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "performance receipt; run explicitly"]
async fn direct_proxy_tcp_latency_receipt() {
    let mock_oracle = Router::new().fallback(any(|body: Bytes| async move {
        std::hint::black_box(body.len());
        Response::builder()
            .status(StatusCode::OK)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::CACHE_CONTROL, "private, no-store")
            .header("x-oracle-upstream", "mock")
            .body(Body::from(r#"{"message":{"ok":true}}"#))
            .unwrap()
    }));
    let oracle_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let oracle_addr = oracle_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(oracle_listener, mock_oracle).await.unwrap();
    });

    let state = bench_state(format!("http://{oracle_addr}"));
    let edge_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge_addr = edge_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(edge_listener, build_router(state))
            .await
            .unwrap();
    });

    let client = reqwest::Client::builder()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(8)
        .build()
        .unwrap();
    let edge_base = format!("http://{edge_addr}");
    let iterations = std::env::var("EDGE_BENCH_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);

    let get_summary = measure_proxy_case(
        &client,
        &edge_base,
        Method::GET,
        "/api/resource/Item/KM-00001?fields=%5B%22name%22%2C%22item_name%22%5D&limit_page_length=20",
        Bytes::new(),
        None,
        iterations,
    )
    .await;

    let small_body = Bytes::from(
        r#"{"doctype":"Sales Invoice","name":"SINV-2026-00001","fieldname":{"custom_counter_status":"parked"},"value":"parked"}"#,
    );
    let small_summary = measure_proxy_case(
        &client,
        &edge_base,
        Method::POST,
        "/api/method/frappe.client.set_value",
        small_body,
        None,
        iterations,
    )
    .await;

    let mut large_doc = String::with_capacity(64 * 1024 + 256);
    large_doc.push_str(r#"{"doctype":"Sales Invoice","customer":"KM-CUST-0001","items":["#);
    while large_doc.len() < 64 * 1024 {
        large_doc.push_str(
            r#"{"item_code":"KM-00001","qty":2,"rate":19.99,"uom":"Nos","description":"counter sale line with realistic textual payload"},"#,
        );
    }
    large_doc.push_str(r#"{"item_code":"KM-00002","qty":1}]}"#);
    let large_body_len = large_doc.len();
    let large_summary = measure_proxy_case(
        &client,
        &edge_base,
        Method::POST,
        "/api/method/frappe.client.insert",
        Bytes::from(large_doc),
        Some(8 * 1024),
        iterations / 2,
    )
    .await;

    println!(
        "edge_direct_proxy_tcp_latency_receipt={}",
        json!({
            "os": std::env::consts::OS,
            "transport": "tcp-loopback",
            "iterations": iterations,
            "get_resource_item": get_summary,
            "post_small_json": small_summary,
            "post_large_json": {
                "body_bytes": large_body_len,
                "client_chunk_bytes": 8192,
                "latency": large_summary,
            },
        })
    );
}
