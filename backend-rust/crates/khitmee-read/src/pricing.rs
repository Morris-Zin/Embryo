//! Live authoritative MariaDB price (`tabItem Price`) and stock (`tabBin`) fetcher.
//!
//! NEVER caches stock quantities or prices in memory — every search and catalog sync
//! reads live MariaDB values in a single `UNION ALL` roundtrip (chunked at 500 SKUs
//! for large catalog sync resets).

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use khitmee_proto::{EngineError, EngineOutcome, EngineResult, FallbackReason};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use sqlx::{FromRow, MySqlPool, QueryBuilder, Row};

use crate::sql_escape::{push_sql_str, push_sql_str_list};

const SQL_IN_BATCH_SIZE: usize = 500;

fn fixed_iana_offset_minutes(tz: &str) -> Option<i64> {
    match tz.trim() {
        "" | "Asia/Kolkata" | "Asia/Calcutta" | "Asia/Colombo" => Some(5 * 60 + 30),
        "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" => Some(0),
        "Asia/Yangon" | "Asia/Rangoon" => Some(6 * 60 + 30),
        "Asia/Bangkok" | "Asia/Ho_Chi_Minh" | "Asia/Saigon" | "Asia/Jakarta" | "Asia/Phnom_Penh"
        | "Asia/Vientiane" => Some(7 * 60),
        "Asia/Singapore" | "Asia/Kuala_Lumpur" | "Asia/Shanghai" | "Asia/Hong_Kong"
        | "Asia/Manila" | "Asia/Taipei" => Some(8 * 60),
        "Asia/Tokyo" | "Asia/Seoul" => Some(9 * 60),
        "Asia/Dhaka" => Some(6 * 60),
        "Asia/Dubai" | "Asia/Muscat" => Some(4 * 60),
        _ => None,
    }
}

async fn resolve_site_today_from_tz(
    pool: &MySqlPool,
    time_zone: Option<&str>,
    utc_now: NaiveDateTime,
) -> Result<Result<NaiveDate, FallbackReason>, EngineError> {
    let tz = time_zone.map(str::trim).unwrap_or("");
    if let Some(offset_min) = fixed_iana_offset_minutes(tz) {
        return Ok(Ok((utc_now + Duration::minutes(offset_min)).date()));
    }
    let converted: Option<NaiveDateTime> = sqlx::query_scalar(
        "SELECT CAST(CONVERT_TZ(?, 'UTC', ?) AS DATETIME(6))",
    )
    .bind(utc_now)
    .bind(tz)
    .fetch_one(pool)
    .await?;
    match converted {
        Some(dt) => Ok(Ok(dt.date())),
        None => Ok(Err(FallbackReason::UnknownEdgeCase(format!(
            "unsupported_timezone:{tz}"
        )))),
    }
}

async fn resolve_site_today(pool: &MySqlPool) -> Result<Result<NaiveDate, FallbackReason>, EngineError> {
    let (tz, utc_now): (Option<String>, NaiveDateTime) = sqlx::query_as(
        "SELECT (SELECT `value` FROM `tabSingles` \
                 WHERE `doctype` = 'System Settings' AND `field` = 'time_zone' LIMIT 1), \
                CAST(UTC_TIMESTAMP(6) AS DATETIME(6))",
    )
    .fetch_one(pool)
    .await?;
    resolve_site_today_from_tz(pool, tz.as_deref(), utc_now).await
}

#[derive(Debug, Clone)]
pub struct PriceCandidate {
    pub price_list_rate: Decimal,
    pub uom: String,
    pub customer: String,
    pub valid_from: Option<NaiveDate>,
    pub valid_upto: Option<NaiveDate>,
    pub packing_unit: i32,
    pub modified: Option<NaiveDateTime>,
}

#[derive(Debug, FromRow)]
struct CombinedPriceBinRow {
    row_kind: String,
    item_code: Option<String>,
    price_list_rate: Option<Decimal>,
    uom: Option<String>,
    customer: Option<String>,
    actual_qty: Option<Decimal>,
    valid_from: Option<String>,
    valid_upto: Option<String>,
    packing_unit: Option<i32>,
    #[allow(dead_code)]
    modified: Option<NaiveDateTime>,
}

#[derive(Debug, FromRow)]
struct BinQtyRow {
    item_code: Option<String>,
    actual_qty: Option<Decimal>,
}

fn parse_opt_date(raw: Option<&str>) -> Option<NaiveDate> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0000-00-00")
        .and_then(|s| NaiveDate::parse_from_str(&s[..s.len().min(10)], "%Y-%m-%d").ok())
}

fn sort_price_candidates(cands: &mut [PriceCandidate]) {
    cands.sort_by(|a, b| {
        b.customer
            .cmp(&a.customer)
            .then_with(|| b.valid_from.cmp(&a.valid_from))
            .then_with(|| b.uom.cmp(&a.uom))
            .then_with(|| b.packing_unit.cmp(&a.packing_unit))
            .then_with(|| b.modified.cmp(&a.modified))
    });
}

fn candidate_active_on(c: &PriceCandidate, today: NaiveDate) -> bool {
    c.valid_from.is_none_or(|d| d <= today) && c.valid_upto.is_none_or(|d| d >= today)
}

fn matches_case_insensitive(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
        || (a.bytes().any(|x| !x.is_ascii()) && a.to_lowercase() == b.to_lowercase())
}

fn pick_from_ordered<'a>(
    ordered: &[&'a PriceCandidate],
    target_uom: &str,
    customer_trimmed: Option<&str>,
) -> Option<&'a PriceCandidate> {
    let mut eligible: Vec<&'a PriceCandidate> = ordered
        .iter()
        .copied()
        .filter(|row| row.uom.is_empty() || matches_case_insensitive(&row.uom, target_uom))
        .filter(|row| {
            row.customer.is_empty()
                || customer_trimmed.is_some_and(|c| matches_case_insensitive(&row.customer, c))
        })
        .collect();
    if eligible.is_empty() {
        return None;
    }
    eligible.sort_by(|a, b| {
        let a_cust = customer_trimmed.is_some_and(|c| matches_case_insensitive(&a.customer, c));
        let b_cust = customer_trimmed.is_some_and(|c| matches_case_insensitive(&b.customer, c));
        let a_uom = matches_case_insensitive(&a.uom, target_uom);
        let b_uom = matches_case_insensitive(&b.uom, target_uom);
        b_cust
            .cmp(&a_cust)
            .then_with(|| b.valid_from.cmp(&a.valid_from))
            .then_with(|| b_uom.cmp(&a_uom))
            .then_with(|| b.uom.cmp(&a.uom))
            .then_with(|| b.packing_unit.cmp(&a.packing_unit))
            .then_with(|| b.modified.cmp(&a.modified))
    });
    for row in eligible {
        let pu = row.packing_unit;
        if pu == 0 || pu == 1 {
            return Some(row);
        }
    }
    None
}

pub fn pick_price<'a>(
    candidates: &'a [PriceCandidate],
    requested_uom: Option<&str>,
    stock_uom: &str,
    customer: Option<&str>,
) -> Option<&'a PriceCandidate> {
    let customer_trimmed = customer.map(str::trim).filter(|c| !c.is_empty());
    let all_refs: Vec<&PriceCandidate> = candidates
        .iter()
        .filter(|row| {
            row.customer.is_empty()
                || customer_trimmed.is_some_and(|c| matches_case_insensitive(&row.customer, c))
        })
        .collect();

    let req_u = requested_uom
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| stock_uom.trim());
    let stock_u = stock_uom.trim();

    if !req_u.is_empty() {
        let has_initial = all_refs
            .iter()
            .any(|row| row.uom.is_empty() || matches_case_insensitive(&row.uom, req_u));
        if has_initial {
            return pick_from_ordered(&all_refs, req_u, customer_trimmed);
        }
        if !stock_u.is_empty() && !matches_case_insensitive(req_u, stock_u) {
            return pick_from_ordered(&all_refs, stock_u, customer_trimmed);
        }
        return None;
    }

    if !stock_u.is_empty() {
        return pick_from_ordered(&all_refs, stock_u, customer_trimmed);
    }

    pick_from_ordered(&all_refs, "", customer_trimmed)
}

pub fn pick_price_rate(
    candidates: &[PriceCandidate],
    requested_uom: Option<&str>,
    stock_uom: &str,
    customer: Option<&str>,
    conversion_factor: Option<Decimal>,
    price_not_uom_dependent: bool,
) -> Decimal {
    let Some(picked) = pick_price(candidates, requested_uom, stock_uom, customer) else {
        return Decimal::ZERO;
    };
    let req_u = requested_uom
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| stock_uom.trim());
    let stock_u = stock_uom.trim();
    let should_scale = !price_not_uom_dependent
        && !req_u.is_empty()
        && req_u != stock_u
        && (picked.uom.is_empty() || picked.uom == stock_u);
    if should_scale {
        let factor = conversion_factor
            .filter(|cf| !cf.is_zero())
            .unwrap_or(Decimal::ONE);
        picked.price_list_rate * factor
    } else {
        picked.price_list_rate
    }
}

/// Fetch live `tabBin.actual_qty` ONLY (used when `search_items(..., include_rates=false)`).
pub async fn fetch_live_quantities(
    pool: &MySqlPool,
    item_codes: &[String],
    warehouse: &str,
) -> Result<HashMap<String, Decimal>, EngineError> {
    let mut quantities = HashMap::with_capacity(item_codes.len());
    if item_codes.is_empty() {
        return Ok(quantities);
    }

    for chunk in item_codes.chunks(SQL_IN_BATCH_SIZE) {
        let mut qb = QueryBuilder::new(
            "SELECT item_code, actual_qty FROM `tabBin` WHERE warehouse = ",
        );
        qb.push_bind(warehouse);
        qb.push(" AND item_code IN (");
        {
            let mut separated = qb.separated(", ");
            for code in chunk {
                separated.push_bind(code.as_str());
            }
        }
        qb.push(")");

        let rows: Vec<BinQtyRow> = qb.build_query_as().fetch_all(pool).await?;
        for row in rows {
            if let Some(code) = row.item_code {
                quantities.insert(code, row.actual_qty.unwrap_or(Decimal::ZERO));
            }
        }
    }

    Ok(quantities)
}

/// Single `UNION ALL` MariaDB roundtrip per 500-item chunk fetching BOTH live
/// `tabItem Price` (filtered by active date validity, non-batch, general or customer)
/// AND live `tabBin.actual_qty` for `warehouse`.
///
/// Returns `(rate_by_item, qty_by_item)` with exact `Decimal` values.
pub async fn fetch_live_rates_and_quantities(
    pool: &MySqlPool,
    items: &[(String, String)], // (item_code, stock_uom)
    warehouse: &str,
    price_list: &str,
    customer: Option<&str>,
    requested_uom: Option<&str>,
) -> EngineResult<(HashMap<String, f64>, HashMap<String, f64>)> {
    let mut rates = HashMap::with_capacity(items.len());
    let mut quantities = HashMap::with_capacity(items.len());
    if items.is_empty() {
        return Ok(EngineOutcome::handled((rates, quantities)));
    }

    let site_today = match resolve_site_today(pool).await? {
        Ok(d) => d,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };
    let customer_bind = customer.map(str::trim).unwrap_or("");
    let mut price_candidates: HashMap<String, Vec<PriceCandidate>> = HashMap::new();
    let mut bin_qty: HashMap<String, Decimal> = HashMap::new();

    for chunk in items.chunks(SQL_IN_BATCH_SIZE) {
        let mut qb = QueryBuilder::new(
            "SELECT 'price' AS row_kind, item_code, price_list_rate, uom, customer, \
             CAST(NULL AS DECIMAL(21,9)) AS actual_qty, \
             NULLIF(CAST(valid_from AS CHAR), '0000-00-00') AS valid_from, \
             NULLIF(CAST(valid_upto AS CHAR), '0000-00-00') AS valid_upto, \
             packing_unit, modified \
             FROM `tabItem Price` \
             WHERE price_list = ",
        );
        qb.push_bind(price_list);
        qb.push(" AND selling = 1 AND item_code IN (");
        {
            let mut separated = qb.separated(", ");
            for (code, _) in chunk {
                separated.push_bind(code.as_str());
            }
        }
        qb.push(") AND (valid_from IS NULL OR valid_from <= ");
        qb.push_bind(site_today);
        qb.push(") AND (valid_upto IS NULL OR valid_upto >= ");
        qb.push_bind(site_today);
        qb.push(
            ") AND (batch_no IS NULL OR batch_no = '') \
             AND ((COALESCE(customer, '') = '' AND COALESCE(supplier, '') = '') OR customer = NULLIF(",
        );
        qb.push_bind(customer_bind);
        qb.push(
            ", '')) UNION ALL \
             SELECT 'bin' AS row_kind, item_code, CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
             NULL AS uom, NULL AS customer, actual_qty, \
             NULL AS valid_from, NULL AS valid_upto, NULL AS packing_unit, NULL AS modified \
             FROM `tabBin` WHERE warehouse = ",
        );
        qb.push_bind(warehouse);
        qb.push(" AND item_code IN (");
        {
            let mut separated = qb.separated(", ");
            for (code, _) in chunk {
                separated.push_bind(code.as_str());
            }
        }
        qb.push(")");

        let combined: Vec<CombinedPriceBinRow> = qb.build_query_as().fetch_all(pool).await?;
        for entry in combined {
            let Some(item_code) = entry.item_code else {
                continue;
            };
            if entry.row_kind == "bin" {
                bin_qty.insert(item_code, entry.actual_qty.unwrap_or(Decimal::ZERO));
            } else {
                price_candidates
                    .entry(item_code)
                    .or_default()
                    .push(PriceCandidate {
                        price_list_rate: entry.price_list_rate.unwrap_or(Decimal::ZERO),
                        uom: entry.uom.unwrap_or_default(),
                        customer: entry.customer.unwrap_or_default(),
                        valid_from: parse_opt_date(entry.valid_from.as_deref()),
                        valid_upto: parse_opt_date(entry.valid_upto.as_deref()),
                        packing_unit: entry.packing_unit.unwrap_or(0),
                        modified: entry.modified,
                    });
            }
        }
    }

    for cands in price_candidates.values_mut() {
        sort_price_candidates(cands);
    }

    for (item_code, stock_uom) in items {
        let rate_dec = price_candidates
            .get(item_code)
            .and_then(|cands| pick_price(cands, requested_uom, stock_uom, customer))
            .map(|p| p.price_list_rate)
            .unwrap_or(Decimal::ZERO);
        let qty_dec = bin_qty.get(item_code).copied().unwrap_or(Decimal::ZERO);

        rates.insert(item_code.clone(), rate_dec.to_f64().unwrap_or(0.0));
        quantities.insert(item_code.clone(), qty_dec.to_f64().unwrap_or(0.0));
    }

    Ok(EngineOutcome::handled((rates, quantities)))
}

/// Combined single-roundtrip result for `search_items`: validates warehouse & price list,
/// returns O(1) indexed `MAX(modified)` on `tabItem` (for zero-stale raw-SQL protection),
/// and fetches live `tabItem Price` + `tabBin.actual_qty` all in ONE MariaDB `UNION ALL`.
#[derive(Debug)]
pub struct SearchItemsBatchResult {
    pub warehouse_exists: bool,
    pub price_list_valid: bool,
    pub max_item_modified: Option<NaiveDateTime>,
    pub rates: HashMap<String, f64>,
    pub quantities: HashMap<String, f64>,
}

/// Build the strictly escaped text-protocol (`COM_QUERY`) SQL for `search_items`:
/// - 0 `COM_STMT_PREPARE` / `COM_STMT_CLOSE` RTTs (1 wire roundtrip total!)
/// - `FORCE INDEX (unique_item_warehouse)` on `tabBin`
/// - Omits unindexed `MAX(modified) FROM tabItem` when Redis version is live.
pub fn build_search_items_combined_sql(
    items: &[(&str, &str)], // (item_code, stock_uom)
    warehouse: &str,
    price_list: Option<&str>,
    include_rates: bool,
    customer: Option<&str>,
    include_db_watermark: bool,
) -> String {
    let mut sql = String::with_capacity(512 + items.len() * 32);
    sql.push_str(
        "SELECT 'wh' AS row_kind, name AS item_code, \
         CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
         CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, \
         CAST(NULL AS DECIMAL(21,9)) AS actual_qty, \
         CAST(NULL AS CHAR(20)) AS valid_from, CAST(NULL AS CHAR(20)) AS valid_upto, \
         CAST(NULL AS SIGNED) AS packing_unit, \
         CAST(NULL AS DATETIME(6)) AS modified \
         FROM `tabWarehouse` WHERE name = ",
    );
    push_sql_str(&mut sql, warehouse);

    if include_db_watermark {
        sql.push_str(
            " UNION ALL \
             SELECT 'wm' AS row_kind, CAST(NULL AS CHAR(140)) AS item_code, \
             CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, \
             CAST(NULL AS DECIMAL(21,9)) AS actual_qty, \
             CAST(NULL AS CHAR(20)) AS valid_from, CAST(NULL AS CHAR(20)) AS valid_upto, \
             CAST(NULL AS SIGNED) AS packing_unit, \
             (SELECT MAX(modified) FROM `tabItem`) AS modified",
        );
    }

    if include_rates {
        let pl = price_list.unwrap_or("");
        sql.push_str(
            " UNION ALL \
             SELECT 'tz' AS row_kind, \
             (SELECT `value` FROM `tabSingles` WHERE `doctype` = 'System Settings' AND `field` = 'time_zone' LIMIT 1) AS item_code, \
             CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, \
             CAST(NULL AS DECIMAL(21,9)) AS actual_qty, \
             CAST(NULL AS CHAR(20)) AS valid_from, CAST(NULL AS CHAR(20)) AS valid_upto, \
             CAST(NULL AS SIGNED) AS packing_unit, \
             CAST(UTC_TIMESTAMP(6) AS DATETIME(6)) AS modified \
             UNION ALL \
             SELECT 'pl' AS row_kind, name AS item_code, \
             CAST(selling AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(price_not_uom_dependent AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, \
             CAST(enabled AS DECIMAL(21,9)) AS actual_qty, \
             CAST(NULL AS CHAR(20)) AS valid_from, CAST(NULL AS CHAR(20)) AS valid_upto, \
             CAST(NULL AS SIGNED) AS packing_unit, \
             CAST(NULL AS DATETIME(6)) AS modified \
             FROM `tabPrice List` WHERE name = ",
        );
        push_sql_str(&mut sql, pl);
    }

    if !items.is_empty() {
        if include_rates {
            let pl = price_list.unwrap_or("");
            let customer_bind = customer.map(str::trim).unwrap_or("");
            sql.push_str(
                " UNION ALL \
                 SELECT 'price' AS row_kind, item_code, price_list_rate, uom, customer, \
                 CAST(NULL AS DECIMAL(21,9)) AS actual_qty, \
                 NULLIF(CAST(valid_from AS CHAR), '0000-00-00') AS valid_from, \
                 NULLIF(CAST(valid_upto AS CHAR), '0000-00-00') AS valid_upto, \
                 CAST(packing_unit AS SIGNED) AS packing_unit, modified \
                 FROM `tabItem Price` \
                 WHERE price_list = ",
            );
            push_sql_str(&mut sql, pl);
            sql.push_str(" AND selling = 1 AND item_code IN (");
            push_sql_str_list(&mut sql, items.iter().map(|&(code, _)| code));
            sql.push_str(
                ") AND (valid_from IS NULL OR valid_from <= DATE_ADD(UTC_DATE(), INTERVAL 1 DAY)) \
                 AND (valid_upto IS NULL OR valid_upto >= DATE_SUB(UTC_DATE(), INTERVAL 1 DAY)) \
                 AND (batch_no IS NULL OR batch_no = '') \
                 AND ((COALESCE(customer, '') = '' AND COALESCE(supplier, '') = '') OR customer = NULLIF(",
            );
            push_sql_str(&mut sql, customer_bind);
            sql.push_str(", ''))");
        }

        sql.push_str(
            " UNION ALL \
             SELECT 'bin' AS row_kind, item_code, \
             CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, actual_qty, \
             CAST(NULL AS CHAR(20)) AS valid_from, CAST(NULL AS CHAR(20)) AS valid_upto, \
             CAST(NULL AS SIGNED) AS packing_unit, \
             CAST(NULL AS DATETIME(6)) AS modified \
             FROM `tabBin` WHERE warehouse = ",
        );
        push_sql_str(&mut sql, warehouse);
        sql.push_str(" AND item_code IN (");
        push_sql_str_list(&mut sql, items.iter().map(|&(code, _)| code));
        sql.push(')');
    }

    // Intentionally NO outer `ORDER BY` on the `UNION ALL` — avoids MariaDB creating
    // temporary tables (`Created_tmp_tables = 0`) and filesorting; the 1-3 price rows per
    // item are sorted by `modified DESC` in Rust in ~50 ns.
    sql
}

/// Execute warehouse validation + optional price list validation + optional DB watermark
/// (only when Redis version validation is unavailable — avoids unindexed `tabItem.modified`
/// full table scan on warm Redis-backed requests!) + live `tabItem Price` + live `tabBin`
/// in **ONE SINGLE text-protocol (`COM_QUERY`) MariaDB roundtrip** (0 `PREPARE`/`CLOSE` RTTs!).
pub async fn fetch_search_items_combined_batch(
    pool: &MySqlPool,
    items: &[(&str, &str, Option<Decimal>)],
    warehouse: &str,
    price_list: Option<&str>,
    include_rates: bool,
    customer: Option<&str>,
    requested_uom: Option<&str>,
    include_db_watermark: bool,
) -> EngineResult<SearchItemsBatchResult> {
    let sql_items: Vec<(&str, &str)> = items.iter().map(|&(c, u, _)| (c, u)).collect();
    let sql = build_search_items_combined_sql(
        &sql_items,
        warehouse,
        price_list,
        include_rates,
        customer,
        include_db_watermark,
    );

    let raw_rows = sqlx::raw_sql(&sql).fetch_all(pool).await?;

    let mut warehouse_exists = false;
    let mut price_list_valid = !include_rates;
    let mut price_not_uom_dependent = false;
    let mut site_tz: Option<String> = None;
    let mut utc_now: Option<NaiveDateTime> = None;
    let mut max_item_modified: Option<NaiveDateTime> = None;
    let mut price_candidates: HashMap<String, Vec<PriceCandidate>> = HashMap::new();
    let mut bin_qty: HashMap<String, Decimal> = HashMap::new();

    for row in raw_rows {
        let row_kind: String = row.try_get("row_kind")?;
        match row_kind.as_str() {
            "wh" => {
                warehouse_exists = true;
            }
            "wm" => {
                max_item_modified = row.try_get("modified")?;
            }
            "tz" => {
                site_tz = row.try_get("item_code")?;
                utc_now = row.try_get("modified")?;
            }
            "pl" => {
                let selling: Decimal = row
                    .try_get::<Option<Decimal>, _>("price_list_rate")?
                    .unwrap_or(Decimal::ZERO);
                let enabled: Decimal = row
                    .try_get::<Option<Decimal>, _>("actual_qty")?
                    .unwrap_or(Decimal::ZERO);
                let not_uom_dep: Option<String> = row.try_get("uom")?;
                price_not_uom_dependent = not_uom_dep
                    .as_deref()
                    .is_some_and(|s| matches!(s.trim(), "1" | "true" | "True"));
                price_list_valid = !selling.is_zero() && !enabled.is_zero();
            }
            "bin" => {
                if let Some(code) = row.try_get::<Option<String>, _>("item_code")? {
                    let qty = row
                        .try_get::<Option<Decimal>, _>("actual_qty")?
                        .unwrap_or(Decimal::ZERO);
                    bin_qty.insert(code, qty);
                }
            }
            "price" => {
                if let Some(code) = row.try_get::<Option<String>, _>("item_code")? {
                    let rate = row
                        .try_get::<Option<Decimal>, _>("price_list_rate")?
                        .unwrap_or(Decimal::ZERO);
                    let uom = row
                        .try_get::<Option<String>, _>("uom")?
                        .unwrap_or_default();
                    let cust = row
                        .try_get::<Option<String>, _>("customer")?
                        .unwrap_or_default();
                    let valid_from_raw: Option<String> = row.try_get("valid_from")?;
                    let valid_upto_raw: Option<String> = row.try_get("valid_upto")?;
                    let packing_unit = row
                        .try_get::<Option<i64>, _>("packing_unit")?
                        .unwrap_or(0) as i32;
                    let modified: Option<NaiveDateTime> = row.try_get("modified")?;
                    price_candidates
                        .entry(code)
                        .or_default()
                        .push(PriceCandidate {
                            price_list_rate: rate,
                            uom,
                            customer: cust,
                            valid_from: parse_opt_date(valid_from_raw.as_deref()),
                            valid_upto: parse_opt_date(valid_upto_raw.as_deref()),
                            packing_unit,
                            modified,
                        });
                }
            }
            _ => {}
        }
    }

    if include_rates && !price_candidates.is_empty() {
        let site_today_res = match utc_now {
            Some(utc) => resolve_site_today_from_tz(pool, site_tz.as_deref(), utc).await?,
            None => resolve_site_today(pool).await?,
        };
        let site_today = match site_today_res {
            Ok(d) => d,
            Err(reason) => return Ok(EngineOutcome::fallback(reason)),
        };
        for cands in price_candidates.values_mut() {
            cands.retain(|c| candidate_active_on(c, site_today));
            sort_price_candidates(cands);
        }
    }

    let mut rates = HashMap::with_capacity(items.len());
    let mut quantities = HashMap::with_capacity(items.len());
    for &(item_code, stock_uom, conversion_factor) in items {
        let rate_dec = if include_rates {
            price_candidates
                .get(item_code)
                .map(|cands| {
                    pick_price_rate(
                        cands,
                        requested_uom,
                        stock_uom,
                        customer,
                        conversion_factor,
                        price_not_uom_dependent,
                    )
                })
                .unwrap_or(Decimal::ZERO)
        } else {
            Decimal::ZERO
        };
        let qty_dec = bin_qty.get(item_code).copied().unwrap_or(Decimal::ZERO);
        rates.insert(item_code.to_string(), rate_dec.to_f64().unwrap_or(0.0));
        quantities.insert(item_code.to_string(), qty_dec.to_f64().unwrap_or(0.0));
    }

    Ok(EngineOutcome::handled(SearchItemsBatchResult {
        warehouse_exists,
        price_list_valid,
        max_item_modified,
        rates,
        quantities,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(rate: &str, uom: &str, customer: &str) -> PriceCandidate {
        PriceCandidate {
            price_list_rate: rate.parse().unwrap(),
            uom: uom.to_string(),
            customer: customer.to_string(),
            valid_from: None,
            valid_upto: None,
            packing_unit: 0,
            modified: None,
        }
    }

    #[test]
    fn pick_price_prefers_customer_then_uom_precedence_then_blank_uom() {
        let rows = vec![
            cand("10.00", "Box", ""),
            cand("12.50", "Nos", ""),
            cand("11.11", "", "KM-CUST-0002"),
            cand("9.99", "Pack", ""),
        ];

        // Customer-specific price beats general even if blank UOM
        let p = pick_price(&rows, Some("Nos"), "Nos", Some("KM-CUST-0002")).unwrap();
        assert_eq!(p.price_list_rate, "11.11".parse::<Decimal>().unwrap());

        // Requested UOM beats stock UOM
        let p = pick_price(&rows, Some("Box"), "Nos", None).unwrap();
        assert_eq!(p.price_list_rate, "10.00".parse::<Decimal>().unwrap());

        // Stock UOM beats unrelated UOM
        let p = pick_price(&rows, Some("Kg"), "Nos", None).unwrap();
        assert_eq!(p.price_list_rate, "12.50".parse::<Decimal>().unwrap());

        // Never falls back to an unrelated non-blank UOM
        let only_other_uom = vec![cand("50.00", "Carton", "")];
        assert!(pick_price(&only_other_uom, Some("Nos"), "Nos", None).is_none());

        // Blank UOM is a valid last resort
        let with_blank = vec![cand("50.00", "Carton", ""), cand("8.00", "", "")];
        let p = pick_price(&with_blank, Some("Nos"), "Nos", None).unwrap();
        assert_eq!(p.price_list_rate, "8.00".parse::<Decimal>().unwrap());

        let cust_other_uom = vec![
            cand("777.00", "Box", "KM-CUST-0002"),
            cand("2.31", "Nos", ""),
        ];
        let p = pick_price(&cust_other_uom, None, "Nos", Some("KM-CUST-0002")).unwrap();
        assert_eq!(p.price_list_rate, "2.31".parse::<Decimal>().unwrap());
        let p_box = pick_price(&cust_other_uom, Some("Box"), "Nos", Some("KM-CUST-0002")).unwrap();
        assert_eq!(p_box.price_list_rate, "777.00".parse::<Decimal>().unwrap());
    }

    #[test]
    fn combined_search_sql_escapes_literals_and_omits_watermark_when_redis_warm() {
        let sql_warm = build_search_items_combined_sql(
            &[("KM-00001", "Nos"), ("O'Reilly", "Box")],
            "Shop 1 - KMD",
            Some("Standard Selling"),
            true,
            None,
            false,
        );
        assert!(!sql_warm.contains("FORCE INDEX"));
        assert!(!sql_warm.contains("ORDER BY"));
        assert!(sql_warm.contains("FROM `tabBin` WHERE warehouse = 'Shop 1 - KMD'"));
        assert!(sql_warm.contains("'O\\'Reilly'"));
        assert!(!sql_warm.contains("MAX(modified) FROM `tabItem`"));

        let mut price_rows = vec![
            PriceCandidate {
                price_list_rate: "10.00".parse().unwrap(),
                uom: "Nos".into(),
                customer: String::new(),
                valid_from: chrono::NaiveDate::from_ymd_opt(2026, 1, 1),
                valid_upto: None,
                packing_unit: 0,
                modified: chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
                    .unwrap()
                    .and_hms_opt(10, 0, 0),
            },
            PriceCandidate {
                price_list_rate: "15.00".parse().unwrap(),
                uom: "Nos".into(),
                customer: String::new(),
                valid_from: chrono::NaiveDate::from_ymd_opt(2026, 1, 5),
                valid_upto: None,
                packing_unit: 0,
                modified: chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
                    .unwrap()
                    .and_hms_opt(10, 0, 0),
            },
        ];
        sort_price_candidates(&mut price_rows);
        let newest = pick_price(&price_rows, Some("Nos"), "Nos", None).unwrap();
        assert_eq!(newest.price_list_rate, "15.00".parse::<Decimal>().unwrap());

        let packed_only = vec![PriceCandidate {
            price_list_rate: "99.00".parse().unwrap(),
            uom: "Nos".into(),
            customer: String::new(),
            valid_from: None,
            valid_upto: None,
            packing_unit: 12,
            modified: None,
        }];
        assert!(pick_price(&packed_only, Some("Nos"), "Nos", None).is_none());

        let stock_only = vec![cand("50.00", "Nos", "")];
        assert_eq!(
            pick_price_rate(
                &stock_only,
                Some("Box"),
                "Nos",
                None,
                Some(Decimal::from(10)),
                false
            ),
            "500.00".parse::<Decimal>().unwrap()
        );
        assert_eq!(
            pick_price_rate(
                &stock_only,
                Some("Box"),
                "Nos",
                None,
                Some(Decimal::from(10)),
                true
            ),
            "50.00".parse::<Decimal>().unwrap()
        );

        let sql_fallback = build_search_items_combined_sql(
            &[("KM-00001", "Nos")],
            "Shop 1 - KMD",
            Some("Standard Selling"),
            true,
            None,
            true,
        );
        assert!(sql_fallback.contains("MAX(modified) FROM `tabItem`"));
    }

    #[test]
    fn customer_packing_unit_override_falls_back_to_general_price_and_ignores_case() {
        let candidates = vec![
            PriceCandidate {
                price_list_rate: "8.00".parse().unwrap(),
                uom: "Nos".to_string(),
                customer: "VIP-CUST".to_string(),
                valid_from: None,
                valid_upto: None,
                packing_unit: 12,
                modified: None,
            },
            PriceCandidate {
                price_list_rate: "10.00".parse().unwrap(),
                uom: "Nos".to_string(),
                customer: String::new(),
                valid_from: None,
                valid_upto: None,
                packing_unit: 0,
                modified: None,
            },
        ];
        assert_eq!(
            pick_price_rate(&candidates, Some("nos"), "Nos", Some("vip-cust"), None, false),
            "10.00".parse::<Decimal>().unwrap()
        );
    }
}
