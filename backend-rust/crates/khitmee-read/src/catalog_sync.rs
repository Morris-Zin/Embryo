//! `sync_catalog`: exact delta & full-reset catalog sync matching
//! `apps/khitmee_ops/khitmee_ops/api/catalog.py`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

use chrono::{Duration, NaiveDateTime};
use khitmee_proto::wire::{CatalogSyncItem, SyncCatalogRequest, SyncCatalogResponse};
use khitmee_proto::{AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason};
use serde_json::{Map, Value};
use sqlx::mysql::MySqlRow;
use sqlx::{FromRow, MySqlPool, QueryBuilder, Row};

use crate::permissions::{
    DocTypeReadCheck, check_doctype_read, require_logged_in, validate_price_list,
    validate_warehouse,
};
use crate::pricing::fetch_live_rates_and_quantities;

pub const SYNC_SCHEMA_VERSION: u32 = 2;
pub const SYNC_OVERLAP_SECONDS: i64 = 10;
const SYNC_UNOBSERVED_TRX_OVERLAP_SECONDS: i64 = 300;
pub const MAX_DELTA_AGE_HOURS: i64 = 24;
pub const MAX_CATALOG_ITEMS: usize = 20_000;
pub const STALE_AFTER_SECONDS: u32 = 120;
const SQL_BATCH_SIZE: usize = 500;

#[derive(Debug, FromRow)]
struct PermVersionRow {
    cnt: i64,
    max_modified: Option<NaiveDateTime>,
}

#[derive(Debug)]
struct CatalogMetadataRow {
    item_code: String,
    item_name: Option<String>,
    stock_uom: Option<String>,
    item_group: Option<String>,
    brand: Option<String>,
    barcode: Option<String>,
    barcode_text: Option<String>,
    barcodes: Vec<String>,
    modified: Option<NaiveDateTime>,
}

impl<'r> FromRow<'r, MySqlRow> for CatalogMetadataRow {
    fn from_row(row: &'r MySqlRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            item_code: row.try_get("item_code")?,
            item_name: row.try_get("item_name")?,
            stock_uom: row.try_get("stock_uom")?,
            item_group: row.try_get("item_group")?,
            brand: row.try_get("brand")?,
            barcode: row.try_get("barcode")?,
            barcode_text: row.try_get("barcode_text")?,
            barcodes: Vec::new(),
            modified: row.try_get("modified")?,
        })
    }
}

#[derive(Debug, FromRow)]
struct CatalogBarcodeRow {
    parent: String,
    barcode: Option<String>,
}

/// Format `NaiveDateTime` identically to Python `datetime.strftime("%Y-%m-%d %H:%M:%S.%f")`.
pub fn format_frappe_datetime(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

/// Parse datetime strings in any format accepted by `catalog.py::_parse_datetime`.
pub fn parse_frappe_datetime(value: &str) -> Option<NaiveDateTime> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    const FORMATS: [&str; 4] = [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
    ];
    for fmt in FORMATS {
        if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(dt);
        }
    }
    None
}

/// Parse `state` whether delivered as a JSON object or JSON-encoded string (malformed -> empty map).
pub fn parse_sync_state(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Map::new();
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            }
        }
        _ => Map::new(),
    }
}

/// Build the exact compact sorted-key `sync_token` string matching Python
/// `json.dumps(state, sort_keys=True, separators=(",", ":"))`.
pub fn build_sync_token(
    schema: u32,
    since: &str,
    permission: &str,
    warehouse: &str,
    price_list: &str,
    customer: &str,
) -> String {
    let mut scope: BTreeMap<&str, &str> = BTreeMap::new();
    scope.insert("customer", customer);
    scope.insert("price_list", price_list);
    scope.insert("warehouse", warehouse);

    let mut root: BTreeMap<&str, Value> = BTreeMap::new();
    root.insert("permission", Value::String(permission.to_string()));
    root.insert("schema", Value::Number(schema.into()));
    root.insert(
        "scope",
        serde_json::to_value(scope).expect("BTreeMap serialization"),
    );
    root.insert("since", Value::String(since.to_string()));

    let json = serde_json::to_string(&root).expect("sync_token serialization");
    let mut token = String::with_capacity(json.len());
    for ch in json.chars() {
        if ch <= '~' {
            token.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                write!(token, "\\u{unit:04x}").expect("write to String");
            }
        }
    }
    token
}

/// Return a watermark older than any write the standard overlap cannot prove visible.
pub fn transaction_safe_checkpoint(
    now: NaiveDateTime,
    oldest_started: Option<NaiveDateTime>,
) -> NaiveDateTime {
    match oldest_started {
        Some(started) if started <= now - Duration::seconds(SYNC_OVERLAP_SECONDS) => started,
        _ => now,
    }
}

pub enum TransactionVisibility {
    Readable(Option<NaiveDateTime>),
    Unobserved,
}

pub fn catalog_checkpoint(now: NaiveDateTime, visibility: TransactionVisibility) -> NaiveDateTime {
    match visibility {
        TransactionVisibility::Readable(oldest_started) => {
            transaction_safe_checkpoint(now, oldest_started)
        }
        TransactionVisibility::Unobserved => {
            now - Duration::seconds(SYNC_UNOBSERVED_TRX_OVERLAP_SECONDS)
        }
    }
}

/// Determine whether the incoming state requires a full reset (exact parity with `catalog.py`).
pub fn should_reset_catalog(
    incoming: &Map<String, Value>,
    permission_version: &str,
    warehouse: &str,
    price_list: &str,
    customer: &str,
    now: NaiveDateTime,
) -> (bool, Option<NaiveDateTime>) {
    let schema_ok = incoming
        .get("schema")
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        == Some(SYNC_SCHEMA_VERSION as u64);

    let perm_ok = incoming
        .get("permission")
        .and_then(Value::as_str)
        == Some(permission_version);

    let scope_ok = incoming
        .get("scope")
        .and_then(Value::as_object)
        .is_some_and(|s| {
            s.get("warehouse").and_then(Value::as_str).unwrap_or("") == warehouse
                && s.get("price_list").and_then(Value::as_str).unwrap_or("") == price_list
                && s.get("customer").and_then(Value::as_str).unwrap_or("") == customer
        });

    let previous_since = incoming
        .get("since")
        .and_then(Value::as_str)
        .and_then(parse_frappe_datetime);

    let reset = match previous_since {
        None => true,
        Some(prev) => {
            !schema_ok
                || !perm_ok
                || !scope_ok
                || prev > now
                || (now - prev) > Duration::hours(MAX_DELTA_AGE_HOURS)
                || prev.date() != now.date()
        }
    };

    (reset, previous_since)
}

/// Execute `sync_catalog` directly against MariaDB for unrestricted users.
pub async fn handle_sync_catalog(
    pool: &MySqlPool,
    auth: &AuthContext,
    req: &SyncCatalogRequest,
) -> EngineResult<SyncCatalogResponse> {
    require_logged_in(auth)?;

    // Item permission restrictions require per-item `frappe.get_list` + forced reset;
    // fail closed to ERPNext Oracle to guarantee zero unpermitted-code disclosure.
    if auth.has_item_permission_restrictions() || auth.is_restricted {
        return Ok(EngineOutcome::fallback(
            FallbackReason::RestrictedUserPermissions,
        ));
    }

    match check_doctype_read(pool, auth, "Item").await? {
        DocTypeReadCheck::Allowed => {}
        DocTypeReadCheck::Fallback(r) => return Ok(EngineOutcome::fallback(r)),
        DocTypeReadCheck::Denied => {
            return Err(EngineError::Permission(
                "No read permission for Item".to_string(),
            ));
        }
    }

    let warehouse = req.warehouse.trim();
    if let Some(reason) = validate_warehouse(pool, auth, warehouse).await? {
        return Ok(EngineOutcome::fallback(reason));
    }

    let price_list = req.price_list.trim();
    if let Some(reason) = validate_price_list(pool, auth, Some(price_list)).await? {
        return Ok(EngineOutcome::fallback(reason));
    }

    let customer = req.customer.as_deref().map(str::trim).unwrap_or("");
    if !customer.is_empty() {
        match check_doctype_read(pool, auth, "Customer").await? {
            DocTypeReadCheck::Allowed => {}
            DocTypeReadCheck::Fallback(r) => return Ok(EngineOutcome::fallback(r)),
            DocTypeReadCheck::Denied => {
                return Err(EngineError::Permission(format!(
                    "No read permission for Customer {customer}"
                )));
            }
        }
        if !auth.is_administrator() && (auth.is_restricted || !auth.user_permissions.is_empty()) {
            return Ok(EngineOutcome::fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }
        let exists: Option<String> =
            sqlx::query_scalar("SELECT name FROM `tabCustomer` WHERE name = ? LIMIT 1")
                .bind(customer)
                .fetch_optional(pool)
                .await?;
        if exists.is_none() {
            return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
                "customer_not_found".to_string(),
            )));
        }
    }

    let now: NaiveDateTime = sqlx::query_scalar("SELECT CAST(NOW(6) AS DATETIME(6))")
        .fetch_one(pool)
        .await?;
    let now_text = format_frappe_datetime(now);
    let transaction_visibility = sqlx::query_scalar::<_, Option<NaiveDateTime>>(
        "SELECT MIN(TRX_STARTED) FROM information_schema.INNODB_TRX",
    )
    .fetch_one(pool)
    .await;
    let checkpoint = match transaction_visibility {
        Ok(oldest_started) => {
            catalog_checkpoint(now, TransactionVisibility::Readable(oldest_started))
        }
        Err(_) => catalog_checkpoint(now, TransactionVisibility::Unobserved),
    };
    let checkpoint_text = format_frappe_datetime(checkpoint);

    let perm_row: PermVersionRow = sqlx::query_as(
        r#"
        SELECT COUNT(*) AS cnt, MAX(modified) AS max_modified
        FROM `tabUser Permission`
        WHERE `user` = ? AND `allow` IN ('Item', 'Item Group', 'Brand')
        "#,
    )
    .bind(&auth.user)
    .fetch_one(pool)
    .await?;

    let perm_modified = perm_row
        .max_modified
        .map(format_frappe_datetime)
        .unwrap_or_default();
    let permission_version = format!("plain:{}:{perm_modified}", perm_row.cnt);

    let incoming = parse_sync_state(req.state.as_ref());
    let (reset, previous_since) = should_reset_catalog(
        &incoming,
        &permission_version,
        warehouse,
        price_list,
        customer,
        now,
    );

    let mut tombstoned_codes: Vec<String> = Vec::new();
    let mut complete = true;
    let changed_codes: Vec<String> = if reset {
        // One query instead of COUNT + SELECT: fetch at most MAX+1 codes, derive `complete`
        // from the row count, and truncate the extra probe row.
        let mut codes: Vec<String> = sqlx::query_scalar(
            r#"
            SELECT name
            FROM `tabItem`
            WHERE disabled = 0 AND has_variants = 0
            ORDER BY name ASC
            LIMIT ?
            "#,
        )
        .bind(MAX_CATALOG_ITEMS as i64 + 1)
        .fetch_all(pool)
        .await?;
        complete = codes.len() <= MAX_CATALOG_ITEMS;
        codes.truncate(MAX_CATALOG_ITEMS);
        codes
    } else {
        let prev = previous_since.expect("non-reset always has previous_since");
        let cutoff = prev - Duration::seconds(SYNC_OVERLAP_SECONDS);
        let mut codes = fetch_changed_item_codes(pool, cutoff, warehouse).await?;
        let mut seen: HashSet<String> = codes.iter().cloned().collect();
        for deleted_price_item in fetch_price_deletion_item_codes(pool, cutoff).await? {
            if seen.insert(deleted_price_item.clone()) {
                codes.push(deleted_price_item);
            }
        }
        tombstoned_codes = fetch_tombstoned_item_codes(pool, cutoff).await?;
        codes
    };

    let metadata_by_code = fetch_catalog_metadata(pool, &changed_codes).await?;
    let active_rows: Vec<&CatalogMetadataRow> = changed_codes
        .iter()
        .filter_map(|code| metadata_by_code.get(code))
        .collect();

    let price_inputs: Vec<(String, String)> = active_rows
        .iter()
        .map(|row| {
            (
                row.item_code.clone(),
                row.stock_uom.clone().unwrap_or_default(),
            )
        })
        .collect();

    let customer_opt = if customer.is_empty() {
        None
    } else {
        Some(customer)
    };
    let (rates, quantities) = match fetch_live_rates_and_quantities(
        pool,
        &price_inputs,
        warehouse,
        price_list,
        customer_opt,
        None,
    )
    .await?
    {
        EngineOutcome::Handled(res) => res,
        EngineOutcome::Fallback(reason) => return Ok(EngineOutcome::fallback(reason)),
    };

    let mut active_by_code: HashMap<String, CatalogSyncItem> =
        HashMap::with_capacity(active_rows.len());
    for row in active_rows {
        let code = row.item_code.clone();
        let item = CatalogSyncItem::Active {
            item_code: code.clone(),
            item_name: row.item_name.clone().unwrap_or_default(),
            stock_uom: row.stock_uom.clone().unwrap_or_default(),
            barcode: row.barcode.clone().unwrap_or_default(),
            rate: rates.get(&code).copied().unwrap_or(0.0),
            actual_qty: quantities.get(&code).copied().unwrap_or(0.0),
            item_group: row.item_group.clone().unwrap_or_default(),
            brand: row.brand.clone().unwrap_or_default(),
            barcode_text: row.barcode_text.clone().unwrap_or_default(),
            barcodes: row.barcodes.clone(),
            modified: row.modified.map(format_frappe_datetime).unwrap_or_default(),
        };
        active_by_code.insert(code, item);
    }

    let mut items: Vec<CatalogSyncItem> = Vec::with_capacity(changed_codes.len() + tombstoned_codes.len());
    for code in &changed_codes {
        if let Some(active) = active_by_code.get(code) {
            items.push(active.clone());
        } else if !reset {
            items.push(CatalogSyncItem::Tombstone {
                item_code: code.clone(),
                deleted: true,
            });
        }
    }
    if !reset {
        // Kept outside MariaDB's case-insensitive UNION so case-only renames emit both
        // the new active item and the old deleted code.
        for code in tombstoned_codes {
            if !active_by_code.contains_key(&code) {
                items.push(CatalogSyncItem::Tombstone {
                    item_code: code,
                    deleted: true,
                });
            }
        }
    }

    let sync_token = build_sync_token(
        SYNC_SCHEMA_VERSION,
        &checkpoint_text,
        &permission_version,
        warehouse,
        price_list,
        customer,
    );

    Ok(EngineOutcome::handled(SyncCatalogResponse {
        schema_version: SYNC_SCHEMA_VERSION,
        reset,
        sync_token,
        server_time: now_text,
        stale_after_seconds: STALE_AFTER_SECONDS,
        complete,
        items,
    }))
}

async fn fetch_changed_item_codes(
    pool: &MySqlPool,
    cutoff: NaiveDateTime,
    warehouse: &str,
) -> Result<Vec<String>, EngineError> {
    let rows: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT changed.item_code FROM (
            SELECT item.name AS item_code
            FROM `tabItem` AS item
            WHERE item.modified >= ?
            UNION
            SELECT barcode.parent AS item_code
            FROM `tabItem Barcode` AS barcode
            WHERE barcode.parentfield = 'barcodes' AND barcode.modified >= ?
            UNION
            SELECT price.item_code AS item_code
            FROM `tabItem Price` AS price
            WHERE price.modified >= ?
            UNION
            SELECT bin.item_code AS item_code
            FROM `tabBin` AS bin
            WHERE bin.warehouse = ? AND bin.modified >= ?
        ) AS changed
        WHERE changed.item_code IS NOT NULL
        ORDER BY changed.item_code ASC
        "#,
    )
    .bind(cutoff)
    .bind(cutoff)
    .bind(cutoff)
    .bind(warehouse)
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

async fn fetch_price_deletion_item_codes(
    pool: &MySqlPool,
    cutoff: NaiveDateTime,
) -> Result<Vec<String>, EngineError> {
    let raw_rows: Vec<Option<String>> = sqlx::query_scalar(
        r#"
        SELECT data
        FROM `tabDeleted Document`
        WHERE deleted_doctype = 'Item Price' AND modified >= ?
        ORDER BY modified ASC
        "#,
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;

    let mut codes = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_rows.into_iter().flatten() {
        let parsed = match serde_json::from_str::<Value>(&raw) {
            Ok(Value::String(inner)) => serde_json::from_str::<Value>(&inner).ok(),
            Ok(v) => Some(v),
            Err(_) => None,
        };
        if let Some(code) = parsed
            .as_ref()
            .and_then(|v| v.get("item_code"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if seen.insert(code.to_string()) {
                codes.push(code.to_string());
            }
        }
    }
    Ok(codes)
}

async fn fetch_tombstoned_item_codes(
    pool: &MySqlPool,
    cutoff: NaiveDateTime,
) -> Result<Vec<String>, EngineError> {
    let rows: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT item_code
        FROM `tabKhitmee Catalog Tombstone`
        WHERE modified >= ?
        ORDER BY item_code ASC
        "#,
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

async fn fetch_catalog_metadata(
    pool: &MySqlPool,
    item_codes: &[String],
) -> Result<HashMap<String, CatalogMetadataRow>, EngineError> {
    let mut result = HashMap::with_capacity(item_codes.len());
    if item_codes.is_empty() {
        return Ok(result);
    }

    for chunk in item_codes.chunks(SQL_BATCH_SIZE) {
        let mut qb = QueryBuilder::new(
            "SELECT item.name AS item_code, item.item_name, item.stock_uom, \
             item.item_group, item.brand, \
             COALESCE(barcode.barcode, '') AS barcode, \
             COALESCE(barcode.barcode_text, '') AS barcode_text, \
             item.modified \
             FROM `tabItem` AS item \
             LEFT JOIN ( \
                 SELECT parent, MIN(barcode) AS barcode, \
                 GROUP_CONCAT(barcode ORDER BY barcode SEPARATOR ' ') AS barcode_text \
                 FROM `tabItem Barcode` \
                 WHERE parent IN (",
        );
        {
            let mut sep = qb.separated(", ");
            for code in chunk {
                sep.push_bind(code.as_str());
            }
        }
        qb.push(
            ") AND parentfield = 'barcodes' GROUP BY parent \
             ) AS barcode ON barcode.parent = item.name \
             WHERE item.name IN (",
        );
        {
            let mut sep = qb.separated(", ");
            for code in chunk {
                sep.push_bind(code.as_str());
            }
        }
        qb.push(") AND item.disabled = 0 AND item.has_variants = 0");

        let rows: Vec<CatalogMetadataRow> = qb.build_query_as().fetch_all(pool).await?;
        for row in rows {
            result.insert(row.item_code.clone(), row);
        }

        let mut barcode_qb = QueryBuilder::new(
            "SELECT parent, barcode FROM `tabItem Barcode` WHERE parentfield = 'barcodes' AND parent IN (",
        );
        {
            let mut sep = barcode_qb.separated(", ");
            for code in chunk {
                sep.push_bind(code.as_str());
            }
        }
        barcode_qb.push(") ORDER BY parent, barcode");
        let barcode_rows: Vec<CatalogBarcodeRow> =
            barcode_qb.build_query_as().fetch_all(pool).await?;
        for barcode_row in barcode_rows {
            if let Some(metadata) = result.get_mut(&barcode_row.parent)
                && let Some(barcode) = barcode_row.barcode.filter(|barcode| !barcode.is_empty())
            {
                metadata.barcodes.push(barcode);
            }
        }
        for code in chunk {
            if let Some(metadata) = result.get_mut(code) {
                metadata.barcode_text = Some(metadata.barcodes.join(" "));
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_token_matches_python_sorted_compact_json_format() {
        let token = build_sync_token(
            1,
            "2026-01-02 12:00:00.123456",
            "plain:0:",
            "Shop 1 - KMD",
            "Standard Selling",
            "",
        );
        assert_eq!(
            token,
            r#"{"permission":"plain:0:","schema":1,"scope":{"customer":"","price_list":"Standard Selling","warehouse":"Shop 1 - KMD"},"since":"2026-01-02 12:00:00.123456"}"#
        );
        let parsed = parse_sync_state(Some(&Value::String(token)));
        assert_eq!(parsed.get("schema").and_then(Value::as_u64), Some(1));
    }

    #[test]
    fn sync_token_escapes_non_ascii_like_python_ensure_ascii() {
        // Golden exact bytes derived from Python
        // `json.dumps(state, sort_keys=True, separators=(",", ":"))` (default ensure_ascii=True):
        // U+1000 -> `\u1000`, U+1F600 -> UTF-16 surrogate pair `\ud83d\ude00`, DEL -> `\u007f`.
        let token = build_sync_token(
            1,
            "2026-01-02 12:00:00.123456",
            "plain:0:",
            "Shop \u{1000} - KMD",
            "Standard\\Selling",
            "A\u{1F600}\u{7f}",
        );
        assert_eq!(
            token,
            r#"{"permission":"plain:0:","schema":1,"scope":{"customer":"A\ud83d\ude00\u007f","price_list":"Standard\\Selling","warehouse":"Shop \u1000 - KMD"},"since":"2026-01-02 12:00:00.123456"}"#
        );
    }

    #[test]
    fn checkpoint_accounts_for_transactions_older_than_the_overlap() {
        let now = parse_frappe_datetime("2026-01-02 10:00:11.000000").unwrap();
        let started_before_overlap = parse_frappe_datetime("2026-01-02 10:00:00.000000");
        assert_eq!(
            transaction_safe_checkpoint(now, started_before_overlap),
            started_before_overlap.unwrap()
        );

        let started_inside_overlap = parse_frappe_datetime("2026-01-02 10:00:05.000000");
        assert_eq!(
            transaction_safe_checkpoint(now, started_inside_overlap),
            now
        );
        assert_eq!(transaction_safe_checkpoint(now, None), now);
    }

    #[test]
    fn uninspectable_transactions_use_the_bounded_overlap_checkpoint() {
        let now = parse_frappe_datetime("2026-01-02 10:00:11.000000").unwrap();
        assert_eq!(
            catalog_checkpoint(now, TransactionVisibility::Unobserved),
            now - Duration::seconds(SYNC_UNOBSERVED_TRX_OVERLAP_SECONDS)
        );
    }

    #[test]
    fn reset_triggers_on_midnight_stale_scope_or_permission_change() {
        let now = parse_frappe_datetime("2026-01-02 12:00:00.000000").unwrap();
        let valid_token = build_sync_token(
            SYNC_SCHEMA_VERSION,
            "2026-01-02 11:58:00.000000",
            "plain:0:",
            "Shop 1",
            "Retail",
            "",
        );
        let state = parse_sync_state(Some(&Value::String(valid_token)));
        let (reset, prev) =
            should_reset_catalog(&state, "plain:0:", "Shop 1", "Retail", "", now);
        assert!(!reset);
        assert!(prev.is_some());

        // Scope mismatch forces reset
        let (reset_scope, _) =
            should_reset_catalog(&state, "plain:0:", "Shop 2", "Retail", "", now);
        assert!(reset_scope);

        // Permission mismatch forces reset
        let (reset_perm, _) =
            should_reset_catalog(&state, "plain:1:2026-01-02", "Shop 1", "Retail", "", now);
        assert!(reset_perm);

        // Midnight rollover forces reset
        let midnight_now = parse_frappe_datetime("2026-01-03 00:00:30.000000").unwrap();
        let (reset_midnight, _) =
            should_reset_catalog(&state, "plain:0:", "Shop 1", "Retail", "", midnight_now);
        assert!(reset_midnight);
    }

    #[test]
    fn catalog_sync_response_wire_json_matches_contract() {
        let resp = SyncCatalogResponse {
            schema_version: 2,
            reset: false,
            sync_token: "{}".into(),
            server_time: "2026-01-02 12:00:00.000000".into(),
            stale_after_seconds: 120,
            complete: true,
            items: vec![
                CatalogSyncItem::Active {
                    item_code: "KM-00001".into(),
                    item_name: "Tea".into(),
                    stock_uom: "Nos".into(),
                    barcode: "111 222".into(),
                    rate: 12.5,
                    actual_qty: 7.0,
                    item_group: "Food".into(),
                    brand: "House".into(),
                    barcode_text: "111 222".into(),
                    barcodes: vec!["111 222".into()],
                    modified: "2026-01-02 11:00:00.000000".into(),
                },
                CatalogSyncItem::Tombstone {
                    item_code: "OLD-ITEM".into(),
                    deleted: true,
                },
            ],
        };
        let v = serde_json::to_value(&resp).unwrap();
        assert_eq!(v["schema_version"], 2);
        assert_eq!(v["items"][0]["item_code"], "KM-00001");
        assert_eq!(v["items"][0]["rate"], 12.5);
        assert_eq!(v["items"][0]["barcodes"], serde_json::json!(["111 222"]));
        assert!(v["items"][0].get("valuation_rate").is_none());
        assert_eq!(v["items"][1]["item_code"], "OLD-ITEM");
        assert_eq!(v["items"][1]["deleted"], true);
    }
}
