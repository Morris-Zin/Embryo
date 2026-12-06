use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One `tabUser Permission` row relevant to session authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPermissionRule {
    pub allow: String,
    pub for_value: String,
    pub is_default: bool,
    pub apply_to_all_doctypes: bool,
    pub applicable_for: Option<String>,
    pub hide_descendants: bool,
}

/// One `tabDocShare` row relevant to session authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocShareGrant {
    pub share_doctype: String,
    pub share_name: String,
    pub everyone: bool,
    pub read: bool,
    pub write: bool,
    pub submit: bool,
    pub share: bool,
}

/// Authenticated Frappe session context verified by `khitmee-edge` from
/// Redis / `tabSessions` + `tabUser` + `tabHas Role` + `tabUser Permission`.
///
/// Any ambiguity, missing permission metadata, or custom permission hook MUST
/// mark `is_restricted = true` or return `FallbackReason::RestrictedUserPermissions`
/// so authorization always fails closed to the ERPNext Oracle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthContext {
    pub user: String,
    pub site: String,
    pub sid: String,
    pub csrf_token: Option<String>,
    pub enabled: bool,
    pub roles: BTreeSet<String>,
    /// Keyed by `allow` doctype (e.g. `"Item"`, `"Item Group"`, `"Brand"`, `"Warehouse"`, `"Company"`, `"Customer"`).
    pub user_permissions: BTreeMap<String, Vec<UserPermissionRule>>,
    /// Active `tabDocShare` grants for this user (or `everyone = 1`).
    pub docshares: Vec<DocShareGrant>,
    /// True if any custom `permission_query_conditions` / `has_permission` hooks or
    /// `if_owner` role rules are active, or if permission metadata could not be proven unrestricted.
    pub is_restricted: bool,
    /// Compact permission fingerprint compatible with `khitmee_ops.api.catalog._permission_version`.
    pub item_permission_version: String,
}

impl AuthContext {
    pub fn is_guest(&self) -> bool {
        self.user.is_empty() || self.user == "Guest"
    }

    pub fn is_administrator(&self) -> bool {
        self.user == "Administrator"
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.is_administrator() || self.roles.contains(role)
    }

    /// Mirrors `khitmee_ops.api.vouchers._item_permission_restrictions_active` and
    /// `khitmee_ops.api.search._item_permission_restrictions_active` (fail-closed).
    pub fn has_item_permission_restrictions(&self) -> bool {
        if self.is_administrator() {
            return false;
        }
        if self.is_restricted {
            return true;
        }
        for dt in ["Item", "Item Group", "Brand"] {
            if self
                .user_permissions
                .get(dt)
                .is_some_and(|rules| !rules.is_empty())
            {
                return true;
            }
        }
        self.user_permissions.values().flatten().any(|rule| {
            rule.applicable_for
                .as_deref()
                .is_some_and(|dt| dt == "Item")
        })
    }

    /// True if the user has any `User Permission` targeting `doctype` (directly or via `applicable_for`).
    pub fn has_user_permissions_for(&self, doctype: &str) -> bool {
        if self.is_administrator() {
            return false;
        }
        if self
            .user_permissions
            .get(doctype)
            .is_some_and(|rules| !rules.is_empty())
        {
            return true;
        }
        self.user_permissions.values().flatten().any(|rule| {
            rule.applicable_for
                .as_deref()
                .is_some_and(|dt| dt == doctype)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_auth(user: &str) -> AuthContext {
        AuthContext {
            user: user.to_string(),
            site: "bench-loadtest.localhost".to_string(),
            sid: "test-sid".to_string(),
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
    fn administrator_never_restricted() {
        let mut auth = sample_auth("Administrator");
        auth.is_restricted = true;
        assert!(!auth.has_item_permission_restrictions());
        assert!(!auth.has_user_permissions_for("Warehouse"));
    }

    #[test]
    fn item_group_or_applicable_for_triggers_restriction() {
        let mut auth = sample_auth("cashier@example.com");
        assert!(!auth.has_item_permission_restrictions());

        auth.user_permissions.insert(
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
        assert!(auth.has_item_permission_restrictions());

        auth.user_permissions.clear();
        auth.user_permissions.insert(
            "Warehouse".to_string(),
            vec![UserPermissionRule {
                allow: "Warehouse".to_string(),
                for_value: "Shop 1 - KMD".to_string(),
                is_default: false,
                apply_to_all_doctypes: false,
                applicable_for: Some("Item".to_string()),
                hide_descendants: false,
            }],
        );
        assert!(auth.has_item_permission_restrictions());
        assert!(auth.has_user_permissions_for("Warehouse"));
    }
}
