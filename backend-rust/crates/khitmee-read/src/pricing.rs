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
use sqlx::{FromRow, MySqlPool, QueryBuilder};

const SQL_IN_BATCH_SIZE: usize = 500;

#[derive(Debug, Clone)]
pub struct PriceCandidate {
    pub price_list_rate: Decimal,
    pub uom: String,
    pub customer: String,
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

    let customer_specific: Vec<&PriceCandidate> = if let Some(cust) = customer_trimmed {
        candidates
            .iter()
            .filter(|row| row.customer == cust)
            .collect()
    } else {
        Vec::new()
    };

    let pool: Vec<&PriceCandidate> = if !customer_specific.is_empty() {
        customer_specific
    } else {
        candidates
            .iter()
            .filter(|row| row.customer.is_empty())
            .collect()
    };

    let mut uom_order: Vec<&str> = Vec::with_capacity(2);
    if let Some(req_u) = requested_uom.map(str::trim).filter(|u| !u.is_empty()) {
        uom_order.push(req_u);
    }
    let stock_u = stock_uom.trim();
    if !stock_u.is_empty() && !uom_order.contains(&stock_u) {
        uom_order.push(stock_u);
    }

    for target_uom in uom_order {
        if let Some(&found) = pool.iter().find(|row| row.uom == target_uom) {
            return Some(found);
        }
    }

    pool.into_iter().find(|row| row.uom.is_empty())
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

/// Execute warehouse validation + optional price list validation + optional DB watermark
/// (only when Redis version validation is unavailable — avoids unindexed `tabItem.modified`
/// full table scan on warm Redis-backed requests!) + live `tabItem Price` + live `tabBin`
/// in **ONE SINGLE MariaDB roundtrip**.
pub async fn fetch_search_items_combined_batch(
    pool: &MySqlPool,
    items: &[(String, String)], // (item_code, stock_uom), max 25 items
    warehouse: &str,
    price_list: Option<&str>,
    include_rates: bool,
    customer: Option<&str>,
    requested_uom: Option<&str>,
    include_db_watermark: bool,
) -> Result<SearchItemsBatchResult, EngineError> {
    let mut qb = QueryBuilder::new(
        "SELECT 'wh' AS row_kind, name AS item_code, \
         CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
         CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, \
         CAST(NULL AS DECIMAL(21,9)) AS actual_qty, \
         CAST(NULL AS DATETIME(6)) AS modified \
         FROM `tabWarehouse` WHERE name = ",
    );
    qb.push_bind(warehouse);

    if include_db_watermark {
        qb.push(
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
        qb.push(
            " UNION ALL \
             SELECT 'pl' AS row_kind, name AS item_code, \
             CAST(selling AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, \
             CAST(enabled AS DECIMAL(21,9)) AS actual_qty, \
             CAST(NULL AS DATETIME(6)) AS modified \
             FROM `tabPrice List` WHERE name = ",
        );
        qb.push_bind(pl);
    }

    if !items.is_empty() {
        if include_rates {
            let pl = price_list.unwrap_or("");
            let customer_bind = customer.map(str::trim).unwrap_or("");
            qb.push(
                " UNION ALL \
                 SELECT 'price' AS row_kind, item_code, price_list_rate, uom, customer, \
                 CAST(NULL AS DECIMAL(21,9)) AS actual_qty, modified \
                 FROM `tabItem Price` \
                 WHERE price_list = ",
            );
            qb.push_bind(pl);
            qb.push(" AND selling = 1 AND item_code IN (");
            {
                let mut separated = qb.separated(", ");
                for (code, _) in items {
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
            qb.push(")");
        }

        qb.push(
            " UNION ALL \
             SELECT 'bin' AS row_kind, item_code, \
             CAST(NULL AS DECIMAL(21,9)) AS price_list_rate, \
             CAST(NULL AS CHAR(140)) AS uom, CAST(NULL AS CHAR(140)) AS customer, actual_qty, \
             CAST(NULL AS DATETIME(6)) AS modified \
             FROM `tabBin` WHERE warehouse = ",
        );
        qb.push_bind(warehouse);
        qb.push(" AND item_code IN (");
        {
            let mut separated = qb.separated(", ");
            for (code, _) in items {
                separated.push_bind(code.as_str());
            }
        }
        qb.push(")");
    }

    qb.push(" ORDER BY modified DESC");

    let combined: Vec<CombinedPriceBinRow> = qb.build_query_as().fetch_all(pool).await?;

    let mut warehouse_exists = false;
    let mut price_list_valid = !include_rates;
    let mut max_item_modified: Option<NaiveDateTime> = None;
    let mut price_candidates: HashMap<String, Vec<PriceCandidate>> = HashMap::new();
    let mut bin_qty: HashMap<String, Decimal> = HashMap::new();

    for entry in combined {
        match entry.row_kind.as_str() {
            "wh" => {
                warehouse_exists = true;
            }
            "wm" => {
                max_item_modified = entry.modified;
            }
            "pl" => {
                let selling = entry.price_list_rate.unwrap_or(Decimal::ZERO) != Decimal::ZERO;
                let enabled = entry.actual_qty.unwrap_or(Decimal::ZERO) != Decimal::ZERO;
                price_list_valid = selling && enabled;
            }
            "bin" => {
                if let Some(code) = entry.item_code {
                    bin_qty.insert(code, entry.actual_qty.unwrap_or(Decimal::ZERO));
                }
            }
            "price" => {
                if let Some(code) = entry.item_code {
                    price_candidates
                        .entry(code)
                        .or_default()
                        .push(PriceCandidate {
                            price_list_rate: entry.price_list_rate.unwrap_or(Decimal::ZERO),
                            uom: entry.uom.unwrap_or_default(),
                            customer: entry.customer.unwrap_or_default(),
                        });
                }
            }
            _ => {}
        }
    }

    let mut rates = HashMap::with_capacity(items.len());
    let mut quantities = HashMap::with_capacity(items.len());
    for (item_code, stock_uom) in items {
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
        rates.insert(item_code.clone(), rate_dec.to_f64().unwrap_or(0.0));
        quantities.insert(item_code.clone(), qty_dec.to_f64().unwrap_or(0.0));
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
    }
}
