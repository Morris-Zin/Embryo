//! Exact Frappe v16 rounding (`flt`), precision envelopes, and site defaults/timezone loaders.

use chrono::{FixedOffset, NaiveDate, NaiveDateTime};
use khitmee_proto::{EngineError, RoundingMethod, schema_catalog};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::{Decimal, RoundingStrategy};
use sqlx::{MySql, Pool, Row};

/// Scale of `DECIMAL(18, 6)` summary columns in `tabDaily Profit by Shop`.
pub const SUMMARY_STORAGE_SCALE: i32 = 6;

/// Frozen calculation version matching `khitmee_ops.profit_summary.store.CALC_VERSION`.
pub const CALC_VERSION: i32 = 2;

/// Margin matching `fast_gross_profit.py::ROUNDING_AMBIGUITY_MARGIN`.
pub const ROUNDING_AMBIGUITY_MARGIN: f64 = 1e-5;

/// Default precision and rounding settings matching `store.current_day_flags()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteProfitFlags {
    pub calc_version: i32,
    pub currency_precision: i32,
    pub float_precision: i32,
    pub rounding_method: RoundingMethod,
}

impl Default for SiteProfitFlags {
    fn default() -> Self {
        Self {
            calc_version: CALC_VERSION,
            currency_precision: 3,
            float_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
        }
    }
}

/// Normative additive magnitude cap matching `budget.py::MAX_SAFE_ABS_SUM`:
/// `min(10^11, 10^(14 - precision))`.
pub fn max_safe_abs_sum(precision: i32) -> Decimal {
    let exp = (14 - precision).clamp(0, 11) as u32;
    let ten_pow = 10_i128.pow(exp);
    let cap = ten_pow.min(100_000_000_000_i128);
    Decimal::from_i128_with_scale(cap, 0)
}

/// Exact Frappe `flt(value, precision, rounding_method)` parity implementation
/// verified against `frappe/utils/data.py` (Frappe 16.60.2).
pub fn flt(value: f64, precision: Option<i32>, method: RoundingMethod) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let Some(prec) = precision else {
        return normalize_zero(value);
    };
    let out = match method {
        RoundingMethod::BankersLegacy => bankers_rounding_legacy(value, prec),
        RoundingMethod::Bankers => decimal_round_f64(value, prec, RoundingStrategy::MidpointNearestEven),
        RoundingMethod::Commercial => {
            decimal_round_f64(value, prec, RoundingStrategy::MidpointAwayFromZero)
        }
    };
    normalize_zero(out)
}

/// Convenience helper for rounding a `Decimal` through exact Frappe `flt()` semantics.
pub fn flt_decimal(value: Decimal, precision: i32, method: RoundingMethod) -> f64 {
    match method {
        RoundingMethod::BankersLegacy => {
            let as_f64 = value.to_f64().unwrap_or(0.0);
            flt(as_f64, Some(precision), method)
        }
        RoundingMethod::Bankers => {
            let rounded = round_decimal_dp(value, precision, RoundingStrategy::MidpointNearestEven);
            normalize_zero(rounded.to_f64().unwrap_or(0.0))
        }
        RoundingMethod::Commercial => {
            let rounded =
                round_decimal_dp(value, precision, RoundingStrategy::MidpointAwayFromZero);
            normalize_zero(rounded.to_f64().unwrap_or(0.0))
        }
    }
}

fn round_decimal_dp(value: Decimal, precision: i32, strategy: RoundingStrategy) -> Decimal {
    if precision >= 0 {
        value.round_dp_with_strategy(precision as u32, strategy)
    } else {
        let factor = Decimal::from_i128_with_scale(10_i128.pow((-precision) as u32), 0);
        (value / factor).round_dp_with_strategy(0, strategy) * factor
    }
}

fn decimal_round_f64(value: f64, precision: i32, strategy: RoundingStrategy) -> f64 {
    let Some(dec) = Decimal::from_f64(value) else {
        return value;
    };
    round_decimal_dp(dec, precision, strategy)
        .to_f64()
        .unwrap_or(value)
}

/// Exact port of Frappe `frappe.utils.data._bankers_rounding_legacy`.
///
/// For `precision > 0`, `decimal_part == 0.5` rounds toward `+inf` (`floor_num + 1.0`).
/// For `precision == 0`, `decimal_part == 0.5` uses banker's round-half-to-even.
fn bankers_rounding_legacy(num: f64, precision: i32) -> f64 {
    let multiplier = 10_f64.powi(precision);
    let raw_scaled = if precision != 0 {
        num * multiplier
    } else {
        num
    };
    let scaled = round_to_8_decimals(raw_scaled);
    let floor_num = scaled.floor();
    let decimal_part = scaled - floor_num;

    let out = if precision == 0 && decimal_part == 0.5 {
        // Note: Python `% 2 == 0` on an integer-valued float matches `(floor_num as i64) % 2 == 0`.
        if (floor_num as i64) % 2 == 0 {
            floor_num
        } else {
            floor_num + 1.0
        }
    } else if decimal_part == 0.5 {
        floor_num + 1.0
    } else {
        scaled.round_ties_even()
    };

    if precision != 0 {
        out / multiplier
    } else {
        out
    }
}

#[inline]
fn round_to_8_decimals(x: f64) -> f64 {
    // Split integer and fractional parts before scaling by 1e8 so large totals
    // (e.g. >90,000 MMK at precision=3, where |x| > 9e7) never overflow f64's 53-bit significand.
    let int_part = x.trunc();
    let frac_part = x.fract();
    int_part + (frac_part * 1e8).round_ties_even() / 1e8
}

#[inline]
fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Mirrors `fast_gross_profit.py::is_rounding_ambiguous`.
pub fn is_rounding_ambiguous(amount: f64, precision: Option<i32>) -> bool {
    let Some(prec) = precision else {
        return false;
    };
    let scale = 10_f64.powi(prec);
    let scaled = amount.abs() * scale;
    let distance_units = (scaled - scaled.floor() - 0.5).abs();
    (distance_units / scale) < ROUNDING_AMBIGUITY_MARGIN
}

/// Format a `f64` identically to Python's `str(float)` for CSV output
/// (e.g., `40.0` -> `"40.0"`, `0.0` -> `"0.0"`, `76.18` -> `"76.18"`).
pub fn format_python_float(value: f64) -> String {
    let v = normalize_zero(value);
    if !v.is_finite() {
        return "0.0".to_string();
    }
    let s = v.to_string();
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        format!("{s}.0")
    } else {
        s
    }
}

/// Parse `SiteProfitFlags` from pre-fetched `tabDefaultValue` and `tabSingles` (`System Settings`)
/// `(key, value)` pairs without extra DB roundtrips.
pub fn parse_site_profit_flags_from_pairs(
    default_pairs: &[(String, Option<String>)],
    single_pairs: &[(String, Option<String>)],
) -> SiteProfitFlags {
    let mut currency_precision: Option<i32> = None;
    let mut float_precision: Option<i32> = None;
    let mut rounding_method_str: Option<String> = None;

    for (key, val) in default_pairs {
        match key.to_ascii_lowercase().as_str() {
            "currency_precision" => {
                if let Some(parsed) = val.as_deref().and_then(parse_nonzero_i32) {
                    currency_precision = Some(parsed);
                }
            }
            "float_precision" => {
                if let Some(parsed) = val.as_deref().and_then(parse_nonzero_i32) {
                    float_precision = Some(parsed);
                }
            }
            "rounding_method" => {
                if let Some(s) = val.as_ref().filter(|s| !s.trim().is_empty()) {
                    rounding_method_str = Some(s.clone());
                }
            }
            _ => {}
        }
    }

    for (field, val) in single_pairs {
        match field.to_ascii_lowercase().as_str() {
            "currency_precision" if currency_precision.is_none() => {
                currency_precision = val.as_deref().and_then(parse_nonzero_i32);
            }
            "float_precision" if float_precision.is_none() => {
                float_precision = val.as_deref().and_then(parse_nonzero_i32);
            }
            "rounding_method" if rounding_method_str.is_none() => {
                rounding_method_str = val.as_ref().filter(|s| !s.trim().is_empty()).cloned();
            }
            _ => {}
        }
    }

    SiteProfitFlags {
        calc_version: CALC_VERSION,
        currency_precision: currency_precision.unwrap_or(3),
        float_precision: float_precision.unwrap_or(2),
        rounding_method: RoundingMethod::from_erpnext_str(rounding_method_str.as_deref()),
    }
}

/// Resolve site local `(NaiveDateTime, NaiveDate)` from already-fetched `(tz_name, utc_now, _db_now)`
/// in zero extra DB roundtrips for all known fixed-offset IANA timezones (including `Asia/Yangon`
/// and Frappe's default `Asia/Kolkata` when `System Settings.time_zone` is `NULL`/empty, matching
/// `frappe/utils/data.py::get_system_timezone()`).
/// Returns `None` only when `tz_name` requires a MariaDB `CONVERT_TZ` lookup (e.g. DST zone).
pub fn resolve_site_now_fast(
    tz_name: Option<&str>,
    utc_now: NaiveDateTime,
    _db_now: NaiveDateTime,
) -> Option<(NaiveDateTime, NaiveDate)> {
    let tz = tz_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Asia/Kolkata");
    let offset = fixed_offset_for_iana(tz)?;
    let local = utc_now + chrono::Duration::seconds(i64::from(offset.local_minus_utc()));
    Some((local, local.date()))
}

/// Read `currency_precision`, `float_precision`, and `rounding_method` from `tabDefaultValue`
/// (`parent = '__default'`), falling back to `tabSingles` (`System Settings`) and finally
/// `store.current_day_flags()` defaults (`currency_precision=3`, `float_precision=2`,
/// `Banker's Rounding (legacy)`).
pub async fn load_site_profit_flags(pool: &Pool<MySql>) -> Result<SiteProfitFlags, EngineError> {
    let rows = crate::sql_batch::raw_fetch_all_pool(
        pool,
        "SELECT 1 AS `_rs`, `defkey` AS `k`, `defvalue` AS `v` \
         FROM `tabDefaultValue` \
         WHERE `parent` = '__default' \
           AND `defkey` IN ('currency_precision', 'float_precision', 'rounding_method'); \
         SELECT 2 AS `_rs`, `field` AS `k`, `value` AS `v` \
         FROM `tabSingles` \
         WHERE `doctype` = 'System Settings' \
           AND `field` IN ('currency_precision', 'float_precision', 'rounding_method')",
    )
    .await?;

    let mut default_pairs = Vec::new();
    let mut single_pairs = Vec::new();
    for row in rows {
        let rs = crate::sql_batch::row_rs_tag(&row);
        let k: String = row.try_get("k").unwrap_or_default();
        let v: Option<String> = row.try_get("v").ok().flatten();
        if rs == 1 {
            default_pairs.push((k, v));
        } else {
            single_pairs.push((k, v));
        }
    }
    Ok(parse_site_profit_flags_from_pairs(
        &default_pairs,
        &single_pairs,
    ))
}

fn parse_nonzero_i32(raw: &str) -> Option<i32> {
    let parsed = raw.trim().parse::<i32>().ok()?;
    if parsed == 0 { None } else { Some(parsed) }
}

/// Resolve current site local `(NaiveDateTime, NaiveDate)` respecting `System Settings.time_zone`.
pub async fn site_now(pool: &Pool<MySql>) -> Result<(NaiveDateTime, NaiveDate), EngineError> {
    let sql = format!(
        "SELECT \
           (SELECT `value` FROM `{}` WHERE `doctype` = 'System Settings' AND `field` = 'time_zone' LIMIT 1) AS `tz`, \
           CAST(UTC_TIMESTAMP(6) AS DATETIME(6)) AS `utc_now`, \
           CAST(NOW(6) AS DATETIME(6)) AS `db_now`",
        schema_catalog::TAB_SINGLES
    );
    let row = crate::sql_batch::raw_fetch_one_pool(pool, &sql).await?;

    let tz_name: Option<String> = row
        .try_get::<Option<String>, _>("tz")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let utc_now: NaiveDateTime = row.try_get("utc_now")?;
    let db_now: NaiveDateTime = row.try_get("db_now")?;

    if let Some(resolved) = resolve_site_now_fast(tz_name.as_deref(), utc_now, db_now) {
        return Ok(resolved);
    }

    if let Some(ref tz) = tz_name
        && let Ok(Some(row)) = sqlx::query(
            "SELECT CAST(CONVERT_TZ(UTC_TIMESTAMP(6), '+00:00', ?) AS DATETIME(6)) AS `local_now`",
        )
        .bind(tz)
        .fetch_optional(pool)
        .await
        && let Ok(Some(dt)) = row.try_get::<Option<NaiveDateTime>, _>("local_now")
    {
        return Ok((dt, dt.date()));
    }

    Err(EngineError::Internal(
        "cannot resolve configured site timezone".into(),
    ))
}

fn fixed_offset_for_iana(tz: &str) -> Option<FixedOffset> {
    let mins = match tz {
        "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" => 0,
        "Asia/Yangon" | "Asia/Rangoon" => 6 * 60 + 30,
        "Asia/Kolkata" | "Asia/Calcutta" => 5 * 60 + 30,
        "Asia/Dhaka" => 6 * 60,
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" | "Asia/Jakarta" => 7 * 60,
        "Asia/Singapore" | "Asia/Kuala_Lumpur" | "Asia/Shanghai" | "Asia/Hong_Kong" => 8 * 60,
        "Asia/Tokyo" | "Asia/Seoul" => 9 * 60,
        "Asia/Dubai" => 4 * 60,
        "Asia/Kathmandu" => 5 * 60 + 45,
        _ => return None,
    };
    FixedOffset::east_opt(mins * 60)
}
