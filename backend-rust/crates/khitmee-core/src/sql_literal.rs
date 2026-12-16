//! Strictly-typed, SQL-injection-immune MariaDB text-protocol literal formatters.
//!
//! Used with `sqlx::raw_sql` to eliminate `COM_STMT_PREPARE` / `COM_STMT_CLOSE` overhead
//! and enable MariaDB multi-statement pipelining while guaranteeing 100% escaping safety
//! for arbitrary UTF-8 (including Myanmar Unicode, quotes, backslashes, NUL bytes).

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use rust_decimal::Decimal;
use std::fmt::Write;

/// Escape and quote a string literal for MariaDB text protocol (`'...'`).
///
/// Escapes every MariaDB special character:
/// - `\` -> `\\`
/// - `'` -> `\'`
/// - `\0` -> `\0`
/// - `\n` -> `\n`
/// - `\r` -> `\r`
/// - `\x1a` (Ctrl-Z) -> `\Z`
pub fn push_sql_str(out: &mut String, s: &str) {
    out.push('\'');
    let mut plain_start = 0;
    for (idx, byte) in s.as_bytes().iter().enumerate() {
        let escaped = match byte {
            b'\\' => "\\\\",
            b'\'' => "\\'",
            0 => "\\0",
            b'\n' => "\\n",
            b'\r' => "\\r",
            0x1a => "\\Z",
            _ => continue,
        };
        if idx > plain_start {
            out.push_str(&s[plain_start..idx]);
        }
        out.push_str(escaped);
        plain_start = idx + 1;
    }
    out.push_str(&s[plain_start..]);
    out.push('\'');
}

/// Format an `Option<&str>` as `NULL` or a quoted escaped string literal.
#[inline]
pub fn push_sql_opt_str(out: &mut String, opt: Option<&str>) {
    match opt {
        Some(s) => push_sql_str(out, s),
        None => out.push_str("NULL"),
    }
}

/// Format an exact `Decimal` literal (unquoted numeric literal, zero float drift).
#[inline]
pub fn push_sql_dec(out: &mut String, d: Decimal) {
    if d.is_zero() {
        out.push('0');
    } else {
        let _ = write!(out, "{d}");
    }
}

/// Format an optional exact `Decimal` literal.
#[inline]
pub fn push_sql_opt_dec(out: &mut String, opt: Option<Decimal>) {
    match opt {
        Some(d) => push_sql_dec(out, d),
        None => out.push_str("NULL"),
    }
}

/// Format an integer literal.
#[inline]
pub fn push_sql_i64(out: &mut String, v: i64) {
    let _ = write!(out, "{v}");
}

/// Format an `i8` literal.
#[inline]
pub fn push_sql_i8(out: &mut String, v: i8) {
    let _ = write!(out, "{v}");
}

/// Format an `i32` literal.
#[inline]
pub fn push_sql_i32(out: &mut String, v: i32) {
    let _ = write!(out, "{v}");
}

/// Format a `NaiveDate` literal (`'YYYY-MM-DD'`).
#[inline]
pub fn push_sql_date(out: &mut String, d: NaiveDate) {
    let _ = write!(out, "'{}'", d.format("%Y-%m-%d"));
}

/// Format an `Option<NaiveDate>` literal.
#[inline]
pub fn push_sql_opt_date(out: &mut String, opt: Option<NaiveDate>) {
    match opt {
        Some(d) => push_sql_date(out, d),
        None => out.push_str("NULL"),
    }
}

/// Format a `NaiveTime` literal (`'HH:MM:SS.ffffff'`).
#[inline]
pub fn push_sql_time(out: &mut String, t: NaiveTime) {
    let _ = write!(out, "'{}'", t.format("%H:%M:%S%.6f"));
}

/// Format a `NaiveDateTime` literal (`'YYYY-MM-DD HH:MM:SS.ffffff'`).
#[inline]
pub fn push_sql_datetime(out: &mut String, dt: NaiveDateTime) {
    let _ = write!(out, "'{}'", dt.format("%Y-%m-%d %H:%M:%S%.6f"));
}

/// Format a comma-separated list of quoted string literals (`'a','b',...`).
pub fn push_sql_str_list<'a>(out: &mut String, items: impl IntoIterator<Item = &'a str>) {
    for (idx, s) in items.into_iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_sql_str(out, s);
    }
}

/// Format a comma-separated list of `(a, b)` string tuple literals (`('a','w'),('b','w')`).
pub fn push_sql_pair_list(out: &mut String, pairs: &[(String, String)]) {
    for (idx, (a, b)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('(');
        push_sql_str(out, a);
        out.push(',');
        push_sql_str(out, b);
        out.push(')');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn legacy_push_sql_str(out: &mut String, s: &str) {
        out.push('\'');
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\'' => out.push_str("\\'"),
                '\0' => out.push_str("\\0"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\x1a' => out.push_str("\\Z"),
                c => out.push(c),
            }
        }
        out.push('\'');
    }

    fn assert_matches_legacy_escaping(input: &str) {
        let mut actual = String::new();
        let mut expected = String::new();
        push_sql_str(&mut actual, input);
        legacy_push_sql_str(&mut expected, input);
        assert_eq!(actual, expected, "input bytes: {:?}", input.as_bytes());
    }

    #[test]
    fn byte_run_escaping_matches_legacy_char_escaping_differentially() {
        for input in [
            "",
            "plain ascii without escapes",
            "\\'\0\n\r\x1a",
            "start\\middle'end\0\n\r\x1afinish",
            "ဆိုင် ၁ - KMD",
            "emoji 😀 and combining a\u{302} plus Myanmar မြန်မာ",
            "ထquoted ' Myanmar \\ backslash \x1a ctrl-z",
        ] {
            assert_matches_legacy_escaping(input);
        }

        let alphabet = [
            'a', '9', ' ', '\\', '\'', '\0', '\n', '\r', '\x1a', 'ဆ', 'ိ', '်', '1', '😀',
        ];
        let mut state = 0x9e3779b97f4a7c15u64;
        for len in 0..160usize {
            let mut input = String::new();
            for _ in 0..len {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                input.push(alphabet[(state as usize) % alphabet.len()]);
            }
            assert_matches_legacy_escaping(&input);
        }
    }

    #[test]
    fn escapes_sql_injection_quotes_backslashes_nul_and_ctrl_z() {
        let mut s = String::new();
        push_sql_str(&mut s, "a' OR '1'='1'; DROP TABLE `tabItem`; -- \\\0\n\r\x1a");
        assert_eq!(
            s,
            r"'a\' OR \'1\'=\'1\'; DROP TABLE `tabItem`; -- \\\0\n\r\Z'"
        );
    }

    #[test]
    fn preserves_myanmar_unicode_and_formats_numerics_and_dates() {
        let mut s = String::new();
        push_sql_str(&mut s, "ဆိုင် ၁ - KMD");
        assert_eq!(s, "'ဆိုင် ၁ - KMD'");

        s.clear();
        push_sql_dec(&mut s, Decimal::from_str("-58.2100").unwrap());
        assert_eq!(s, "-58.2100");

        s.clear();
        push_sql_dec(&mut s, Decimal::from_str("-0.00").unwrap());
        assert_eq!(s, "0");

        s.clear();
        push_sql_date(&mut s, NaiveDate::from_ymd_opt(2026, 12, 6).unwrap());
        assert_eq!(s, "'2026-12-06'");

        s.clear();
        push_sql_opt_str(&mut s, None);
        assert_eq!(s, "NULL");
    }
}
