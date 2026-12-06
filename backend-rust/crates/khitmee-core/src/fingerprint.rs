//! Exact SHA-256 request & sale fingerprinting and idempotency key helpers.
//!
//! Guaranteed byte-for-byte identical to `apps/khitmee_ops/khitmee_ops/api/payloads.py`:
//! - `normalize_client_voucher_id` (trim, non-empty, <= 140 chars)
//! - `idempotency_key` (`"{user}:{kind}:{client_voucher_id}"`)
//! - `request_fingerprint` (transfers & legacy unordered sales)
//! - `sale_fingerprint` (ordered items + optional `override_rate` with `-0.0` folded to `0.0`)
//! - Python `json.dumps(..., sort_keys=True, separators=(",", ":"))` float formatting (`1.0`, not `1`)
//!   and ASCII-escaping parity (`ensure_ascii=True` default in Python `json.dumps`!).

use crate::rounding::format_python_float;
use khitmee_proto::EngineError;
use khitmee_proto::wire::VoucherItemInput;
use rust_decimal::prelude::ToPrimitive;
use sha2::{Digest, Sha256};

pub const MAX_CLIENT_VOUCHER_ID_LENGTH: usize = 140;

/// Exact port of `payloads.normalize_client_voucher_id`.
pub fn normalize_client_voucher_id(raw: &str) -> Result<String, EngineError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EngineError::Validation(
            "client_voucher_id is required".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_CLIENT_VOUCHER_ID_LENGTH {
        return Err(EngineError::Validation(
            "client_voucher_id is too long".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Exact port of `payloads.idempotency_key`.
pub fn idempotency_key(
    voucher_kind: &str,
    client_voucher_id: &str,
    user: Option<&str>,
) -> Result<String, EngineError> {
    let normalized = normalize_client_voucher_id(client_voucher_id)?;
    match user {
        Some(u) if !u.is_empty() => Ok(format!("{u}:{voucher_kind}:{normalized}")),
        _ => Ok(format!("{voucher_kind}:{normalized}")),
    }
}

/// Serialize a JSON string identically to Python `json.dumps(s, ensure_ascii=True)`.
///
/// Python's `json.dumps` escapes all non-ASCII code points as `\uXXXX` (or surrogate pairs
/// for U+10000+) by default (`ensure_ascii=True`). Matching this ensures Myanmar Unicode or
/// accented item/customer/warehouse names hash byte-for-byte identically to Python!
pub fn write_python_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if c.is_ascii() => out.push(c),
            c => {
                use std::fmt::Write;
                let code = c as u32;
                if code <= 0xFFFF {
                    let _ = write!(out, "\\u{code:04x}");
                } else {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        let _ = write!(out, "\\u{unit:04x}");
                    }
                }
            }
        }
    }
    out.push('"');
}

fn write_opt_str(out: &mut String, val: Option<&str>) {
    match val {
        Some(s) => write_python_json_string(out, s.trim()),
        None => out.push_str("null"),
    }
}

#[derive(Debug, Clone)]
struct CanonicalItem {
    item_code: String,
    qty: f64,
    uom: String,
    /// `Some(None)` => `"rate":null`; `Some(Some(v))` => `"rate":v`; `None` => omit key.
    rate: Option<Option<f64>>,
}

impl CanonicalItem {
    fn from_input(item: &VoucherItemInput, include_rate: bool) -> Self {
        let qty = item.qty.to_f64().unwrap_or(0.0);
        // Python `float(item.get("qty") or 0)` converts 0 to 0.0 (never -0.0).
        let qty = if qty == 0.0 { 0.0 } else { qty };
        let rate = if include_rate {
            Some(item.rate.map(|r| {
                let f = r.to_f64().unwrap_or(0.0) + 0.0;
                if f == 0.0 { 0.0 } else { f }
            }))
        } else {
            None
        };
        Self {
            item_code: item.item_code.trim().to_string(),
            qty,
            uom: item.uom.as_deref().unwrap_or("").trim().to_string(),
            rate,
        }
    }

    fn write_json(&self, out: &mut String) {
        // Keys sorted alphabetically: item_code, qty, [rate], uom
        out.push_str("{\"item_code\":");
        write_python_json_string(out, &self.item_code);
        out.push_str(",\"qty\":");
        out.push_str(&format_python_float(self.qty));
        if let Some(rate_opt) = self.rate {
            out.push_str(",\"rate\":");
            match rate_opt {
                Some(r) => out.push_str(&format_python_float(r)),
                None => out.push_str("null"),
            }
        }
        out.push_str(",\"uom\":");
        write_python_json_string(out, &self.uom);
        out.push('}');
    }
}

fn sha256_hex(s: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    hex::encode(hasher.finalize())
}

/// Exact port of `payloads.sale_fingerprint`.
///
/// Keys sorted alphabetically:
/// `customer`, `ordered_items`, `override_rate`, `payment_mode`, `price_list`, `warehouse`.
pub fn sale_fingerprint(
    customer: &str,
    warehouse: &str,
    price_list: &str,
    payment_mode: Option<&str>,
    override_rate: bool,
    items: &[VoucherItemInput],
) -> String {
    let mut json = String::with_capacity(128 + items.len() * 64);
    json.push_str("{\"customer\":");
    write_python_json_string(&mut json, customer.trim());
    json.push_str(",\"ordered_items\":[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            json.push(',');
        }
        CanonicalItem::from_input(item, override_rate).write_json(&mut json);
    }
    json.push_str("],\"override_rate\":");
    json.push_str(if override_rate { "true" } else { "false" });
    json.push_str(",\"payment_mode\":");
    write_opt_str(&mut json, payment_mode);
    json.push_str(",\"price_list\":");
    write_python_json_string(&mut json, price_list.trim());
    json.push_str(",\"warehouse\":");
    write_python_json_string(&mut json, warehouse.trim());
    json.push('}');
    sha256_hex(&json)
}

/// Exact port of `payloads.request_fingerprint` for historical/legacy sales.
///
/// Keys sorted alphabetically:
/// `customer`, `items` (sorted by `(item_code, uom, qty)`), `payment_mode`, `price_list`, `warehouse`.
pub fn legacy_sale_fingerprint(
    customer: &str,
    warehouse: &str,
    price_list: &str,
    payment_mode: Option<&str>,
    items: &[VoucherItemInput],
) -> String {
    let mut canonical: Vec<CanonicalItem> = items
        .iter()
        .map(|i| CanonicalItem::from_input(i, false))
        .collect();
    canonical.sort_by(|a, b| {
        a.item_code
            .cmp(&b.item_code)
            .then_with(|| a.uom.cmp(&b.uom))
            .then_with(|| a.qty.total_cmp(&b.qty))
    });

    let mut json = String::with_capacity(128 + canonical.len() * 64);
    json.push_str("{\"customer\":");
    write_python_json_string(&mut json, customer.trim());
    json.push_str(",\"items\":[");
    for (idx, item) in canonical.iter().enumerate() {
        if idx > 0 {
            json.push(',');
        }
        item.write_json(&mut json);
    }
    json.push_str("],\"payment_mode\":");
    write_opt_str(&mut json, payment_mode);
    json.push_str(",\"price_list\":");
    write_python_json_string(&mut json, price_list.trim());
    json.push_str(",\"warehouse\":");
    write_python_json_string(&mut json, warehouse.trim());
    json.push('}');
    sha256_hex(&json)
}

/// Exact port of `payloads.request_fingerprint` for stock transfers.
///
/// Keys sorted alphabetically:
/// `items` (sorted by `(item_code, uom, qty)`), `outgoing_stock_entry`,
/// `source_warehouse`, `target_warehouse`, `transfer_mode`.
pub fn transfer_fingerprint(
    source_warehouse: &str,
    target_warehouse: &str,
    transfer_mode: &str,
    outgoing_stock_entry: Option<&str>,
    items: &[VoucherItemInput],
) -> String {
    let mut canonical: Vec<CanonicalItem> = items
        .iter()
        .map(|i| CanonicalItem::from_input(i, false))
        .collect();
    canonical.sort_by(|a, b| {
        a.item_code
            .cmp(&b.item_code)
            .then_with(|| a.uom.cmp(&b.uom))
            .then_with(|| a.qty.total_cmp(&b.qty))
    });

    let mut json = String::with_capacity(128 + canonical.len() * 64);
    json.push_str("{\"items\":[");
    for (idx, item) in canonical.iter().enumerate() {
        if idx > 0 {
            json.push(',');
        }
        item.write_json(&mut json);
    }
    json.push_str("],\"outgoing_stock_entry\":");
    write_opt_str(&mut json, outgoing_stock_entry);
    json.push_str(",\"source_warehouse\":");
    write_python_json_string(&mut json, source_warehouse.trim());
    json.push_str(",\"target_warehouse\":");
    write_python_json_string(&mut json, target_warehouse.trim());
    json.push_str(",\"transfer_mode\":");
    write_python_json_string(&mut json, transfer_mode.trim());
    json.push('}');
    sha256_hex(&json)
}

/// Verdict from verifying an existing `tabKhitmee Idempotency Log` row's fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayVerification {
    ExactMatch,
    LegacyMatch,
    Conflict,
}

/// Mirrors `vouchers.py::_verify_replay`.
pub fn verify_replay_fingerprint(
    stored: Option<&str>,
    fingerprint: &str,
    legacy_fingerprint: Option<&str>,
) -> ReplayVerification {
    let stored = stored.unwrap_or("");
    if stored.is_empty() || fingerprint.is_empty() {
        return ReplayVerification::ExactMatch;
    }
    if stored == fingerprint {
        return ReplayVerification::ExactMatch;
    }
    if let Some(legacy) = legacy_fingerprint
        && stored == legacy
    {
        return ReplayVerification::LegacyMatch;
    }
    ReplayVerification::Conflict
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn item(code: &str, qty: &str, uom: Option<&str>, rate: Option<&str>) -> VoucherItemInput {
        VoucherItemInput {
            item_code: code.to_string(),
            qty: Decimal::from_str(qty).unwrap(),
            uom: uom.map(str::to_string),
            rate: rate.map(|r| Decimal::from_str(r).unwrap()),
        }
    }

    #[test]
    fn idempotency_key_and_normalization() {
        assert_eq!(
            idempotency_key("sale", "  abc-123  ", Some("cashier@example.com")).unwrap(),
            "cashier@example.com:sale:abc-123"
        );
        assert!(normalize_client_voucher_id("   ").is_err());
        assert!(normalize_client_voucher_id(&"a".repeat(141)).is_err());
        assert_eq!(
            normalize_client_voucher_id(&"a".repeat(140)).unwrap().len(),
            140
        );
    }

    #[test]
    fn sale_fingerprint_folds_negative_zero_rate() {
        let h1 = sale_fingerprint(
            "KM-CUST-0030",
            "Shop 1 - KMD",
            "Standard Selling",
            Some("Cash"),
            true,
            &[item("KM-00001", "2", Some("Nos"), Some("-0.00"))],
        );
        let h2 = sale_fingerprint(
            "KM-CUST-0030",
            "Shop 1 - KMD",
            "Standard Selling",
            Some("Cash"),
            true,
            &[item("KM-00001", "2", Some("Nos"), Some("0"))],
        );
        assert_eq!(h1, h2);
    }

    #[test]
    fn sale_fingerprint_preserves_item_order_unlike_legacy() {
        let a = item("KM-00001", "1", Some("Nos"), None);
        let b = item("KM-00002", "2", Some("Box"), None);

        let ord_ab = sale_fingerprint("C1", "W1", "PL1", None, false, &[a.clone(), b.clone()]);
        let ord_ba = sale_fingerprint("C1", "W1", "PL1", None, false, &[b.clone(), a.clone()]);
        assert_ne!(ord_ab, ord_ba);

        let leg_ab = legacy_sale_fingerprint("C1", "W1", "PL1", None, &[a.clone(), b.clone()]);
        let leg_ba = legacy_sale_fingerprint("C1", "W1", "PL1", None, &[b, a]);
        assert_eq!(leg_ab, leg_ba);
    }

    #[test]
    fn transfer_fingerprint_sorts_items_canonically() {
        let a = item("KM-00002", "3", Some("Nos"), None);
        let b = item("KM-00001", "1.5", None, None);

        let h1 = transfer_fingerprint("Dist Hub 1 - KMD", "Shop 1 - KMD", "direct", None, &[a.clone(), b.clone()]);
        let h2 = transfer_fingerprint("Dist Hub 1 - KMD", "Shop 1 - KMD", "direct", None, &[b, a]);
        assert_eq!(h1, h2);
    }

    #[test]
    fn unicode_escaping_matches_python_ensure_ascii() {
        let mut s = String::new();
        write_python_json_string(&mut s, "ဆိုင် ၁");
        assert_eq!(s, "\"\\u1006\\u102d\\u102f\\u1004\\u103a \\u1041\"");
    }
}
