use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::{OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, RwLockReadGuard, Semaphore};

use crate::config::EdgeConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OracleAdmissionClass {
    PythonReport,
    PythonStockWrite,
}

impl OracleAdmissionClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PythonReport => "python-report",
            Self::PythonStockWrite => "python-stock-write",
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

struct WaiterSlot<'a>(&'a AtomicUsize);

impl Drop for WaiterSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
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
        let waiter = WaiterSlot(&self.waiting);
        if waiting > self.max_waiters {
            drop(waiter);
            self.queue_full_total.fetch_add(1, Ordering::Relaxed);
            return Err(AdmissionRejection::QueueFull);
        }

        let acquired = tokio::time::timeout(
            self.queue_timeout,
            self.semaphore.clone().acquire_owned(),
        )
        .await;
        drop(waiter);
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

    fn enabled(&self) -> bool {
        self.permits > 0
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
pub struct StockCoordination {
    turn: Arc<RwLock<()>>,
    native_waiters: Semaphore,
    max_wait: Duration,
}

impl StockCoordination {
    fn new(permits: usize, queue: usize, wait_ms: u64) -> Option<Self> {
        (permits == 1 && queue > 0 && wait_ms > 0).then(|| Self {
            turn: Arc::new(RwLock::new(())),
            native_waiters: Semaphore::new(queue),
            max_wait: Duration::from_millis(wait_ms),
        })
    }

    pub async fn native_turn(&self) -> Option<RwLockReadGuard<'_, ()>> {
        if let Ok(turn) = self.turn.try_read() {
            return Some(turn);
        }
        let Ok(_slot) = self.native_waiters.try_acquire() else {
            tracing::debug!("stock coordination queue full; native write will use oracle fallback");
            return None;
        };
        tokio::time::timeout(self.max_wait, self.turn.read())
            .await
            .inspect_err(|_| tracing::debug!("native stock wait expired; native write will use oracle fallback"))
            .ok()
    }

    async fn python_turn(&self) -> Option<OwnedRwLockWriteGuard<()>> {
        tokio::time::timeout(self.max_wait, self.turn.clone().write_owned())
            .await
            .inspect_err(|_| tracing::debug!("Python stock wait expired; rejecting stock write"))
            .ok()
    }
}

#[derive(Debug)]
pub struct OraclePermit {
    _stock_turn: Option<OwnedRwLockWriteGuard<()>>,
    _lane: OwnedSemaphorePermit,
}

#[derive(Debug)]
pub struct OracleAdmission {
    pub stock_coordination: Option<StockCoordination>,
    python_report: AdmissionLane,
    python_stock_write: AdmissionLane,
    retry_after_seconds: u64,
}

impl OracleAdmission {
    pub fn from_config(config: &EdgeConfig) -> Self {
        Self {
            stock_coordination: StockCoordination::new(
                config.oracle_stock_write_permits,
                config.oracle_stock_write_queue,
                config.stock_coordination_ms,
            ),
            python_report: AdmissionLane::new(
                config.oracle_report_permits,
                config.oracle_report_queue,
                Duration::from_secs(config.oracle_report_queue_timeout_secs),
            ),
            python_stock_write: AdmissionLane::new(
                config.oracle_stock_write_permits,
                config.oracle_stock_write_queue,
                Duration::from_secs(config.oracle_stock_write_queue_timeout_secs),
            ),
            retry_after_seconds: config.oracle_admission_retry_after_secs,
        }
    }

    pub fn retry_after_seconds(&self) -> u64 {
        self.retry_after_seconds
    }

    pub fn is_enabled(&self, class: OracleAdmissionClass) -> bool {
        match class {
            OracleAdmissionClass::PythonReport => self.python_report.enabled(),
            OracleAdmissionClass::PythonStockWrite => self.python_stock_write.enabled(),
        }
    }

    pub async fn acquire(
        &self,
        class: OracleAdmissionClass,
        authenticated: impl Future<Output = bool>,
    ) -> Result<OraclePermit, AdmissionRejection> {
        let lane = match class {
            OracleAdmissionClass::PythonReport => &self.python_report,
            OracleAdmissionClass::PythonStockWrite => &self.python_stock_write,
        };
        let permit = lane.acquire().await?;
        let turn = match (&self.stock_coordination, class) {
            (Some(order), OracleAdmissionClass::PythonStockWrite) if authenticated.await => {
                let Some(turn) = order.python_turn().await else {
                    return Err(AdmissionRejection::QueueTimeout);
                };
                Some(turn)
            }
            _ => None,
        };
        Ok(OraclePermit {
            _stock_turn: turn,
            _lane: permit,
        })
    }

    pub fn snapshot(&self) -> BTreeMap<String, AdmissionLaneSnapshot> {
        BTreeMap::from([
            (
                OracleAdmissionClass::PythonReport.as_str().to_string(),
                self.python_report.snapshot(),
            ),
            (
                OracleAdmissionClass::PythonStockWrite.as_str().to_string(),
                self.python_stock_write.snapshot(),
            ),
        ])
    }
}

const STOCK_WRITE_DOCTYPES: &[&str] = &[
    "Delivery Note",
    "Purchase Invoice",
    "Purchase Receipt",
    "Sales Invoice",
    "Stock Entry",
    "Stock Reconciliation",
];

fn stock_submit_or_cancel_doc_type(value: &serde_json::Value) -> Option<bool> {
    let action = value.get("action").and_then(|v| v.as_str());
    if let Some(action) = action
        && !action.eq_ignore_ascii_case("submit")
        && !action.eq_ignore_ascii_case("cancel")
    {
        return Some(false);
    }
    let doc = value.get("doc")?;
    let doc = if let Some(text) = doc.as_str() {
        serde_json::from_str::<serde_json::Value>(text).ok()?
    } else {
        doc.clone()
    };
    let doctype = doc.get("doctype").and_then(|v| v.as_str())?;
    Some(STOCK_WRITE_DOCTYPES.contains(&doctype))
}

fn document_value(value: &serde_json::Value) -> Option<serde_json::Value> {
    let doc = value.get("doc")?;
    if let Some(text) = doc.as_str() {
        serde_json::from_str::<serde_json::Value>(text).ok()
    } else {
        Some(doc.clone())
    }
}

fn stock_write_doctype(doc: &serde_json::Value) -> bool {
    doc.get("doctype")
        .and_then(|value| value.as_str())
        .is_some_and(|doctype| STOCK_WRITE_DOCTYPES.contains(&doctype))
}

fn submitted_document(doc: &serde_json::Value) -> bool {
    match doc.get("docstatus") {
        Some(serde_json::Value::Number(number)) => number.as_i64() == Some(1),
        Some(serde_json::Value::String(text)) => text.trim() == "1",
        _ => false,
    }
}

fn form_request(body: &[u8]) -> Option<(serde_json::Value, Option<serde_json::Value>)> {
    let fields = serde_urlencoded::from_bytes::<BTreeMap<String, String>>(body).ok()?;
    let doc = fields
        .get("doc")
        .and_then(|doc| serde_json::from_str::<serde_json::Value>(doc).ok());
    let value = serde_json::Value::Object(
        fields
            .into_iter()
            .map(|(key, value)| (key, serde_json::Value::String(value)))
            .collect(),
    );
    Some((value, doc))
}

fn request_documents(body: &[u8]) -> Option<(serde_json::Value, Option<serde_json::Value>)> {
    if body.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
        let doc = document_value(&value);
        return Some((value, doc));
    }
    form_request(body)
}

fn client_insert_stock_write(body: &[u8]) -> bool {
    let Some((_, Some(doc))) = request_documents(body) else {
        return false;
    };
    stock_write_doctype(&doc) && submitted_document(&doc)
}

fn client_insert_many_stock_write(body: &[u8]) -> bool {
    let Some((value, _)) = request_documents(body) else {
        return false;
    };
    if let Some(text) = value.get("docs").and_then(|docs| docs.as_str()) {
        let Ok(docs) = serde_json::from_str::<serde_json::Value>(text) else {
            return false;
        };
        return docs.as_array().is_some_and(|docs| {
            docs.iter()
                .any(|doc| stock_write_doctype(doc) && submitted_document(doc))
        });
    }
    value
        .get("docs")
        .and_then(|docs| docs.as_array())
        .is_some_and(|docs| {
            docs.iter()
                .any(|doc| stock_write_doctype(doc) && submitted_document(doc))
        })
}

fn client_submit_stock_write(body: &[u8]) -> bool {
    let Some((_, Some(doc))) = request_documents(body) else {
        return false;
    };
    stock_write_doctype(&doc)
}

fn client_cancel_stock_write(body: &[u8]) -> bool {
    let Some((value, doc)) = request_documents(body) else {
        return false;
    };
    stock_write_doctype(&value) || doc.as_ref().is_some_and(stock_write_doctype)
}

fn savedocs_stock_write_submit_or_cancel(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(result) = stock_submit_or_cancel_doc_type(&value)
    {
        return result;
    }
    let Ok(fields) = serde_urlencoded::from_bytes::<BTreeMap<String, String>>(body) else {
        return false;
    };
    if let Some(action) = fields.get("action")
        && !action.eq_ignore_ascii_case("submit")
        && !action.eq_ignore_ascii_case("cancel")
    {
        return false;
    }
    let Some(doc) = fields.get("doc") else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(doc) else {
        return true;
    };
    doc.get("doctype")
        .and_then(|value| value.as_str())
        .is_some_and(|doctype| STOCK_WRITE_DOCTYPES.contains(&doctype))
}

pub fn fallback_admission_class(path: &str, body: &[u8]) -> Option<OracleAdmissionClass> {
    if path == "/api/method/frappe.desk.query_report.run" {
        Some(OracleAdmissionClass::PythonReport)
    } else if matches!(
        path,
        "/api/method/khitmee_ops.api.vouchers.submit_sale"
            | "/api/method/khitmee_ops.api.vouchers.submit_transfer"
    ) {
        Some(OracleAdmissionClass::PythonStockWrite)
    } else if path == "/api/method/frappe.desk.form.save.savedocs" && savedocs_stock_write_submit_or_cancel(body) {
        Some(OracleAdmissionClass::PythonStockWrite)
    } else if path == "/api/method/frappe.desk.form.save.cancel" && client_cancel_stock_write(body) {
        Some(OracleAdmissionClass::PythonStockWrite)
    } else if path == "/api/method/frappe.client.insert" && client_insert_stock_write(body) {
        Some(OracleAdmissionClass::PythonStockWrite)
    } else if path == "/api/method/frappe.client.insert_many" && client_insert_many_stock_write(body) {
        Some(OracleAdmissionClass::PythonStockWrite)
    } else if path == "/api/method/frappe.client.submit" && client_submit_stock_write(body) {
        Some(OracleAdmissionClass::PythonStockWrite)
    } else if path == "/api/method/frappe.client.cancel" && client_cancel_stock_write(body) {
        Some(OracleAdmissionClass::PythonStockWrite)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_coordination_requires_opt_in_and_a_single_queued_writer() {
        for (permits, queue, wait) in [(0, 8, 100), (2, 8, 100), (1, 0, 100), (1, 8, 0)] {
            assert!(StockCoordination::new(permits, queue, wait).is_none());
        }
    }

    #[tokio::test]
    async fn only_stock_admission_holds_the_python_turn_until_response_drop() {
        let admission = OracleAdmission {
            stock_coordination: StockCoordination::new(1, 1, 500),
            python_report: AdmissionLane::new(1, 1, Duration::from_secs(1)),
            python_stock_write: AdmissionLane::new(1, 1, Duration::from_secs(1)),
            retry_after_seconds: 5,
        };
        let order = admission.stock_coordination.as_ref().unwrap();
        let _report = admission
            .acquire(OracleAdmissionClass::PythonReport, async { panic!("unexpected auth lookup") })
            .await
            .unwrap();
        assert!(order.turn.try_read().is_ok());
        let guest = admission
            .acquire(OracleAdmissionClass::PythonStockWrite, async { false })
            .await
            .unwrap();
        assert!(order.turn.try_read().is_ok());
        drop(guest);
        let stock = admission
            .acquire(OracleAdmissionClass::PythonStockWrite, async { true })
            .await
            .unwrap();
        assert!(order.turn.try_read().is_err());
        drop(stock);
        assert!(order.turn.try_read().is_ok());
        assert_eq!(admission.python_stock_write.semaphore.available_permits(), 1);
    }

    #[tokio::test]
    async fn native_writes_can_overlap_but_yield_to_python_with_a_deadline() {
        let order = StockCoordination::new(1, 1, 10).unwrap();
        let first = order.native_turn().await.unwrap();
        let second = order.native_turn().await.unwrap();
        assert!(order.python_turn().await.is_none());
        drop((first, second));
        let exclusive = order.python_turn().await.unwrap();
        let waiting = order.native_turn();
        tokio::pin!(waiting);
        tokio::select! {
            biased;
            _ = &mut waiting => panic!("native write did not wait"),
            _ = std::future::ready(()) => {}
        }
        assert!(order.native_turn().await.is_none());
        assert!(waiting.await.is_none());
        assert_eq!(order.native_waiters.available_permits(), 1);
        drop(exclusive);
        assert!(order.native_turn().await.is_some());
    }

    #[tokio::test]
    async fn cancelled_waiter_releases_its_queue_slot() {
        let lane = AdmissionLane::new(1, 1, Duration::from_secs(60));
        let held = lane.acquire().await.unwrap();
        let cancelled = tokio::time::timeout(Duration::from_millis(10), lane.acquire()).await;
        assert!(cancelled.is_err());
        assert_eq!(lane.waiting.load(Ordering::Acquire), 0);
        drop(held);
        assert!(lane.acquire().await.is_ok());
    }

    #[test]
    fn admission_classifier_separates_report_and_stock_write_lanes() {
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.query_report.run", b""),
            Some(OracleAdmissionClass::PythonReport)
        );
        assert_eq!(
            fallback_admission_class("/api/method/khitmee_ops.api.vouchers.submit_sale", b"{}"),
            Some(OracleAdmissionClass::PythonStockWrite)
        );
        assert_eq!(
            fallback_admission_class("/api/method/khitmee_ops.api.vouchers.submit_transfer", b"{}"),
            Some(OracleAdmissionClass::PythonStockWrite)
        );
    }

    #[test]
    fn savedocs_stock_submit_classifier_reads_form_and_json_bodies() {
        let doc = serde_json::json!({"doctype":"Purchase Receipt","items":[]});
        let form = serde_urlencoded::to_string([
            ("doc", doc.to_string()),
            ("action", "Submit".to_string()),
        ])
        .expect("form encoding");
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.form.save.savedocs", form.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );

        let json = serde_json::json!({"doc":{"doctype":"Stock Entry"},"action":"Submit"}).to_string();
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.form.save.savedocs", json.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );
    }

    #[test]
    fn savedocs_classifier_excludes_saves_and_non_stock_doctypes() {
        let cancel = serde_json::json!({"doc":{"doctype":"Purchase Receipt"},"action":"Cancel"}).to_string();
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.form.save.savedocs", cancel.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );
        let save = serde_json::json!({"doc":{"doctype":"Purchase Receipt"},"action":"Save"}).to_string();
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.form.save.savedocs", save.as_bytes()),
            None
        );
        let customer = serde_json::json!({"doc":{"doctype":"Customer"},"action":"Submit"}).to_string();
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.form.save.savedocs", customer.as_bytes()),
            None
        );
    }

    #[test]
    fn client_stock_write_classifier_covers_insert_submit_and_cancel() {
        let insert = serde_json::json!({"doc":{"doctype":"Purchase Receipt","docstatus":1}}).to_string();
        assert_eq!(
            fallback_admission_class("/api/method/frappe.client.insert", insert.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );

        let draft = serde_json::json!({"doc":{"doctype":"Purchase Receipt","docstatus":0}}).to_string();
        assert_eq!(fallback_admission_class("/api/method/frappe.client.insert", draft.as_bytes()), None);

        let many = serde_json::json!({"docs":[{"doctype":"Purchase Receipt","docstatus":1}]}).to_string();
        assert_eq!(
            fallback_admission_class("/api/method/frappe.client.insert_many", many.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );

        let submit_doc = serde_json::json!({"doctype":"Stock Entry","docstatus":0});
        let submit_form = serde_urlencoded::to_string([("doc", submit_doc.to_string())]).expect("form encoding");
        assert_eq!(
            fallback_admission_class("/api/method/frappe.client.submit", submit_form.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );

        let cancel = serde_json::json!({"doctype":"Purchase Receipt","name":"MAT-PRE-1"}).to_string();
        assert_eq!(
            fallback_admission_class("/api/method/frappe.client.cancel", cancel.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );
        let cancel_form = serde_urlencoded::to_string([
            ("doctype", "Purchase Receipt"),
            ("name", "MAT-PRE-1"),
        ])
        .expect("form encoding");
        assert_eq!(
            fallback_admission_class("/api/method/frappe.client.cancel", cancel_form.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );

        let customer = serde_json::json!({"doc":{"doctype":"Customer","docstatus":1}}).to_string();
        assert_eq!(fallback_admission_class("/api/method/frappe.client.insert", customer.as_bytes()), None);

        let desk_cancel = serde_urlencoded::to_string([
            ("doctype", "Purchase Receipt"),
            ("name", "MAT-PRE-1"),
        ])
        .expect("form encoding");
        assert_eq!(
            fallback_admission_class("/api/method/frappe.desk.form.save.cancel", desk_cancel.as_bytes()),
            Some(OracleAdmissionClass::PythonStockWrite)
        );
    }

    #[tokio::test]
    async fn authenticated_stock_write_times_out_instead_of_bypassing_coordination() {
        let admission = OracleAdmission {
            stock_coordination: StockCoordination::new(1, 1, 20),
            python_report: AdmissionLane::new(1, 1, Duration::from_secs(1)),
            python_stock_write: AdmissionLane::new(1, 1, Duration::from_secs(1)),
            retry_after_seconds: 5,
        };
        let native = admission
            .stock_coordination
            .as_ref()
            .expect("coordination")
            .native_turn()
            .await
            .expect("native turn");
        let rejected = admission
            .acquire(OracleAdmissionClass::PythonStockWrite, async { true })
            .await;
        assert!(matches!(rejected, Err(AdmissionRejection::QueueTimeout)));
        drop(native);
    }

    #[test]
    fn zero_permit_stock_write_lane_is_disabled() {
        let admission = OracleAdmission {
            stock_coordination: None,
            python_report: AdmissionLane::new(1, 1, Duration::from_millis(20)),
            python_stock_write: AdmissionLane::new(0, 8, Duration::from_millis(20)),
            retry_after_seconds: 5,
        };
        assert!(admission.is_enabled(OracleAdmissionClass::PythonReport));
        assert!(!admission.is_enabled(OracleAdmissionClass::PythonStockWrite));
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
