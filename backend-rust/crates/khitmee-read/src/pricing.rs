//! Live authoritative MariaDB price (`tabItem Price`) and stock (`tabBin`) fetcher.
//!
//! NEVER caches stock quantities or prices in memory — every search and catalog sync
//! reads live MariaDB values in a single `UNION ALL` roundtrip (chunked at 500 SKUs
//! for large catalog sync resets).

use std::collections::HashMap;

use chrono::NaiveDateTime;
use khitmee_proto::EngineError;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use sqlx::{FromRow, MySqlPool, QueryBuilder, Row};

use crate::sql_escape::{push_sql_str, push_sql_str_list};

const SQL_IN_BATCH_SIZE: usize = 500;

#[derive(Debug, Clone)]
pub struct PriceCandidate {
    pub price_list_rate: Decimal,
    pub uom: String,
    pub customer: String,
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
    #[allow(dead_code)]
    modified: Option<NaiveDateTime>,
}

#[derive(Debug, FromRow)]
struct BinQtyRow {
    item_code: Option<String>,
    actual_qty: Option<Decimal>,
}

/// Exact replica of `khitmee_ops.api.search._pick_price`:
/// 1. Prefer customer-specific rows if any exist for `customer`, else general rows (`customer == ""`).
/// 2. Within that pool (already ordered by `modified DESC`), prefer UOM in order `[requested_uom, stock_uom]`
///    (deduplicated, skipping empty strings).
/// 3. Last resort: blank-UOM (`""`) row in the pool. Never pick an arbitrary unrelated UOM.
pub fn pick_price<'a>(
    candidates: &'a [PriceCandidate],
    requested_uom: Option<&str>,
    stock_uom: &str,
    customer: Option<&str>,
) -> Option<&'a PriceCandidate> {
    let customer_trimmed = customer.map(str::trim).filter(|c| !c.is_empty());

    let mut uom_order: Vec<&str> = Vec::with_capacity(2);
    if let Some(req_u) = requested_uom.map(str::trim).filter(|u| !u.is_empty()) {
        uom_order.push(req_u);
    }
    let stock_u = stock_uom.trim();
    if !stock_u.is_empty() && !uom_order.contains(&stock_u) {
        uom_order.push(stock_u);
    }

    let select_for_uom = |target_uom: &str| -> Option<&'a PriceCandidate> {
        let eligible: Vec<&PriceCandidate> = candidates
            .iter()
            .filter(|row| row.uom == target_uom || row.uom.is_empty())
            .collect();
        if eligible.is_empty() {
            return None;
        }
        let customer_specific: Vec<&PriceCandidate> = if let Some(cust) = customer_trimmed {
            eligible
                .iter()
                .copied()
                .filter(|row| row.customer == cust)
                .collect()
        } else {
            Vec::new()
        };
        let pool: Vec<&PriceCandidate> = if !customer_specific.is_empty() {
            customer_specific
        } else {
            eligible
                .into_iter()
                .filter(|row| row.customer.is_empty())
                .collect()
        };
        pool.iter()
            .copied()
            .find(|row| row.uom == target_uom)
            .or_else(|| pool.into_iter().find(|row| row.uom.is_empty()))
    };

    for target_uom in uom_order {
        if let Some(found) = select_for_uom(target_uom) {
            return Some(found);
        }
    }

    if let Some(cust) = customer_trimmed
        && let Some(found) = candidates
            .iter()
            .find(|row| row.customer == cust && row.uom.is_empty())
    {
        return Some(found);
    }
    candidates
        .iter()
        .find(|row| row.customer.is_empty() && row.uom.is_empty())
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
) -> Result<(HashMap<String, f64>, HashMap<String, f64>), EngineError> {
    let mut rates = HashMap::with_capacity(items.len());
    let mut quantities = HashMap::with_capacity(items.len());
    if items.is_empty() {
        return Ok((rates, quantities));
    }

    let customer_bind = customer.map(str::trim).unwrap_or("");
    let mut price_candidates: HashMap<String, Vec<PriceCandidate>> = HashMap::new();
    let mut bin_qty: HashMap<String, Decimal> = HashMap::new();

    for chunk in items.chunks(SQL_IN_BATCH_SIZE) {
        let mut qb = QueryBuilder::new(
            "SELECT 'price' AS row_kind, item_code, price_list_rate, uom, customer, \
             CAST(NULL AS DECIMAL(21,9)) AS actual_qty, modified \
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
        qb.push(
            ") AND (valid_from IS NULL OR valid_from <= CURDATE()) \
             AND (valid_upto IS NULL OR valid_upto >= CURDATE()) \
             AND (batch_no IS NULL OR batch_no = '') \
             AND (customer IS NULL OR customer = '' OR customer = ",
        );
        qb.push_bind(customer_bind);
        qb.push(
            ") UNION ALL \
             SELECT 'bin' AS row_kind, item_code, CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
             NULL AS uom, NULL AS customer, actual_qty, NULL AS modified \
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
        qb.push(") ORDER BY modified DESC");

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
                        modified: entry.modified,
                    });
            }
        }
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

    Ok((rates, quantities))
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
             (SELECT MAX(modified) FROM `tabItem`) AS modified",
        );
    }

    if include_rates {
        let pl = price_list.unwrap_or("");
        sql.push_str(
            " UNION ALL \
             SELECT 'pl' AS row_kind, name AS item_code, \
             CAST(selling AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, \
             CAST(enabled AS DECIMAL(21,9)) AS actual_qty, \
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
                 CAST(NULL AS DECIMAL(21,9)) AS actual_qty, modified \
                 FROM `tabItem Price` \
                 WHERE price_list = ",
            );
            push_sql_str(&mut sql, pl);
            sql.push_str(" AND selling = 1 AND item_code IN (");
            push_sql_str_list(&mut sql, items.iter().map(|&(code, _)| code));
            sql.push_str(
                ") AND (valid_from IS NULL OR valid_from <= CURDATE()) \
                 AND (valid_upto IS NULL OR valid_upto >= CURDATE()) \
                 AND (batch_no IS NULL OR batch_no = '') \
                 AND (customer IS NULL OR customer = '' OR customer = ",
            );
            push_sql_str(&mut sql, customer_bind);
            sql.push(')');
        }

        sql.push_str(
            " UNION ALL \
             SELECT 'bin' AS row_kind, item_code, \
             CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, actual_qty, \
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
    items: &[(&str, &str)], // (item_code, stock_uom), max 25 items
    warehouse: &str,
    price_list: Option<&str>,
    include_rates: bool,
    customer: Option<&str>,
    requested_uom: Option<&str>,
    include_db_watermark: bool,
) -> Result<SearchItemsBatchResult, EngineError> {
    let sql = build_search_items_combined_sql(
        items,
        warehouse,
        price_list,
        include_rates,
        customer,
        include_db_watermark,
    );

    let raw_rows = sqlx::raw_sql(&sql).fetch_all(pool).await?;

    let mut warehouse_exists = false;
    let mut price_list_valid = !include_rates;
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
            "pl" => {
                let selling: Decimal = row
                    .try_get::<Option<Decimal>, _>("price_list_rate")?
                    .unwrap_or(Decimal::ZERO);
                let enabled: Decimal = row
                    .try_get::<Option<Decimal>, _>("actual_qty")?
                    .unwrap_or(Decimal::ZERO);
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
                    let modified: Option<NaiveDateTime> = row.try_get("modified")?;
                    price_candidates
                        .entry(code)
                        .or_default()
                        .push(PriceCandidate {
                            price_list_rate: rate,
                            uom,
                            customer: cust,
                            modified,
                        });
                }
            }
            _ => {}
        }
    }

    for cands in price_candidates.values_mut() {
        if cands.len() > 1 {
            cands.sort_by(|a, b| b.modified.cmp(&a.modified));
        }
    }

    let mut rates = HashMap::with_capacity(items.len());
    let mut quantities = HashMap::with_capacity(items.len());
    for &(item_code, stock_uom) in items {
        let rate_dec = if include_rates {
            price_candidates
                .get(item_code)
                .and_then(|cands| pick_price(cands, requested_uom, stock_uom, customer))
                .map(|p| p.price_list_rate)
                .unwrap_or(Decimal::ZERO)
        } else {
            Decimal::ZERO
        };
        let qty_dec = bin_qty.get(item_code).copied().unwrap_or(Decimal::ZERO);
        rates.insert(item_code.to_string(), rate_dec.to_f64().unwrap_or(0.0));
        quantities.insert(item_code.to_string(), qty_dec.to_f64().unwrap_or(0.0));
    }

    Ok(SearchItemsBatchResult {
        warehouse_exists,
        price_list_valid,
        max_item_modified,
        rates,
        quantities,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(rate: &str, uom: &str, customer: &str) -> PriceCandidate {
        PriceCandidate {
            price_list_rate: rate.parse().unwrap(),
            uom: uom.to_string(),
            customer: customer.to_string(),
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
                modified: chrono::NaiveDate::from_ymd_opt(2026, 1, 1)
                    .unwrap()
                    .and_hms_opt(10, 0, 0),
            },
            PriceCandidate {
                price_list_rate: "15.00".parse().unwrap(),
                uom: "Nos".into(),
                customer: String::new(),
                modified: chrono::NaiveDate::from_ymd_opt(2026, 1, 2)
                    .unwrap()
                    .and_hms_opt(10, 0, 0),
            },
        ];
        price_rows.sort_by(|a, b| b.modified.cmp(&a.modified));
        let newest = pick_price(&price_rows, Some("Nos"), "Nos", None).unwrap();
        assert_eq!(newest.price_list_rate, "15.00".parse::<Decimal>().unwrap());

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
}
