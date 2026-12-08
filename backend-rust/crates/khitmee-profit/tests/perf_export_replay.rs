//! Opt-in file replay on the isolated acceptance fixture. No enqueue, publication or DB writes.
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use khitmee_profit::ProfitConfig;
use khitmee_profit::export::stream_export_to_tmp;
use khitmee_profit::invoice_detail::parse_invoice_filters;
use serde_json::{Value, json};
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};

#[tokio::test]
#[ignore = "requires isolated khitmee-perf fixture, site config and fresh private output mount"]
async fn emit_cold_and_warm_csv_for_independent_comparison() {
    let config: Value = serde_json::from_slice(&fs::read("/fixture/site_config.json").unwrap()).unwrap();
    let db = config["db_name"].as_str().unwrap();
    assert_eq!(db, "_a540a3a0df36f60d", "not the measured export fixture");
    let pool = MySqlPoolOptions::new()
        .max_connections(2)
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET SESSION TRANSACTION READ ONLY").execute(c).await?;
            Ok(())
        }))
        .connect_with(MySqlConnectOptions::new()
            .host("khitmee-perf-db-1")
            .username(config["db_user"].as_str().unwrap_or(db))
            .password(config["db_password"].as_str().unwrap())
            .database(db))
        .await.unwrap();
    let filters = json!({
        "group_by": "Invoice", "company": "Khit Me Distribution",
        "from_date": "2025-11-27", "to_date": "2026-11-26"
    });
    let filters = parse_invoice_filters(filters.as_object().unwrap(), false).unwrap().unwrap();
    let output = Path::new("/evidence/replay");
    fs::create_dir(output).expect("must use a fresh evidence directory");
    let (segments, arms): (_, &[&str]) = if std::env::var_os("KHITMEE_REPLAY_RETAINED_SEGMENTS").is_some() {
        let segments = Path::new("/fixture/segments");
        assert!(fs::read_dir(segments).unwrap().any(|e| e.is_ok()));
        (segments.to_owned(), &["warm-1", "warm-2", "warm-3"])
    } else {
        (output.join("segments"), &["cold", "warm"])
    };
    let cfg = ProfitConfig {
        segment_dir_override: Some(segments),
        ..Default::default()
    };
    for arm in arms {
        let path = output.join(format!("{arm}.csv"));
        let started = Instant::now();
        let count = stream_export_to_tmp(&pool, &cfg, "bench-loadtest.localhost", &filters,
            &path, &AtomicBool::new(false)).await.unwrap();
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        assert_eq!(count, 1_346_850);
        fs::write(output.join(format!("{arm}.json")),
            serde_json::to_vec(&json!({"arm":arm, "rows":count, "stream_ns":elapsed_ns})).unwrap()).unwrap();
    }
}
