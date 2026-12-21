//! Frappe v16 session, CSRF, role, and permission verifier.
//!
//! Strictly enforces #13 §1.2 and #22 §4:
//! - Lowercase hex `SHA-256(raw_sid)` lookup against MariaDB `tabSessions`.
//! - ZERO TTL caching of `tabSessions` or `tabUser.enabled` (immediate logout/revocation!).
//! - Missing or seemingly expired `tabSessions` rows FAIL CLOSED by returning
//!   `EngineOutcome::Fallback(FallbackReason::UnauthenticatedOrSessionMiss)` so `backend`
//!   Oracle validates Redis-refreshed `last_updated` timestamps (never a false 403!).
//! - Constant-time CSRF verification on unsafe HTTP methods (`POST`/`PUT`/`DELETE`/`PATCH`),
//!   emitting HTTP 400 `CSRFTokenError` on mismatch.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Duration, NaiveDateTime};
use http::{HeaderMap, Method};
use khitmee_core::sql_batch::fixed_iana_offset_minutes;
use khitmee_proto::{
    AuthContext, DocShareGrant, EngineError, FallbackReason, UserPermissionRule,
    schema::SessionRow,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::MySqlPool;

/// Explicit CSRF mismatch error (maps to HTTP 400 `CSRFTokenError`).
#[derive(Debug)]
pub enum AuthResolution {
    Authenticated(AuthContext),
    Fallback(FallbackReason),
    CsrfMismatch,
    Error(EngineError),
}

/// Frappe v16 `frappe.sessions.hash_sid`: lowercase 64-char hex SHA-256,
/// leaving empty or `"Guest"` unchanged.
pub fn hash_sid(raw_sid: &str) -> String {
    let trimmed = raw_sid.trim();
    if trimmed.is_empty() || trimmed == "Guest" {
        return "Guest".to_string();
    }
    let mut hasher = Sha256::new();
    hasher.update(trimmed.as_bytes());
    hex::encode(hasher.finalize())
}

/// Extract raw `sid` cookie value (percent-decoded) from `Cookie` header or optional fallback param.
pub fn extract_raw_sid(headers: &HeaderMap, param_sid: Option<&str>) -> Option<String> {
    for val in headers.get_all(http::header::COOKIE) {
        if let Ok(cookie_str) = val.to_str() {
            for part in cookie_str.split(';') {
                let mut kv = part.trim().splitn(2, '=');
                if let (Some(k), Some(v)) = (kv.next(), kv.next())
                    && k.trim() == "sid"
                {
                    let decoded = percent_decode(v.trim());
                    if !decoded.is_empty() {
                        return Some(decoded);
                    }
                }
            }
        }
    }
    param_sid
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Extract CSRF token from `X-Frappe-CSRF-Token` header or `csrf_token` param.
pub fn extract_csrf_token(headers: &HeaderMap, param_csrf: Option<&str>) -> Option<String> {
    if let Some(val) = headers
        .get("x-frappe-csrf-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(val.to_string());
    }
    param_csrf
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Constant-time string comparison for CSRF tokens.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Parse Frappe `session_expiry` duration like `"170:00:00"` or `"170:00"` -> total seconds.
pub fn parse_session_expiry_secs(expiry: &str) -> Option<i64> {
    let parts: Vec<&str> = expiry.trim().split(':').collect();
    match parts.len() {
        2 => {
            let h: i64 = parts[0].parse().ok()?;
            let m: i64 = parts[1].parse().ok()?;
            Some(h * 3600 + m * 60)
        }
        3 => {
            let h: i64 = parts[0].parse().ok()?;
            let m: i64 = parts[1].parse().ok()?;
            let s: i64 = parts[2].parse().ok()?;
            Some(h * 3600 + m * 60 + s)
        }
        _ => None,
    }
}

pub fn is_unsafe_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::DELETE | Method::PATCH
    )
}

fn percent_decode(input: &str) -> String {
    if !input.as_bytes().contains(&b'%') {
        return input.to_owned();
    }

    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    }
}

/// Verify session, enabled user, CSRF token, roles, User Permissions, and DocShares
/// directly against MariaDB with ZERO session/user/permission TTL caching (#22 §4).
///
/// Collapsed into:
/// - **1 query** (~0.17 ms) for `Administrator` (`tabSessions LEFT JOIN tabUser`)
/// - **2 queries** (~0.52 ms) for non-Admin users (Q1 session+user + Q2 single `UNION ALL`
///   covering `tabHas Role`/`tabRole`, `tabUser Permission` + `modified`, `tabDocShare`,
///   and `tabDocPerm`/`tabCustom DocPerm` `if_owner = 1`).
fn has_authorization_header(headers: &HeaderMap) -> bool {
    headers.get_all(http::header::AUTHORIZATION).iter().any(|v| {
        match v.to_str() {
            Ok(s) => !s.trim().is_empty(),
            Err(_) => true,
        }
    })
}

fn resolve_session_expiry_secs(
    live_system_expiry: Option<&str>,
    sessiondata_expiry: Option<&str>,
) -> i64 {
    let live = live_system_expiry.and_then(parse_session_expiry_secs);
    let session = sessiondata_expiry.and_then(parse_session_expiry_secs);
    match (live, session) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => 21_600,
    }
}

pub async fn resolve_auth_context(
    pool: &MySqlPool,
    headers: &HeaderMap,
    method: &Method,
    site: &str,
    param_sid: Option<&str>,
    param_csrf: Option<&str>,
    ignore_csrf: bool,
) -> AuthResolution {
    if has_authorization_header(headers) {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    }
    let Some(raw_sid) = extract_raw_sid(headers, param_sid) else {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    };
    if raw_sid == "Guest" {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    }

    let sid_hash = hash_sid(&raw_sid);

    #[allow(clippy::type_complexity)]
    let session_row: Option<(
        Option<String>,
        Option<String>,
        Option<NaiveDateTime>,
        NaiveDateTime,
        Option<i8>,
        Option<String>,
        Option<String>,
    )> = match sqlx::query_as(
        "SELECT s.`user`, s.`sessiondata`, s.`lastupdate`, \
                CAST(UTC_TIMESTAMP(6) AS DATETIME(6)), u.`enabled`, \
                (SELECT `value` FROM `tabSingles` \
                 WHERE `doctype` = 'System Settings' AND `field` = 'time_zone' LIMIT 1), \
                (SELECT `value` FROM `tabSingles` \
                 WHERE `doctype` = 'System Settings' AND `field` = 'session_expiry' LIMIT 1) \
         FROM `tabSessions` AS s \
         LEFT JOIN `tabUser` AS u ON u.`name` = s.`user` \
         WHERE s.`sid` = ? AND s.`status` = 'Active' \
         LIMIT 1",
    )
    .bind(&sid_hash)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(err) => return AuthResolution::Error(EngineError::Db(err)),
    };

    let Some((
        session_user_opt,
        sessiondata_opt,
        lastupdate_opt,
        utc_now,
        user_enabled_opt,
        site_tz_opt,
        live_expiry_opt,
    )) = session_row
    else {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    };

    let Some(sessiondata_str) = sessiondata_opt.as_deref() else {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    };
    let Ok(session_json) = serde_json::from_str::<Value>(sessiondata_str) else {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    };

    let user = session_user_opt
        .or_else(|| {
            session_json
                .get("user")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .unwrap_or_default();
    if user.is_empty() || user == "Guest" {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    }

    let site_now = {
        let tz = site_tz_opt.as_deref().map(str::trim).unwrap_or("");
        if let Some(offset_min) = fixed_iana_offset_minutes(tz) {
            utc_now + Duration::minutes(offset_min)
        } else {
            match sqlx::query_scalar::<_, Option<NaiveDateTime>>(
                "SELECT CAST(CONVERT_TZ(?, 'UTC', ?) AS DATETIME(6))",
            )
            .bind(utc_now)
            .bind(tz)
            .fetch_one(pool)
            .await
            {
                Ok(Some(dt)) => dt,
                Ok(None) => {
                    return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
                }
                Err(err) => return AuthResolution::Error(EngineError::Db(err)),
            }
        }
    };

    if let Some(lastupdate) = lastupdate_opt {
        let expiry_secs = resolve_session_expiry_secs(
            live_expiry_opt.as_deref(),
            session_json.get("session_expiry").and_then(Value::as_str),
        );
        let elapsed = (site_now - lastupdate).num_seconds();
        if elapsed > expiry_secs {
            return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
        }
    } else {
        return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
    }

    let csrf_token = session_json
        .get("csrf_token")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    // 2. Verify CSRF on unsafe methods before touching any domain engine.
    if is_unsafe_method(method) && !ignore_csrf {
        let Some(expected_csrf) = csrf_token.as_deref() else {
            return AuthResolution::Fallback(FallbackReason::UnauthenticatedOrSessionMiss);
        };
        let supplied = extract_csrf_token(headers, param_csrf);
        match supplied.as_deref() {
            Some(tok) if constant_time_eq(tok, expected_csrf) => {}
            _ => return AuthResolution::CsrfMismatch,
        }
    }

    // 3. Verify fresh `tabUser.enabled == 1` from Query 1 (zero caching, instant revocation!).
    if user_enabled_opt != Some(1) {
        return AuthResolution::Error(EngineError::Permission(
            "User disabled or not found.".to_string(),
        ));
    }

    match load_auth_context_for_user(pool, &user, site, &raw_sid, csrf_token).await {
        Ok(ctx) => AuthResolution::Authenticated(ctx),
        Err(err) => AuthResolution::Error(err),
    }
}

/// Build an `AuthContext` for a known enabled user in **0 queries** for `Administrator`
/// or **1 single `UNION ALL` query** (~0.35 ms) for non-Admin users (also used by internal parity).
pub async fn load_auth_context_for_user(
    pool: &MySqlPool,
    user: &str,
    site: &str,
    raw_sid: &str,
    csrf_token: Option<String>,
) -> Result<AuthContext, EngineError> {
    if user == "Administrator" {
        return Ok(AuthContext {
            user: user.to_string(),
            site: site.to_string(),
            sid: raw_sid.to_string(),
            csrf_token,
            enabled: true,
            roles: BTreeSet::from(["Administrator".to_string(), "System Manager".to_string()]),
            user_permissions: BTreeMap::new(),
            docshares: Vec::new(),
            is_restricted: false,
            item_permission_version: "plain:0:".to_string(),
        });
    }

    // Single `UNION ALL` round-trip collapsing 5 sequential queries (#75):
    //   'R' = active roles (`tabHas Role` JOIN `tabRole.disabled = 0`)
    //   'P' = `tabUser Permission` rows + `modified` (computes item_permission_version in Rust!)
    //   'D' = `tabDocShare` rows (indexed `user = ?` + indexed `everyone = 1`)
    //   'O' = roles with `if_owner = 1` across hot doctypes (`tabDocPerm` + `tabCustom DocPerm`)
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT 'R' AS kind, hr.`role` AS c1, NULL AS c2, NULL AS c3, \
                NULL AS c4, NULL AS c5, NULL AS c6, NULL AS c7 \
         FROM `tabHas Role` AS hr \
         INNER JOIN `tabRole` AS r ON r.`name` = hr.`role` AND r.`disabled` = 0 \
         WHERE hr.`parent` = ? AND hr.`parenttype` = 'User' \
           AND hr.`role` NOT IN ('All', 'Guest', 'Desk User', 'Administrator') \
         UNION ALL \
         SELECT 'R', 'Desk User', NULL, NULL, NULL, NULL, NULL, NULL \
         FROM `tabUser` \
         WHERE `name` = ? AND `enabled` = 1 AND BINARY `user_type` = 'System User' \
         UNION ALL \
         SELECT 'P', up.`allow`, up.`for_value`, CAST(up.`is_default` AS CHAR), \
                CAST(up.`apply_to_all_doctypes` AS CHAR), up.`applicable_for`, \
                CAST(up.`hide_descendants` AS CHAR), \
                DATE_FORMAT(up.`modified`, '%Y-%m-%d %H:%i:%s.%f') \
         FROM `tabUser Permission` AS up \
         WHERE up.`user` = ? \
         UNION ALL \
         SELECT 'D', ds.`share_doctype`, ds.`share_name`, CAST(ds.`everyone` AS CHAR), \
                CAST(ds.`read` AS CHAR), CAST(ds.`write` AS CHAR), \
                CAST(ds.`submit` AS CHAR), CAST(ds.`share` AS CHAR) \
         FROM `tabDocShare` AS ds \
         WHERE ds.`user` = ? \
         UNION ALL \
         SELECT 'D', ds.`share_doctype`, ds.`share_name`, CAST(ds.`everyone` AS CHAR), \
                CAST(ds.`read` AS CHAR), CAST(ds.`write` AS CHAR), \
                CAST(ds.`submit` AS CHAR), CAST(ds.`share` AS CHAR) \
         FROM `tabDocShare` AS ds \
         WHERE ds.`everyone` = 1 AND (ds.`user` IS NULL OR ds.`user` != ?) \
         UNION ALL \
         SELECT 'O', dp.`role`, NULL, NULL, NULL, NULL, NULL, NULL \
         FROM `tabDocPerm` AS dp \
         WHERE dp.`parent` IN ('Item', 'Sales Invoice', 'Stock Entry', 'Warehouse', 'Customer', 'Price List', 'Mode of Payment', 'Report', 'Stock Ledger Entry', 'GL Entry', 'Account', 'Company', 'Fiscal Year', 'Purchase Receipt', 'Purchase Invoice') \
           AND dp.`if_owner` = 1 \
         UNION ALL \
         SELECT 'O', cp.`role`, NULL, NULL, NULL, NULL, NULL, NULL \
         FROM `tabCustom DocPerm` AS cp \
         WHERE cp.`parent` IN ('Item', 'Sales Invoice', 'Stock Entry', 'Warehouse', 'Customer', 'Price List', 'Mode of Payment', 'Report', 'Stock Ledger Entry', 'GL Entry', 'Account', 'Company', 'Fiscal Year', 'Purchase Receipt', 'Purchase Invoice') \
           AND cp.`if_owner` = 1",
    )
    .bind(user)
    .bind(user)
    .bind(user)
    .bind(user)
    .bind(user)
    .fetch_all(pool)
    .await?;

    let mut roles: BTreeSet<String> = BTreeSet::from(["All".to_string(), "Guest".to_string()]);
    let mut user_permissions: BTreeMap<String, Vec<UserPermissionRule>> = BTreeMap::new();
    let mut docshares: Vec<DocShareGrant> = Vec::new();
    let mut if_owner_roles: Vec<String> = Vec::new();
    let mut item_perm_count: i64 = 0;
    let mut item_perm_max_mod: Option<String> = None;

    for (kind, c1, c2, c3, c4, c5, c6, c7) in rows {
        match kind.as_str() {
            "R" => {
                if let Some(role) = c1.filter(|s| !s.is_empty()) {
                    roles.insert(role);
                }
            }
            "P" => {
                let Some(allow) = c1 else { continue };
                let Some(for_value) = c2 else { continue };
                if matches!(allow.as_str(), "Item" | "Item Group" | "Brand") {
                    item_perm_count += 1;
                    if let Some(m) = c7.filter(|s| !s.is_empty())
                        && item_perm_max_mod.as_ref().is_none_or(|cur| m > *cur)
                    {
                        item_perm_max_mod = Some(m);
                    }
                }
                user_permissions
                    .entry(allow.clone())
                    .or_default()
                    .push(UserPermissionRule {
                        allow,
                        for_value,
                        is_default: c3.as_deref() == Some("1"),
                        apply_to_all_doctypes: c4.as_deref() == Some("1"),
                        applicable_for: c5.filter(|s| !s.is_empty()),
                        hide_descendants: c6.as_deref() == Some("1"),
                    });
            }
            "D" => {
                let Some(share_doctype) = c1 else { continue };
                let Some(share_name) = c2 else { continue };
                docshares.push(DocShareGrant {
                    share_doctype,
                    share_name,
                    everyone: c3.as_deref() == Some("1"),
                    read: c4.as_deref() == Some("1"),
                    write: c5.as_deref() == Some("1"),
                    submit: c6.as_deref() == Some("1"),
                    share: c7.as_deref() == Some("1"),
                });
            }
            "O" => {
                if let Some(role) = c1.filter(|s| !s.is_empty()) {
                    if_owner_roles.push(role);
                }
            }
            _ => {}
        }
    }

    let is_restricted = if_owner_roles.iter().any(|r| roles.contains(r));
    let has_applicable_for_item = user_permissions
        .values()
        .flatten()
        .any(|rule| rule.applicable_for.as_deref() == Some("Item"));
    let hooks_tag = if is_restricted || item_perm_count > 0 || has_applicable_for_item {
        "hooks"
    } else {
        "plain"
    };
    let mod_str = item_perm_max_mod.unwrap_or_default();
    let item_permission_version = format!("{hooks_tag}:{item_perm_count}:{mod_str}");

    Ok(AuthContext {
        user: user.to_string(),
        site: site.to_string(),
        sid: raw_sid.to_string(),
        csrf_token,
        enabled: true,
        roles,
        user_permissions,
        docshares,
        is_restricted,
        item_permission_version,
    })
}

/// Touch `SessionRow` type to confirm compile-time schema binding.
#[allow(dead_code)]
fn _assert_session_row_bound(_: SessionRow) {}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn hash_sid_matches_frappe_v16() {
        assert_eq!(hash_sid(""), "Guest");
        assert_eq!(hash_sid("Guest"), "Guest");
        let hashed = hash_sid("abc123");
        assert_eq!(hashed.len(), 64);
        assert_eq!(
            hashed,
            "6ca13d52ca70c883e0f0bb101e425a89e8624de51db2d2392593af6a84118090"
        );
    }

    #[test]
    fn extract_sid_from_cookies_and_percent_decode() {
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            HeaderValue::from_static("full_name=Cashier; sid=abc%20123; system_user=yes"),
        );
        assert_eq!(extract_raw_sid(&headers, None).as_deref(), Some("abc 123"));
        assert_eq!(
            extract_raw_sid(&HeaderMap::new(), Some("fallback-sid")).as_deref(),
            Some("fallback-sid")
        );
    }

    #[test]
    fn constant_time_csrf_comparison() {
        assert!(constant_time_eq("token123", "token123"));
        assert!(!constant_time_eq("token123", "token124"));
        assert!(!constant_time_eq("token123", "token12"));
    }

    #[test]
    fn parses_frappe_session_expiry() {
        assert_eq!(parse_session_expiry_secs("170:00:00"), Some(170 * 3600));
        assert_eq!(parse_session_expiry_secs("170:00"), Some(170 * 3600));
        assert_eq!(parse_session_expiry_secs("06:30:15"), Some(6 * 3600 + 30 * 60 + 15));
        assert_eq!(parse_session_expiry_secs("invalid"), None);
    }

    #[test]
    fn live_system_expiry_tightens_stale_sessiondata_expiry() {
        assert_eq!(
            resolve_session_expiry_secs(Some("00:05:00"), Some("06:00:00")),
            300
        );
        assert_eq!(
            resolve_session_expiry_secs(Some("06:00:00"), Some("01:00:00")),
            3600
        );
        assert_eq!(resolve_session_expiry_secs(None, None), 21_600);
    }

    #[test]
    fn authorization_header_forces_fallback_even_with_cookie_sid() {
        let mut headers = HeaderMap::new();
        assert!(!has_authorization_header(&headers));
        headers.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("token key:secret"),
        );
        assert!(has_authorization_header(&headers));
    }
}
