//! Exact Frappe v16 rounding (`flt`), precision envelopes, and site defaults/timezone loaders.

use chrono::{FixedOffset, NaiveDate, NaiveDateTime};
use khitmee_proto::{EngineError, RoundingMethod, schema_catalog};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use sqlx::{MySql, MySqlConnection, Pool, Row};
use std::cmp::Ordering;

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
        RoundingMethod::Bankers => bankers_rounding_frappe(value, prec),
        RoundingMethod::Commercial => commercial_rounding_frappe(value, prec),
    };
    normalize_zero(out)
}

pub(crate) fn normalize_currency_zero(value: f64, precision: i32, method: RoundingMethod) -> f64 {
    if flt(value, Some(precision), method) == 0.0 {
        0.0
    } else {
        value
    }
}

/// Convenience helper for rounding a `Decimal` through exact Frappe `flt()` semantics.
pub fn flt_decimal(value: Decimal, precision: i32, method: RoundingMethod) -> f64 {
    let as_f64 = value.to_f64().unwrap_or(0.0);
    flt(as_f64, Some(precision), method)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExactRoundMode {
    HalfEven,
    HalfAwayFromZero,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct BigUint {
    limbs: Vec<u32>,
}

impl BigUint {
    fn from_u64(v: u64) -> Self {
        let mut out = Self { limbs: Vec::new() };
        if v != 0 {
            out.limbs.push(v as u32);
            let hi = (v >> 32) as u32;
            if hi != 0 {
                out.limbs.push(hi);
            }
        }
        out
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn is_odd(&self) -> bool {
        self.limbs.first().is_some_and(|w| (w & 1) == 1)
    }

    fn bit_len(&self) -> usize {
        let Some(&top) = self.limbs.last() else {
            return 0;
        };
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    fn get_bit(&self, bit: usize) -> bool {
        let idx = bit / 32;
        if idx >= self.limbs.len() {
            return false;
        }
        ((self.limbs[idx] >> (bit % 32)) & 1) != 0
    }

    fn set_bit(&mut self, bit: usize) {
        let idx = bit / 32;
        if idx >= self.limbs.len() {
            self.limbs.resize(idx + 1, 0);
        }
        self.limbs[idx] |= 1_u32 << (bit % 32);
    }

    fn any_bit_below(&self, bit: usize) -> bool {
        let full_words = (bit / 32).min(self.limbs.len());
        for w in &self.limbs[..full_words] {
            if *w != 0 {
                return true;
            }
        }
        let rem_bits = bit % 32;
        let idx = bit / 32;
        if rem_bits > 0 && idx < self.limbs.len() {
            let mask = (1_u32 << rem_bits) - 1;
            if (self.limbs[idx] & mask) != 0 {
                return true;
            }
        }
        false
    }

    fn add_one(&mut self) {
        let mut carry = 1_u64;
        for limb in &mut self.limbs {
            let sum = (*limb as u64) + carry;
            *limb = sum as u32;
            carry = sum >> 32;
            if carry == 0 {
                return;
            }
        }
        if carry != 0 {
            self.limbs.push(carry as u32);
        }
    }

    fn mul_u32(&mut self, factor: u32) {
        if self.is_zero() || factor == 1 {
            return;
        }
        if factor == 0 {
            self.limbs.clear();
            return;
        }
        let mut carry = 0_u64;
        for limb in &mut self.limbs {
            let prod = (*limb as u64) * (factor as u64) + carry;
            *limb = prod as u32;
            carry = prod >> 32;
        }
        if carry != 0 {
            self.limbs.push(carry as u32);
        }
    }

    fn mul_pow5(&mut self, mut exp: u32) {
        while exp >= 13 {
            self.mul_u32(1_220_703_125);
            exp -= 13;
        }
        if exp > 0 {
            self.mul_u32(5_u32.pow(exp));
        }
    }

    fn shl_bits(&mut self, bits: u32) {
        if self.is_zero() || bits == 0 {
            return;
        }
        let word_shift = (bits / 32) as usize;
        let bit_shift = bits % 32;
        if bit_shift != 0 {
            let mut carry = 0_u32;
            for limb in &mut self.limbs {
                let next_carry = *limb >> (32 - bit_shift);
                *limb = (*limb << bit_shift) | carry;
                carry = next_carry;
            }
            if carry != 0 {
                self.limbs.push(carry);
            }
        }
        if word_shift > 0 {
            let mut out = vec![0_u32; word_shift];
            out.extend_from_slice(&self.limbs);
            self.limbs = out;
        }
    }

    fn shr_bits(&self, bits: u32) -> Self {
        let word_shift = (bits / 32) as usize;
        if word_shift >= self.limbs.len() {
            return Self::default();
        }
        let bit_shift = bits % 32;
        let mut out = self.limbs[word_shift..].to_vec();
        if bit_shift != 0 {
            let mut carry = 0_u32;
            for limb in out.iter_mut().rev() {
                let next_carry = *limb << (32 - bit_shift);
                *limb = (*limb >> bit_shift) | carry;
                carry = next_carry;
            }
        }
        let mut res = Self { limbs: out };
        res.trim();
        res
    }

    fn cmp_mag(&self, other: &Self) -> Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for (a, b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
            if a != b {
                return a.cmp(b);
            }
        }
        Ordering::Equal
    }

    fn sub_assign_mag(&mut self, rhs: &Self) {
        let mut borrow = 0_u64;
        for i in 0..self.limbs.len() {
            let a = self.limbs[i] as u64;
            let b = rhs.limbs.get(i).copied().unwrap_or(0) as u64 + borrow;
            if a >= b {
                self.limbs[i] = (a - b) as u32;
                borrow = 0;
            } else {
                self.limbs[i] = ((1_u64 << 32) + a - b) as u32;
                borrow = 1;
            }
        }
        self.trim();
    }

    fn div_rem_u32(&mut self, divisor: u32) -> u32 {
        let mut rem = 0_u64;
        let d = divisor as u64;
        for limb in self.limbs.iter_mut().rev() {
            let cur = (rem << 32) | (*limb as u64);
            *limb = (cur / d) as u32;
            rem = cur % d;
        }
        self.trim();
        rem as u32
    }

    fn to_decimal_string(&self) -> String {
        if self.is_zero() {
            return "0".to_string();
        }
        let mut tmp = self.clone();
        let mut chunks = Vec::new();
        while !tmp.is_zero() {
            chunks.push(tmp.div_rem_u32(1_000_000_000));
        }
        let mut out = String::with_capacity(chunks.len() * 9);
        if let Some(&top) = chunks.last() {
            out.push_str(&top.to_string());
            for &chunk in chunks[..chunks.len() - 1].iter().rev() {
                use std::fmt::Write;
                let _ = write!(out, "{chunk:09}");
            }
        }
        out
    }

    fn div_rem_round(num: &Self, den: &Self, mode: ExactRoundMode) -> Self {
        let mut q = Self::default();
        let mut rem = Self::default();
        for bit in (0..num.bit_len()).rev() {
            rem.shl_bits(1);
            if num.get_bit(bit) {
                if rem.limbs.is_empty() {
                    rem.limbs.push(1);
                } else {
                    rem.limbs[0] |= 1;
                }
            }
            if rem.cmp_mag(den) != Ordering::Less {
                rem.sub_assign_mag(den);
                q.set_bit(bit);
            }
        }
        q.trim();
        rem.shl_bits(1);
        let round_up = match rem.cmp_mag(den) {
            Ordering::Greater => true,
            Ordering::Equal => mode == ExactRoundMode::HalfAwayFromZero || q.is_odd(),
            Ordering::Less => false,
        };
        if round_up {
            q.add_one();
        }
        q
    }
}

#[inline]
fn python_ulp(a: f64) -> f64 {
    let bits = a.to_bits();
    let exp_bits = (bits >> 52) & 0x7ff;
    if exp_bits > 52 {
        f64::from_bits((exp_bits - 52) << 52)
    } else if exp_bits > 0 {
        f64::from_bits(1_u64 << (exp_bits - 1))
    } else {
        f64::from_bits(1)
    }
}

fn format_scaled_int_to_f64(sign: bool, digits: &str, precision: i32) -> f64 {
    if digits == "0" {
        return 0.0;
    }
    let sign_prefix = if sign { "-" } else { "" };
    let text = if precision == 0 {
        format!("{sign_prefix}{digits}")
    } else {
        format!("{sign_prefix}{digits}e{}", -precision)
    };
    text.parse::<f64>().unwrap_or(0.0)
}

fn round_f64_exact_decimal(value: f64, precision: i32, mode: ExactRoundMode) -> f64 {
    if value == 0.0 || !value.is_finite() {
        return 0.0;
    }
    if precision < -310 {
        return 0.0;
    }
    if precision > 1074 {
        return value;
    }

    let sign = value.is_sign_negative();
    let bits = value.abs().to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & ((1_u64 << 52) - 1);
    let (mantissa, exp2) = if exp_bits == 0 {
        (frac_bits, -1074)
    } else {
        ((1_u64 << 52) | frac_bits, exp_bits - 1023 - 52)
    };

    let shift2 = exp2 + precision;
    if precision >= 0 {
        if shift2 >= 0 {
            return value;
        }
        let d2 = (-shift2) as u32;
        let n5 = precision as u32;
        if n5 <= 28 && d2 < 128 {
            let n = (mantissa as u128) * 5_u128.pow(n5);
            let mut q = n >> d2;
            let rem = n & ((1_u128 << d2) - 1);
            let half = 1_u128 << (d2 - 1);
            let round_up = match mode {
                ExactRoundMode::HalfEven => rem > half || (rem == half && (q & 1) == 1),
                ExactRoundMode::HalfAwayFromZero => rem >= half,
            };
            if round_up {
                q += 1;
            }
            return format_scaled_int_to_f64(sign, &q.to_string(), precision);
        }

        let mut num = BigUint::from_u64(mantissa);
        num.mul_pow5(n5);
        let half_bit = num.get_bit((d2 - 1) as usize);
        let sticky = num.any_bit_below((d2 - 1) as usize);
        let mut q = num.shr_bits(d2);
        let round_up = match mode {
            ExactRoundMode::HalfEven => half_bit && (sticky || q.is_odd()),
            ExactRoundMode::HalfAwayFromZero => half_bit,
        };
        if round_up {
            q.add_one();
        }
        return format_scaled_int_to_f64(sign, &q.to_decimal_string(), precision);
    }

    let d5 = (-precision) as u32;
    let mut num = BigUint::from_u64(mantissa);
    let mut den = BigUint::from_u64(1);
    den.mul_pow5(d5);
    if shift2 >= 0 {
        num.shl_bits(shift2 as u32);
    } else {
        den.shl_bits((-shift2) as u32);
    }
    let q = BigUint::div_rem_round(&num, &den, mode);
    format_scaled_int_to_f64(sign, &q.to_decimal_string(), precision)
}

fn commercial_rounding_frappe(num: f64, precision: i32) -> f64 {
    if num == 0.0 || !num.is_finite() {
        return 0.0;
    }
    let epsilon = python_ulp(num.abs());
    let rounding_step = 10_f64.powi(-precision);
    if epsilon >= rounding_step / 4.0 {
        return round_f64_exact_decimal(num, precision, ExactRoundMode::HalfAwayFromZero);
    }
    round_f64_exact_decimal(
        num + epsilon.copysign(num),
        precision,
        ExactRoundMode::HalfEven,
    )
}

fn bankers_rounding_frappe(num: f64, precision: i32) -> f64 {
    if num == 0.0 || !num.is_finite() {
        return 0.0;
    }
    let sign = if num < 0.0 { -1.0 } else { 1.0 };
    let multiplier = 10_f64.powi(precision);
    let scaled = round_f64_exact_decimal(num.abs() * multiplier, 12, ExactRoundMode::HalfEven);
    if scaled == 0.0 {
        return 0.0;
    }
    let floor_num = scaled.floor();
    let decimal_part = scaled - floor_num;
    let epsilon = 2.0_f64.powf(scaled.log2() - 52.0);
    let out = if epsilon < 0.5 && (decimal_part - 0.5).abs() < epsilon {
        if (floor_num % 2.0) == 0.0 {
            floor_num
        } else {
            floor_num + 1.0
        }
    } else {
        scaled.round_ties_even()
    };
    sign * out / multiplier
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

/// Write a `f64` identically to Python's `str(float)` into `buf`.
pub fn write_python_float(buf: &mut String, value: f64) {
    use std::fmt::Write as _;

    let v = normalize_zero(value);
    if !v.is_finite() {
        buf.push_str("0.0");
        return;
    }
    let abs = v.abs();
    if v != 0.0 && !(1e-4..1e16).contains(&abs) {
        let raw = format!("{v:e}");
        if let Some((mantissa, exp_str)) = raw.split_once('e') {
            let exponent: i32 = exp_str.parse().unwrap_or(0);
            let sign = if exponent < 0 { '-' } else { '+' };
            let abs_exp = exponent.abs();
            let _ = write!(buf, "{mantissa}e{sign}{abs_exp:02}");
            return;
        }
    }
    let start = buf.len();
    let _ = write!(buf, "{v:?}");
    let slice = &buf[start..];
    if let Some(rel_pos) = slice.find('e') {
        let exponent: i32 = slice[rel_pos + 1..].parse().expect("Rust float exponent");
        let sign = if exponent < 0 { '-' } else { '+' };
        let abs_exp = exponent.abs();
        buf.truncate(start + rel_pos);
        let _ = write!(buf, "e{sign}{abs_exp:02}");
    } else if !slice.contains('.') {
        buf.push_str(".0");
    }
}

/// Format a `f64` identically to Python's `str(float)` for CSV output
/// (e.g., `40.0` -> `"40.0"`, `0.0` -> `"0.0"`, `76.18` -> `"76.18"`).
pub fn format_python_float(value: f64) -> String {
    let mut out = String::new();
    write_python_float(&mut out, value);
    out
}

/// Parse `SiteProfitFlags` from pre-fetched `tabDefaultValue` and `tabSingles` (`System Settings`)
/// `(key, value)` pairs without extra DB roundtrips.
pub fn parse_site_profit_flags_from_pairs(
    default_pairs: &[(String, Option<String>)],
    single_pairs: &[(String, Option<String>)],
) -> SiteProfitFlags {
    parse_site_profit_flags_checked(default_pairs, single_pairs).unwrap_or_else(|| {
        let mut flags = SiteProfitFlags::default();
        for (key, val) in default_pairs {
            match key.to_ascii_lowercase().as_str() {
                "currency_precision" => {
                    if let Some(parsed) = val.as_deref().and_then(parse_nonzero_i32) {
                        flags.currency_precision = parsed;
                    }
                }
                "float_precision" => {
                    if let Some(parsed) = val.as_deref().and_then(parse_nonzero_i32) {
                        flags.float_precision = parsed;
                    }
                }
                _ => {}
            }
        }
        flags
    })
}

/// Fail-closed variant of `parse_site_profit_flags_from_pairs` returning `None` when a configured
/// non-empty `rounding_method` is not a recognized Frappe rounding method.
pub fn parse_site_profit_flags_checked(
    default_pairs: &[(String, Option<String>)],
    single_pairs: &[(String, Option<String>)],
) -> Option<SiteProfitFlags> {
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

    if let Some(raw) = rounding_method_str.as_deref().map(str::trim)
        && !matches!(
            raw,
            "Banker's Rounding (legacy)" | "Banker's Rounding" | "Commercial Rounding"
        )
    {
        return None;
    }

    Some(SiteProfitFlags {
        calc_version: CALC_VERSION,
        currency_precision: currency_precision.unwrap_or(3),
        float_precision: float_precision.unwrap_or(2),
        rounding_method: RoundingMethod::from_erpnext_str(rounding_method_str.as_deref()),
    })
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

/// Resolve current site local `(NaiveDateTime, NaiveDate)` respecting `System Settings.time_zone`
/// on an existing connection or consistent-snapshot transaction.
pub async fn site_now_on_conn(
    conn: &mut MySqlConnection,
) -> Result<(NaiveDateTime, NaiveDate), EngineError> {
    let sql = format!(
        "SELECT \
           (SELECT `value` FROM `{}` WHERE `doctype` = 'System Settings' AND `field` = 'time_zone' LIMIT 1) AS `tz`, \
           CAST(UTC_TIMESTAMP(6) AS DATETIME(6)) AS `utc_now`, \
           CAST(NOW(6) AS DATETIME(6)) AS `db_now`",
        schema_catalog::TAB_SINGLES
    );
    let rows = crate::sql_batch::raw_fetch_all_conn(&mut *conn, &sql).await?;
    let row = rows
        .first()
        .ok_or_else(|| EngineError::Internal("site_now query returned no row".into()))?;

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
        .fetch_optional(&mut *conn)
        .await
        && let Ok(Some(dt)) = row.try_get::<Option<NaiveDateTime>, _>("local_now")
    {
        return Ok((dt, dt.date()));
    }

    Err(EngineError::Internal(
        "cannot resolve configured site timezone".into(),
    ))
}

/// Resolve current site local `(NaiveDateTime, NaiveDate)` respecting `System Settings.time_zone`.
pub async fn site_now(pool: &Pool<MySql>) -> Result<(NaiveDateTime, NaiveDate), EngineError> {
    let mut conn = pool.acquire().await?;
    site_now_on_conn(&mut conn).await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commercial_and_bankers_rounding_match_frappe_vectors() {
        let vectors: &[(f64, i32, f64, f64, f64)] = &[
            (194.38649999999996, 3, 194.386, 194.386, 194.387),
            (476.7704999999999, 3, 476.77, 476.77, 476.771),
            (-194.38649999999996, 3, -194.386, -194.386, -194.386),
            (-476.7704999999999, 3, -476.77, -476.77, -476.77),
            (194.3865, 3, 194.387, 194.386, 194.387),
            (194.38649999999998, 3, 194.387, 194.386, 194.387),
            (2.675, 2, 2.68, 2.68, 2.68),
            (-2.675, 2, -2.68, -2.68, -2.67),
            (0.005, 2, 0.01, 0.0, 0.01),
            (-0.005, 2, -0.01, 0.0, 0.0),
            (1.005, 2, 1.01, 1.0, 1.01),
            (1.0049999999999997, 2, 1.0, 1.0, 1.01),
            (0.5, 0, 1.0, 0.0, 0.0),
            (1.5, 0, 2.0, 2.0, 2.0),
            (2.5, 0, 3.0, 2.0, 2.0),
            (-0.5, 0, -1.0, 0.0, 0.0),
            (-1.5, 0, -2.0, -2.0, -2.0),
            (-2.5, 0, -3.0, -2.0, -2.0),
            (15.0, -1, 20.0, 20.0, 20.0),
            (25.0, -1, 30.0, 20.0, 30.0),
            (-15.0, -1, -20.0, -20.0, -10.0),
            (-25.0, -1, -30.0, -20.0, -20.0),
            (1000000000000000.5, 0, 1000000000000001.0, 1000000000000000.0, 1000000000000000.0),
            (1000000000000001.5, 0, 1000000000000002.0, 1000000000000002.0, 1000000000000002.0),
            (10000000000000.006, 2, 10000000000000.01, 10000000000000.0, 10000000000000.01),
            (999999999999.995, 2, 1000000000000.0, 1000000000000.0, 1000000000000.0),
            (0.30000000000000004, 2, 0.3, 0.3, 0.3),
            (0.145, 2, 0.15, 0.14, 0.15),
            (123456.785, 2, 123456.79, 123456.78, 123456.79),
            (123456.78499999999, 2, 123456.79, 123456.78, 123456.79),
            (0.0, 3, 0.0, 0.0, 0.0),
            (-0.0, 3, 0.0, 0.0, 0.0),
            (1e-10, 3, 0.0, 0.0, 0.0),
            (0.0005, 3, 0.001, 0.0, 0.001),
            (0.0004999999999999999, 3, 0.001, 0.0, 0.001),
            (0.0004999999999999998, 3, 0.0, 0.0, 0.001),
            (1.225, 2, 1.23, 1.22, 1.23),
            (1.235, 2, 1.24, 1.24, 1.24),
        ];
        for &(val, prec, exp_c, exp_b, exp_bl) in vectors {
            assert_eq!(
                flt(val, Some(prec), RoundingMethod::Commercial),
                exp_c,
                "Commercial mismatch for ({val:?}, {prec})"
            );
            assert_eq!(
                flt(val, Some(prec), RoundingMethod::Bankers),
                exp_b,
                "Bankers mismatch for ({val:?}, {prec})"
            );
            assert_eq!(
                flt(val, Some(prec), RoundingMethod::BankersLegacy),
                exp_bl,
                "BankersLegacy mismatch for ({val:?}, {prec})"
            );
        }
    }

    #[test]
    fn parse_site_profit_flags_checked_rejects_unknown_rounding_method() {
        let single_pairs = vec![(
            "rounding_method".to_string(),
            Some("Half Up Custom".to_string()),
        )];
        assert!(parse_site_profit_flags_checked(&[], &single_pairs).is_none());
        let ok_pairs = vec![(
            "rounding_method".to_string(),
            Some("Commercial Rounding".to_string()),
        )];
        assert_eq!(
            parse_site_profit_flags_checked(&[], &ok_pairs)
                .unwrap()
                .rounding_method,
            RoundingMethod::Commercial
        );
    }
}
