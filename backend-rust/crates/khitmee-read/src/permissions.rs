//! Strict fail-closed Frappe permission & counter input validation helpers.
//!
//! Guarantees zero security regressions:
//! - Rejects Guest / disabled users with `EngineError::Permission` (HTTP 403).
//! - Verifies role `read` grant via `tabCustom DocPerm` / `tabDocPerm` (fail-closed
//!   if `if_owner = 1` or ambiguous).
//! - For `Item` search with `User Permission` restrictions:
//!   - Direct `Item` / `Brand` allowlists (`apply_to_all_doctypes = true` or
//!     `applicable_for = Some("Item")`, no `Item Group` tree rules, no `DocShare`,
//!     no custom hooks) can be evaluated deterministically in memory.
//!   - Any `Item Group` tree rule, `DocShare`, custom `permission_query_conditions`,
//!     or `auth.is_restricted` fails closed to `FallbackReason::RestrictedUserPermissions`.

use std::collections::{HashMap, HashSet};

use khitmee_proto::{AuthContext, EngineError, FallbackReason, UserPermissionRule};
use sqlx::{FromRow, MySqlPool, QueryBuilder, Row};

use crate::arena::CatalogArena;
use crate::sql_escape::push_sql_str_list;

/// Result of checking DocType read permission for a non-Administrator user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocTypeReadCheck {
    Allowed,
    /// Must fail-closed to ERPNext Oracle (`if_owner = 1`, `DocShare`, or custom hook).
    Fallback(FallbackReason),
    /// Definite HTTP 403 PermissionError.
    Denied,
}

#[derive(Debug, FromRow)]
struct PermCheckRow {
    #[sqlx(rename = "read")]
    can_read: i8,
    if_owner: i8,
}

#[derive(Debug, FromRow)]
struct PriceListCheckRow {
    selling: i8,
    enabled: i8,
}

/// Batched DocType read permission check for multiple DocTypes in ONE single MariaDB query
/// (0 SQL queries for `Administrator`!).
///
/// Preserves exact Frappe `tabCustom DocPerm` overrides `tabDocPerm` per DocType.
pub async fn check_doctypes_read(
    pool: &MySqlPool,
    auth: &AuthContext,
    doctypes: &[&str],
) -> Result<HashMap<String, DocTypeReadCheck>, EngineError> {
    let mut out = HashMap::with_capacity(doctypes.len());
    if doctypes.is_empty() {
        return Ok(out);
    }
    if auth.is_administrator() {
        for &dt in doctypes {
            out.insert(dt.to_string(), DocTypeReadCheck::Allowed);
        }
        return Ok(out);
    }
    if auth.is_restricted {
        for &dt in doctypes {
            out.insert(
                dt.to_string(),
                DocTypeReadCheck::Fallback(FallbackReason::RestrictedUserPermissions),
            );
        }
        return Ok(out);
    }
    if auth.roles.is_empty() {
        for &dt in doctypes {
            let check = if auth
                .docshares
                .iter()
                .any(|s| s.share_doctype == dt && s.read)
            {
                DocTypeReadCheck::Fallback(FallbackReason::RestrictedUserPermissions)
            } else {
                DocTypeReadCheck::Denied
            };
            out.insert(dt.to_string(), check);
        }
        return Ok(out);
    }

    let mut need_query: Vec<&str> = Vec::with_capacity(doctypes.len());
    for &dt in doctypes {
        if auth
            .docshares
            .iter()
            .any(|s| s.share_doctype == dt && s.read)
        {
            out.insert(
                dt.to_string(),
                DocTypeReadCheck::Fallback(FallbackReason::RestrictedUserPermissions),
            );
        } else {
            need_query.push(dt);
        }
    }
    if need_query.is_empty() {
        return Ok(out);
    }

    // Single text-protocol (`COM_QUERY`) UNION ALL — 0 `COM_STMT_PREPARE`/`CLOSE` RTTs:
    // - 'has_custom': which doctypes have ANY row in `tabCustom DocPerm`
    // - 'custom': matching role perms from `tabCustom DocPerm`
    // - 'std': matching role perms from `tabDocPerm`
    let mut sql = String::with_capacity(512);
    sql.push_str(
        "SELECT 'has_custom' AS src, parent, CAST(0 AS SIGNED) AS `read`, CAST(0 AS SIGNED) AS if_owner \
         FROM `tabCustom DocPerm` WHERE parent IN (",
    );
    push_sql_str_list(&mut sql, need_query.iter().copied());
    sql.push_str(
        ") GROUP BY parent \
         UNION ALL \
         SELECT 'custom' AS src, parent, CAST(`read` AS SIGNED) AS `read`, CAST(if_owner AS SIGNED) AS if_owner \
         FROM `tabCustom DocPerm` WHERE parent IN (",
    );
    push_sql_str_list(&mut sql, need_query.iter().copied());
    sql.push_str(") AND permlevel = 0 AND role IN (");
    push_sql_str_list(&mut sql, auth.roles.iter().map(String::as_str));
    sql.push_str(
        ") UNION ALL \
         SELECT 'std' AS src, parent, CAST(`read` AS SIGNED) AS `read`, CAST(if_owner AS SIGNED) AS if_owner \
         FROM `tabDocPerm` WHERE parent IN (",
    );
    push_sql_str_list(&mut sql, need_query.iter().copied());
    sql.push_str(") AND permlevel = 0 AND role IN (");
    push_sql_str_list(&mut sql, auth.roles.iter().map(String::as_str));
    sql.push(')');

    let raw_rows = sqlx::raw_sql(&sql).fetch_all(pool).await?;
    let mut has_custom: HashSet<String> = HashSet::new();
    let mut custom_flags: HashMap<String, (bool, bool)> = HashMap::new();
    let mut std_flags: HashMap<String, (bool, bool)> = HashMap::new();

    for row in raw_rows {
        let src: String = row.try_get("src")?;
        let parent: String = row.try_get("parent")?;
        let can_read: i64 = row.try_get("read")?;
        let if_owner: i64 = row.try_get("if_owner")?;
        match src.as_str() {
            "has_custom" => {
                has_custom.insert(parent);
            }
            "custom" => {
                if can_read != 0 {
                    let entry = custom_flags.entry(parent).or_insert((false, false));
                    if if_owner != 0 {
                        entry.1 = true;
                    } else {
                        entry.0 = true;
                    }
                }
            }
            "std" => {
                if can_read != 0 {
                    let entry = std_flags.entry(parent).or_insert((false, false));
                    if if_owner != 0 {
                        entry.1 = true;
                    } else {
                        entry.0 = true;
                    }
                }
            }
            _ => {}
        }
    }

    for &dt in &need_query {
        let (unconditional, if_owner) = if has_custom.contains(dt) {
            custom_flags.get(dt).copied().unwrap_or((false, false))
        } else {
            std_flags.get(dt).copied().unwrap_or((false, false))
        };
        let check = if unconditional {
            DocTypeReadCheck::Allowed
        } else if if_owner {
            DocTypeReadCheck::Fallback(FallbackReason::RestrictedUserPermissions)
        } else {
            DocTypeReadCheck::Denied
        };
        out.insert(dt.to_string(), check);
    }

    Ok(out)
}

/// Mirror `khitmee_ops.api.search._require_counter_user` auth check (logged-in active user).
pub fn require_logged_in(auth: &AuthContext) -> Result<(), EngineError> {
    if auth.is_guest() || !auth.enabled {
        return Err(EngineError::Permission(
            "Please log in to use the counter.".to_string(),
        ));
    }
    Ok(())
}

/// Check whether `auth` has `read` permission on `doctype` at `permlevel = 0`.
///
/// Mirrors Frappe's `get_role_permissions`: if `tabCustom DocPerm` has ANY rows for `doctype`,
/// Frappe ignores `tabDocPerm` and evaluates `tabCustom DocPerm` exclusively.
pub async fn check_doctype_read(
    pool: &MySqlPool,
    auth: &AuthContext,
    doctype: &str,
) -> Result<DocTypeReadCheck, EngineError> {
    if auth.is_administrator() {
        return Ok(DocTypeReadCheck::Allowed);
    }
    if auth.is_restricted {
        return Ok(DocTypeReadCheck::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }
    if auth
        .docshares
        .iter()
        .any(|s| s.share_doctype == doctype && s.read)
    {
        // DocShare grants interact with per-record visibility; delegate to Oracle.
        return Ok(DocTypeReadCheck::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }
    if auth.roles.is_empty() {
        return Ok(DocTypeReadCheck::Denied);
    }

    let has_custom: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM `tabCustom DocPerm` WHERE parent = ? LIMIT 1",
    )
    .bind(doctype)
    .fetch_optional(pool)
    .await?;

    let table = if has_custom.is_some() {
        "`tabCustom DocPerm`"
    } else {
        "`tabDocPerm`"
    };

    let mut qb = QueryBuilder::new(format!(
        "SELECT `read`, if_owner FROM {table} WHERE parent = "
    ));
    qb.push_bind(doctype);
    qb.push(" AND permlevel = 0 AND role IN (");
    {
        let mut separated = qb.separated(", ");
        for role in &auth.roles {
            separated.push_bind(role.as_str());
        }
    }
    qb.push(")");

    let rows: Vec<PermCheckRow> = qb.build_query_as().fetch_all(pool).await?;
    let mut allowed_unconditional = false;
    let mut allowed_if_owner = false;

    for row in rows {
        if row.can_read != 0 {
            if row.if_owner != 0 {
                allowed_if_owner = true;
            } else {
                allowed_unconditional = true;
            }
        }
    }

    if allowed_unconditional {
        Ok(DocTypeReadCheck::Allowed)
    } else if allowed_if_owner {
        Ok(DocTypeReadCheck::Fallback(
            FallbackReason::RestrictedUserPermissions,
        ))
    } else {
        Ok(DocTypeReadCheck::Denied)
    }
}

/// Validate `warehouse` exists and is permitted for `auth`.
/// Returns `Ok(Some(FallbackReason))` if user has `Warehouse` User Permissions (fail-closed).
pub async fn validate_warehouse(
    pool: &MySqlPool,
    auth: &AuthContext,
    warehouse: &str,
) -> Result<Option<FallbackReason>, EngineError> {
    let wh = warehouse.trim();
    if wh.is_empty() {
        return Err(EngineError::Validation("Warehouse is required".to_string()));
    }
    let exists: Option<String> =
        sqlx::query_scalar("SELECT name FROM `tabWarehouse` WHERE name = ? LIMIT 1")
            .bind(wh)
            .fetch_optional(pool)
            .await?;
    if exists.is_none() {
        return Err(EngineError::Validation(format!(
            "Warehouse {wh} does not exist"
        )));
    }
    match check_doctype_read(pool, auth, "Warehouse").await? {
        DocTypeReadCheck::Allowed => {}
        DocTypeReadCheck::Fallback(reason) => return Ok(Some(reason)),
        DocTypeReadCheck::Denied => {
            return Err(EngineError::Permission(format!(
                "No read permission for Warehouse {wh}"
            )));
        }
    }
    if auth.has_user_permissions_for("Warehouse") || auth.has_user_permissions_for("Company") {
        return Ok(Some(FallbackReason::RestrictedUserPermissions));
    }
    Ok(None)
}

/// Validate `price_list` is an enabled selling Price List and permitted for `auth`.
pub async fn validate_price_list(
    pool: &MySqlPool,
    auth: &AuthContext,
    price_list: Option<&str>,
) -> Result<Option<FallbackReason>, EngineError> {
    let pl = price_list.map(str::trim).unwrap_or("");
    if pl.is_empty() {
        return Err(EngineError::Validation(
            "Price List is required".to_string(),
        ));
    }
    let row: Option<PriceListCheckRow> =
        sqlx::query_as("SELECT selling, enabled FROM `tabPrice List` WHERE name = ? LIMIT 1")
            .bind(pl)
            .fetch_optional(pool)
            .await?;
    match row {
        Some(r) if r.selling != 0 && r.enabled != 0 => {}
        _ => {
            return Err(EngineError::Validation(format!(
                "Price List {pl} is not an enabled selling price list"
            )));
        }
    }
    match check_doctype_read(pool, auth, "Price List").await? {
        DocTypeReadCheck::Allowed => {}
        DocTypeReadCheck::Fallback(reason) => return Ok(Some(reason)),
        DocTypeReadCheck::Denied => {
            return Err(EngineError::Permission(format!(
                "No read permission for Price List {pl}"
            )));
        }
    }
    if auth.has_user_permissions_for("Price List") {
        return Ok(Some(FallbackReason::RestrictedUserPermissions));
    }
    Ok(None)
}

/// Compiled in-memory filter for simple direct `Item` `User Permission` allowlists.
///
/// Any complex rule (`Item Group` nested tree, `Brand` with `apply_strict_user_permissions`
/// blank-value semantics, `DocShare`, mixed `applicable_for`/`apply_to_all_doctypes`
/// specificity, or `is_restricted`) fails closed to `FallbackReason::RestrictedUserPermissions`.
#[derive(Debug, Clone)]
pub enum ItemPermissionFilter {
    Unrestricted,
    AllowList {
        allowed_items: HashSet<String>,
    },
}

impl ItemPermissionFilter {
    pub fn from_auth(auth: &AuthContext) -> Result<Self, FallbackReason> {
        if auth.is_administrator() {
            return Ok(Self::Unrestricted);
        }
        if auth.is_restricted {
            return Err(FallbackReason::RestrictedUserPermissions);
        }
        if auth
            .docshares
            .iter()
            .any(|s| s.share_doctype == "Item" && s.read)
        {
            return Err(FallbackReason::RestrictedUserPermissions);
        }
        if auth.user_permissions.is_empty() {
            return Ok(Self::Unrestricted);
        }

        for (allow_dt, rules) in &auth.user_permissions {
            if allow_dt != "Item"
                && rules.iter().any(|r| {
                    r.apply_to_all_doctypes || r.applicable_for.as_deref() == Some("Item")
                })
            {
                return Err(FallbackReason::RestrictedUserPermissions);
            }
        }

        let Some(allowed_items) = extract_direct_item_allow_set(auth.user_permissions.get("Item"))?
        else {
            return Ok(Self::Unrestricted);
        };

        Ok(Self::AllowList { allowed_items })
    }

    pub fn permits(&self, arena: &CatalogArena, idx: u32) -> bool {
        match self {
            Self::Unrestricted => true,
            Self::AllowList { allowed_items } => allowed_items.contains(arena.item_code(idx)),
        }
    }
}

/// Extract direct `Item` allowlist while respecting Frappe specificity:
/// - `applicable_for == Some("Item")` rules are doctype-specific and override global
///   `apply_to_all_doctypes == true` rules (never widen by unioning both!).
/// - If BOTH specific and global rules coexist, fail closed to ERPNext Oracle.
fn extract_direct_item_allow_set(
    rules: Option<&Vec<UserPermissionRule>>,
) -> Result<Option<HashSet<String>>, FallbackReason> {
    let Some(rules) = rules else {
        return Ok(None);
    };
    if rules.is_empty() {
        return Ok(None);
    }

    let mut specific = HashSet::new();
    let mut global = HashSet::new();
    for rule in rules {
        match rule.applicable_for.as_deref() {
            Some("Item") => {
                specific.insert(rule.for_value.clone());
            }
            None if rule.apply_to_all_doctypes => {
                global.insert(rule.for_value.clone());
            }
            Some(_) | None => {}
        }
    }

    if !specific.is_empty() && !global.is_empty() {
        return Err(FallbackReason::RestrictedUserPermissions);
    }
    if !specific.is_empty() {
        Ok(Some(specific))
    } else if !global.is_empty() {
        Ok(Some(global))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::CatalogSourceRow;
    use std::collections::{BTreeMap, BTreeSet};

    fn base_auth(user: &str) -> AuthContext {
        AuthContext {
            user: user.to_string(),
            site: "bench-loadtest.localhost".to_string(),
            sid: "sid".to_string(),
            csrf_token: Some("csrf".to_string()),
            enabled: true,
            roles: BTreeSet::from(["Sales User".to_string()]),
            user_permissions: BTreeMap::new(),
            docshares: Vec::new(),
            is_restricted: false,
            item_permission_version: "plain:0:".to_string(),
        }
    }

    #[test]
    fn direct_item_user_permission_filters_deterministically() {
        let mut auth = base_auth("cashier@example.com");
        auth.user_permissions.insert(
            "Item".to_string(),
            vec![UserPermissionRule {
                allow: "Item".to_string(),
                for_value: "KM-00001".to_string(),
                is_default: false,
                apply_to_all_doctypes: true,
                applicable_for: None,
                hide_descendants: false,
            }],
        );
        let filter = ItemPermissionFilter::from_auth(&auth).expect("direct Item allowlist");
        let arena = CatalogArena::build(
            vec![
                CatalogSourceRow {
                    name: "KM-00001".into(),
                    item_code: "KM-00001".into(),
                    item_name: "Allowed".into(),
                    stock_uom: "Nos".into(),
                    item_group: "G".into(),
                    brand: "B".into(),
                    barcode: "".into(),
                    barcode_text: "".into(),
                    barcodes: vec![],
                    uom_conversions: vec![],
                },
                CatalogSourceRow {
                    name: "KM-00002".into(),
                    item_code: "KM-00002".into(),
                    item_name: "Denied".into(),
                    stock_uom: "Nos".into(),
                    item_group: "G".into(),
                    brand: "B".into(),
                    barcode: "".into(),
                    barcode_text: "".into(),
                    barcodes: vec![],
                    uom_conversions: vec![],
                },
            ],
            None,
        );
        assert!(filter.permits(&arena, 0));
        assert!(!filter.permits(&arena, 1));
    }

    #[test]
    fn item_group_or_is_restricted_fails_closed() {
        let mut auth = base_auth("cashier@example.com");
        auth.user_permissions.insert(
            "Item Group".to_string(),
            vec![UserPermissionRule {
                allow: "Item Group".to_string(),
                for_value: "Tools".to_string(),
                is_default: false,
                apply_to_all_doctypes: true,
                applicable_for: None,
                hide_descendants: false,
            }],
        );
        assert_eq!(
            ItemPermissionFilter::from_auth(&auth).unwrap_err(),
            FallbackReason::RestrictedUserPermissions
        );

        let mut auth2 = base_auth("cashier@example.com");
        auth2.is_restricted = true;
        assert_eq!(
            ItemPermissionFilter::from_auth(&auth2).unwrap_err(),
            FallbackReason::RestrictedUserPermissions
        );

        // Brand User Permission fails closed (blank-brand depends on apply_strict_user_permissions)
        let mut auth_brand = base_auth("cashier@example.com");
        auth_brand.user_permissions.insert(
            "Brand".to_string(),
            vec![UserPermissionRule {
                allow: "Brand".to_string(),
                for_value: "Angkor Best".to_string(),
                is_default: false,
                apply_to_all_doctypes: true,
                applicable_for: None,
                hide_descendants: false,
            }],
        );
        assert_eq!(
            ItemPermissionFilter::from_auth(&auth_brand).unwrap_err(),
            FallbackReason::RestrictedUserPermissions
        );

        // Mixed applicable_for="Item" + global apply_to_all_doctypes fails closed instead of widening
        let mut auth_mixed = base_auth("cashier@example.com");
        auth_mixed.user_permissions.insert(
            "Item".to_string(),
            vec![
                UserPermissionRule {
                    allow: "Item".to_string(),
                    for_value: "KM-00001".to_string(),
                    is_default: false,
                    apply_to_all_doctypes: false,
                    applicable_for: Some("Item".to_string()),
                    hide_descendants: false,
                },
                UserPermissionRule {
                    allow: "Item".to_string(),
                    for_value: "KM-00002".to_string(),
                    is_default: false,
                    apply_to_all_doctypes: true,
                    applicable_for: None,
                    hide_descendants: false,
                },
            ],
        );
        assert_eq!(
            ItemPermissionFilter::from_auth(&auth_mixed).unwrap_err(),
            FallbackReason::RestrictedUserPermissions
        );

        let mut auth_uom = base_auth("cashier@example.com");
        auth_uom.user_permissions.insert(
            "UOM".to_string(),
            vec![UserPermissionRule {
                allow: "UOM".to_string(),
                for_value: "Nos".to_string(),
                is_default: false,
                apply_to_all_doctypes: true,
                applicable_for: None,
                hide_descendants: false,
            }],
        );
        assert_eq!(
            ItemPermissionFilter::from_auth(&auth_uom).unwrap_err(),
            FallbackReason::RestrictedUserPermissions
        );
    }
}
