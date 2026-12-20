use crate::*;
use khitmee_erp::counter_sale::{SaleRequestError, SaleSubmission};
use serde_json::Value;
use slint::Timer;

pub(crate) struct PendingSale {
    submission: SaleSubmission,
    request_id: Option<String>,
    replay_allowed: bool,
    print: (String, String),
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
    state.pending_sale = Some(PendingSale {
        submission: submission.clone(),
        request_id: None,
        replay_allowed: true,
        print,
    });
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
            let Some(pending) = state.pending_sale.as_mut() else { return };
            match pending.advance(operation, result) {
                Progress::Wait { message, after_secs } => {
                    app.set_status_text(format!("{message} Wait before taking payment or releasing goods.").into());
                    arm_sale_check(&app, pending, client, generation, delay.max(after_secs).min(60));
                }
                Progress::Replay => dispatch_sale(&app, client, pending.submission.clone(), generation, Operation::Replay, delay),
                Progress::Review(message) => {
                    pending.replay_allowed = false;
                    app.set_counter_sale_review(true);
                    let reference = pending.request_id.as_deref().unwrap_or(&id);
                    app.set_status_text(format!("Sale {reference} requires review. {message} Wait before taking payment or releasing goods.").into());
                }
                Progress::Posted(receipt) => {
                    let (endpoint, token) = pending.print.clone();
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
                    let failed = matches!(pending.request_id, Some(_));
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
}
