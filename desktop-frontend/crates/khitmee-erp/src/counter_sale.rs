use crate::{compact_error, ErpClient, SaleItem};
use serde_json::{json, Value};
use std::time::Duration;

const SUBMIT: &str = "khitmee_ops.api.vouchers.submit_sale";
const STATUS: &str = "khitmee_ops.api.vouchers.get_sale_status";

/// The exact submitted basket is kept for a possible replay with the same ID.
#[derive(Clone)]
pub struct SaleSubmission {
    pub client_voucher_id: String,
    payload: Value,
}

impl SaleSubmission {
    pub fn new(
        id: &str,
        warehouse: &str,
        customer: &str,
        price_list: &str,
        items: &[SaleItem],
        payment_mode: Option<&str>,
        printer_type: &str,
        corrects: Option<&str>,
    ) -> Self {
        let mut payload = json!({
            "client_voucher_id": id,
            "warehouse": warehouse,
            "customer": customer,
            "price_list": price_list,
            "items": items,
            "payment_mode": payment_mode,
            "printer_type": printer_type,
        });
        if items.len() >= 100 {
            let rates: Vec<_> = items
                .iter()
                .map(|item| item.rate.unwrap_or_default())
                .collect();
            let amounts: Vec<_> = items
                .iter()
                .zip(&rates)
                .map(|(item, rate)| item.qty * rate)
                .collect();
            payload["displayed_terms"] = json!({
                "rates": rates.iter().map(|rate| format!("{rate:.2}")).collect::<Vec<_>>(),
                "amounts": amounts.iter().map(|amount| format!("{amount:.2}")).collect::<Vec<_>>(),
                "total": format!("{:.2}", amounts.iter().sum::<f64>()),
            });
        }
        if let Some(corrects) = corrects {
            payload["corrects_client_voucher_id"] = json!(corrects);
        }
        Self {
            client_voucher_id: id.to_owned(),
            payload,
        }
    }

    pub fn printer_type(&self) -> &str {
        self.payload["printer_type"].as_str().unwrap_or("voucher")
    }
}

#[derive(Debug)]
pub enum SaleRequestError {
    NotFound,
    Rejected(String),
    Retry { message: String, after_secs: u64 },
    Review(String),
}

impl std::fmt::Display for SaleRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("No sale was found for this request."),
            Self::Rejected(message) | Self::Retry { message, .. } | Self::Review(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for SaleRequestError {}

impl ErpClient {
    pub fn send_counter_sale(&self, sale: &SaleSubmission) -> Result<Value, SaleRequestError> {
        self.counter_sale_request(
            self.client
                .post(format!("{}/api/method/{SUBMIT}", self.base_url))
                .json(&sale.payload),
        )
    }

    pub fn counter_sale_status(&self, id: &str) -> Result<Value, SaleRequestError> {
        self.counter_sale_request(
            self.client
                .get(format!("{}/api/method/{STATUS}", self.base_url))
                .query(&[("client_voucher_id", id)]),
        )
    }

    fn counter_sale_request(
        &self,
        mut request: reqwest::blocking::RequestBuilder,
    ) -> Result<Value, SaleRequestError> {
        if let Some(token) = self.csrf_token() {
            request = request.header("X-Frappe-CSRF-Token", token);
        }
        let response = request
            .timeout(Duration::from_secs(30))
            .send()
            .map_err(|error| SaleRequestError::Retry {
                message: error.to_string(),
                after_secs: 0,
            })?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_default();
        let body: Value = response.json().map_err(|error| SaleRequestError::Retry {
            message: error.to_string(),
            after_secs: retry_after,
        })?;
        let message = body.get("message").unwrap_or(&body);
        if status.is_success() {
            return Ok(message.clone());
        }
        let error = message["error"]["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| compact_error(&body));
        Err(match status.as_u16() {
            404 if message["error"]["code"] == "not_found" => SaleRequestError::NotFound,
            400 | 403 | 417 | 422
                if body.get("exc_type").is_some() || body.get("_server_messages").is_some() =>
            {
                SaleRequestError::Rejected(error)
            }
            408 | 429 | 500..=599 => SaleRequestError::Retry {
                message: error,
                after_secs: retry_after,
            },
            _ => SaleRequestError::Review(error),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displayed_terms_match_the_background_threshold_and_display_precision() {
        let item = SaleItem {
            item_code: "TEST".into(),
            qty: 2.0,
            uom: "Nos".into(),
            rate: Some(1.25),
        };
        let items = vec![item; 100];
        let sale = |count| {
            SaleSubmission::new(
                "test",
                "Shop",
                "Customer",
                "Standard Selling",
                &items[..count],
                Some("Cash"),
                "voucher",
                None,
            )
        };
        assert!(sale(99).payload.get("displayed_terms").is_none());
        let terms = &sale(100).payload["displayed_terms"];
        assert_eq!(terms["rates"], json!(vec!["1.25"; 100]));
        assert_eq!(terms["amounts"], json!(vec!["2.50"; 100]));
        assert_eq!(terms["total"], "250.00");
    }
}
