use crate::{compact_error, ErpClient, SaleItem};
use rust_decimal::prelude::*;
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

const SUBMIT: &str = "khitmee_ops.api.vouchers.submit_sale";
const STATUS: &str = "khitmee_ops.api.vouchers.get_sale_status";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundingMethod {
    BankersLegacy,
    Bankers,
    Commercial,
}

impl RoundingMethod {
    pub fn from_label(label: &str) -> Self {
        match label {
            "Banker's Rounding" => Self::Bankers,
            "Commercial Rounding" => Self::Commercial,
            _ => Self::BankersLegacy,
        }
    }
}

fn pow10(exp: u32) -> Decimal {
    Decimal::from_i128_with_scale(10_i128.pow(exp), 0)
}

fn clean_zero(value: Decimal) -> Decimal {
    if value.is_zero() {
        Decimal::ZERO
    } else {
        value
    }
}

fn scale_by_precision(value: Decimal, precision: i32) -> Decimal {
    if precision == 0 {
        value
    } else if precision > 0 {
        value * pow10(precision as u32)
    } else {
        value / pow10(precision.unsigned_abs())
    }
}

fn unscale_by_precision(value: Decimal, precision: i32) -> Decimal {
    if precision == 0 {
        value
    } else if precision > 0 {
        value / pow10(precision as u32)
    } else {
        value * pow10(precision.unsigned_abs())
    }
}

fn bankers_rounding_legacy(value: Decimal, precision: i32) -> Decimal {
    let scaled = scale_by_precision(value, precision)
        .round_dp_with_strategy(8, RoundingStrategy::MidpointNearestEven);
    let floor = scaled.floor();
    let fraction = scaled - floor;
    let half = Decimal::new(5, 1);
    let rounded = if precision == 0 && fraction == half {
        if (floor % Decimal::from(2)).is_zero() {
            floor
        } else {
            floor + Decimal::ONE
        }
    } else if fraction == half {
        floor + Decimal::ONE
    } else {
        scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven)
    };
    unscale_by_precision(rounded, precision)
}

fn bankers_rounding(value: Decimal, precision: i32) -> Decimal {
    let sign = if value.is_sign_negative() {
        -Decimal::ONE
    } else {
        Decimal::ONE
    };
    let scaled = scale_by_precision(value.abs(), precision)
        .round_dp_with_strategy(12, RoundingStrategy::MidpointNearestEven);
    let rounded = scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven);
    sign * unscale_by_precision(rounded, precision)
}

fn commercial_rounding(value: Decimal, precision: i32) -> Decimal {
    if precision >= 0 {
        value.round_dp_with_strategy(precision as u32, RoundingStrategy::MidpointAwayFromZero)
    } else {
        let scaled = scale_by_precision(value, precision);
        let rounded = scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
        unscale_by_precision(rounded, precision)
    }
}

fn rounded(value: Decimal, precision: i32, method: RoundingMethod) -> Decimal {
    if value.is_zero() {
        return Decimal::ZERO;
    }
    clean_zero(match method {
        RoundingMethod::BankersLegacy => bankers_rounding_legacy(value, precision),
        RoundingMethod::Bankers => bankers_rounding(value, precision),
        RoundingMethod::Commercial => commercial_rounding(value, precision),
    })
}

fn decimal(value: f64) -> Decimal {
    Decimal::from_f64(value).unwrap_or(Decimal::ZERO)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SaleTerms {
    rate_precision: u32,
    amount_precision: u32,
    total_precision: u32,
    rounded_total_precision: u32,
    rounded_total_enabled: bool,
    smallest_currency_fraction_value: Option<Decimal>,
    rounding_method: RoundingMethod,
}

impl SaleTerms {
    pub fn new(
        rate_precision: u32,
        amount_precision: u32,
        total_precision: u32,
        rounded_total_enabled: bool,
        smallest_currency_fraction_value: Option<Decimal>,
        rounding_method: RoundingMethod,
    ) -> Self {
        Self {
            rate_precision: rate_precision.min(9),
            amount_precision: amount_precision.min(9),
            total_precision: total_precision.min(9),
            rounded_total_precision: total_precision.min(9),
            rounded_total_enabled,
            smallest_currency_fraction_value,
            rounding_method,
        }
    }

    pub fn with_rounded_total_precision(mut self, precision: u32) -> Self {
        self.rounded_total_precision = precision.min(9);
        self
    }

    pub fn fallback() -> Self {
        Self::new(2, 2, 2, false, None, RoundingMethod::BankersLegacy)
    }

    fn precision(value: Option<&Value>) -> u32 {
        value.and_then(Value::as_u64).filter(|value| *value <= 9).map(|value| value as u32).unwrap_or(2)
    }

    fn from_context(value: &Value, rounded_total_enabled: bool, method: RoundingMethod) -> Self {
        let fraction = value
            .get("smallest_currency_fraction_value")
            .and_then(Value::as_f64)
            .filter(|fraction| *fraction > 0.0)
            .and_then(Decimal::from_f64_retain);
        Self::new(
            Self::precision(value.get("rate_precision")),
            Self::precision(value.get("amount_precision")),
            Self::precision(value.get("total_precision")),
            rounded_total_enabled,
            fraction,
            method,
        )
        .with_rounded_total_precision(Self::precision(value.get("rounded_total_precision")))
    }

    fn round(&self, value: Decimal, precision: u32) -> Decimal {
        rounded(value, precision as i32, self.rounding_method)
    }

    pub fn rate_precision(&self) -> u32 {
        self.rate_precision
    }

    pub fn amount_precision(&self) -> u32 {
        self.amount_precision
    }

    pub fn payable_total_precision(&self) -> u32 {
        if self.rounded_total_enabled {
            self.rounded_total_precision
        } else {
            self.total_precision
        }
    }

    pub fn line_rate(&self, rate: f64) -> Decimal {
        self.round(decimal(rate), self.rate_precision)
    }

    pub fn line_amount(&self, qty: f64, rate: f64) -> Decimal {
        self.round(decimal(qty) * self.line_rate(rate), self.amount_precision)
    }

    pub fn value_as_f64(value: Decimal) -> f64 {
        value.to_f64().unwrap_or(0.0)
    }

    pub fn line_rate_f64(&self, rate: f64) -> f64 {
        Self::value_as_f64(self.line_rate(rate))
    }

    pub fn line_amount_f64(&self, qty: f64, rate: f64) -> f64 {
        Self::value_as_f64(self.line_amount(qty, rate))
    }

    pub fn total_as_f64(&self, grand_total: Decimal) -> f64 {
        Self::value_as_f64(self.payable_total(grand_total))
    }

    pub fn grand_total(&self, amounts: &[Decimal]) -> Decimal {
        self.round(amounts.iter().copied().sum(), self.total_precision)
    }

    pub fn payable_total(&self, grand_total: Decimal) -> Decimal {
        if !self.rounded_total_enabled {
            return grand_total;
        }
        let adjusted = if let Some(fraction) = self.smallest_currency_fraction_value {
            let half = fraction / Decimal::from(2);
            let mut remainder = grand_total % fraction;
            if remainder < Decimal::ZERO {
                remainder += fraction;
            }
            let remainder = self.round(remainder, self.rounded_total_precision);
            if remainder > half {
                grand_total + fraction - remainder
            } else {
                grand_total - remainder
            }
        } else {
            rounded(grand_total, 0, self.rounding_method)
        };
        self.round(adjusted, self.rounded_total_precision)
    }

    fn format(&self, value: Decimal, precision: u32) -> String {
        format!("{:.*}", precision as usize, self.round(value, precision))
    }

    pub fn displayed_terms(&self, items: &[SaleItem]) -> Option<Value> {
        if items.len() < 100 {
            return None;
        }
        let rates: Vec<_> = items
            .iter()
            .map(|item| self.line_rate(item.rate.unwrap_or_default()))
            .collect();
        let amounts: Vec<_> = items
            .iter()
            .zip(&rates)
            .map(|(item, rate)| self.round(decimal(item.qty) * *rate, self.amount_precision))
            .collect();
        let grand_total = self.grand_total(&amounts);
        let payable_total = self.payable_total(grand_total);
        let total_precision = if self.rounded_total_enabled {
            self.rounded_total_precision
        } else {
            self.total_precision
        };
        Some(json!({
            "rates": rates.iter().map(|rate| self.format(*rate, self.rate_precision)).collect::<Vec<_>>(),
            "amounts": amounts.iter().map(|amount| self.format(*amount, self.amount_precision)).collect::<Vec<_>>(),
            "total": self.format(payable_total, total_precision),
        }))
    }
}

#[derive(Clone, Debug, Default)]
pub struct SaleTermSettings {
    pub default_currency: String,
    pub company_currencies: HashMap<String, String>,
    currencies: HashMap<String, SaleTerms>,
}

impl SaleTermSettings {
    pub fn from_counter_context(context: &Value) -> Self {
        let sale_terms = context.get("sale_terms").cloned().unwrap_or_else(|| json!({}));
        let method = RoundingMethod::from_label(sale_terms["rounding_method"].as_str().unwrap_or(""));
        let rounded_total_enabled = sale_terms["rounded_total_enabled"].as_bool().unwrap_or(false);
        let company_currencies = sale_terms
            .get("company_currencies")
            .and_then(Value::as_object)
            .map(|rows| {
                rows.iter()
                    .filter_map(|(company, currency)| currency.as_str().map(|currency| (company.clone(), currency.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let currencies = sale_terms
            .get("currencies")
            .and_then(Value::as_object)
            .map(|rows| {
                rows.iter()
                    .map(|(currency, terms)| {
                        (currency.clone(), SaleTerms::from_context(terms, rounded_total_enabled, method))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            default_currency: sale_terms["default_currency"].as_str().unwrap_or_default().to_owned(),
            company_currencies,
            currencies,
        }
    }

    pub fn terms_for(&self, currency: &str) -> SaleTerms {
        self.currencies.get(currency).cloned().unwrap_or_else(SaleTerms::fallback)
    }
}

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
        terms: &SaleTerms,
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
        if let Some(displayed_terms) = terms.displayed_terms(items) {
            payload["displayed_terms"] = displayed_terms;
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

    fn legacy_terms(precision: u32, rounded_total_enabled: bool) -> SaleTerms {
        SaleTerms::new(
            precision,
            precision,
            precision,
            rounded_total_enabled,
            None,
            RoundingMethod::BankersLegacy,
        )
    }

    fn identical_items(count: usize, qty: f64, rate: f64) -> Vec<SaleItem> {
        vec![
            SaleItem {
                item_code: "TEST".into(),
                qty,
                uom: "Nos".into(),
                rate: Some(rate),
            };
            count
        ]
    }

    fn sale_with_terms(items: &[SaleItem], terms: &SaleTerms) -> SaleSubmission {
        SaleSubmission::new(
            "test",
            "Shop",
            "Customer",
            "Standard Selling",
            items,
            Some("Cash"),
            "voucher",
            None,
            terms,
        )
    }

    #[test]
    fn displayed_terms_match_the_background_threshold_and_display_precision() {
        let items = identical_items(100, 2.0, 1.25);
        let terms = legacy_terms(2, false);
        let sale = |count| sale_with_terms(&items[..count], &terms);
        assert!(sale(99).payload.get("displayed_terms").is_none());
        let terms = &sale(100).payload["displayed_terms"];
        assert_eq!(terms["rates"], json!(vec!["1.25"; 100]));
        assert_eq!(terms["amounts"], json!(vec!["2.50"; 100]));
        assert_eq!(terms["total"], "250.00");
    }

    #[test]
    fn erpnext_rounding_methods_cover_decimal_ties_and_negative_legacy_halves() {
        let legacy = legacy_terms(1, false);
        assert_eq!(legacy.line_rate(2.45), Decimal::new(25, 1));
        assert_eq!(legacy.line_rate(-1.25), Decimal::new(-12, 1));
        let commercial = SaleTerms::new(2, 2, 2, false, None, RoundingMethod::Commercial);
        assert_eq!(commercial.line_rate(1.005), Decimal::new(101, 2));
        assert_eq!(commercial.line_rate(-1.005), Decimal::new(-101, 2));
    }

    #[test]
    fn displayed_terms_sum_erpnext_rounded_rows() {
        let items = identical_items(100, 0.1, 1.24);
        let terms = sale_with_terms(&items, &legacy_terms(2, false));
        let displayed = &terms.payload["displayed_terms"];
        assert_eq!(displayed["rates"], json!(vec!["1.24"; 100]));
        assert_eq!(displayed["amounts"], json!(vec!["0.12"; 100]));
        assert_eq!(displayed["total"], "12.00");
    }

    #[test]
    fn displayed_terms_quote_erpnext_rounded_payable_total() {
        let items = identical_items(101, 0.5, 333.0);
        let terms = sale_with_terms(&items, &legacy_terms(2, true));
        let displayed = &terms.payload["displayed_terms"];
        assert_eq!(displayed["rates"], json!(vec!["333.00"; 101]));
        assert_eq!(displayed["amounts"], json!(vec!["166.50"; 101]));
        assert_eq!(displayed["total"], "16816.00");
    }

    #[test]
    fn displayed_terms_preserve_three_decimal_currency_precision() {
        let items = identical_items(100, 1.0, 1.234);
        let terms = sale_with_terms(&items, &legacy_terms(3, false));
        let displayed = &terms.payload["displayed_terms"];
        assert_eq!(displayed["rates"], json!(vec!["1.234"; 100]));
        assert_eq!(displayed["amounts"], json!(vec!["1.234"; 100]));
        assert_eq!(displayed["total"], "123.400");
    }
}
