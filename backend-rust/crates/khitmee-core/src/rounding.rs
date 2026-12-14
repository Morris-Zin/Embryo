//! Exact ERPNext `flt()`, `rounded()`, currency-fraction rounding, and Python float JSON formatting.
//!
//! All financial arithmetic uses `rust_decimal::Decimal` to eliminate IEEE-754 accumulation drift,
//! while faithfully replicating all 3 ERPNext `System Settings.rounding_method` behaviors:
//! - `Banker's Rounding (legacy)` (live `khitmee-perf` default):
//!   - `precision == 0` and fractional part == `0.5` -> half-to-even
//!   - `precision != 0` and fractional part == `0.5` -> `floor + 1` (rounds toward `+inf`!)
//! - `Banker's Rounding`: strict round-half-to-even
//! - `Commercial Rounding`: round-half-away-from-zero

use khitmee_proto::RoundingMethod;
use rust_decimal::prelude::*;
use rust_decimal::{Decimal, RoundingStrategy};

/// Compute `10^exp` as an exact `Decimal` for non-negative `exp <= 28`.
fn pow10(exp: u32) -> Decimal {
    Decimal::from_i128_with_scale(10_i128.pow(exp), 0)
}

/// Normalize `-0` to `0` and strip superfluous trailing fractional zeros when appropriate.
#[inline]
pub fn clean_zero(d: Decimal) -> Decimal {
    if d.is_zero() {
        Decimal::ZERO
    } else {
        d
    }
}

/// Exact ERPNext `frappe.utils.data.rounded(num, precision, rounding_method)`.
pub fn rounded(num: Decimal, precision: i32, method: RoundingMethod) -> Decimal {
    if num.is_zero() {
        return Decimal::ZERO;
    }

    let result = match method {
        RoundingMethod::BankersLegacy => bankers_rounding_legacy(num, precision),
        RoundingMethod::Bankers => bankers_rounding(num, precision),
        RoundingMethod::Commercial => commercial_rounding(num, precision),
    };
    clean_zero(result)
}

/// Exact ERPNext `frappe.utils.data.flt(value, precision, rounding_method)`.
#[inline]
pub fn flt(value: Decimal, precision: Option<i32>, method: RoundingMethod) -> Decimal {
    match precision {
        Some(p) => rounded(value, p, method),
        None => clean_zero(value),
    }
}

/// Exact port of `frappe.utils.data._bankers_rounding_legacy`.
///
/// ```python
/// multiplier = 10**precision
/// num = round(num * multiplier if precision else num, 8)
/// floor_num = math.floor(num)
/// decimal_part = num - floor_num
/// if not precision and decimal_part == 0.5:
///     num = floor_num if (floor_num % 2 == 0) else floor_num + 1
/// else:
///     if decimal_part == 0.5:
///         num = floor_num + 1
///     else:
///         num = round(num)
/// return (num / multiplier) if precision else num
/// ```
fn bankers_rounding_legacy(num: Decimal, precision: i32) -> Decimal {
    let scaled_raw = scale_by_precision(num, precision);
    // Python `round(x, 8)` uses round-half-to-even to 8 decimal places.
    let scaled = scaled_raw.round_dp_with_strategy(8, RoundingStrategy::MidpointNearestEven);
    let floor_num = scaled.floor();
    let decimal_part = scaled - floor_num;
    let half = Decimal::new(5, 1); // 0.5

    let out = if precision == 0 && decimal_part == half {
        let rem = floor_num % Decimal::from(2);
        if rem.is_zero() {
            floor_num
        } else {
            floor_num + Decimal::ONE
        }
    } else if decimal_part == half {
        // NOTE: For precision != 0, ERPNext legacy rounds `.5` toward +infinity (`floor + 1`).
        floor_num + Decimal::ONE
    } else {
        scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven)
    };

    unscale_by_precision(out, precision)
}

/// Exact port of `frappe.utils.data._bankers_rounding` (round-half-to-even).
fn bankers_rounding(num: Decimal, precision: i32) -> Decimal {
    if precision >= 0 {
        // Pre-round scaled magnitude at 12 decimal places (matching `round(abs(num) * 10**p, 12)`),
        // then apply half-to-even.
        let sign = if num.is_sign_negative() {
            -Decimal::ONE
        } else {
            Decimal::ONE
        };
        let scaled = scale_by_precision(num.abs(), precision)
            .round_dp_with_strategy(12, RoundingStrategy::MidpointNearestEven);
        let rounded_int = scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven);
        sign * unscale_by_precision(rounded_int, precision)
    } else {
        let scaled = scale_by_precision(num, precision);
        let rounded_int = scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven);
        unscale_by_precision(rounded_int, precision)
    }
}

/// Exact port of `frappe.utils.data._round_away_from_zero` (`Commercial Rounding`).
fn commercial_rounding(num: Decimal, precision: i32) -> Decimal {
    if precision >= 0 {
        num.round_dp_with_strategy(precision as u32, RoundingStrategy::MidpointAwayFromZero)
    } else {
        let scaled = scale_by_precision(num, precision);
        let rounded_int = scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
        unscale_by_precision(rounded_int, precision)
    }
}

fn scale_by_precision(num: Decimal, precision: i32) -> Decimal {
    if precision == 0 {
        num
    } else if precision > 0 {
        num * pow10(precision as u32)
    } else {
        num / pow10(precision.unsigned_abs())
    }
}

fn unscale_by_precision(num: Decimal, precision: i32) -> Decimal {
    if precision == 0 {
        num
    } else if precision > 0 {
        num / pow10(precision as u32)
    } else {
        num * pow10(precision.unsigned_abs())
    }
}

/// Exact port of `erpnext.stock.valuation.round_off_if_near_zero(number, precision=7)`.
pub fn round_off_if_near_zero(number: Decimal, precision: u32) -> Decimal {
    let threshold = Decimal::new(1, precision);
    if number.abs() < threshold {
        Decimal::ZERO
    } else {
        clean_zero(number)
    }
}

/// Exact port of `erpnext.accounts.utils.round_based_on_smallest_currency_fraction`.
///
/// - When `smallest_currency_fraction_value > 0` (e.g. `0.01` for USD, `0.05` for CHF),
///   rounds `value` to the nearest multiple of `smallest_currency_fraction_value`.
/// - When `smallest_currency_fraction_value == 0`, falls back to integer `rounded(value, 0, method)`.
/// - Finally rounds to `currency_precision`.
pub fn round_based_on_smallest_currency_fraction(
    value: Decimal,
    smallest_currency_fraction_value: Decimal,
    currency_precision: i32,
    method: RoundingMethod,
) -> Decimal {
    let adjusted = if smallest_currency_fraction_value > Decimal::ZERO {
        let half_fraction = smallest_currency_fraction_value / Decimal::from(2);
        // Python `%` always yields a remainder in `[0, fraction)` for positive divisor.
        let mut rem = value % smallest_currency_fraction_value;
        if rem < Decimal::ZERO {
            rem += smallest_currency_fraction_value;
        }
        let remainder_val = flt(rem, Some(currency_precision), method);
        if remainder_val > half_fraction {
            value + (smallest_currency_fraction_value - remainder_val)
        } else {
            value - remainder_val
        }
    } else {
        rounded(value, 0, method)
    };
    flt(adjusted, Some(currency_precision), method)
}

/// Exact Python `round(x, precision)` (round-half-to-even) used by `payloads.py::_money`.
pub fn python_round_f64(value: Decimal, precision: Option<i32>) -> f64 {
    let d = match precision {
        Some(p) if p >= 0 => value.round_dp_with_strategy(p as u32, RoundingStrategy::MidpointNearestEven),
        Some(p) => {
            let scaled = scale_by_precision(value, p);
            let r = scaled.round_dp_with_strategy(0, RoundingStrategy::MidpointNearestEven);
            unscale_by_precision(r, p)
        }
        None => value,
    };
    let f = clean_zero(d).to_f64().unwrap_or(0.0);
    if f == 0.0 { 0.0 } else { f }
}

/// Format an `f64` identically to Python 3 `json.dumps(float(x))`.
///
/// Key Python guarantees replicated here:
/// - Whole numbers emit `.0` (e.g. `1.0`, `0.0`, `17685.0`).
/// - Numbers with `0 < |x| < 1e-4` or `|x| >= 1e16` use scientific notation with
///   Python's exponent format (`1e-05`, `1.5e-05`, `1e+16`, `1.23e+20`).
/// - Shortest round-trip decimal digits matching Rust's Ryū (`f64::to_string`) for normal ranges.
pub fn format_python_float(value: f64) -> String {
    debug_assert!(value.is_finite(), "non-finite float cannot be serialized to Python JSON");
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }

    let abs = value.abs();
    if !(1e-4..1e16).contains(&abs) {
        // Scientific notation matching Python: e.g. `1e-05`, `1.5e-05`, `1e+16`.
        let raw = format!("{value:e}");
        if let Some((mantissa, exp_str)) = raw.split_once('e') {
            let exp: i32 = exp_str.parse().unwrap_or(0);
            let sign = if exp < 0 { '-' } else { '+' };
            let abs_exp = exp.abs();
            // Python pads exponents to at least 2 digits (`e-05`, `e+16`).
            return format!("{mantissa}e{sign}{abs_exp:02}");
        }
        return raw;
    }

    let s = value.to_string();
    if s.contains('.') || s.contains('e') || s.contains('E') {
        s
    } else {
        format!("{s}.0")
    }
}

/// Convert a `Decimal` to `f64` folding `-0.0` to `+0.0`.
#[inline]
pub fn decimal_to_clean_f64(d: Decimal) -> f64 {
    let f = d.to_f64().unwrap_or(0.0);
    if f == 0.0 { 0.0 } else { f }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn bankers_legacy_precision_zero_is_half_to_even() {
        assert_eq!(flt(dec("42.5"), Some(0), RoundingMethod::BankersLegacy), dec("42"));
        assert_eq!(flt(dec("43.5"), Some(0), RoundingMethod::BankersLegacy), dec("44"));
        assert_eq!(flt(dec("0.5"), Some(0), RoundingMethod::BankersLegacy), dec("0"));
        assert_eq!(flt(dec("1.5"), Some(0), RoundingMethod::BankersLegacy), dec("2"));
        assert_eq!(flt(dec("2.5"), Some(0), RoundingMethod::BankersLegacy), dec("2"));
        assert_eq!(flt(dec("-2.5"), Some(0), RoundingMethod::BankersLegacy), dec("-2"));
        assert_eq!(flt(dec("-3.5"), Some(0), RoundingMethod::BankersLegacy), dec("-4"));
    }

    #[test]
    fn bankers_legacy_precision_positive_rounds_half_toward_plus_inf() {
        // Crucial ERPNext quirk: for precision > 0, .5 rounds via `floor + 1` (toward +inf)!
        assert_eq!(flt(dec("1.005"), Some(2), RoundingMethod::BankersLegacy), dec("1.01"));
        assert_eq!(flt(dec("1.015"), Some(2), RoundingMethod::BankersLegacy), dec("1.02"));
        assert_eq!(flt(dec("1.025"), Some(2), RoundingMethod::BankersLegacy), dec("1.03"));
        assert_eq!(flt(dec("2.55"), Some(1), RoundingMethod::BankersLegacy), dec("2.6"));
        assert_eq!(flt(dec("2.45"), Some(1), RoundingMethod::BankersLegacy), dec("2.5"));
        // Negative half with precision > 0: floor(-12.5) = -13, floor + 1 = -12 -> -1.2 (toward +inf!)
        assert_eq!(flt(dec("-1.25"), Some(1), RoundingMethod::BankersLegacy), dec("-1.2"));
        assert_eq!(flt(dec("-1.35"), Some(1), RoundingMethod::BankersLegacy), dec("-1.3"));
        // Non-half values round normally
        assert_eq!(flt(dec("10500.5666"), Some(2), RoundingMethod::BankersLegacy), dec("10500.57"));
        assert_eq!(flt(dec("58.212"), Some(2), RoundingMethod::BankersLegacy), dec("58.21"));
    }

    #[test]
    fn bankers_standard_is_strict_half_to_even() {
        assert_eq!(flt(dec("1.005"), Some(2), RoundingMethod::Bankers), dec("1.00"));
        assert_eq!(flt(dec("1.015"), Some(2), RoundingMethod::Bankers), dec("1.02"));
        assert_eq!(flt(dec("1.025"), Some(2), RoundingMethod::Bankers), dec("1.02"));
        assert_eq!(flt(dec("-1.015"), Some(2), RoundingMethod::Bankers), dec("-1.02"));
        assert_eq!(flt(dec("-1.025"), Some(2), RoundingMethod::Bankers), dec("-1.02"));
    }

    #[test]
    fn commercial_rounding_is_half_away_from_zero() {
        assert_eq!(flt(dec("1.005"), Some(2), RoundingMethod::Commercial), dec("1.01"));
        assert_eq!(flt(dec("1.025"), Some(2), RoundingMethod::Commercial), dec("1.03"));
        assert_eq!(flt(dec("-1.005"), Some(2), RoundingMethod::Commercial), dec("-1.01"));
        assert_eq!(flt(dec("-1.025"), Some(2), RoundingMethod::Commercial), dec("-1.03"));
        assert_eq!(flt(dec("42.5"), Some(0), RoundingMethod::Commercial), dec("43"));
        assert_eq!(flt(dec("-42.5"), Some(0), RoundingMethod::Commercial), dec("-43"));
    }

    #[test]
    fn smallest_currency_fraction_rounding() {
        // USD: smallest_currency_fraction_value = 0.01
        assert_eq!(
            round_based_on_smallest_currency_fraction(dec("76.18"), dec("0.01"), 2, RoundingMethod::BankersLegacy),
            dec("76.18")
        );
        assert_eq!(
            round_based_on_smallest_currency_fraction(dec("76.186"), dec("0.01"), 2, RoundingMethod::BankersLegacy),
            dec("76.19")
        );
        // CHF: smallest_currency_fraction_value = 0.05
        assert_eq!(
            round_based_on_smallest_currency_fraction(dec("10.03"), dec("0.05"), 2, RoundingMethod::BankersLegacy),
            dec("10.05")
        );
        assert_eq!(
            round_based_on_smallest_currency_fraction(dec("10.02"), dec("0.05"), 2, RoundingMethod::BankersLegacy),
            dec("10.00")
        );
        // Zero fraction -> integer rounding
        assert_eq!(
            round_based_on_smallest_currency_fraction(dec("76.60"), dec("0"), 2, RoundingMethod::BankersLegacy),
            dec("77")
        );
    }

    #[test]
    fn python_float_formatting_matches_json_dumps() {
        assert_eq!(format_python_float(0.0), "0.0");
        assert_eq!(format_python_float(-0.0), "-0.0");
        assert_eq!(format_python_float(1.0), "1.0");
        assert_eq!(format_python_float(17685.0), "17685.0");
        assert_eq!(format_python_float(1.5), "1.5");
        assert_eq!(format_python_float(26.46), "26.46");
        assert_eq!(format_python_float(0.005), "0.005");
        assert_eq!(format_python_float(0.0001), "0.0001");
        assert_eq!(format_python_float(0.00001), "1e-05");
        assert_eq!(format_python_float(1e16), "1e+16");
    }

    #[test]
    fn round_off_near_zero_threshold() {
        assert_eq!(round_off_if_near_zero(dec("0.00000001"), 7), Decimal::ZERO);
        assert_eq!(round_off_if_near_zero(dec("-0.00000005"), 7), Decimal::ZERO);
        assert_eq!(round_off_if_near_zero(dec("0.0000001"), 7), dec("0.0000001"));
    }
}
