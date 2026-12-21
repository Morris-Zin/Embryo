pub mod arena;
pub mod catalog_sync;
pub mod counter;
pub mod customer_arena;
pub mod folding;
pub mod permissions;
pub mod preview;
pub mod pricing;
pub mod sql_escape;

use std::sync::Arc;

use async_trait::async_trait;
use khitmee_proto::wire::{
    PublicItemRow, PurchaseRecoveryQuery, SaleStatusResponse, SearchCustomersRequest,
    SearchCustomersResponse, SearchItemsRequest, SearchItemsResponse, SyncCatalogRequest,
    SyncCatalogResponse,
};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, ReadEngine,
    RoundingMethod,
};
use serde_json::Value;
use sqlx::MySqlPool;

use crate::arena::{CatalogArena, CatalogStore};
use crate::catalog_sync::handle_sync_catalog;
use crate::counter::{
    CounterReadConfig, handle_get_counter_context, handle_get_sale_status, handle_list_open_sales,
    handle_purchase_recovery, handle_search_customers,
};
use crate::customer_arena::CustomerStore;
use crate::folding::fold_text;
use crate::permissions::{
    DocTypeReadCheck, ItemPermissionFilter, check_doctypes_read, require_logged_in,
};
use crate::pricing::fetch_search_items_combined_batch;
use crate::preview::recalculate_preview;

/// Production `ReadEngine` implementation backed by MariaDB + compact in-memory
/// `CatalogStore` (items) & `CustomerStore` (customers).
#[derive(Clone)]
pub struct DirectReadEngine {
    pub pool: MySqlPool,
    pub catalog: Arc<CatalogStore>,
    pub customers: Arc<CustomerStore>,
    pub config: Arc<CounterReadConfig>,
}

impl DirectReadEngine {
    /// Construct a `DirectReadEngine` using `KHITMEE_REDIS_URL` / `KHITMEE_DB_NAME` env defaults
    /// if present, staying 100% compatible with `DirectReadEngine::new(pool)`.
    pub fn new(pool: MySqlPool) -> Self {
        let config = CounterReadConfig {
            print_endpoint: std::env::var("KHITMEE_PRINT_ENDPOINT")
                .unwrap_or_else(|_| "http://127.0.0.1:18421/print".to_string()),
            print_token: std::env::var("KHITMEE_PRINT_TOKEN").unwrap_or_default(),
            background_sales_enabled: std::env::var("KHITMEE_BACKGROUND_SALES")
                .map(|v| matches!(v.trim(), "1" | "true" | "True"))
                .unwrap_or(false),
            redis_url: std::env::var("KHITMEE_REDIS_URL").ok(),
            db_name: std::env::var("KHITMEE_DB_NAME").ok(),
        };
        Self::with_config(pool, config)
    }

    pub fn with_config(pool: MySqlPool, config: CounterReadConfig) -> Self {
        let catalog = Arc::new(CatalogStore::new(
            config.redis_url.as_deref(),
            config.db_name.as_deref(),
        ));
        let customers = Arc::new(CustomerStore::new());
        Self {
            pool,
            catalog,
            customers,
            config: Arc::new(config),
        }
    }

    /// Parameterized variant of `get_counter_context` supporting `mode="transfer"` and customer paging.
    pub async fn get_counter_context_with_params(
        &self,
        auth: &AuthContext,
        mode: &str,
        customer_query: Option<&str>,
        customer_start: usize,
    ) -> EngineResult<Value> {
        handle_get_counter_context(
            &self.pool,
            &self.customers,
            auth,
            &self.config,
            mode,
            customer_query,
            customer_start,
        )
        .await
    }

    /// Read durable or synchronous sale status (`khitmee_ops.api.vouchers.get_sale_status`).
    pub async fn get_sale_status(
        &self,
        auth: &AuthContext,
        client_voucher_id: &str,
    ) -> EngineResult<SaleStatusResponse> {
        handle_get_sale_status(&self.pool, auth, client_voucher_id).await
    }

    /// List up to 20 open background sales for the current cashier (`sale_posting.list_open_sales`).
    pub async fn list_open_sales(
        &self,
        auth: &AuthContext,
    ) -> EngineResult<Vec<SaleStatusResponse>> {
        handle_list_open_sales(&self.pool, auth).await
    }

    /// Set A unsaved `Sales Invoice` preview recalculation (`transaction_preview.recalculate`),
    /// failing closed to ERPNext Oracle on any Set B attribute.
    pub fn recalculate_preview(
        &self,
        auth: &AuthContext,
        document: &Value,
        item_idx: Option<usize>,
        field: &str,
        currency_precision: u32,
        float_precision: u32,
        rounding_method: RoundingMethod,
    ) -> EngineResult<Value> {
        recalculate_preview(
            auth,
            document,
            item_idx,
            field,
            currency_precision,
            float_precision,
            rounding_method,
        )
    }

    /// Pure catalog ranking + permission filtering helper (also used in unit tests).
    pub fn select_ranked_candidates(
        arena: &CatalogArena,
        perm_filter: &ItemPermissionFilter,
        folded_term: &str,
        limit: usize,
    ) -> Vec<u32> {
        arena
            .search_ranking(folded_term, limit)
            .iter()
            .copied()
            .filter(|&idx| perm_filter.permits(arena, idx))
            .filter(|&idx| arena.item_matches_term(idx, folded_term))
            .take(limit)
            .collect()
    }
}

#[async_trait]
impl ReadEngine for DirectReadEngine {
    async fn search_items(
        &self,
        auth: &AuthContext,
        req: &SearchItemsRequest,
    ) -> EngineResult<SearchItemsResponse> {
        require_logged_in(auth)?;

        let warehouse = req.warehouse.trim();
        if warehouse.is_empty() {
            return Err(EngineError::Validation("Warehouse is required".to_string()));
        }
        let price_list = req.price_list.as_deref().map(str::trim).unwrap_or("");
        if req.include_rates && price_list.is_empty() {
            return Err(EngineError::Validation(
                "Price List is required".to_string(),
            ));
        }

        let has_customer = req
            .customer
            .as_deref()
            .map(str::trim)
            .is_some_and(|c| !c.is_empty());
        let required_doctypes: &[&str] = if req.include_rates && has_customer {
            &["Item", "Warehouse", "Price List", "Customer"]
        } else if req.include_rates {
            &["Item", "Warehouse", "Price List"]
        } else {
            &["Item", "Warehouse"]
        };
        let perm_checks = check_doctypes_read(&self.pool, auth, required_doctypes).await?;

        match perm_checks.get("Item") {
            Some(DocTypeReadCheck::Allowed) => {}
            Some(DocTypeReadCheck::Fallback(reason)) => {
                return Ok(EngineOutcome::fallback(reason.clone()));
            }
            _ => {
                return Err(EngineError::Permission(
                    "No read permission for Item".to_string(),
                ));
            }
        }

        if req.include_rates && has_customer {
            match perm_checks.get("Customer") {
                Some(DocTypeReadCheck::Allowed) => {}
                Some(DocTypeReadCheck::Fallback(reason)) => {
                    return Ok(EngineOutcome::fallback(reason.clone()));
                }
                _ => {
                    return Err(EngineError::Permission(
                        "No read permission for Customer".to_string(),
                    ));
                }
            }
            if auth.has_user_permissions_for("Customer")
                || auth.has_user_permissions_for("Customer Group")
            {
                return Ok(EngineOutcome::fallback(
                    FallbackReason::RestrictedUserPermissions,
                ));
            }
        }

        if auth.has_user_permissions_for("Warehouse") || auth.has_user_permissions_for("Company") {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
        if req.include_rates && auth.has_user_permissions_for("Price List") {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }

        // 3. Compile Item User Permission allowlist (or fail closed for Item Group / Brand / hooks).
        let perm_filter = match ItemPermissionFilter::from_auth(auth) {
            Ok(f) => f,
            Err(reason) => return Ok(EngineOutcome::fallback(reason)),
        };

        let folded_term = fold_text(req.q.trim());
        let limit = if req.limit == 0 {
            15
        } else {
            req.limit.clamp(1, 25)
        };

        let mut arena = if folded_term.is_empty() {
            None
        } else {
            Some(self.catalog.get_or_refresh(&self.pool).await?)
        };

        // At most 2 iterations: iteration 2 only runs if Redis is unavailable and the
        // fallback DB watermark detects a raw-SQL `tabItem` mutation.
        for attempt in 0..2 {
            let selected_indices: Vec<u32> = if let Some(ref a) = arena {
                // Fail closed when the cached arena does not contain every allowlisted item
                // (`index_of` is an exact binary search): a stale/partial cache could otherwise
                // silently hide permitted items the Oracle would return.
                if let ItemPermissionFilter::AllowList { allowed_items } = &perm_filter
                    && allowed_items.iter().any(|code| a.index_of(code).is_none())
                {
                    return Ok(EngineOutcome::fallback(FallbackReason::RestrictedUserPermissions));
                }
                Self::select_ranked_candidates(a, &perm_filter, &folded_term, limit)
            } else {
                Vec::new()
            };

            let requested_uom_trimmed = req.uom.as_deref().map(str::trim).filter(|u| !u.is_empty());
            let lookup_keys: Vec<(&str, &str, Option<rust_decimal::Decimal>)> =
                if let Some(ref a) = arena {
                    selected_indices
                        .iter()
                        .map(|&idx| {
                            let cf = requested_uom_trimmed
                                .and_then(|u| a.uom_conversion_factor(idx, u));
                            (a.item_code(idx), a.stock_uom(idx), cf)
                        })
                        .collect()
                } else {
                    Vec::new()
                };

            let include_db_watermark = arena
                .as_ref()
                .is_some_and(|a| !a.has_redis_version());

            // ONE SINGLE text-protocol (`COM_QUERY`) MariaDB roundtrip: validates warehouse +
            // price list + live tabItem Price + live tabBin (FORCE INDEX) with 0 PREPARE/CLOSE!
            let batch = match fetch_search_items_combined_batch(
                &self.pool,
                &lookup_keys,
                warehouse,
                if req.include_rates {
                    Some(price_list)
                } else {
                    None
                },
                req.include_rates,
                req.customer.as_deref(),
                req.uom.as_deref(),
                include_db_watermark,
            )
            .await?
            {
                EngineOutcome::Handled(batch) => batch,
                EngineOutcome::Fallback(reason) => return Ok(EngineOutcome::fallback(reason)),
            };

            // Exact validation & permission error precedence matching `search.py`.
            if !batch.warehouse_exists {
                return Err(EngineError::Validation(format!(
                    "Warehouse {warehouse} does not exist"
                )));
            }
            match perm_checks.get("Warehouse") {
                Some(DocTypeReadCheck::Allowed) => {}
                Some(DocTypeReadCheck::Fallback(reason)) => {
                    return Ok(EngineOutcome::fallback(reason.clone()));
                }
                _ => {
                    return Err(EngineError::Permission(format!(
                        "No read permission for Warehouse {warehouse}"
                    )));
                }
            }
            if req.include_rates {
                if !batch.price_list_valid {
                    return Err(EngineError::Validation(format!(
                        "Price List {price_list} is not an enabled selling price list"
                    )));
                }
                match perm_checks.get("Price List") {
                    Some(DocTypeReadCheck::Allowed) => {}
                    Some(DocTypeReadCheck::Fallback(reason)) => {
                        return Ok(EngineOutcome::fallback(reason.clone()));
                    }
                    _ => {
                        return Err(EngineError::Permission(format!(
                            "No read permission for Price List {price_list}"
                        )));
                    }
                }
            }

            if folded_term.is_empty() {
                return Ok(EngineOutcome::handled(SearchItemsResponse {
                    items: Vec::new(),
                }));
            }

            // Fallback staleness check when Redis is unavailable.
            if attempt == 0 && include_db_watermark {
                if let Some(ref a) = arena {
                    if a.max_item_modified() != batch.max_item_modified {
                        arena = Some(self.catalog.force_refresh(&self.pool).await?);
                        continue;
                    }
                }
            }

            let rows: Vec<PublicItemRow> = if let Some(ref a) = arena {
                selected_indices
                    .iter()
                    .map(|&idx| {
                        let code = a.item_code(idx);
                        PublicItemRow {
                            item_code: code.to_string(),
                            item_name: a.item_name(idx).to_string(),
                            stock_uom: a.stock_uom(idx).to_string(),
                            barcode: a.barcode(idx).to_string(),
                            rate: batch.rates.get(code).copied().unwrap_or(0.0),
                            actual_qty: batch.quantities.get(code).copied().unwrap_or(0.0),
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };

            return Ok(EngineOutcome::handled(SearchItemsResponse { items: rows }));
        }

        Ok(EngineOutcome::handled(SearchItemsResponse {
            items: Vec::new(),
        }))
    }

    async fn sync_catalog(
        &self,
        auth: &AuthContext,
        req: &SyncCatalogRequest,
    ) -> EngineResult<SyncCatalogResponse> {
        handle_sync_catalog(&self.pool, auth, req).await
    }

    async fn search_customers(
        &self,
        auth: &AuthContext,
        req: &SearchCustomersRequest,
    ) -> EngineResult<SearchCustomersResponse> {
        handle_search_customers(&self.pool, &self.customers, auth, req).await
    }

    async fn get_counter_context(&self, auth: &AuthContext) -> EngineResult<Value> {
        self.get_counter_context_with_params(auth, "sales", None, 0)
            .await
    }

    async fn purchase_recovery(
        &self,
        auth: &AuthContext,
        query: &PurchaseRecoveryQuery,
    ) -> EngineResult<Value> {
        handle_purchase_recovery(&self.pool, auth, query).await
    }

    async fn invalidate_catalog(&self) {
        self.catalog.invalidate();
        self.customers.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::CatalogSourceRow;
    use khitmee_proto::UserPermissionRule;
    use std::collections::{BTreeMap, BTreeSet};

    fn sample_arena() -> CatalogArena {
        CatalogArena::build(
            vec![
                CatalogSourceRow {
                    name: "A-PREFIX".into(),
                    item_code: "A-PREFIX".into(),
                    item_name: "Red Hammer".into(),
                    stock_uom: "Nos".into(),
                    item_group: "Tools".into(),
                    brand: "BrandA".into(),
                    barcode: "111".into(),
                    barcode_text: "111".into(),
                    barcodes: vec!["111".into()],
                    uom_conversions: vec![],
                },
                CatalogSourceRow {
                    name: "B-SUBSTRING".into(),
                    item_code: "B-SUBSTRING".into(),
                    item_name: "Large Red Nail".into(),
                    stock_uom: "Nos".into(),
                    item_group: "Tools".into(),
                    brand: "BrandB".into(),
                    barcode: "222".into(),
                    barcode_text: "222".into(),
                    barcodes: vec!["222".into()],
                    uom_conversions: vec![],
                },
                CatalogSourceRow {
                    name: "C-EXACT".into(),
                    item_code: "C-EXACT".into(),
                    item_name: "Other".into(),
                    stock_uom: "Nos".into(),
                    item_group: "Tools".into(),
                    brand: "BrandA".into(),
                    barcode: "red".into(),
                    barcode_text: "red".into(),
                    barcodes: vec!["red".into()],
                    uom_conversions: vec![],
                },
            ],
            None,
        )
    }

    #[test]
    fn public_item_row_serializes_only_6_allowlisted_fields() {
        let arena = sample_arena();
        let row = arena.public_row_stub(0);
        let json_val = serde_json::to_value(&row).unwrap();
        let obj = json_val.as_object().unwrap();
        let keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
        let expected: BTreeSet<&str> = BTreeSet::from([
            "item_code",
            "item_name",
            "stock_uom",
            "barcode",
            "rate",
            "actual_qty",
        ]);
        assert_eq!(keys, expected);
    }

    #[test]
    fn ranked_selection_enforces_direct_item_user_permission_allowlist() {
        let arena = sample_arena();
        let mut auth = AuthContext {
            user: "restricted@example.com".into(),
            site: "bench-loadtest.localhost".into(),
            sid: "sid".into(),
            csrf_token: Some("tok".into()),
            enabled: true,
            roles: BTreeSet::from(["Sales User".into()]),
            user_permissions: BTreeMap::new(),
            docshares: vec![],
            is_restricted: false,
            item_permission_version: "plain:1:".into(),
        };
        auth.user_permissions.insert(
            "Item".into(),
            vec![UserPermissionRule {
                allow: "Item".into(),
                for_value: "A-PREFIX".into(),
                is_default: false,
                apply_to_all_doctypes: true,
                applicable_for: None,
                hide_descendants: false,
            }],
        );
        let filter = ItemPermissionFilter::from_auth(&auth).unwrap();
        let selected =
            DirectReadEngine::select_ranked_candidates(&arena, &filter, &fold_text("red"), 10);
        let codes: Vec<&str> = selected.iter().map(|&i| arena.item_code(i)).collect();
        assert_eq!(codes, vec!["A-PREFIX"]);
    }

    #[test]
    fn search_ranking_cache_is_limit_keyed_snapshot_scoped_and_permission_safe() {
        let arena = sample_arena();
        let folded = fold_text("red");

        let wide = arena.search_ranking(&folded, 10);
        let narrow = arena.search_ranking(&folded, 1);
        assert!(wide.len() >= narrow.len());
        let wide_again = arena.search_ranking(&folded, 10);
        assert!(std::sync::Arc::ptr_eq(&wide, &wide_again));
        let none1 = arena.search_ranking(&fold_text("zzz-no-such-item"), 10);
        let none2 = arena.search_ranking(&fold_text("zzz-no-such-item"), 10);
        assert!(none1.is_empty() && std::sync::Arc::ptr_eq(&none1, &none2));

        let arena2 = sample_arena();
        let wide2 = arena2.search_ranking(&folded, 10);
        assert!(!std::sync::Arc::ptr_eq(&wide, &wide2));
        assert_eq!(wide, wide2, "identical catalog content ranks identically");

        let warm = DirectReadEngine::select_ranked_candidates(
            &arena,
            &ItemPermissionFilter::Unrestricted,
            &folded,
            10,
        );
        assert!(warm.len() > 1, "unrestricted warmup sees multiple red items");
        let mut allowed = std::collections::HashSet::new();
        allowed.insert("A-PREFIX".to_string());
        let restricted = DirectReadEngine::select_ranked_candidates(
            &arena,
            &ItemPermissionFilter::AllowList {
                allowed_items: allowed,
            },
            &folded,
            10,
        );
        let codes: Vec<&str> = restricted.iter().map(|&i| arena.item_code(i)).collect();
        assert_eq!(codes, vec!["A-PREFIX"]);
    }
}
