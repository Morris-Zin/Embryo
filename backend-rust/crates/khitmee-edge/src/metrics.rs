//! Lock-free runtime counters for `khitmee-edge` `/metrics` and `/healthz`.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

#[derive(Debug, Default)]
pub struct EdgeMetrics {
    pub requests_total: AtomicU64,
    pub handled_fastpath_total: AtomicU64,
    pub fallback_proxy_total: AtomicU64,
    pub direct_proxy_total: AtomicU64,
    pub errors_total: AtomicU64,
    pub in_flight: AtomicU64,
    pub total_latency_us: AtomicU64,
    pub scheduler_ticks_total: AtomicU64,
    fallback_reasons: Mutex<BTreeMap<&'static str, u64>>,
    handled_endpoints: Mutex<BTreeMap<&'static str, u64>>,
}

#[derive(Debug, Serialize)]
pub struct MetricsSnapshot {
    pub requests_total: u64,
    pub handled_fastpath_total: u64,
    pub fallback_proxy_total: u64,
    pub direct_proxy_total: u64,
    pub errors_total: u64,
    pub in_flight: u64,
    pub avg_latency_ms: f64,
    pub scheduler_ticks_total: u64,
    pub handled_endpoints: BTreeMap<String, u64>,
    pub fallback_reasons: BTreeMap<String, u64>,
}

impl EdgeMetrics {
    pub fn record_handled(&self, endpoint: &'static str, elapsed_us: u64) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.handled_fastpath_total.fetch_add(1, Ordering::Relaxed);
        self.total_latency_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
        if let Ok(mut map) = self.handled_endpoints.lock() {
            *map.entry(endpoint).or_insert(0) += 1;
        }
    }

    pub fn record_fallback(&self, reason_code: &'static str, elapsed_us: u64) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.fallback_proxy_total.fetch_add(1, Ordering::Relaxed);
        self.total_latency_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
        if let Ok(mut map) = self.fallback_reasons.lock() {
            *map.entry(reason_code).or_insert(0) += 1;
        }
    }

    pub fn record_direct_proxy(&self, elapsed_us: u64) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.direct_proxy_total.fetch_add(1, Ordering::Relaxed);
        self.total_latency_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
    }

    pub fn record_error(&self, elapsed_us: u64) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.errors_total.fetch_add(1, Ordering::Relaxed);
        self.total_latency_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        let reqs = self.requests_total.load(Ordering::Relaxed);
        let lat_us = self.total_latency_us.load(Ordering::Relaxed);
        let avg_ms = if reqs > 0 {
            (lat_us as f64) / (reqs as f64) / 1000.0
        } else {
            0.0
        };
        MetricsSnapshot {
            requests_total: reqs,
            handled_fastpath_total: self.handled_fastpath_total.load(Ordering::Relaxed),
            fallback_proxy_total: self.fallback_proxy_total.load(Ordering::Relaxed),
            direct_proxy_total: self.direct_proxy_total.load(Ordering::Relaxed),
            errors_total: self.errors_total.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            avg_latency_ms: (avg_ms * 1000.0).round() / 1000.0,
            scheduler_ticks_total: self.scheduler_ticks_total.load(Ordering::Relaxed),
            handled_endpoints: self
                .handled_endpoints
                .lock()
                .map(|m| m.iter().map(|(k, v)| ((*k).to_string(), *v)).collect())
                .unwrap_or_default(),
            fallback_reasons: self
                .fallback_reasons
                .lock()
                .map(|m| m.iter().map(|(k, v)| ((*k).to_string(), *v)).collect())
                .unwrap_or_default(),
        }
    }
}
