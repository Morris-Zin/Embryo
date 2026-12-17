//! Safe MariaDB text-protocol escaping and multi-statement batch helpers for `sqlx::raw_sql`.
//!
//! Using `sqlx::raw_sql` (`COM_QUERY`) instead of dynamic prepared statements eliminates
//! `COM_STMT_PREPARE` + `COM_STMT_CLOSE` roundtrips on variable-arity `IN (...)` lists and
//! collapses 10–17 sequential read queries into 1–2 MariaDB roundtrips while preserving
//! identical `REPEATABLE READ` snapshot isolation and zero-injection escaping.

use std::future::Future;
use std::pin::Pin;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use sqlx::mysql::MySqlRow;
use sqlx::{Executor, MySql, MySqlConnection, Pool, Row};

/// Execute a text-protocol (`COM_QUERY`) SQL string on a `&Pool<MySql>`.
pub fn raw_fetch_all_pool<'a>(
    pool: &'a Pool<MySql>,
    sql: &'a str,
) -> Pin<Box<dyn Future<Output = Result<Vec<MySqlRow>, sqlx::Error>> + Send + 'a>> {
    pool.fetch_all(sqlx::raw_sql(sql))
}

/// Execute a text-protocol (`COM_QUERY`) SQL string returning 1 row on a `&Pool<MySql>`.
pub fn raw_fetch_one_pool<'a>(
    pool: &'a Pool<MySql>,
    sql: &'a str,
) -> Pin<Box<dyn Future<Output = Result<MySqlRow, sqlx::Error>> + Send + 'a>> {
    pool.fetch_one(sqlx::raw_sql(sql))
}

/// Execute a text-protocol (`COM_QUERY`) SQL string on a `&mut MySqlConnection`.
///
/// Calls `Executor::fetch_all` directly (returning sqlx's `BoxFuture`) to avoid `RawSql::fetch_all`'s
/// async-fn HRTB `Send` bug on `&mut MySqlConnection`.
pub fn raw_fetch_all_conn<'a>(
    conn: &'a mut MySqlConnection,
    sql: &'a str,
) -> Pin<Box<dyn Future<Output = Result<Vec<MySqlRow>, sqlx::Error>> + Send + 'a>> {
    conn.fetch_all(sqlx::raw_sql(sql))
}

/// Execute a text-protocol (`COM_QUERY`) statement (e.g. `ROLLBACK`) on a `&mut MySqlConnection`.
pub async fn raw_execute_conn<'a>(
    conn: &'a mut MySqlConnection,
    sql: &'a str,
) -> Result<(), sqlx::Error> {
    conn.execute(sqlx::raw_sql(sql)).await?;
    Ok(())
}

/// Escape and single-quote a UTF-8 string literal for MariaDB `COM_QUERY`
/// (exact `mysql_real_escape_string` escaping for `\`, `'`, `\0`, `\n`, `\r`, `\x1a`).
pub fn sql_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    sql_quote_into(&mut out, value);
    out
}

/// Append a safely single-quoted MariaDB string literal into `out`.
pub fn sql_quote_into(out: &mut String, value: &str) {
    out.push('\'');
    let mut plain_start = 0usize;
    for (idx, byte) in value.bytes().enumerate() {
        let escaped = match byte {
            b'\\' => "\\\\",
            b'\'' => "\\'",
            b'\0' => "\\0",
            b'\n' => "\\n",
            b'\r' => "\\r",
            0x1a => "\\Z",
            _ => continue,
        };
        out.push_str(&value[plain_start..idx]);
        out.push_str(escaped);
        plain_start = idx + 1;
    }
    out.push_str(&value[plain_start..]);
    out.push('\'');
}

/// Format a `NaiveDate` as a quoted MariaDB `DATE` literal (`'YYYY-MM-DD'`).
pub fn sql_quote_date(d: NaiveDate) -> String {
    format!("'{}'", d.format("%Y-%m-%d"))
}

/// Format a `NaiveTime` as a quoted MariaDB `TIME` literal.
pub fn sql_quote_time(t: NaiveTime) -> String {
    if t.nanosecond() == 0 {
        format!("'{}'", t.format("%H:%M:%S"))
    } else {
        format!("'{}'", t.format("%H:%M:%S%.6f"))
    }
}

/// Format a `NaiveDateTime` as a quoted MariaDB `DATETIME` literal.
pub fn sql_quote_datetime(dt: NaiveDateTime) -> String {
    if dt.nanosecond() == 0 {
        format!("'{}'", dt.format("%Y-%m-%d %H:%M:%S"))
    } else {
        format!("'{}'", dt.format("%Y-%m-%d %H:%M:%S%.6f"))
    }
}

/// Format a non-empty slice of string values as a comma-separated quoted SQL `IN (...)` list.
pub fn sql_in_list(values: &[String]) -> String {
    let mut out = String::with_capacity(values.len() * 20);
    for (idx, val) in values.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        sql_quote_into(&mut out, val);
    }
    out
}

/// Format a slice of `&str` values as a comma-separated quoted SQL `IN (...)` list.
pub fn sql_in_str_list(values: &[&str]) -> String {
    let mut out = String::with_capacity(values.len() * 16);
    for (idx, val) in values.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        sql_quote_into(&mut out, val);
    }
    out
}

/// Read the `_rs` result-set discriminator tag from a multi-statement `MySqlRow`.
#[inline]
pub fn row_rs_tag(row: &MySqlRow) -> i64 {
    row.try_get::<i64, _>("_rs")
        .or_else(|_| row.try_get::<i32, _>("_rs").map(i64::from))
        .unwrap_or(0)
}

/// Read an integer column defensively across binary/text MySQL wire types (`i64`, `i32`, `i8`, `u64`).
#[inline]
pub fn row_i64(row: &MySqlRow, col: &str) -> i64 {
    row.try_get::<i64, _>(col)
        .or_else(|_| row.try_get::<i32, _>(col).map(i64::from))
        .or_else(|_| row.try_get::<i8, _>(col).map(i64::from))
        .or_else(|_| row.try_get::<u64, _>(col).map(|v| v as i64))
        .unwrap_or(0)
}

/// Parse a MariaDB `TIME` string (`"HH:MM:SS"`, `"H:MM:SS"`, or `"HH:MM:SS.ffffff"`).
pub fn parse_mariadb_time_str(raw: &str) -> Option<NaiveTime> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(t) = NaiveTime::parse_from_str(trimmed, "%H:%M:%S%.f") {
        return Some(t);
    }
    if let Ok(t) = NaiveTime::parse_from_str(trimmed, "%H:%M:%S") {
        return Some(t);
    }
    // MariaDB `TIME` text format can omit leading zero on single-digit hour (e.g. "9:05:03").
    let (hms, frac) = match trimmed.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (trimmed, None),
    };
    let mut parts = hms.split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let s: u32 = parts.next()?.parse().ok()?;
    let micros: u32 = match frac {
        Some(f) if !f.is_empty() => {
            let digits: String = f.chars().take(6).collect();
            let padded = format!("{digits:0<6}");
            padded.parse().ok()?
        }
        _ => 0,
    };
    NaiveTime::from_hms_micro_opt(h, m, s, micros)
}

/// Read a `NaiveTime` column safely across BOTH binary (`MYSQL_TYPE_TIME`) and text-protocol
/// `raw_sql` (`VAR_STRING` produced by `COALESCE(posting_time, '00:00:00')`).
pub fn row_naive_time(row: &MySqlRow, col: &str) -> NaiveTime {
    if let Ok(Some(t)) = row.try_get::<Option<NaiveTime>, _>(col) {
        return t;
    }
    if let Ok(Some(s)) = row.try_get::<Option<String>, _>(col)
        && let Some(t) = parse_mariadb_time_str(&s)
    {
        return t;
    }
    if let Ok(Some(bytes)) = row.try_get::<Option<Vec<u8>>, _>(col)
        && let Ok(s) = std::str::from_utf8(&bytes)
        && let Some(t) = parse_mariadb_time_str(s)
    {
        return t;
    }
    NaiveTime::from_hms_opt(0, 0, 0).unwrap()
}

/// Read an unsigned 64-bit integer defensively across binary/text MySQL wire types (`u64`, `i64`).
#[inline]
fn decimal_u64(value: Decimal) -> u64 {
    value.to_u64().unwrap_or(0)
}

pub fn row_u64(row: &MySqlRow, col: &str) -> u64 {
    row.try_get::<u64, _>(col)
        .or_else(|_| row.try_get::<i64, _>(col).map(|v| v.max(0) as u64))
        .or_else(|_| row.try_get::<Decimal, _>(col).map(decimal_u64))
        .or_else(|_| row.try_get::<Option<u64>, _>(col).map(|v| v.unwrap_or(0)))
        .or_else(|_| {
            row.try_get::<Option<i64>, _>(col)
                .map(|v| v.unwrap_or(0).max(0) as u64)
        })
        .or_else(|_| {
            row.try_get::<Option<Decimal>, _>(col)
                .map(|v| v.map(decimal_u64).unwrap_or(0))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{Decimal, sql_in_list, sql_quote};

    fn legacy_sql_quote(value: &str) -> String {
        let mut out = String::with_capacity(value.len() + 2);
        out.push('\'');
        for ch in value.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\'' => out.push_str("\\'"),
                '\0' => out.push_str("\\0"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\x1a' => out.push_str("\\Z"),
                other => out.push(other),
            }
        }
        out.push('\'');
        out
    }

    #[test]
    fn decimal_u64_accepts_integral_unsigned_32_bit_digest_values() {
        assert_eq!(super::decimal_u64(Decimal::new(2103364196, 0)), 2103364196);
        assert_eq!(super::decimal_u64(Decimal::new(-1, 0)), 0);
    }

    #[test]
    fn sql_quote_matches_legacy_escaping_across_utf8_and_control_boundaries() {
        let cases = [
            "",
            "plain ASCII warehouse",
            "\\'\0\n\r\x1a",
            "မင်္ဂလာပါ 'က' \\ tail",
            "a\0b\u{1a}c\nd\re\\f'g",
            "emoji 🧾 and unicode café",
        ];
        for case in cases {
            assert_eq!(sql_quote(case), legacy_sql_quote(case));
        }
    }

    #[test]
    fn sql_in_list_matches_legacy_quote_concatenation() {
        let values = vec![
            "ACC-SINV-2026-000001".to_string(),
            "quote'backslash\\nul\0lf\nret\rsub\x1a".to_string(),
            "မင်္ဂလာပါ".to_string(),
        ];
        let expected = values
            .iter()
            .map(|v| legacy_sql_quote(v))
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(sql_in_list(&values), expected);
    }
}
