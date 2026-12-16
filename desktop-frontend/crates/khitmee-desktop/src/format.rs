use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Utc};
use khitmee_erp::sysdefaults::{format_compact_number, format_number_with_format, number_format_precision, SysDefaults};
use std::sync::RwLock;

static SITE_SYSDEFAULTS: RwLock<Option<SysDefaults>> = RwLock::new(None);

pub fn set_site_sysdefaults(defaults: SysDefaults) {
    if let Ok(mut slot) = SITE_SYSDEFAULTS.write() {
        *slot = Some(defaults);
    }
}

pub fn has_site_sysdefaults() -> bool {
    SITE_SYSDEFAULTS
        .read()
        .map(|slot| slot.is_some())
        .unwrap_or(false)
}

pub fn site_sysdefaults() -> SysDefaults {
    SITE_SYSDEFAULTS
        .read()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_default()
}

/// Resolve a Currency option against the current row before trying a literal code.
pub(crate) fn currency_from_options<'a>(
    options: &'a str,
    lookup: impl FnOnce(&str) -> Option<&'a str>,
) -> Option<&'a str> {
    let options = options.trim();
    if options.is_empty() {
        return None;
    }
    lookup(options)
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .or_else(|| {
            (options.len() == 3 && options.bytes().all(|byte| byte.is_ascii_uppercase()))
                .then_some(options)
        })
}

pub fn format_currency(value: f64, currency: Option<&str>, defaults: &SysDefaults) -> String {
    let requested = currency
        .map(str::trim)
        .filter(|currency| !currency.is_empty());
    let uses_default_currency = requested
        .map(|currency| currency.eq_ignore_ascii_case(&defaults.default_currency))
        .unwrap_or(true);
    let currency_code = if uses_default_currency {
        defaults.default_currency.as_str()
    } else {
        requested.unwrap_or(defaults.default_currency.as_str())
    };
    let symbol = if uses_default_currency {
        let symbol = defaults.currency_symbol.trim();
        if symbol.is_empty() {
            currency_code
        } else {
            symbol
        }
    } else {
        currency_code
    };
    let number_format = if uses_default_currency && !defaults.currency_number_format.trim().is_empty() {
        defaults.currency_number_format.as_str()
    } else {
        defaults.number_format.as_str()
    };
    let value = if uses_default_currency {
        round_to_currency_fraction(value, defaults.smallest_currency_fraction_value)
    } else {
        value
    };
    format_currency_display(value, CurrencyDisplay {
        number_format,
        precision: defaults.currency_precision,
        symbol,
        symbol_on_right: uses_default_currency && defaults.currency_symbol_on_right,
        hide_symbol: false,
    })
}

#[derive(Clone, Copy)]
pub(crate) struct CurrencyDisplay<'a> {
    pub(crate) number_format: &'a str,
    pub(crate) precision: usize,
    pub(crate) symbol: &'a str,
    pub(crate) symbol_on_right: bool,
    pub(crate) hide_symbol: bool,
}

pub(crate) fn currency_display_precision(
    number_format: &str,
    explicit_precision: Option<usize>,
    decimal_places: usize,
    fraction_units: Option<usize>,
) -> usize {
    let mut precision = explicit_precision.unwrap_or_else(|| number_format_precision(number_format));
    if precision > 2 && (decimal_places < 3 || decimal_places < precision) {
        let units = fraction_units.filter(|units| *units > 0).unwrap_or(100);
        let unit_digits = units.to_string().len();
        if decimal_places < unit_digits {
            precision = unit_digits - 1;
        }
    }
    precision
}

pub(crate) fn format_currency_display(value: f64, display: CurrencyDisplay<'_>) -> String {
    let formatted = format_number_with_format(value, display.precision, display.number_format);
    if display.hide_symbol || display.symbol.is_empty() {
        return formatted;
    }
    if display.symbol_on_right {
        format!("{formatted} {}", display.symbol)
    } else {
        format!("{} {formatted}", display.symbol)
    }
}

pub fn format_number(value: f64, precision: usize, defaults: &SysDefaults) -> String {
    format_number_with_format(value, precision, &defaults.number_format)
}

pub fn format_compact(value: f64) -> String {
    format_compact_number(value)
}

pub fn format_date(iso: &str, defaults: &SysDefaults) -> String {
    let Some(date) = parse_iso_date(iso) else {
        return iso.to_owned();
    };
    let year = format!("{:04}", date.year());
    let month = format!("{:02}", date.month());
    let day = format!("{:02}", date.day());
    defaults
        .date_format
        .replace("yyyy", &year)
        .replace("mm", &month)
        .replace("dd", &day)
}

pub fn format_relative(datetime: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = now.signed_duration_since(datetime).num_seconds();
    if seconds.abs() < 60 {
        return "just now".to_owned();
    }
    let abs_seconds = seconds.unsigned_abs();
    let (amount, unit) = if abs_seconds < 3_600 {
        (abs_seconds / 60, "m")
    } else if abs_seconds < 86_400 {
        (abs_seconds / 3_600, "h")
    } else if abs_seconds < 7 * 86_400 {
        (abs_seconds / 86_400, "d")
    } else if abs_seconds < 30 * 86_400 {
        (abs_seconds / (7 * 86_400), "w")
    } else if abs_seconds < 365 * 86_400 {
        (abs_seconds / (30 * 86_400), "mo")
    } else {
        (abs_seconds / (365 * 86_400), "y")
    };
    if seconds >= 0 {
        format!("{amount} {unit} ago")
    } else {
        format!("in {amount} {unit}")
    }
}

fn round_to_currency_fraction(value: f64, fraction: Option<f64>) -> f64 {
    let Some(fraction) = fraction.filter(|fraction| fraction.is_finite() && *fraction > 0.0) else {
        return value;
    };
    (value / fraction).round() * fraction
}

fn parse_iso_date(value: &str) -> Option<NaiveDate> {
    let trimmed = value.trim();
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Some(date);
    }
    if trimmed.len() >= 10 {
        if let Ok(date) = NaiveDate::parse_from_str(&trimmed[..10], "%Y-%m-%d") {
            return Some(date);
        }
    }
    if let Ok(datetime) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f") {
        return Some(datetime.date());
    }
    if let Ok(datetime) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S%.f") {
        return Some(datetime.date());
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|datetime| datetime.date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn defaults(number_format: &str) -> SysDefaults {
        SysDefaults {
            number_format: number_format.to_owned(),
            ..SysDefaults::default()
        }
    }

    #[test]
    fn number_format_groups_western_style() {
        assert_eq!(format_number(12_345_678.5, 2, &defaults("#,###.##")), "12,345,678.50");
    }

    #[test]
    fn number_format_uses_european_separators() {
        assert_eq!(format_number(12_345.5, 2, &defaults("#.###,##")), "12.345,50");
    }

    #[test]
    fn number_format_uses_indian_grouping() {
        assert_eq!(format_number(12_345_678.0, 0, &defaults("#,##,###.##")), "1,23,45,678");
    }

    #[test]
    fn number_format_uses_space_grouping() {
        assert_eq!(format_number(12_345.5, 1, &defaults("# ###.##")), "12 345.5");
    }

    #[test]
    fn currency_uses_symbol_precision_and_left_placement() {
        let mut site = SysDefaults::default();
        site.currency_symbol = "Ks".to_owned();
        assert_eq!(format_currency(1_250.5, Some("MMK"), &site), "Ks 1,250.50");
    }

    #[test]
    fn currency_honours_symbol_on_right() {
        let mut site = SysDefaults::default();
        site.currency_symbol_on_right = true;
        assert_eq!(format_currency(1_250.5, None, &site), "1,250.50 MMK");
    }

    #[test]
    fn currency_display_hides_or_places_symbol() {
        let display = CurrencyDisplay {
            number_format: "#,###.##",
            precision: 2,
            symbol: "$",
            symbol_on_right: true,
            hide_symbol: false,
        };
        assert_eq!(format_currency_display(12.5, display), "12.50 $");
        assert_eq!(
            format_currency_display(12.5, CurrencyDisplay { hide_symbol: true, ..display }),
            "12.50"
        );
    }

    #[test]
    fn currency_display_precision_uses_fraction_units_for_short_values() {
        assert_eq!(currency_display_precision("#,###.###", None, 0, None), 2);
        assert_eq!(currency_display_precision("#,###.###", None, 3, Some(100)), 3);
        assert_eq!(currency_display_precision("#,###.###", Some(4), 2, Some(1000)), 3);
        assert_eq!(currency_display_precision("#.###,##", None, 0, Some(100)), 2);
    }

    #[test]
    fn currency_rounds_to_smallest_fraction() {
        let mut site = SysDefaults::default();
        site.smallest_currency_fraction_value = Some(0.05);
        assert_eq!(format_currency(10.026, Some("MMK"), &site), "MMK 10.05");
    }

    #[test]
    fn compact_format_uses_one_decimal_when_needed() {
        assert_eq!(format_compact(35_600_000.0), "35.6M");
        assert_eq!(format_compact(12_000.0), "12K");
    }

    #[test]
    fn date_uses_system_date_format() {
        let mut site = SysDefaults::default();
        site.date_format = "dd/mm/yyyy".to_owned();
        assert_eq!(format_date("2026-11-27T14:03:22Z", &site), "27/11/2026");
    }

    #[test]
    fn unparsed_date_is_returned_unchanged() {
        assert_eq!(format_date("not a date", &SysDefaults::default()), "not a date");
    }

    #[test]
    fn relative_time_uses_compact_hours() {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        let then = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
        assert_eq!(format_relative(then, now), "3 h ago");
    }

    #[test]
    fn relative_time_handles_future_times() {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap();
        let later = Utc.with_ymd_and_hms(2026, 12, 1, 12, 30, 0).unwrap();
        assert_eq!(format_relative(later, now), "in 30 m");
    }
}
