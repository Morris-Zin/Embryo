//! Strictly typed, SQL-injection-safe MariaDB text-protocol literal formatter.
//!
//! Enables `sqlx::raw_sql` (`COM_QUERY`) for variable-arity `IN (...)` and batched
//! `UNION ALL` reads, eliminating 2 wire roundtrips (`COM_STMT_PREPARE` + `COM_STMT_CLOSE`)
//! and server-side prepared-statement cache pressure on every request.

use std::fmt::Write;

/// Format a Rust `&str` as a single-quoted MariaDB/MySQL string literal,
/// escaping `\`, `'`, `\0`, `\n`, `\r`, and `\x1a` (Ctrl+Z).
#[inline]
pub fn push_sql_str(buf: &mut String, value: &str) {
    buf.push('\'');
    for ch in value.chars() {
        match ch {
            '\\' => buf.push_str("\\\\"),
            '\'' => buf.push_str("\\'"),
            '\0' => buf.push_str("\\0"),
            '\n' => buf.push_str("\\n"),
            '\r' => buf.push_str("\\r"),
            '\x1a' => buf.push_str("\\Z"),
            other => buf.push(other),
        }
    }
    buf.push('\'');
}

/// Convenience helper returning an owned single-quoted MariaDB string literal.
pub fn sql_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    push_sql_str(&mut out, value);
    out
}

/// Push a comma-separated list of single-quoted MariaDB string literals.
#[inline]
pub fn push_sql_str_list<'a, I>(buf: &mut String, items: I)
where
    I: IntoIterator<Item = &'a str>,
{
    let mut first = true;
    for item in items {
        if !first {
            buf.push(',');
        }
        first = false;
        push_sql_str(buf, item);
    }
}

/// Push a signed integer directly into a SQL buffer with zero allocations.
#[inline]
pub fn push_sql_i64(buf: &mut String, value: i64) {
    let _ = write!(buf, "{value}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_sql_injection_and_control_characters() {
        assert_eq!(sql_str("Shop 1 - KMD"), "'Shop 1 - KMD'");
        assert_eq!(
            sql_str("'; DROP TABLE `tabItem`; --"),
            "'\\'; DROP TABLE `tabItem`; --'"
        );
        assert_eq!(
            sql_str("a\\b'c\0d\ne\rf\x1ag"),
            "'a\\\\b\\'c\\0d\\ne\\rf\\Zg'"
        );
        assert_eq!(sql_str("10% under_score!"), "'10% under_score!'");
    }

    #[test]
    fn preserves_myanmar_and_unicode_verbatim() {
        assert_eq!(
            sql_str("Phsar Select Baby Care 00327 မြန်မာ"),
            "'Phsar Select Baby Care 00327 မြန်မာ'"
        );
    }

    #[test]
    fn pushes_comma_separated_string_list() {
        let mut s = String::new();
        push_sql_str_list(&mut s, ["KM-00001", "O'Reilly"]);
        assert_eq!(s, "'KM-00001','O\\'Reilly'");
    }
}
