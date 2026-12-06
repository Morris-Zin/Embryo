//! `khitmee-edge`: Unified HTTP edge gateway, Frappe session/CSRF verifier,
//! fail-closed reverse proxy to single ERPNext Oracle (`backend:8000`),
//! bounded MariaDB pool, Tokio dirty-range scheduler, and hot-path router.

mod auth;
mod config;
mod metrics;
mod proxy;
mod router;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use khitmee_core::DirectLedgerEngine;
use khitmee_profit::DirectProfitEngine;
use khitmee_proto::{LedgerEngine, ProfitEngine, ReadEngine};
use khitmee_read::{DirectReadEngine, counter::CounterReadConfig};
use sqlx::mysql::MySqlPoolOptions;
use tracing_subscriber::EnvFilter;

use crate::config::EdgeConfig;
use crate::metrics::EdgeMetrics;
use crate::router::{AppState, build_router};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .json()
        .init();

    let config = Arc::new(EdgeConfig::from_env()?);

    let pool = MySqlPoolOptions::new()
        .max_connections(config.db_pool_max)
        .min_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(300))
        .connect_lazy(&config.db_url)?;

    let http_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(16)
        .timeout(Duration::from_secs(125))
        .build()?;

    let ledger: Arc<dyn LedgerEngine> = Arc::new(DirectLedgerEngine::new(
        pool.clone(),
        config.stock_lock_protocol,
    ));
    let mut read_cfg = CounterReadConfig::default();
    if let Ok(ep) = std::env::var("KHITMEE_PRINT_ENDPOINT") {
        read_cfg.print_endpoint = ep;
    }
    if let Ok(tok) = std::env::var("KHITMEE_PRINT_TOKEN") {
        read_cfg.print_token = tok;
    }
    if let Ok(bg) = std::env::var("KHITMEE_BACKGROUND_SALES") {
        read_cfg.background_sales_enabled = matches!(bg.trim(), "1" | "true" | "True");
    }
    read_cfg.redis_url = Some(config.redis_cache_url.clone());
    read_cfg.db_name = Some(config.db_name.clone());
    let read: Arc<dyn ReadEngine> = Arc::new(DirectReadEngine::with_config(pool.clone(), read_cfg));
    let profit: Arc<dyn ProfitEngine> = Arc::new(DirectProfitEngine::new(pool.clone()));
    let metrics = Arc::new(EdgeMetrics::default());

    // Lightweight Tokio background scheduler replacing the 96 MiB Python `scheduler` container.
    if config.scheduler_enabled {
        let sched_profit = Arc::clone(&profit);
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

    let state = AppState {
        config: Arc::clone(&config),
        pool,
        ledger,
        read,
        profit,
        http_client,
        metrics,
    };

    let app = build_router(state);
    tracing::info!(
        bind_addr = %config.bind_addr,
        site = %config.site_name,
        db_name = %config.db_name,
        redis_cache_url = %config.redis_cache_url,
        sites_dir = %config.sites_dir.display(),
        oracle_url = %config.oracle_url,
        db_pool_max = config.db_pool_max,
        "khitmee-edge starting"
    );

    let listener = tokio::net::TcpListener::bind(config.bind_addr).await?;
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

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
