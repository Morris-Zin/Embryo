//! `khitmee-edge`: Unified HTTP edge gateway, Frappe session/CSRF verifier,
//! fail-closed reverse proxy to single ERPNext Oracle (`backend:8000`),
//! Unix-domain-socket + TCP MariaDB pool (`REPEATABLE-READ` set in `after_connect`),
//! dual Unix-socket + TCP_NODELAY Axum listener, Tokio dirty-range scheduler, and hot-path router.

mod auth;
mod config;
mod metrics;
mod oracle_admission;
mod proxy;
mod router;
#[cfg(test)]
mod router_bench;

use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::serve::ListenerExt;
use khitmee_core::DirectLedgerEngine;
use khitmee_profit::DirectProfitEngine;
use khitmee_proto::{LedgerEngine, ProfitEngine, ReadEngine};
use khitmee_read::{DirectReadEngine, counter::CounterReadConfig};
use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};
use sqlx::{Executor, MySqlPool};
use tracing_subscriber::EnvFilter;

use crate::config::EdgeConfig;
use crate::metrics::EdgeMetrics;
use crate::oracle_admission::OracleAdmission;
use crate::router::{AppState, build_router};

async fn build_mysql_connect_options(config: &EdgeConfig) -> anyhow::Result<(MySqlConnectOptions, &'static str)> {
    #[allow(unused_mut)]
    let mut opts = MySqlConnectOptions::from_str(&config.db_url)?
        .statement_cache_capacity(128);

    #[cfg(unix)]
    if let Some(sock_path) = config.db_socket.as_ref() {
        // Wait briefly for MariaDB to create the shared tmpfs socket during parallel container startup.
        for _ in 0..25 {
            if sock_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if sock_path.exists() {
            opts = opts.socket(sock_path);
            return Ok((opts, "unix"));
        }
        tracing::warn!(
            socket = %sock_path.display(),
            "KHITMEE_DB_SOCKET not found after startup wait; falling back to TCP"
        );
    }

    Ok((opts, "tcp"))
}

fn db_pool(connect_opts: MySqlConnectOptions, limit: u32, search_only_sessions: bool) -> MySqlPool {
    MySqlPoolOptions::new()
        .max_connections(limit)
        .min_connections(limit.min(4))
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(300))
        .after_connect(move |conn, _meta| {
            Box::pin(async move {
                conn.execute("SET SESSION transaction_isolation = 'REPEATABLE-READ'")
                    .await?;
                if search_only_sessions {
                    conn.execute("SET SESSION TRANSACTION READ ONLY").await?;
                }
                Ok(())
            })
        })
        .connect_lazy_with(connect_opts)
}

fn db_pools(
    config: &EdgeConfig,
    connect_opts: MySqlConnectOptions,
    reserve_counter: bool,
) -> (MySqlPool, MySqlPool) {
    if reserve_counter
        && config.db_pool_max >= 3
        && !config.search_only
        && !config.scheduler_only
        && !config.scheduler_enabled
    {
        let counter_limit = (config.db_pool_max / 3).max(1);
        let counter = db_pool(connect_opts.clone(), counter_limit, false);
        let general = db_pool(connect_opts, config.db_pool_max - counter_limit, false);
        (general, counter)
    } else {
        let shared = db_pool(connect_opts, config.db_pool_max, config.search_only);
        (shared.clone(), shared)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .json()
        .init();

    let config = Arc::new(EdgeConfig::from_env()?);
    let (connect_opts, db_transport) = build_mysql_connect_options(&config).await?;
    let scan_pool = db_pool(connect_opts.clone(), config.db_scan_pool_max, false);
    let maintenance_pool = db_pool(connect_opts.clone(), config.db_maintenance_pool_max, false);
    let (pool, counter_pool) = db_pools(
        &config,
        connect_opts,
        config::env_bool("KHITMEE_DB_COUNTER_RESERVE").unwrap_or(false),
    );

    let http_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .pool_max_idle_per_host(32)
        .timeout(Duration::from_secs(125))
        .build()?;

    let ledger: Arc<dyn LedgerEngine> = Arc::new(
        DirectLedgerEngine::new(pool.clone(), config.stock_lock_protocol)
            .with_fastpath_bin_first(config.fastpath_bin_first),
    );
    let mut read_cfg = CounterReadConfig::default();
    if let Ok(ep) = std::env::var("KHITMEE_PRINT_ENDPOINT") {
        read_cfg.print_endpoint = ep;
    }
    if let Ok(tok) = std::env::var("KHITMEE_PRINT_TOKEN") {
        read_cfg.print_token = tok;
    }
    read_cfg.background_sales_enabled = config.background_sales_enabled;
    read_cfg.redis_url = Some(config.redis_cache_url.clone());
    read_cfg.db_name = Some(config.db_name.clone());
    let read: Arc<dyn ReadEngine> = Arc::new(DirectReadEngine::with_config(
        counter_pool.clone(),
        read_cfg,
    ));
    let profit: Arc<dyn ProfitEngine> = Arc::new(DirectProfitEngine::new(scan_pool.clone()));
    let scheduler_profit: Arc<dyn ProfitEngine> = Arc::new(DirectProfitEngine::new(maintenance_pool));
    let metrics = Arc::new(EdgeMetrics::default());

    if config.scheduler_only {
        let liveness_router = axum::Router::new().route(
            "/livez",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "status": "ok",
                    "service": "khitmee-scheduler",
                }))
            }),
        );
        let liveness_listener = tokio::net::TcpListener::bind(config.bind_addr)
            .await
            .map_err(|err| {
                anyhow::anyhow!(
                    "failed to bind scheduler liveness listener on {}: {err}",
                    config.bind_addr
                )
            })?;
        let liveness_task = tokio::spawn(async move {
            if let Err(err) = axum::serve(liveness_listener, liveness_router)
                .with_graceful_shutdown(shutdown_signal())
                .await
            {
                tracing::error!(error = %err, "scheduler liveness server error");
            }
        });
        let mut ticker = tokio::time::interval(Duration::from_secs(config.scheduler_interval_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tracing::info!(
            bind_addr = %config.bind_addr,
            interval_secs = config.scheduler_interval_secs,
            "khitmee-edge scheduler-only loop listening"
        );
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    metrics.scheduler_ticks_total.fetch_add(1, Ordering::Relaxed);
                    if let Err(err) = scheduler_profit.tick_dirty_rebuilder().await {
                        tracing::warn!(error = %err, "scheduler dirty-rebuilder tick failed");
                    }
                }
                _ = shutdown_signal() => break,
            }
        }
        liveness_task.abort();
        return Ok(());
    }

    // Lightweight Tokio background scheduler replacing the 96 MiB Python `scheduler` container.
    if config.scheduler_enabled {
        let sched_profit = Arc::clone(&scheduler_profit);
        let sched_metrics = Arc::clone(&metrics);
        let interval_secs = config.scheduler_interval_secs;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                sched_metrics
                    .scheduler_ticks_total
                    .fetch_add(1, Ordering::Relaxed);
                if let Err(err) = sched_profit.tick_dirty_rebuilder().await {
                    tracing::warn!(error = %err, "scheduler dirty-rebuilder tick failed");
                }
            }
        });
    }

    let counter_pool_max = counter_pool.options().get_max_connections();
    let state = AppState {
        config: Arc::clone(&config),
        pool: counter_pool,
        scan_pool,
        ledger,
        read,
        profit,
        http_client,
        metrics,
        oracle_admission: Arc::new(OracleAdmission::from_config(&config)),
        db_transport,
    };

    let app = build_router(state);

    // Optional Unix domain socket listener for zero-TCP Nginx <-> khitmee-edge transport (#94).
    #[cfg(unix)]
    let unix_task = if let Some(sock_path) = config.edge_socket.clone() {
        if let Some(parent) = sock_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::remove_file(&sock_path);
        match tokio::net::UnixListener::bind(&sock_path) {
            Ok(uds_listener) => {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::env::var("KHITMEE_EDGE_SOCKET_MODE")
                    .ok()
                    .and_then(|raw| u32::from_str_radix(raw.trim().trim_start_matches("0o"), 8).ok())
                    .unwrap_or(0o660);
                let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(mode));
                let uds_app = app.clone();
                let cleanup_path = sock_path.clone();
                tracing::info!(edge_socket = %sock_path.display(), "khitmee-edge unix socket listening");
                Some(tokio::spawn(async move {
                    if let Err(err) = axum::serve(uds_listener, uds_app)
                        .with_graceful_shutdown(shutdown_signal())
                        .await
                    {
                        tracing::error!(error = %err, "unix socket server error");
                    }
                    let _ = std::fs::remove_file(&cleanup_path);
                }))
            }
            Err(err) => {
                tracing::warn!(
                    edge_socket = %sock_path.display(),
                    error = %err,
                    "failed to bind KHITMEE_EDGE_SOCKET; continuing with TCP only"
                );
                None
            }
        }
    } else {
        None
    };

    tracing::info!(
        bind_addr = %config.bind_addr,
        edge_socket = ?config.edge_socket,
        site = %config.site_name,
        db_name = %config.db_name,
        db_transport = db_transport,
        redis_cache_url = %config.redis_cache_url,
        sites_dir = %config.sites_dir.display(),
        oracle_url = %config.oracle_url,
        db_pool_max = config.db_pool_max,
        counter_pool_max,
        scan_pool_max = config.db_scan_pool_max,
        maintenance_pool_max = config.db_maintenance_pool_max,
        "khitmee-edge starting"
    );

    let listener = tokio::net::TcpListener::bind(config.bind_addr)
        .await?
        .tap_io(|tcp_stream| {
            let _ = tcp_stream.set_nodelay(true);
        });
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    #[cfg(unix)]
    if let Some(handle) = unix_task {
        let _ = handle.await;
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("khitmee-edge shutting down gracefully");
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_proto::StockLockProtocol;
    use std::path::PathBuf;

    fn test_config() -> EdgeConfig {
        EdgeConfig {
            bind_addr: "127.0.0.1:8088".parse().unwrap(),
            edge_socket: None,
            db_socket: None,
            site_name: "bench-loadtest.localhost".to_string(),
            sites_dir: PathBuf::from("/tmp/sites"),
            db_url: "mysql://user:pass@127.0.0.1:3306/test_db".to_string(),
            db_name: "test_db".to_string(),
            db_pool_max: 8,
            db_scan_pool_max: 1,
            db_maintenance_pool_max: 3,
            oracle_url: "http://127.0.0.1:8000".to_string(),
            redis_cache_url: "redis://127.0.0.1:6379/0".to_string(),
            stock_lock_protocol: StockLockProtocol::Legacy,
            fastpath_bin_first: false,
            background_sales_enabled: false,
            scheduler_enabled: false,
            scheduler_only: false,
            scheduler_interval_secs: 60,
            ignore_csrf: false,
            parity_internal_enabled: false,
            parity_token: None,
            max_body_bytes: 50 * 1024 * 1024,
            search_only: false,
            oracle_report_permits: 1,
            oracle_report_queue: 1,
            oracle_report_queue_timeout_secs: 30,
            oracle_stock_write_permits: 1,
            oracle_stock_write_queue: 8,
            oracle_stock_write_queue_timeout_secs: 30,
            stock_coordination_ms: 0,
            oracle_admission_retry_after_secs: 5,
        }
    }

    #[tokio::test]
    async fn counter_reservation_shares_or_partitions_the_connection_budget() {
        let mut cfg = test_config();
        cfg.db_pool_max = 3;
        let (general, counter) = db_pools(&cfg, MySqlConnectOptions::new(), true);
        assert_eq!(general.options().get_max_connections(), 2);
        assert_eq!(counter.options().get_max_connections(), 1);
        general.close().await;
        assert!(!counter.is_closed());

        cfg.db_pool_max = 6;
        let (general6, counter6) = db_pools(&cfg, MySqlConnectOptions::new(), true);
        assert_eq!(general6.options().get_max_connections(), 4);
        assert_eq!(counter6.options().get_max_connections(), 2);
        general6.close().await;
        assert!(!counter6.is_closed());

        for (limit, enabled, search_only, scheduler_only, scheduler_enabled) in [
            (3, false, false, false, false),
            (2, true, false, false, false),
            (3, true, true, false, false),
            (3, true, false, true, true),
            (3, true, false, false, true),
        ] {
            cfg.db_pool_max = limit;
            cfg.search_only = search_only;
            cfg.scheduler_only = scheduler_only;
            cfg.scheduler_enabled = scheduler_enabled;
            let (general, counter) = db_pools(&cfg, MySqlConnectOptions::new(), enabled);
            assert_eq!(general.options().get_max_connections(), limit);
            general.close().await;
            assert!(counter.is_closed());
        }
    }

    #[tokio::test]
    async fn mysql_connect_options_defaults_to_tcp_without_socket() {
        let cfg = test_config();
        let (_opts, transport) = build_mysql_connect_options(&cfg).await.unwrap();
        assert_eq!(transport, "tcp");
    }
}
