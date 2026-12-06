//! Profit report & export authorization, fail-closed permission checks, and
//! `export_service.py`-compatible permission fingerprinting.

use std::collections::BTreeSet;

use khitmee_proto::{AuthContext, EngineError, FallbackReason, schema_catalog};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{MySql, Pool, Row};

pub const PROFIT_REPORT_NAME: &str = "Fast Gross Profit";

/// Link filter fields checked for `read` DocPerm matching `eligibility.py::LINK_FILTER_DOCTYPES`.
pub const LINK_FILTER_DOCTYPES: [(&str, &str); 10] = [
    ("company", "Company"),
    ("warehouse", "Warehouse"),
    ("sales_invoice", "Sales Invoice"),
    ("customer", "Customer"),
    ("item_code", "Item"),
    ("item_group", "Item Group"),
    ("brand", "Brand"),
    ("cost_center", "Cost Center"),
    ("project", "Project"),
    ("territory", "Territory"),
];

/// Result of checking authorization and User Permission scope for profit endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfitAuthOutcome {
    /// Authorized and provably unrestricted (empty match conditions for `Sales Invoice`).
    Unrestricted,
    /// Authorized and provably restricted ONLY to the requested `company` equality
    /// (`company_only_match_conditions == true`). Safe for Summary reads, NOT for Rust
    /// export fingerprinting unless match conditions string is empty.
    CompanyOnlySafe,
    /// Authorized check cannot be proven unrestricted in Rust (e.g., `User Permission`,
    /// `DocShare`, `if_owner`, custom hooks) -> MUST fail closed to ERPNext Oracle.
    Fallback(FallbackReason),
}

/// Collect `(linked_doctype, value)` pairs for every non-empty link filter present in `filter_map`.
pub fn collect_link_filters(filter_map: &Map<String, Value>) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (fieldname, doctype) in LINK_FILTER_DOCTYPES {
        let Some(val) = filter_map.get(fieldname) else {
            continue;
        };
        match val {
            Value::Null | Value::Bool(false) => {}
            Value::String(s) if !s.trim().is_empty() => {
                for part in s.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        out.push((doctype, trimmed.to_string()));
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    if let Some(s) = item.as_str()
                        && !s.trim().is_empty()
                    {
                        out.push((doctype, s.trim().to_string()));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Fail-closed authorization matching `eligibility.py::authorize_profit_request`.
pub async fn authorize_profit_request(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    company: &str,
    from_date: &str,
    to_date: &str,
    link_filters: &[(&str, String)],
    require_export: bool,
) -> Result<ProfitAuthOutcome, EngineError> {
    if auth.is_guest() || !auth.enabled {
        return Err(EngineError::Permission("Not permitted".to_string()));
    }
    if company.trim().is_empty() {
        return Err(EngineError::Validation(
            "Missing required profit filter: company".to_string(),
        ));
    }
    if from_date.trim().is_empty() {
        return Err(EngineError::Validation(
            "Missing required profit filter: from_date".to_string(),
        ));
    }
    if to_date.trim().is_empty() {
        return Err(EngineError::Validation(
            "Missing required profit filter: to_date".to_string(),
        ));
    }

    if auth.is_administrator() {
        return Ok(ProfitAuthOutcome::Unrestricted);
    }

    // 1. Check `Report` DocType `read` permission (`eligibility.py:165`).
    let report_perm = doctype_role_grants(pool, "Report", &auth.roles).await?;
    if !report_perm.read {
        return Err(EngineError::Permission(
            "Not permitted to read Fast Gross Profit".to_string(),
        ));
    }
    if report_perm.if_owner {
        return Ok(ProfitAuthOutcome::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    // 2. Check `Fast Gross Profit` report role membership (`tabHas Role`, `eligibility.py:167`).
    if !report_role_permitted(pool, auth).await? {
        return Err(EngineError::Permission(
            "Not permitted to run Fast Gross Profit".to_string(),
        ));
    }

    // 3. Check `Sales Invoice` DocPerm (`read`, `report`, and `export` if required).
    let perms = doctype_role_grants(pool, "Sales Invoice", &auth.roles).await?;
    if !perms.report {
        return Err(EngineError::Permission(
            "Not permitted to report Sales Invoice".to_string(),
        ));
    }
    if !perms.read {
        return Err(EngineError::Permission(
            "Not permitted to read Sales Invoice".to_string(),
        ));
    }
    if require_export && !perms.export {
        return Err(EngineError::Permission(
            "Not permitted to export Sales Invoice".to_string(),
        ));
    }

    // 4. Check `read` permission on every active link filter DocType (`eligibility.py:173`).
    let mut checked_doctypes = BTreeSet::new();
    checked_doctypes.insert("Sales Invoice");
    for (linked_doctype, linked_name) in link_filters {
        if checked_doctypes.insert(*linked_doctype) {
            let link_perm = doctype_role_grants(pool, linked_doctype, &auth.roles).await?;
            if !link_perm.read {
                return Err(EngineError::Permission(format!(
                    "Not permitted to access {linked_doctype} {linked_name}"
                )));
            }
            if link_perm.if_owner {
                return Ok(ProfitAuthOutcome::Fallback(
                    FallbackReason::RestrictedUserPermissions,
                ));
            }
        }
    }

    // 5. Fail closed if `if_owner` applies or any custom hooks / docshares exist.
    if perms.if_owner || auth.is_restricted || !auth.docshares.is_empty() {
        return Ok(ProfitAuthOutcome::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    // Also double-check live `tabDocShare` for Sales Invoice (never trust stale snapshot).
    let has_docshare: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` WHERE `share_doctype` = 'Sales Invoice' AND (`user` = ? OR `everyone` = 1) LIMIT 1",
        schema_catalog::TAB_DOCSHARE
    ))
    .bind(&auth.user)
    .fetch_optional(pool)
    .await?;
    if has_docshare.is_some() {
        return Ok(ProfitAuthOutcome::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    // 6. Inspect `auth.user_permissions`.
    if auth.user_permissions.is_empty() {
        return Ok(ProfitAuthOutcome::Unrestricted);
    }

    // Check if the ONLY user permission is an exact single-company rule matching `company`.
    if !require_export && is_strictly_single_company_permission(auth, company) {
        return Ok(ProfitAuthOutcome::CompanyOnlySafe);
    }

    Ok(ProfitAuthOutcome::Fallback(
        FallbackReason::RestrictedUserPermissions,
    ))
}

/// True ONLY when `auth.user_permissions` contains nothing except a single non-descendant
/// `Company` permission equal to `company` applying to `Sales Invoice` (or all doctypes).
pub fn is_strictly_single_company_permission(auth: &AuthContext, company: &str) -> bool {
    if auth.user_permissions.len() != 1 {
        return false;
    }
    let Some(rules) = auth.user_permissions.get("Company") else {
        return false;
    };
    if rules.len() != 1 {
        return false;
    }
    let rule = &rules[0];
    let applies = rule.apply_to_all_doctypes
        || rule.applicable_for.as_deref() == Some("Sales Invoice");
    applies && !rule.hide_descendants && rule.for_value == company
}

async fn report_role_permitted(
    pool: &Pool<MySql>,
    auth: &AuthContext,
) -> Result<bool, EngineError> {
    let rows = sqlx::query(&format!(
        "SELECT `role` FROM `{}` WHERE `parent` = ? AND `parenttype` = 'Report'",
        schema_catalog::TAB_HAS_ROLE
    ))
    .bind(PROFIT_REPORT_NAME)
    .fetch_all(pool)
    .await?;

    let allowed: BTreeSet<String> = rows
        .into_iter()
        .filter_map(|r| r.try_get::<Option<String>, _>("role").ok().flatten())
        .filter(|s| !s.is_empty())
        .collect();

    if allowed.is_empty() {
        return Ok(true);
    }
    Ok(allowed.iter().any(|r| auth.roles.contains(r)))
}

#[derive(Debug, Default)]
struct DocTypeGrants {
    read: bool,
    report: bool,
    export: bool,
    if_owner: bool,
}

async fn doctype_role_grants(
    pool: &Pool<MySql>,
    doctype: &str,
    roles: &BTreeSet<String>,
) -> Result<DocTypeGrants, EngineError> {
    if roles.is_empty() {
        return Ok(DocTypeGrants::default());
    }

    // Frappe uses `tabCustom DocPerm` for a DocType if ANY row exists there, else `tabDocPerm`.
    let has_custom: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` WHERE `parent` = ? LIMIT 1",
        schema_catalog::TAB_CUSTOM_DOCPERM
    ))
    .bind(doctype)
    .fetch_optional(pool)
    .await?;

    let table = if has_custom.is_some() {
        schema_catalog::TAB_CUSTOM_DOCPERM
    } else {
        schema_catalog::TAB_DOCPERM
    };

    let rows = sqlx::query(&format!(
        "SELECT `role`, `read`, `report`, `export`, `if_owner` \
         FROM `{table}` \
         WHERE `parent` = ? AND `permlevel` = 0"
    ))
    .bind(doctype)
    .fetch_all(pool)
    .await?;

    let mut grants = DocTypeGrants::default();
    let mut unconditional_read = false;
    let mut owner_only_read = false;

    for row in rows {
        let role: String = row.try_get("role").unwrap_or_default();
        if !roles.contains(&role) {
            continue;
        }
        let read: i8 = row.try_get("read").unwrap_or(0);
        let report: i8 = row.try_get("report").unwrap_or(0);
        let export: i8 = row.try_get("export").unwrap_or(0);
        let if_owner: i8 = row.try_get("if_owner").unwrap_or(0);

        if read != 0 {
            grants.read = true;
            if if_owner != 0 {
                owner_only_read = true;
            } else {
                unconditional_read = true;
            }
        }
        if report != 0 {
            grants.report = true;
        }
        if export != 0 {
            grants.export = true;
        }
    }

    // If user ONLY has `if_owner` read access, mark `if_owner = true` so we fail closed.
    grants.if_owner = owner_only_read && !unconditional_read;
    Ok(grants)
}

/// Load the exact role set returned by Frappe's `frappe.get_roles(user)` so
/// `permission_fingerprint` matches Python `export_service.py` byte-for-byte.
pub async fn load_frappe_roles(
    pool: &Pool<MySql>,
    auth: &AuthContext,
) -> Result<BTreeSet<String>, EngineError> {
    let mut roles: BTreeSet<String> = auth.roles.clone();
    roles.insert("All".to_string());
    roles.insert("Guest".to_string());
    if auth.is_administrator() {
        roles.insert("Administrator".to_string());
        let rows = sqlx::query("SELECT `name` FROM `tabRole` WHERE `disabled` = 0")
            .fetch_all(pool)
            .await?;
        for row in rows {
            if let Ok(name) = row.try_get::<String, _>("name")
                && !name.is_empty()
            {
                roles.insert(name);
            }
        }
    }
    Ok(roles)
}

/// Compute exact SHA-256 `permission_fingerprint` matching
/// `export_service.py::compute_permission_fingerprint` for an unrestricted user
/// (`normalized_match_conditions == ""`, `companies == []`, `warehouses == []`,
/// `active_si_docshares == []`).
pub fn compute_unrestricted_permission_fingerprint_from_roles(
    roles: &BTreeSet<String>,
    can_export: bool,
) -> String {
    let roles_vec: Vec<&str> = roles.iter().map(String::as_str).collect();

    // Keys sorted alphabetically, compact JSON matching `json.dumps(..., sort_keys=True, separators=(",", ":"))`.
    let mut map = Map::new();
    map.insert("active_si_docshares".to_string(), json!([]));
    map.insert("can_export".to_string(), Value::Bool(can_export));
    map.insert("companies".to_string(), json!([]));
    map.insert(
        "normalized_match_conditions".to_string(),
        Value::String(String::new()),
    );
    map.insert("roles".to_string(), json!(roles_vec));
    map.insert("warehouses".to_string(), json!([]));

    let serialized = serde_json::to_string(&Value::Object(map)).unwrap_or_default();
    let digest = Sha256::digest(serialized.as_bytes());
    hex::encode(digest)
}

/// Convenience helper for callers that already hold `AuthContext` and a DB pool.
pub async fn compute_unrestricted_permission_fingerprint(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    can_export: bool,
) -> Result<String, EngineError> {
    let roles = load_frappe_roles(pool, auth).await?;
    Ok(compute_unrestricted_permission_fingerprint_from_roles(
        &roles, can_export,
    ))
}
