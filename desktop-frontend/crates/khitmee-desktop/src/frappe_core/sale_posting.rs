use crate::*;
use khitmee_erp::counter_sale::{SaleRequestError, SaleSubmission};
use khitmee_erp::SaleItem;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use slint::Timer;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PendingSale {
    submission: SaleSubmission,
    request_id: Option<String>,
    replay_allowed: bool,
    print: (String, String),
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PendingTransfer {
    pub(crate) client_voucher_id: String,
    pub(crate) warehouse: String,
    pub(crate) target_warehouse: String,
    pub(crate) transfer_mode: String,
    pub(crate) outgoing_stock_entry: String,
    pub(crate) items: Vec<SaleItem>,
    pub(crate) print_format: String,
    pub(crate) print: (String, String),
}

#[derive(Default, Serialize, Deserialize)]
struct CounterRecoveryJournal {
    version: u32,
    pending_sale: Option<PendingSale>,
    pending_transfer: Option<PendingTransfer>,
    pending_counter_prints: Vec<crate::PendingCounterPrint>,
}

fn recovery_path(client: &ErpClient) -> Option<PathBuf> {
    if client.username().is_empty() {
        return None;
    }
    let root = if let Some(path) = std::env::var_os("KHITMEE_STATE_DIR") {
        PathBuf::from(path)
    } else {
        let automation = std::env::var_os("SLINT_MCP_PORT").is_some()
            || std::env::var_os("KHITMEE_ALLOW_MULTIPLE_INSTANCES").is_some();
        if automation {
            return None;
        }
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Khitmee")
    };
    let mut key = DefaultHasher::new();
    (client.base_url(), client.username()).hash(&mut key);
    Some(
        root.join("counter-recovery-v1")
            .join(format!("{:016x}.json", key.finish())),
    )
}

fn write_recovery_atomic(path: &std::path::Path, journal: &CounterRecoveryJournal) -> Result<(), String> {
    let folder = path
        .parent()
        .ok_or_else(|| "recovery path has no parent directory".to_owned())?;
    fs::create_dir_all(folder)
        .map_err(|err| format!("failed to create recovery directory: {err}"))?;
    let bytes = serde_json::to_vec(journal)
        .map_err(|err| format!("failed to encode recovery journal: {err}"))?;
    let staged = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        crate::new_client_voucher_id()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&staged)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&staged);
        return Err(format!("failed to write recovery journal: {err}"));
    }
    if let Err(err) = fs::rename(&staged, path) {
        let _ = fs::remove_file(&staged);
        return Err(format!("failed to commit recovery journal: {err}"));
    }
    Ok(())
}

pub(crate) fn save_counter_recovery(state: &PilotState) -> Result<(), String> {
    let Some(client) = state.erp_client.as_ref() else {
        return Ok(());
    };
    let owner = (client.base_url().to_owned(), client.username().to_owned());
    if state
        .counter_recovery_owner
        .as_ref()
        .is_some_and(|existing| existing != &owner)
    {
        return Ok(());
    }
    let Some(path) = recovery_path(client) else {
        return Ok(());
    };
    if state.pending_sale.is_none()
        && state.pending_transfer.is_none()
        && state.pending_counter_prints.is_empty()
    {
        match fs::remove_file(&path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(format!("failed to remove recovery journal: {err}")),
        }
    }
    let journal = CounterRecoveryJournal {
        version: 1,
        pending_sale: state.pending_sale.clone(),
        pending_transfer: state.pending_transfer.clone(),
        pending_counter_prints: state.pending_counter_prints.iter().cloned().collect(),
    };
    write_recovery_atomic(&path, &journal)
}

fn load_counter_recovery(client: &ErpClient) -> Option<CounterRecoveryJournal> {
    let path = recovery_path(client)?;
    let bytes = fs::read(path).ok()?;
    let journal: CounterRecoveryJournal = serde_json::from_slice(&bytes).ok()?;
    (journal.version == 1).then_some(journal)
}

fn reset_in_memory_recovery_for_identity_change(state: &mut PilotState, owner: &(String, String)) -> bool {
    let changed = state.counter_recovery_owner.as_ref() != Some(owner);
    if changed {
        state.clear_counter_submission();
        state.pending_counter_prints.clear();
        state.counter_recovery_owner = Some(owner.clone());
    }
    changed
}

pub(crate) fn recover_pending_counter_state(
    app: &AppWindow,
    state: &mut PilotState,
    client: &ErpClient,
) {
    let current_owner = (client.base_url().to_owned(), client.username().to_owned());
    if reset_in_memory_recovery_for_identity_change(state, &current_owner) {
        app.set_counter_submit_busy(false);
        app.set_counter_sale_review(false);
        app.set_counter_transfer_review(false);
        app.set_counter_print_retry(false);
    }
    if let Some(journal) = load_counter_recovery(client) {
        if state.pending_sale.is_none() {
            state.pending_sale = journal.pending_sale;
        }
        if state.pending_transfer.is_none() {
            state.pending_transfer = journal.pending_transfer;
        }
        for mut receipt in journal.pending_counter_prints {
            if !state
                .pending_counter_prints
                .iter()
                .any(|existing| existing.voucher_no == receipt.voucher_no)
            {
                receipt.attempted = true;
                state.pending_counter_prints.push_back(receipt);
            }
        }
    }

    let has_retry_prints = state
        .pending_counter_prints
        .iter()
        .any(|receipt| receipt.attempted);
    app.set_counter_print_retry(has_retry_prints);

    if let Some(pending) = state.pending_sale.clone() {
        let generation = state.counter_submit_generation.bump();
        state.counter_submission = Some(pending.submission.client_voucher_id.clone());
        app.set_counter_loading(false);
        app.set_counter_submit_busy(true);
        app.set_counter_sale_review(false);
        app.set_counter_transfer_review(false);
        app.set_status_text("Recovering pending sale status…".into());
        dispatch_sale(
            app,
            client.clone(),
            pending.submission,
            generation,
            Operation::Check,
            1,
        );
        return;
    }

    if let Some(transfer) = state.pending_transfer.as_ref() {
        state.counter_submission = Some(transfer.client_voucher_id.clone());
        app.set_counter_loading(false);
        app.set_counter_submit_busy(false);
        app.set_counter_sale_review(false);
        app.set_counter_transfer_review(true);
        app.set_status_text(
            format!(
                "Transfer {} needs retry confirmation. Click Retry Transfer to replay safely.",
                transfer.client_voucher_id
            )
            .into(),
        );
        return;
    }

    if has_retry_prints {
        app.set_status_text(
            format!(
                "{} receipt(s) waiting to print — click Retry Print.",
                state.pending_counter_prints.len()
            )
            .into(),
        );
    }
}

pub(crate) fn is_uncertain_transfer_error(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(err);
    let mut combined = String::new();
    while let Some(cause) = current {
        if let Some(reqwest_err) = cause.downcast_ref::<reqwest::Error>() {
            if reqwest_err.is_timeout()
                || reqwest_err.is_connect()
                || reqwest_err.is_request()
                || reqwest_err.is_body()
                || reqwest_err.is_decode()
            {
                return true;
            }
            if let Some(status) = reqwest_err.status() {
                let code = status.as_u16();
                if matches!(code, 408 | 429 | 500..=599) {
                    return true;
                }
            }
        }
        if cause.downcast_ref::<std::io::Error>().is_some() {
            return true;
        }
        if !combined.is_empty() {
            combined.push(' ');
        }
        combined.push_str(&cause.to_string().to_ascii_lowercase());
        current = cause.source();
    }
    if combined.contains("idempotency_conflict") {
        return false;
    }
    if combined.contains("http 400")
        || combined.contains("http 403")
        || combined.contains("http 404")
        || combined.contains("http 417")
        || combined.contains("http 422")
        || combined.contains("validationerror")
        || combined.contains("permissionerror")
    {
        return false;
    }
    combined.contains("timed out")
        || combined.contains("timeout")
        || combined.contains("connection")
        || combined.contains("error sending request")
        || combined.contains("broken pipe")
        || combined.contains("reset by peer")
        || combined.contains("http 408")
        || combined.contains("http 429")
        || combined.contains("http 500")
        || combined.contains("http 502")
        || combined.contains("http 503")
        || combined.contains("http 504")
}

pub(crate) fn is_transfer_idempotency_conflict(err: &(dyn std::error::Error + 'static)) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    text.contains("idempotency_conflict") || text.contains("http 409")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Submit,
    Check,
    Replay,
}

#[derive(Debug, PartialEq)]
enum Progress {
    Wait { message: String, after_secs: u64 },
    Replay,
    Posted(Value),
    Failed(String),
    Rejected(String),
    Conflict(String),
    Review(String),
}

impl PendingSale {
    fn advance(
        &mut self,
        operation: Operation,
        result: Result<Value, SaleRequestError>,
    ) -> Progress {
        let response = match result {
            Ok(response) => response,
            Err(SaleRequestError::NotFound)
                if operation == Operation::Check
                    && self.replay_allowed
                    && self.request_id.is_none() =>
            {
                return Progress::Replay;
            }
            Err(SaleRequestError::Rejected(message))
                if operation != Operation::Check && self.request_id.is_none() =>
            {
                return Progress::Rejected(message);
            }
            Err(SaleRequestError::Conflict(message))
                if operation != Operation::Check && self.request_id.is_none() =>
            {
                return Progress::Conflict(message);
            }
            Err(SaleRequestError::Retry {
                message,
                after_secs,
            }) => {
                return Progress::Wait {
                    message: format!("Checking sale status. {message}"),
                    after_secs,
                };
            }
            Err(error) => return Progress::Review(error.to_string()),
        };
        let Some(status) = response["status"].as_str() else {
            return if operation != Operation::Check
                && self.request_id.is_none()
                && confirmed_receipt(&response)
            {
                Progress::Posted(with_submission_printer_type(
                    response,
                    self.submission.printer_type(),
                ))
            } else {
                Progress::Wait {
                    message: "Waiting for a confirmed receipt.".into(),
                    after_secs: 0,
                }
            };
        };
        let request_id = response["request_id"].as_str().filter(|id| !id.is_empty());
        if response["client_voucher_id"].as_str()
            != Some(self.submission.client_voucher_id.as_str())
            || response["status_url"].as_str().is_none()
            || self
                .request_id
                .as_deref()
                .is_some_and(|id| Some(id) != request_id)
            || (!matches!(status, "posted" | "failed" | "needs_review") && request_id.is_none())
        {
            return Progress::Review(
                "ERPNext returned a status that could not be matched to this sale.".into(),
            );
        }
        self.request_id = request_id.map(str::to_owned);
        let error = || {
            response["error"]["message"]
                .as_str()
                .unwrap_or("Check the sale with a supervisor.")
                .to_owned()
        };
        match status {
            "pending" | "posting" => Progress::Wait {
                message: "Sale accepted. Waiting for the posted receipt.".into(),
                after_secs: 0,
            },
            "posted"
                if confirmed_receipt(&response["receipt"])
                    && response["receipt"]["voucher_no"] == response["voucher_no"] =>
            {
                Progress::Posted(with_submission_printer_type(
                    response["receipt"].clone(),
                    self.submission.printer_type(),
                ))
            }
            "failed" => Progress::Failed(error()),
            "needs_review" => Progress::Review(error()),
            _ => Progress::Review("ERPNext did not confirm a posted receipt.".into()),
        }
    }
}

fn with_submission_printer_type(mut receipt: Value, printer_type: &str) -> Value {
    if let Some(payload) = receipt
        .get_mut("receipt_payload")
        .and_then(Value::as_object_mut)
    {
        payload.insert("printer_type".into(), printer_type.into());
    }
    receipt
}

fn confirmed_receipt(response: &Value) -> bool {
    response["voucher_no"]
        .as_str()
        .is_some_and(|name| !name.is_empty())
        && response["receipt_payload"].is_object()
}

pub(crate) fn start_sale(
    app: &AppWindow,
    state: &mut PilotState,
    client: ErpClient,
    submission: SaleSubmission,
    print: (String, String),
    generation: u64,
) {
    let id = submission.client_voucher_id.clone();
    state.counter_recovery_owner = Some((
        client.base_url().to_owned(),
        client.username().to_owned(),
    ));
    state.pending_sale = Some(PendingSale {
        submission: submission.clone(),
        request_id: None,
        replay_allowed: true,
        print,
    });
    if let Err(err) = save_counter_recovery(state) {
        state.pending_sale = None;
        let _ = state.finish_counter_submission(&id, false);
        app.set_counter_submit_busy(false);
        app.set_counter_sale_review(false);
        app.set_status_text(
            format!("Cannot save local recovery journal ({err}). Check disk space before submitting.").into(),
        );
        return;
    }
    dispatch_sale(app, client, submission, generation, Operation::Submit, 1);
}

pub(crate) fn check_sale_now(app: &AppWindow, state: &PilotState) {
    let (Some(client), Some(pending)) = (state.erp_client.clone(), state.pending_sale.as_ref())
    else {
        return;
    };
    app.set_counter_sale_review(false);
    app.set_status_text("Checking sale status…".into());
    dispatch_sale(
        app,
        client,
        pending.submission.clone(),
        state.counter_submit_generation.current(),
        Operation::Check,
        1,
    );
}

fn dispatch_sale(
    app: &AppWindow,
    client: ErpClient,
    submission: SaleSubmission,
    generation: u64,
    operation: Operation,
    delay: u64,
) {
    let id = submission.client_voucher_id.clone();
    let worker_client = client.clone();
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || match operation {
            Operation::Check => worker_client.counter_sale_status(&submission.client_voucher_id),
            Operation::Submit | Operation::Replay => worker_client.send_counter_sale(&submission),
        },
        move |app, result| {
            PILOT_STATE.with(|slot| {
            let slot = slot.borrow();
            let Some(state) = slot.as_ref() else { return };
            let mut state = state.borrow_mut();
            if !state.counter_submit_generation.is_current(generation) {
                return;
            }
            let outcome = {
                let Some(pending) = state.pending_sale.as_mut() else { return };
                pending.advance(operation, result)
            };
            match outcome {
                Progress::Wait { message, after_secs } => {
                    let _ = save_counter_recovery(&state);
                    app.set_status_text(format!("{message} Wait before taking payment or releasing goods.").into());
                    if let Some(pending) = state.pending_sale.as_ref() {
                        arm_sale_check(&app, pending, client, generation, delay.max(after_secs).min(60));
                    }
                }
                Progress::Replay => {
                    if let Some(pending) = state.pending_sale.as_ref() {
                        dispatch_sale(&app, client, pending.submission.clone(), generation, Operation::Replay, delay);
                    }
                }
                Progress::Review(message) => {
                    let reference = if let Some(pending) = state.pending_sale.as_mut() {
                        pending.replay_allowed = false;
                        pending.request_id.clone().unwrap_or_else(|| id.clone())
                    } else {
                        id.clone()
                    };
                    let _ = save_counter_recovery(&state);
                    app.set_counter_sale_review(true);
                    app.set_status_text(format!("Sale {reference} requires review. {message} Wait before taking payment or releasing goods.").into());
                }
                Progress::Posted(receipt) => {
                    let (endpoint, token) = state
                        .pending_sale
                        .as_ref()
                        .map(|pending| pending.print.clone())
                        .unwrap_or_default();
                    state.pending_sale = None;
                    state.corrects_sale = None;
                    if let Ok(path) = env::var("KHITMEE_NATIVE_OUTCOME") {
                        write_native_outcome(&path, &id, &receipt);
                    }
                    finish_counter_post(&app, &mut state, &id, Ok(receipt), endpoint, token);
                }
                Progress::Conflict(message) => {
                    state.pending_sale = None;
                    state.client_voucher_id = new_client_voucher_id();
                    finish_counter_post(&app, &mut state, &id, Err(khitmee_erp::ErpError(message).into()), String::new(), String::new());
                }
                Progress::Failed(message) | Progress::Rejected(message) => {
                    let failed = state
                        .pending_sale
                        .as_ref()
                        .is_some_and(|pending| pending.request_id.is_some());
                    state.pending_sale = None;
                    if failed {
                        state.corrects_sale = Some(id.clone());
                        state.client_voucher_id = new_client_voucher_id();
                    }
                    finish_counter_post(&app, &mut state, &id, Err(khitmee_erp::ErpError(message).into()), String::new(), String::new());
                }
            }
        })
        },
    );
}

fn arm_sale_check(
    app: &AppWindow,
    pending: &PendingSale,
    client: ErpClient,
    generation: u64,
    delay: u64,
) {
    let weak = app.as_weak();
    let submission = pending.submission.clone();
    Timer::single_shot(std::time::Duration::from_secs(delay), move || {
        let Some(app) = weak.upgrade() else { return };
        let current = PILOT_STATE.with(|slot| {
            slot.borrow().as_ref().is_some_and(|state| {
                let state = state.borrow();
                state.counter_submit_generation.is_current(generation)
                    && state.pending_sale.is_some()
            })
        });
        if current {
            dispatch_sale(
                &app,
                client,
                submission,
                generation,
                Operation::Check,
                (delay * 2).min(8),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::counter_sale::SaleTerms;
    use serde_json::json;

    fn pending_with_printer_type(printer_type: &str) -> PendingSale {
        PendingSale {
            submission: SaleSubmission::new(
                "client",
                "Shop",
                "Customer",
                "Selling",
                &[],
                None,
                printer_type,
                None,
                &SaleTerms::fallback(),
            ),
            request_id: None,
            replay_allowed: true,
            print: Default::default(),
        }
    }

    fn pending() -> PendingSale {
        pending_with_printer_type("voucher")
    }

    fn status(status: &str) -> Value {
        json!({"client_voucher_id": "client", "request_id": "REQ-1", "status_url": "/status", "status": status})
    }

    #[test]
    fn lost_acceptance_checks_status_without_submitting_again() {
        let mut sale = pending();
        let lost = SaleRequestError::Retry {
            message: "lost response".into(),
            after_secs: 0,
        };
        assert!(matches!(
            sale.advance(Operation::Submit, Err(lost)),
            Progress::Wait { .. }
        ));
        assert!(matches!(
            sale.advance(Operation::Check, Ok(status("posting"))),
            Progress::Wait { .. }
        ));
        assert!(matches!(
            sale.advance(Operation::Check, Err(SaleRequestError::NotFound)),
            Progress::Review(_)
        ));
        let mut posted = status("posted");
        posted["voucher_no"] = json!("INV-1");
        let receipt = json!({"voucher_no": "INV-1", "receipt_payload": {}});
        posted["receipt"] = receipt.clone();
        let mut expected = receipt;
        expected["receipt_payload"]["printer_type"] = json!("voucher");
        assert_eq!(
            sale.advance(Operation::Check, Ok(posted)),
            Progress::Posted(expected)
        );
    }

    #[test]
    fn recovered_status_uses_the_pending_sale_printer_type() {
        let mut sale = pending_with_printer_type("a4");
        let mut posted = status("posted");
        posted["voucher_no"] = json!("INV-1");
        posted["receipt"] = json!({
            "voucher_no": "INV-1",
            "receipt_payload": {"voucher_no": "INV-1", "printer_type": "voucher"}
        });

        assert_eq!(
            sale.advance(Operation::Check, Ok(posted)),
            Progress::Posted(json!({
                "voucher_no": "INV-1",
                "receipt_payload": {"voucher_no": "INV-1", "printer_type": "a4"}
            }))
        );
    }

    #[test]
    fn cancelled_legacy_status_without_a_request_id_requires_review() {
        let mut sale = pending();
        let cancelled = json!({
            "client_voucher_id": "client",
            "request_id": null,
            "status_url": "/status",
            "status": "needs_review",
            "error": {"code": "cancelled", "message": "The Sales Invoice INV-1 was cancelled."}
        });

        assert_eq!(
            sale.advance(Operation::Check, Ok(cancelled)),
            Progress::Review("The Sales Invoice INV-1 was cancelled.".into())
        );
    }

    #[test]
    fn failed_acceptance_returns_the_server_error_for_correction() {
        let mut sale = pending();
        let mut failed = status("failed");
        failed["error"] = json!({"code": "terms_changed", "message": "Prices changed."});
        assert_eq!(
            sale.advance(Operation::Submit, Ok(failed)),
            Progress::Failed("Prices changed.".into())
        );
        assert_eq!(sale.request_id.as_deref(), Some("REQ-1"));
    }

    #[test]
    fn needs_review_409_and_unstructured_4xx_keep_pending_sale_for_review() {
        let mut sale = pending();
        let review = SaleRequestError::Review(
            "Ask a supervisor to reconcile this request before accepting payment or releasing goods.".into(),
        );
        assert_eq!(
            sale.advance(Operation::Submit, Err(review)),
            Progress::Review(
                "Ask a supervisor to reconcile this request before accepting payment or releasing goods.".into()
            )
        );

        let mut replay_sale = pending();
        assert_eq!(
            replay_sale.advance(
                Operation::Replay,
                Err(SaleRequestError::Review("Ask a supervisor.".into()))
            ),
            Progress::Review("Ask a supervisor.".into())
        );
    }

    #[test]
    fn replay_rejection_and_idempotency_conflict_unlock_instead_of_freezing() {
        let mut replay_sale = pending();
        assert_eq!(
            replay_sale.advance(
                Operation::Replay,
                Err(SaleRequestError::Rejected(
                    "Warehouse access revoked.".into()
                )),
            ),
            Progress::Rejected("Warehouse access revoked.".into())
        );

        let mut conflict_sale = pending();
        assert_eq!(
            conflict_sale.advance(
                Operation::Submit,
                Err(SaleRequestError::Conflict(
                    "Use a new client voucher ID.".into()
                )),
            ),
            Progress::Conflict("Use a new client voucher ID.".into())
        );
    }

    #[test]
    fn recovery_journal_roundtrips_pending_sale_transfer_and_prints() {
        let journal = CounterRecoveryJournal {
            version: 1,
            pending_sale: Some(pending_with_printer_type("a4")),
            pending_transfer: Some(PendingTransfer {
                client_voucher_id: "tr-1".into(),
                warehouse: "Shop - KMD".into(),
                target_warehouse: "Hub - KMD".into(),
                transfer_mode: "direct".into(),
                outgoing_stock_entry: String::new(),
                items: vec![SaleItem {
                    item_code: "ITEM-1".into(),
                    qty: 2.0,
                    uom: "Nos".into(),
                    rate: None,
                }],
                print_format: "voucher".into(),
                print: ("http://127.0.0.1:9191/print".into(), "tok".into()),
            }),
            pending_counter_prints: vec![crate::PendingCounterPrint {
                voucher_no: "SINV-001".into(),
                endpoint: "http://127.0.0.1:9191/print".into(),
                token: "tok".into(),
                payload: json!({"voucher_no": "SINV-001"}),
                attempted: true,
            }],
        };
        let encoded = serde_json::to_vec(&journal).expect("serialize journal");
        let decoded: CounterRecoveryJournal =
            serde_json::from_slice(&encoded).expect("deserialize journal");
        assert_eq!(decoded.version, 1);
        assert_eq!(
            decoded
                .pending_sale
                .as_ref()
                .map(|p| p.submission.printer_type()),
            Some("a4")
        );
        assert_eq!(
            decoded
                .pending_transfer
                .as_ref()
                .map(|t| t.client_voucher_id.as_str()),
            Some("tr-1")
        );
        assert_eq!(decoded.pending_counter_prints.len(), 1);
    }

    #[test]
    fn transfer_error_classification_locks_uncertain_transport_errors_only() {
        assert!(is_uncertain_transfer_error(&khitmee_erp::ErpError(
            "operation timed out".into()
        )));
        assert!(is_uncertain_transfer_error(&khitmee_erp::ErpError(
            "HTTP 503: Service Unavailable".into()
        )));
        assert!(!is_uncertain_transfer_error(&khitmee_erp::ErpError(
            "HTTP 417: ValidationError: Insufficient stock".into()
        )));
        assert!(is_transfer_idempotency_conflict(&khitmee_erp::ErpError(
            "HTTP 409: idempotency_conflict".into()
        )));
    }

    #[test]
    fn transfer_error_classification_detects_real_reqwest_transport_failures() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .expect("client");
        let err = client
            .post(format!("http://{addr}/api/method/khitmee_ops.api.vouchers.submit_transfer"))
            .send()
            .expect_err("dropped socket should fail");
        let _ = handle.join();
        assert!(is_uncertain_transfer_error(&err));
    }

    #[test]
    fn switching_account_clears_previous_accounts_in_memory_pending_state() {
        let mut state = PilotState::default();
        let account_a = ("http://erp.local".to_owned(), "cashier_a@example.com".to_owned());
        let account_b = ("http://erp.local".to_owned(), "cashier_b@example.com".to_owned());
        state.counter_recovery_owner = Some(account_a.clone());
        state.counter_submission = Some("client".into());
        state.pending_sale = Some(pending());
        state.pending_counter_prints.push_back(crate::PendingCounterPrint {
            voucher_no: "SINV-A".into(),
            endpoint: "http://127.0.0.1:9191/print".into(),
            token: "tok".into(),
            payload: json!({"voucher_no": "SINV-A"}),
            attempted: true,
        });

        assert!(!reset_in_memory_recovery_for_identity_change(&mut state, &account_a));
        assert!(state.pending_sale.is_some());
        assert_eq!(state.pending_counter_prints.len(), 1);

        assert!(reset_in_memory_recovery_for_identity_change(&mut state, &account_b));
        assert!(state.pending_sale.is_none());
        assert!(state.pending_transfer.is_none());
        assert!(state.counter_submission.is_none());
        assert!(state.pending_counter_prints.is_empty());
        assert_eq!(state.counter_recovery_owner, Some(account_b));
    }

    #[test]
    fn write_recovery_atomic_surfaces_unwritable_path_errors() {
        let temp = tempfile::tempdir().expect("temp dir");
        let blocker = temp.path().join("not-a-directory");
        fs::write(&blocker, b"file").expect("create blocker file");
        let target = blocker.join("journal.json");
        let journal = CounterRecoveryJournal {
            version: 1,
            pending_sale: Some(pending()),
            pending_transfer: None,
            pending_counter_prints: Vec::new(),
        };
        assert!(write_recovery_atomic(&target, &journal).is_err());
    }
}
