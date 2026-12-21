//! Runtime configuration loader for `khitmee-edge`.
//!
//! Supports explicit environment variables (`KHITMEE_DB_URL`, etc.) AND automatic
//! Frappe `site_config.json` + `common_site_config.json` discovery inside
//! `/home/frappe/frappe-bench/sites` so Docker deployments need zero duplicate secrets.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use khitmee_proto::StockLockProtocol;
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct EdgeConfig {
    pub bind_addr: SocketAddr,
    pub edge_socket: Option<PathBuf>,
    pub site_name: String,
    pub db_name: String,
    pub db_url: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub db_socket: Option<PathBuf>,
    pub redis_cache_url: String,
    pub oracle_url: String,
    pub sites_dir: PathBuf,
    pub db_pool_max: u32,
    pub db_scan_pool_max: u32,
    pub db_maintenance_pool_max: u32,
    pub stock_lock_protocol: StockLockProtocol,
    pub fastpath_bin_first: bool,
    pub background_sales_enabled: bool,
    pub ignore_csrf: bool,
    pub scheduler_enabled: bool,
    pub scheduler_only: bool,
    pub scheduler_interval_secs: u64,
    pub parity_internal_enabled: bool,
    pub parity_token: Option<String>,
    pub max_body_bytes: usize,
    pub search_only: bool,
    pub oracle_report_permits: usize,
    pub oracle_report_queue: usize,
    pub oracle_report_queue_timeout_secs: u64,
    pub oracle_stock_write_permits: usize,
    pub oracle_stock_write_queue: usize,
    pub oracle_stock_write_queue_timeout_secs: u64,
    pub stock_coordination_ms: u64,
    pub oracle_admission_retry_after_secs: u64,
}

impl EdgeConfig {
    pub fn from_env() -> Result<Self> {
        let bind_addr: SocketAddr = std::env::var("KHITMEE_EDGE_BIND")
            .unwrap_or_else(|_| "0.0.0.0:8088".to_string())
            .parse()
            .context("invalid KHITMEE_EDGE_BIND")?;

        let site_name = std::env::var("KHITMEE_SITE_NAME")
            .or_else(|_| std::env::var("SITE_NAME"))
            .unwrap_or_else(|_| "bench-loadtest.localhost".to_string());

        let sites_dir = PathBuf::from(
            std::env::var("KHITMEE_SITES_DIR")
                .unwrap_or_else(|_| "/home/frappe/frappe-bench/sites".to_string()),
        );

        let common_cfg = read_json_file(&sites_dir.join("common_site_config.json"));
        let site_cfg = read_json_file(&sites_dir.join(&site_name).join("site_config.json"));

        let db_name = std::env::var("KHITMEE_DB_NAME")
            .ok()
            .or_else(|| json_str(&site_cfg, "db_name"))
            .unwrap_or_else(|| "khitmee".to_string());

        let db_url = match std::env::var("KHITMEE_DB_URL") {
            Ok(url) if !url.trim().is_empty() => url,
            _ => build_db_url_from_site_config(&common_cfg, &site_cfg, &db_name),
        };

        let db_socket = std::env::var("KHITMEE_DB_SOCKET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let edge_socket = std::env::var("KHITMEE_EDGE_SOCKET")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let redis_cache_url = std::env::var("KHITMEE_REDIS_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| json_str(&site_cfg, "redis_cache"))
            .or_else(|| json_str(&common_cfg, "redis_cache"))
            .unwrap_or_else(|| "redis://redis-cache:6379/0".to_string());

        let oracle_url = std::env::var("KHITMEE_ORACLE_URL")
            .unwrap_or_else(|_| "http://backend:8000".to_string())
            .trim_end_matches('/')
            .to_string();

        let db_pool_max = std::env::var("KHITMEE_DB_POOL_MAX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(16u32)
            .clamp(2, 64);
        let db_scan_pool_max = std::env::var("KHITMEE_DB_SCAN_POOL_MAX")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1u32)
            .clamp(1, 8);
        let db_maintenance_pool_max =
            parse_db_maintenance_pool_max(std::env::var("KHITMEE_DB_MAINTENANCE_POOL_MAX").ok());

        let lock_proto_str = std::env::var("KHITMEE_STOCK_LOCK_PROTOCOL")
            .ok()
            .or_else(|| json_str(&site_cfg, "khitmee_stock_lock_protocol"));
        let stock_lock_protocol = StockLockProtocol::from_config_str(lock_proto_str.as_deref());
        let fastpath_bin_first = env_bool("KHITMEE_EDGE_FASTPATH_BIN_FIRST")
            .unwrap_or_else(|| json_truthy(&site_cfg, "khitmee_edge_fastpath_bin_first"));
        let background_sales_enabled = env_bool("KHITMEE_BACKGROUND_SALES")
            .unwrap_or_else(|| json_truthy(&site_cfg, "khitmee_background_sales"));

        let ignore_csrf = env_bool("KHITMEE_IGNORE_CSRF")
            .unwrap_or_else(|| json_truthy(&site_cfg, "ignore_csrf") || json_truthy(&common_cfg, "ignore_csrf"));

        let search_only = env_bool("KHITMEE_SEARCH_ONLY").unwrap_or(false);
        let scheduler_only = env_bool("KHITMEE_SCHEDULER_ONLY").unwrap_or(false) && !search_only;
        let scheduler_enabled =
            (scheduler_only || env_bool("KHITMEE_SCHEDULER_ENABLED").unwrap_or(true)) && !search_only;
        let scheduler_interval_secs = std::env::var("KHITMEE_SCHEDULER_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60u64)
            .max(5);

        let parity_internal_enabled =
            env_bool("KHITMEE_PARITY_INTERNAL_ENABLED").unwrap_or(false) && !search_only;
        let parity_token = std::env::var("KHITMEE_PARITY_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty());

        let max_body_bytes = std::env::var("KHITMEE_MAX_BODY_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(16 * 1024 * 1024);

        let oracle_report_permits = std::env::var("KHITMEE_ORACLE_REPORT_PERMITS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1usize)
            .clamp(1, 8);
        let oracle_report_queue = std::env::var("KHITMEE_ORACLE_REPORT_QUEUE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3usize)
            .min(32);
        let oracle_report_queue_timeout_secs =
            std::env::var("KHITMEE_ORACLE_REPORT_QUEUE_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30u64)
                .clamp(1, 300);
        let oracle_stock_write_permits = std::env::var("KHITMEE_ORACLE_STOCK_WRITE_PERMITS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1usize)
            .min(8);
        let oracle_stock_write_queue = std::env::var("KHITMEE_ORACLE_STOCK_WRITE_QUEUE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8usize)
            .min(64);
        let oracle_stock_write_queue_timeout_secs =
            std::env::var("KHITMEE_ORACLE_STOCK_WRITE_QUEUE_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(30u64)
                .clamp(1, 300);
        let oracle_admission_retry_after_secs =
            std::env::var("KHITMEE_ORACLE_ADMISSION_RETRY_AFTER_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5u64)
                .clamp(1, 60);
        let stock_coordination_ms = std::env::var("KHITMEE_STOCK_COORDINATION_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5000u64)
            .min(5000);

        Ok(Self {
            bind_addr,
            edge_socket,
            site_name,
            db_name,
            db_url,
            db_socket,
            redis_cache_url,
            oracle_url,
            sites_dir,
            db_pool_max,
            db_scan_pool_max,
            db_maintenance_pool_max,
            stock_lock_protocol,
            fastpath_bin_first,
            background_sales_enabled,
            ignore_csrf,
            scheduler_enabled,
            scheduler_only,
            scheduler_interval_secs,
            parity_internal_enabled,
            parity_token,
            max_body_bytes,
            search_only,
            oracle_report_permits,
            oracle_report_queue,
            oracle_report_queue_timeout_secs,
            oracle_stock_write_permits,
            oracle_stock_write_queue,
            oracle_stock_write_queue_timeout_secs,
            stock_coordination_ms,
            oracle_admission_retry_after_secs,
        })
    }
}

fn parse_db_maintenance_pool_max(raw: Option<String>) -> u32 {
    raw.and_then(|v| v.parse().ok()).unwrap_or(3u32).clamp(3, 8)
}

fn read_json_file(path: &PathBuf) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

fn json_str(val: &Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn json_truthy(val: &Value, key: &str) -> bool {
    match val.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        _ => false,
    }
}

pub(crate) fn env_bool(name: &str) -> Option<bool> {
    std::env::var(name).ok().map(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn percent_encode_userinfo(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn build_db_url_from_site_config(common: &Value, site: &Value, db_name: &str) -> String {
    let host = json_str(site, "db_host")
        .or_else(|| json_str(common, "db_host"))
        .unwrap_or_else(|| "db".to_string());
    let port = site
        .get("db_port")
        .or_else(|| common.get("db_port"))
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(3306);
    let user = percent_encode_userinfo(
        &json_str(site, "db_user").unwrap_or_else(|| db_name.to_string()),
    );
    let pass = percent_encode_userinfo(&json_str(site, "db_password").unwrap_or_default());
    format!("mysql://{user}:{pass}@{host}:{port}/{db_name}")
}

#[cfg(test)]
mod tests {
    use super::parse_db_maintenance_pool_max;

    #[test]
    fn maintenance_pool_max_clamps_below_the_scheduler_connection_minimum() {
        assert_eq!(parse_db_maintenance_pool_max(Some("1".to_string())), 3);
        assert_eq!(parse_db_maintenance_pool_max(Some("2".to_string())), 3);
        assert_eq!(parse_db_maintenance_pool_max(Some("5".to_string())), 5);
        assert_eq!(parse_db_maintenance_pool_max(Some("99".to_string())), 8);
        assert_eq!(parse_db_maintenance_pool_max(None), 3);
        assert_eq!(
            parse_db_maintenance_pool_max(Some("invalid".to_string())),
            3
        );
    }

    #[test]
    fn db_url_percent_encodes_special_password_characters() {
        let common = serde_json::json!({"db_host": "db.internal", "db_port": 3306});
        let site = serde_json::json!({"db_user": "usr@1", "db_password": "p@ss:w/ord#?%"});
        let url = super::build_db_url_from_site_config(&common, &site, "site_db");
        assert_eq!(url, "mysql://usr%401:p%40ss%3Aw%2Ford%23%3F%25@db.internal:3306/site_db");
    }
}
