//! Profit report & export authorization, fail-closed permission checks, and
//! `export_service.py`-compatible permission fingerprinting.

use std::collections::{BTreeSet, HashMap, HashSet};

use khitmee_proto::{AuthContext, EngineError, FallbackReason, schema_catalog};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{MySql, Pool, Row};

use crate::sql_batch::{row_i64, row_rs_tag, sql_in_str_list, sql_quote};

pub const PROFIT_REPORT_NAME: &str = "Fast Gross Profit";
pub const STOCK_GROSS_PROFIT_REPORT_NAME: &str = "Gross Profit";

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

fn is_multi_select_link_filter(fieldname: &str) -> bool {
    matches!(fieldname, "cost_center" | "project")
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
                let trimmed = s.trim();
                if is_multi_select_link_filter(fieldname) {
                    if trimmed.starts_with('[')
                        && let Ok(parsed) = serde_json::from_str::<Vec<Value>>(trimmed)
                    {
                        for item in parsed {
                            if let Some(entry) = item.as_str()
                                && !entry.trim().is_empty()
                            {
                                out.push((doctype, entry.trim().to_string()));
                            }
                        }
                        continue;
                    }
                    for part in trimmed.split(',') {
                        let part_trimmed = part.trim();
                        if !part_trimmed.is_empty() {
                            out.push((doctype, part_trimmed.to_string()));
                        }
                    }
                } else {
                    out.push((doctype, trimmed.to_string()));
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

fn missing_export_grant(roles: &BTreeSet<String>) -> Result<ProfitAuthOutcome, EngineError> {
    if roles.contains("System Manager") {
        return Ok(ProfitAuthOutcome::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }
    Err(EngineError::Permission(
        "Not permitted to export Sales Invoice".to_string(),
    ))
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
    authorize_profit_request_for_report(
        pool,
        auth,
        PROFIT_REPORT_NAME,
        company,
        from_date,
        to_date,
        link_filters,
        require_export,
    )
    .await
}

pub async fn authorize_profit_request_for_report(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    report_name: &str,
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

    // Collect every unique DocType whose DocPerm must be checked (`Report`, `Sales Invoice`,
    // plus every active link filter DocType) and execute ALL permission + DocShare queries in
    // ONE single multi-statement `raw_sql` roundtrip!
    let mut all_doctypes: Vec<&str> = vec!["Report", "Sales Invoice"];
    let mut seen_dt: HashSet<&str> = HashSet::from(["Report", "Sales Invoice"]);
    for (linked_doctype, _) in link_filters {
        if seen_dt.insert(*linked_doctype) {
            all_doctypes.push(*linked_doctype);
        }
    }

    let dt_in = sql_in_str_list(&all_doctypes);
    let report_q = sql_quote(report_name);
    let user_q = sql_quote(&auth.user);
    let batch_sql = format!(
        "SELECT 1 AS `_rs`, `role` FROM `{}` WHERE `parent` = {report_q} AND `parenttype` = 'Report'; \
         SELECT 2 AS `_rs`, `parent` FROM `{}` WHERE `parent` IN ({dt_in}) GROUP BY `parent`; \
         SELECT 3 AS `_rs`, `parent`, `role`, `read`, `report`, `export`, `if_owner` \
           FROM `{}` WHERE `parent` IN ({dt_in}) AND `permlevel` = 0; \
         SELECT 4 AS `_rs`, `parent`, `role`, `read`, `report`, `export`, `if_owner` \
           FROM `{}` WHERE `parent` IN ({dt_in}) AND `permlevel` = 0; \
         SELECT 5 AS `_rs`, 1 AS `found` FROM `{}` \
           WHERE `share_doctype` = 'Sales Invoice' AND (`user` = {user_q} OR `everyone` = 1) LIMIT 1; \
         SELECT 6 AS `_rs`, cr.`name` AS `custom_role`, hr.`role` AS `role` \
           FROM `tabCustom Role` AS cr \
           LEFT JOIN `{}` AS hr ON hr.`parent` = cr.`name` AND hr.`parenttype` = 'Custom Role' \
           WHERE cr.`report` = {report_q}; \
         SELECT 7 AS `_rs`, 1 AS `found` FROM `tabServer Script` \
           WHERE `disabled` = 0 AND `script_type` = 'Permission Query' \
             AND `reference_doctype` = 'Sales Invoice' LIMIT 1",
        schema_catalog::TAB_HAS_ROLE,
        schema_catalog::TAB_CUSTOM_DOCPERM,
        schema_catalog::TAB_CUSTOM_DOCPERM,
        schema_catalog::TAB_DOCPERM,
        schema_catalog::TAB_DOCSHARE,
        schema_catalog::TAB_HAS_ROLE,
    );

    let rows = crate::sql_batch::raw_fetch_all_pool(pool, &batch_sql).await?;

    let mut allowed_report_roles: BTreeSet<String> = BTreeSet::new();
    let mut custom_role_names: BTreeSet<String> = BTreeSet::new();
    let mut custom_report_roles: BTreeSet<String> = BTreeSet::new();
    let mut custom_parents: HashSet<String> = HashSet::new();
    let mut custom_rows: HashMap<String, Vec<(String, bool, bool, bool, bool)>> = HashMap::new();
    let mut std_rows: HashMap<String, Vec<(String, bool, bool, bool, bool)>> = HashMap::new();
    let mut has_docshare = false;
    let mut has_perm_query_script = false;

    for row in rows {
        match row_rs_tag(&row) {
            1 => {
                if let Ok(Some(role)) = row.try_get::<Option<String>, _>("role")
                    && !role.is_empty()
                {
                    allowed_report_roles.insert(role);
                }
            }
            2 => {
                if let Ok(parent) = row.try_get::<String, _>("parent") {
                    custom_parents.insert(parent);
                }
            }
            3 | 4 => {
                let rs = row_rs_tag(&row);
                let parent: String = row.try_get("parent").unwrap_or_default();
                let role: String = row.try_get("role").unwrap_or_default();
                let entry = (
                    role,
                    row_i64(&row, "read") != 0,
                    row_i64(&row, "report") != 0,
                    row_i64(&row, "export") != 0,
                    row_i64(&row, "if_owner") != 0,
                );
                if rs == 3 {
                    custom_rows.entry(parent).or_default().push(entry);
                } else {
                    std_rows.entry(parent).or_default().push(entry);
                }
            }
            5 => {
                has_docshare = true;
            }
            6 => {
                if let Ok(Some(cr_name)) = row.try_get::<Option<String>, _>("custom_role")
                    && !cr_name.is_empty()
                {
                    custom_role_names.insert(cr_name);
                }
                if let Ok(Some(role)) = row.try_get::<Option<String>, _>("role")
                    && !role.is_empty()
                {
                    custom_report_roles.insert(role);
                }
            }
            7 => {
                has_perm_query_script = true;
            }
            _ => {}
        }
    }

    if has_perm_query_script || custom_role_names.len() > 1 {
        return Ok(ProfitAuthOutcome::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }
    let effective_report_roles = if !custom_report_roles.is_empty() {
        &custom_report_roles
    } else {
        &allowed_report_roles
    };

    let grants_for = |doctype: &str| -> DocTypeGrants {
        if auth.roles.is_empty() {
            return DocTypeGrants::default();
        }
        let table_rows = if custom_parents.contains(doctype) {
            custom_rows.get(doctype)
        } else {
            std_rows.get(doctype)
        };
        let Some(entries) = table_rows else {
            return DocTypeGrants::default();
        };
        let mut grants = DocTypeGrants::default();
        let mut unconditional_read = false;
        let mut owner_only_read = false;
        let mut unconditional_report = false;
        let mut owner_only_report = false;
        let mut unconditional_export = false;
        let mut owner_only_export = false;
        for (role, read, report, export, if_owner) in entries {
            if !auth.roles.contains(role) {
                continue;
            }
            if *read {
                grants.read = true;
                if *if_owner {
                    owner_only_read = true;
                } else {
                    unconditional_read = true;
                }
            }
            if *report {
                grants.report = true;
                if *if_owner {
                    owner_only_report = true;
                } else {
                    unconditional_report = true;
                }
            }
            if *export {
                grants.export = true;
                if *if_owner {
                    owner_only_export = true;
                } else {
                    unconditional_export = true;
                }
            }
        }
        grants.if_owner = (owner_only_read && !unconditional_read)
            || (owner_only_report && !unconditional_report)
            || (owner_only_export && !unconditional_export);
        grants
    };

    // 1. Check `Report` DocType `read` permission (`eligibility.py:165`).
    let report_perm = grants_for("Report");
    if !report_perm.read {
        return Err(EngineError::Permission(
            format!("Not permitted to read {report_name}"),
        ));
    }
    if report_perm.if_owner {
        return Ok(ProfitAuthOutcome::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    if !effective_report_roles.is_empty()
        && !effective_report_roles.iter().any(|r| auth.roles.contains(r))
    {
        return Err(EngineError::Permission(
            format!("Not permitted to run {report_name}"),
        ));
    }

    // 3. Check `Sales Invoice` DocPerm (`read`, `report`, and `export` if required).
    let perms = grants_for("Sales Invoice");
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
        return missing_export_grant(&auth.roles);
    }

    // 4. Check `read` permission on every active link filter DocType (`eligibility.py:173`).
    let mut checked_doctypes = BTreeSet::new();
    checked_doctypes.insert("Sales Invoice");
    for (linked_doctype, linked_name) in link_filters {
        if checked_doctypes.insert(*linked_doctype) {
            let link_perm = grants_for(linked_doctype);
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
    if perms.if_owner
        || auth.is_restricted
        || has_docshare_on(auth, &checked_doctypes)
        || has_docshare
    {
        return Ok(ProfitAuthOutcome::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    // 6. Inspect `auth.user_permissions`.
    if auth.user_permissions.is_empty() {
        return Ok(ProfitAuthOutcome::Unrestricted);
    }

    if !require_export
        && link_filters_only_match_company(link_filters, company)
        && is_strictly_single_company_permission(auth, company)
    {
        return Ok(ProfitAuthOutcome::CompanyOnlySafe);
    }

    Ok(ProfitAuthOutcome::Fallback(
        FallbackReason::RestrictedUserPermissions,
    ))
}

fn link_filters_only_match_company(link_filters: &[(&str, String)], company: &str) -> bool {
    link_filters
        .iter()
        .all(|(doctype, value)| *doctype == "Company" && value == company)
}

fn has_docshare_on(auth: &AuthContext, doctypes: &BTreeSet<&str>) -> bool {
    auth.docshares
        .iter()
        .any(|share| doctypes.contains(share.share_doctype.as_str()))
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

#[derive(Debug, Default)]
struct DocTypeGrants {
    read: bool,
    report: bool,
    export: bool,
    if_owner: bool,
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

    let serialized = crate::python_json::compact_ascii(&Value::Object(map));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn share(doctype: &str) -> khitmee_proto::DocShareGrant {
        khitmee_proto::DocShareGrant {
            share_doctype: doctype.to_string(),
            share_name: "x".to_string(),
            everyone: false,
            read: true,
            write: false,
            submit: false,
            share: false,
        }
    }

    #[test]
    fn frappe_user_self_share_does_not_force_profit_fallback() {
        let mut auth = AuthContext {
            user: "manager0@example.com".to_string(),
            site: "bench-loadtest.localhost".to_string(),
            sid: "sid".to_string(),
            csrf_token: None,
            enabled: true,
            roles: BTreeSet::from(["Accounts Manager".to_string()]),
            user_permissions: Default::default(),
            docshares: vec![share("User")],
            is_restricted: false,
            item_permission_version: String::new(),
        };
        let checked = BTreeSet::from(["Sales Invoice", "Customer"]);
        assert!(!has_docshare_on(&auth, &checked));
        auth.docshares.push(share("Customer"));
        assert!(has_docshare_on(&auth, &checked));
        auth.docshares = vec![share("Sales Invoice")];
        assert!(has_docshare_on(&auth, &checked));
    }

    #[test]
    fn frappe_decides_system_manager_exports_without_a_docperm_grant() {
        let mut roles = BTreeSet::from(["Accounts Manager".to_string()]);
        assert!(matches!(
            missing_export_grant(&roles),
            Err(EngineError::Permission(_))
        ));
        roles.insert("System Manager".to_string());
        assert_eq!(
            missing_export_grant(&roles).unwrap(),
            ProfitAuthOutcome::Fallback(FallbackReason::RestrictedUserPermissions)
        );
    }

    #[test]
    fn single_company_link_filter_guard_allows_matching_company_only() {
        assert!(link_filters_only_match_company(&[], "Demo"));
        assert!(link_filters_only_match_company(
            &[("Company", "Demo".to_string())],
            "Demo"
        ));
        assert!(!link_filters_only_match_company(
            &[("Company", "Other".to_string())],
            "Demo"
        ));
        assert!(!link_filters_only_match_company(
            &[
                ("Company", "Demo".to_string()),
                ("Warehouse", "Shop 1".to_string()),
            ],
            "Demo"
        ));
    }

    #[test]
    fn collect_link_filters_preserves_commas_in_single_link_names() {
        let map = serde_json::json!({
            "customer": "Acme, Inc.",
            "company": "Demo, Co.",
            "cost_center": "Main - D, Sales - D",
            "project": "[\"PRJ-1\", \"PRJ-2\"]"
        });
        let collected = collect_link_filters(map.as_object().unwrap());
        assert_eq!(
            collected,
            vec![
                ("Company", "Demo, Co.".to_string()),
                ("Customer", "Acme, Inc.".to_string()),
                ("Cost Center", "Main - D".to_string()),
                ("Cost Center", "Sales - D".to_string()),
                ("Project", "PRJ-1".to_string()),
                ("Project", "PRJ-2".to_string()),
            ]
        );
    }
}
