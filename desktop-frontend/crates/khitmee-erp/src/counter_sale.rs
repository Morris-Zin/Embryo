use crate::{compact_error, ErpClient, SaleItem};
use rust_decimal::prelude::*;
use rust_decimal::Decimal;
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

fn float_ulp(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::from_bits(1);
    }
    let exp_bits = ((x.abs().to_bits() >> 52) & 0x7ff) as i32;
    if exp_bits <= 52 {
        f64::from_bits(1)
    } else {
        2_f64.powi(exp_bits - 1075)
    }
}

fn clean_zero_f64(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn round_exact_decimal(x: f64, ndigits: u32, half_away: bool) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return 0.0;
    }
    let bits = x.to_bits();
    let neg = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & 0x000f_ffff_ffff_ffff;
    let mantissa = if exp_bits == 0 {
        frac_bits
    } else {
        (1_u64 << 52) | frac_bits
    };
    let exp = if exp_bits == 0 {
        -1074
    } else {
        exp_bits - 1075
    };
    if exp >= 0 {
        return x;
    }
    let k = (-exp) as u32;
    let pow10 = 10_u128.pow(ndigits);
    let num = (mantissa as u128) * pow10;
    if k >= 104 {
        return if neg { -0.0 } else { 0.0 };
    }
    let den = 1_u128 << k;
    let mut q = num / den;
    let twice_rem = (num % den) << 1;
    if twice_rem > den || (twice_rem == den && (half_away || (q & 1) == 1)) {
        q += 1;
    }
    if q == 0 {
        return if neg { -0.0 } else { 0.0 };
    }
    let mag = if ndigits == 0 {
        q as f64
    } else {
        let digits = q.to_string();
        let text = if digits.len() <= ndigits as usize {
            format!("0.{}{digits}", "0".repeat(ndigits as usize - digits.len()))
        } else {
            let split = digits.len() - ndigits as usize;
            format!("{}.{}", &digits[..split], &digits[split..])
        };
        text.parse::<f64>().unwrap_or(0.0)
    };
    if neg {
        -mag
    } else {
        mag
    }
}

pub fn frappe_flt(value: f64, precision: u32, method: RoundingMethod) -> f64 {
    if !value.is_finite() || value == 0.0 {
        return 0.0;
    }
    let precision = precision.min(15);
    match method {
        RoundingMethod::Commercial => {
            let ulp = float_ulp(value);
            if ulp >= 10_f64.powi(-(precision as i32)) / 4.0 {
                clean_zero_f64(round_exact_decimal(value, precision, true))
            } else {
                let bumped = value + if value < 0.0 { -ulp } else { ulp };
                clean_zero_f64(round_exact_decimal(bumped, precision, false))
            }
        }
        RoundingMethod::Bankers => {
            let scale = 10_f64.powi(precision as i32);
            let scaled = value.abs() * scale;
            if !scaled.is_finite() {
                return value;
            }
            let mut units = round_exact_decimal(scaled, 12, false);
            if units == 0.0 {
                return 0.0;
            }
            let lower = units.floor();
            let epsilon = 2_f64.powf(units.log2() - 52.0);
            if epsilon < 0.5 && (units - (lower + 0.5)).abs() < epsilon {
                units = lower + (lower % 2.0);
            }
            let result = round_exact_decimal(units, 0, false) / scale;
            if result == 0.0 {
                0.0
            } else if value < 0.0 {
                -result
            } else {
                result
            }
        }
        RoundingMethod::BankersLegacy => {
            let scale = 10_f64.powi(precision as i32);
            let scaled = value * scale;
            if !scaled.is_finite() {
                return value;
            }
            let units = round_exact_decimal(scaled, 8, false);
            let lower = units.floor();
            if precision != 0 && units - lower == 0.5 {
                clean_zero_f64((lower + 1.0) / scale)
            } else {
                clean_zero_f64(round_exact_decimal(units, 0, false) / scale)
            }
        }
    }
}

fn decimal(value: f64) -> Decimal {
    Decimal::from_f64(if value == 0.0 { 0.0 } else { value }).unwrap_or(Decimal::ZERO)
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
        value
            .and_then(Value::as_u64)
            .filter(|value| *value <= 9)
            .map(|value| value as u32)
            .unwrap_or(2)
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

    fn round_f64(&self, value: f64, precision: u32) -> f64 {
        frappe_flt(value, precision, self.rounding_method)
    }

    fn round(&self, value: Decimal, precision: u32) -> Decimal {
        decimal(self.round_f64(value.to_f64().unwrap_or(0.0), precision))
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
        decimal(self.round_f64(rate, self.rate_precision))
    }

    pub fn line_amount(&self, qty: f64, rate: f64) -> Decimal {
        let rounded_rate = self.round_f64(rate, self.rate_precision);
        decimal(self.round_f64(qty * rounded_rate, self.amount_precision))
    }

    pub fn value_as_f64(value: Decimal) -> f64 {
        value.to_f64().unwrap_or(0.0)
    }

    pub fn line_rate_f64(&self, rate: f64) -> f64 {
        self.round_f64(rate, self.rate_precision)
    }

    pub fn line_amount_f64(&self, qty: f64, rate: f64) -> f64 {
        let rounded_rate = self.round_f64(rate, self.rate_precision);
        self.round_f64(qty * rounded_rate, self.amount_precision)
    }

    pub fn total_as_f64(&self, grand_total: Decimal) -> f64 {
        Self::value_as_f64(self.payable_total(grand_total))
    }

    pub fn grand_total(&self, amounts: &[Decimal]) -> Decimal {
        let sum: f64 = amounts.iter().filter_map(Decimal::to_f64).sum();
        decimal(self.round_f64(sum, self.total_precision))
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
            self.round(grand_total, 0)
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
            .map(|item| self.line_amount(item.qty, item.rate.unwrap_or_default()))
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
        let sale_terms = context
            .get("sale_terms")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let method =
            RoundingMethod::from_label(sale_terms["rounding_method"].as_str().unwrap_or(""));
        let rounded_total_enabled = sale_terms["rounded_total_enabled"]
            .as_bool()
            .unwrap_or(false);
        let company_currencies = sale_terms
            .get("company_currencies")
            .and_then(Value::as_object)
            .map(|rows| {
                rows.iter()
                    .filter_map(|(company, currency)| {
                        currency
                            .as_str()
                            .map(|currency| (company.clone(), currency.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let currencies = sale_terms
            .get("currencies")
            .and_then(Value::as_object)
            .map(|rows| {
                rows.iter()
                    .map(|(currency, terms)| {
                        (
                            currency.clone(),
                            SaleTerms::from_context(terms, rounded_total_enabled, method),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            default_currency: sale_terms["default_currency"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            company_currencies,
            currencies,
        }
    }

    pub fn terms_for(&self, currency: &str) -> SaleTerms {
        self.currencies
            .get(currency)
            .cloned()
            .unwrap_or_else(SaleTerms::fallback)
    }
}

/// The exact submitted basket is kept for a possible replay with the same ID.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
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

#[derive(Debug, PartialEq, Eq)]
pub enum SaleRequestError {
    NotFound,
    Rejected(String),
    Conflict(String),
    Retry { message: String, after_secs: u64 },
    Review(String),
}

impl std::fmt::Display for SaleRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("No sale was found for this request."),
            Self::Rejected(message)
            | Self::Conflict(message)
            | Self::Retry { message, .. }
            | Self::Review(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SaleRequestError {}

fn classify_sale_error(status: u16, body: &Value, retry_after: u64) -> SaleRequestError {
    let message = body.get("message").unwrap_or(body);
    let error = message["error"]["message"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| compact_error(body));
    match status {
        404 if message["error"]["code"] == "not_found" => SaleRequestError::NotFound,
        409 if message["error"]["code"] == "idempotency_conflict" => {
            SaleRequestError::Conflict(error)
        }
        400 | 403 | 417 | 422
            if body.get("exc_type").is_some()
                || body.get("exception").is_some()
                || body.get("_server_messages").is_some() =>
        {
            SaleRequestError::Rejected(error)
        }
        408 | 429 | 500..=599 => SaleRequestError::Retry {
            message: error,
            after_secs: retry_after,
        },
        _ => SaleRequestError::Review(error),
    }
}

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
        Err(classify_sale_error(status.as_u16(), &body, retry_after))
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

    #[test]
    fn frappe_flt_matches_erpnext_large_values_and_midpoints() {
        let cases = [
            (76054837.835, 2, RoundingMethod::BankersLegacy, 76054837.83),
            (76054837.835, 2, RoundingMethod::Bankers, 76054837.84),
            (76054837.835, 2, RoundingMethod::Commercial, 76054837.84),
            (
                -76054837.835,
                2,
                RoundingMethod::BankersLegacy,
                -76054837.83,
            ),
            (-76054837.835, 2, RoundingMethod::Bankers, -76054837.84),
            (-76054837.835, 2, RoundingMethod::Commercial, -76054837.84),
            (1.005, 2, RoundingMethod::BankersLegacy, 1.01),
            (1.005, 2, RoundingMethod::Bankers, 1.0),
            (1.005, 2, RoundingMethod::Commercial, 1.01),
            (-1.005, 2, RoundingMethod::BankersLegacy, -1.0),
            (-1.005, 2, RoundingMethod::Bankers, -1.0),
            (-1.005, 2, RoundingMethod::Commercial, -1.01),
            (1.00499999999, 2, RoundingMethod::BankersLegacy, 1.01),
            (1.00499999999, 2, RoundingMethod::Bankers, 1.0),
            (1.00499999999, 2, RoundingMethod::Commercial, 1.0),
            (1e13 + 0.125, 3, RoundingMethod::Bankers, 10000000000000.123),
            (
                1e13 + 0.125,
                3,
                RoundingMethod::Commercial,
                10000000000000.125,
            ),
        ];
        for (value, precision, method, expected) in cases {
            assert_eq!(
                frappe_flt(value, precision, method),
                expected,
                "{method:?}({value}, {precision})"
            );
        }
        let terms = SaleTerms::new(2, 2, 2, false, None, RoundingMethod::Bankers);
        assert_eq!(terms.line_rate_f64(76054837.835), 76054837.84);
        assert_eq!(terms.line_amount_f64(1.0, 76054837.835), 76054837.84);
    }

    #[test]
    fn http_4xx_and_409_classification_separates_review_from_definitive_rejection() {
        let needs_review = json!({
            "message": { "error": { "code": "needs_review", "message": "Ask a supervisor to reconcile." } }
        });
        assert_eq!(
            classify_sale_error(409, &needs_review, 0),
            SaleRequestError::Review("Ask a supervisor to reconcile.".into())
        );

        let conflict = json!({
            "message": { "error": { "code": "idempotency_conflict", "message": "Use a new ID." } }
        });
        assert_eq!(
            classify_sale_error(409, &conflict, 0),
            SaleRequestError::Conflict("Use a new ID.".into())
        );

        let unknown_409 =
            json!({ "message": { "error": { "code": "other", "message": "Other" } } });
        assert_eq!(
            classify_sale_error(409, &unknown_409, 0),
            SaleRequestError::Review("Other".into())
        );

        let server_rejected = json!({
            "exc_type": "PermissionError",
            "message": { "error": { "message": "Access denied." } }
        });
        assert_eq!(
            classify_sale_error(403, &server_rejected, 0),
            SaleRequestError::Rejected("Access denied.".into())
        );

        let proxy_403 = json!({ "message": { "error": { "message": "Proxy forbidden." } } });
        assert_eq!(
            classify_sale_error(403, &proxy_403, 0),
            SaleRequestError::Review("Proxy forbidden.".into())
        );
    }
}
