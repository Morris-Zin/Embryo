use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::EdgeConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OracleAdmissionClass {
    PythonReport,
    NativeStockWrite,
}

impl OracleAdmissionClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PythonReport => "python-report",
            Self::NativeStockWrite => "native-stock-write",
        }
    }
}

#[derive(Debug)]
pub enum AdmissionRejection {
    QueueFull,
    QueueTimeout,
    Closed,
}

impl AdmissionRejection {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::QueueFull => "queue_full",
            Self::QueueTimeout => "queue_timeout",
            Self::Closed => "closed",
        }
    }
}

#[derive(Debug)]
struct AdmissionLane {
    semaphore: Arc<Semaphore>,
    permits: usize,
    max_waiters: usize,
    queue_timeout: Duration,
    waiting: AtomicUsize,
    admitted_total: AtomicU64,
    queue_full_total: AtomicU64,
    queue_timeout_total: AtomicU64,
    wait_micros_total: AtomicU64,
}

#[derive(Debug, Serialize)]
pub struct AdmissionLaneSnapshot {
    pub permits: usize,
    pub waiting: usize,
    pub max_waiters: usize,
    pub queue_timeout_ms: u64,
    pub admitted_total: u64,
    pub queue_full_total: u64,
    pub queue_timeout_total: u64,
    pub avg_wait_ms: f64,
}

impl AdmissionLane {
    fn new(permits: usize, max_waiters: usize, queue_timeout: Duration) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            permits,
            max_waiters,
            queue_timeout,
            waiting: AtomicUsize::new(0),
            admitted_total: AtomicU64::new(0),
            queue_full_total: AtomicU64::new(0),
            queue_timeout_total: AtomicU64::new(0),
            wait_micros_total: AtomicU64::new(0),
        }
    }

    async fn acquire(&self) -> Result<OwnedSemaphorePermit, AdmissionRejection> {
        let start = std::time::Instant::now();
        if let Ok(permit) = self.semaphore.clone().try_acquire_owned() {
            self.admitted_total.fetch_add(1, Ordering::Relaxed);
            return Ok(permit);
        }

        let waiting = self.waiting.fetch_add(1, Ordering::AcqRel) + 1;
        if waiting > self.max_waiters {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
            self.queue_full_total.fetch_add(1, Ordering::Relaxed);
            return Err(AdmissionRejection::QueueFull);
        }

        let acquired = tokio::time::timeout(
            self.queue_timeout,
            self.semaphore.clone().acquire_owned(),
        )
        .await;
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        match acquired {
            Ok(Ok(permit)) => {
                self.admitted_total.fetch_add(1, Ordering::Relaxed);
                self.wait_micros_total
                    .fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
                Ok(permit)
            }
            Ok(Err(_)) => Err(AdmissionRejection::Closed),
            Err(_) => {
                self.queue_timeout_total.fetch_add(1, Ordering::Relaxed);
                Err(AdmissionRejection::QueueTimeout)
            }
        }
    }

    fn snapshot(&self) -> AdmissionLaneSnapshot {
        let admitted = self.admitted_total.load(Ordering::Relaxed);
        let wait_us = self.wait_micros_total.load(Ordering::Relaxed);
        AdmissionLaneSnapshot {
            permits: self.permits,
            waiting: self.waiting.load(Ordering::Relaxed),
            max_waiters: self.max_waiters,
            queue_timeout_ms: self.queue_timeout.as_millis() as u64,
            admitted_total: admitted,
            queue_full_total: self.queue_full_total.load(Ordering::Relaxed),
            queue_timeout_total: self.queue_timeout_total.load(Ordering::Relaxed),
            avg_wait_ms: if admitted > 0 {
                ((wait_us as f64 / admitted as f64) / 1000.0 * 1000.0).round() / 1000.0
            } else {
                0.0
            },
        }
    }
}

#[derive(Debug)]
pub struct OracleAdmission {
    python_report: AdmissionLane,
    native_stock_write: AdmissionLane,
    retry_after_seconds: u64,
}

impl OracleAdmission {
    pub fn from_config(config: &EdgeConfig) -> Self {
        Self {
            python_report: AdmissionLane::new(
                config.oracle_report_permits,
                config.oracle_report_queue,
                Duration::from_secs(config.oracle_report_queue_timeout_secs),
            ),
            native_stock_write: AdmissionLane::new(
                config.native_stock_write_permits,
                config.native_stock_write_queue,
                Duration::from_secs(config.native_stock_write_queue_timeout_secs),
            ),
            retry_after_seconds: config.oracle_admission_retry_after_secs,
        }
    }

    pub fn retry_after_seconds(&self) -> u64 {
        self.retry_after_seconds
    }

    pub async fn acquire(
        &self,
        class: OracleAdmissionClass,
    ) -> Result<OwnedSemaphorePermit, AdmissionRejection> {
        match class {
            OracleAdmissionClass::PythonReport => self.python_report.acquire().await,
            OracleAdmissionClass::NativeStockWrite => self.native_stock_write.acquire().await,
        }
    }

    pub fn snapshot(&self) -> BTreeMap<String, AdmissionLaneSnapshot> {
        BTreeMap::from([
            (
                OracleAdmissionClass::PythonReport.as_str().to_string(),
                self.python_report.snapshot(),
            ),
            (
                OracleAdmissionClass::NativeStockWrite.as_str().to_string(),
                self.native_stock_write.snapshot(),
            ),
        ])
    }
}

pub fn fallback_admission_class(path: &str) -> Option<OracleAdmissionClass> {
    if path == "/api/method/frappe.desk.query_report.run" {
        Some(OracleAdmissionClass::PythonReport)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_report_fallbacks_are_python_report_admission_class() {
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.query_report.run"),
            Some(OracleAdmissionClass::PythonReport)
        );
        assert_eq!(fallback_admission_class("/api/method/khitmee_ops.api.vouchers.submit_sale"), None);
    }

    #[tokio::test]
    async fn native_stock_write_lane_is_independent_and_exposed() {
        let admission = OracleAdmission {
            python_report: AdmissionLane::new(1, 1, Duration::from_millis(20)),
            native_stock_write: AdmissionLane::new(1, 1, Duration::from_millis(20)),
            retry_after_seconds: 5,
        };
        let write_permit = admission
            .acquire(OracleAdmissionClass::NativeStockWrite)
            .await
            .expect("native write permit");
        let report_permit = admission
            .acquire(OracleAdmissionClass::PythonReport)
            .await
            .expect("report lane remains independent");
        let snapshot = admission.snapshot();
        assert_eq!(snapshot["native-stock-write"].permits, 1);
        assert_eq!(snapshot["native-stock-write"].admitted_total, 1);
        assert_eq!(snapshot["python-report"].admitted_total, 1);
        drop(write_permit);
        drop(report_permit);
    }

    #[tokio::test]
    async fn lane_rejects_queue_timeout_and_reuses_permit() {
        let lane = AdmissionLane::new(1, 1, Duration::from_millis(20));
        let first = lane.acquire().await.expect("first permit");
        let timed_out = lane.acquire().await;
        assert!(matches!(timed_out, Err(AdmissionRejection::QueueTimeout)));
        drop(first);
        let second = lane.acquire().await.expect("permit reused after release");
        drop(second);
    }

    #[tokio::test]
    async fn lane_rejects_when_bounded_waiter_queue_is_full() {
        let lane = Arc::new(AdmissionLane::new(1, 1, Duration::from_millis(100)));
        let first = lane.acquire().await.expect("first permit");
        let waiting_lane = Arc::clone(&lane);
        let waiter = tokio::spawn(async move { waiting_lane.acquire().await });
        tokio::task::yield_now().await;
        let rejected = lane.acquire().await;
        assert!(matches!(rejected, Err(AdmissionRejection::QueueFull)));
        drop(first);
        let waited = waiter.await.expect("waiting task");
        assert!(waited.is_ok());
    }
}
