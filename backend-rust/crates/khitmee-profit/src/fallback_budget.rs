use chrono::NaiveDate;
use serde_json::{Map, Value};
use sqlx::{MySql, Pool};

use khitmee_proto::{EngineError, schema_catalog};

use crate::sql_batch::{
    raw_fetch_all_pool, row_i64, sql_in_str_list, sql_quote, sql_quote_date,
};
use crate::summary::{get_filter_str, parse_iso_date};

pub const GROSS_PROFIT_FALLBACK_SYNC_ROW_BUDGET: i64 = 35_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrossProfitFallbackPreflight {
    NotApplicable,
    WithinBudget { input_rows: i64 },
    ExceedsBudget { input_rows: i64, budget: i64 },
}

#[derive(Debug)]
struct FallbackPreflightFilters {
    company: String,
    from_date: NaiveDate,
    to_date: NaiveDate,
    group_by: String,
    warehouse: Option<String>,
    sales_invoice: Option<String>,
    item_code: Option<String>,
    item_group: Option<String>,
    sales_person: Option<String>,
    cost_center: Vec<String>,
    project: Vec<String>,
}

fn string_list_filter(map: &Map<String, Value>, key: &str) -> Vec<String> {
    fn array_values(items: &[Value]) -> Vec<String> {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .collect()
    }

    match map.get(key) {
        Some(Value::Array(items)) => array_values(items),
        Some(Value::String(raw)) => {
            if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) {
                return array_values(&items);
            }
            raw.split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
                .collect()
        }
        _ => Vec::new(),
    }
}

fn parse_preflight_filters(map: &Map<String, Value>) -> Option<FallbackPreflightFilters> {
    let company = get_filter_str(map, "company")?;
    let from_date = parse_iso_date(&get_filter_str(map, "from_date")?).ok()?;
    let to_date = parse_iso_date(&get_filter_str(map, "to_date")?).ok()?;
    Some(FallbackPreflightFilters {
        company,
        from_date,
        to_date,
        group_by: get_filter_str(map, "group_by").unwrap_or_default(),
        warehouse: get_filter_str(map, "warehouse"),
        sales_invoice: get_filter_str(map, "sales_invoice"),
        item_code: get_filter_str(map, "item_code"),
        item_group: get_filter_str(map, "item_group"),
        sales_person: get_filter_str(map, "sales_person"),
        cost_center: string_list_filter(map, "cost_center"),
        project: string_list_filter(map, "project"),
    })
}

fn quoted_list(values: &[String]) -> String {
    let refs: Vec<&str> = values.iter().map(String::as_str).collect();
    sql_in_str_list(&refs)
}

fn nested_set_condition(table: &str, column_sql: &str, values: &[String]) -> String {
    format!(
        "{column_sql} IN ( \
            SELECT `child`.`name` FROM `{table}` AS `parent` \
            INNER JOIN `{table}` AS `child` \
              ON `child`.`lft` >= `parent`.`lft` AND `child`.`rgt` <= `parent`.`rgt` \
            WHERE `parent`.`name` IN ({}) \
        )",
        quoted_list(values)
    )
}

fn build_fallback_preflight_sql(filters: &FallbackPreflightFilters, cap: i64) -> String {
    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);
    let mut where_clauses = vec![
        format!("`si`.`company` = {co_q}"),
        "`si`.`docstatus` = 1".to_string(),
        "`si`.`is_return` IN (0, 1)".to_string(),
        "`si`.`is_opening` != 'Yes'".to_string(),
        format!("`si`.`posting_date` BETWEEN {from_q} AND {to_q}"),
    ];

    if let Some(ref sales_invoice) = filters.sales_invoice {
        let si_q = sql_quote(sales_invoice);
        where_clauses.push(format!(
            "(`si`.`name` = {si_q} OR `si`.`return_against` = {si_q})"
        ));
    }
    if let Some(ref warehouse) = filters.warehouse {
        where_clauses.push(nested_set_condition(
            schema_catalog::TAB_WAREHOUSE,
            "`sii`.`warehouse`",
            &[warehouse.clone()],
        ));
    }
    if let Some(ref item_code) = filters.item_code {
        where_clauses.push(format!("`sii`.`item_code` = {}", sql_quote(item_code)));
    }
    if let Some(ref item_group) = filters.item_group {
        where_clauses.push(nested_set_condition(
            "tabItem Group",
            "`item`.`item_group`",
            &[item_group.clone()],
        ));
    }
    if let Some(ref sales_person) = filters.sales_person {
        where_clauses.push(format!(
            "EXISTS (SELECT 1 FROM `tabSales Team` AS `st_f` \
             WHERE `st_f`.`parent` = `si`.`name` \
               AND `st_f`.`sales_person` = {})",
            sql_quote(sales_person)
        ));
    }
    if !filters.cost_center.is_empty() {
        where_clauses.push(nested_set_condition(
            "tabCost Center",
            "`sii`.`cost_center`",
            &filters.cost_center,
        ));
    }
    if !filters.project.is_empty() {
        where_clauses.push(format!(
            "`sii`.`project` IN ({})",
            quoted_list(&filters.project)
        ));
    }

    let group_by = filters.group_by.to_ascii_lowercase();
    let mut group_joins = Vec::new();
    if group_by == "sales person" {
        group_joins.push(
            "LEFT JOIN `tabSales Team` AS `st` ON `st`.`parent` = `si`.`name`".to_string(),
        );
    }
    if group_by == "payment term" {
        group_joins.push(
            "LEFT JOIN `tabPayment Schedule` AS `ps` ON `ps`.`parent` = `si`.`name` \
             AND `ps`.`parenttype` = 'Sales Invoice' AND `si`.`is_return` = 0"
                .to_string(),
        );
    }
    let group_join_sql = if group_joins.is_empty() {
        String::new()
    } else {
        format!("\n             {}", group_joins.join("\n             "))
    };

    let si_hint = if filters.sales_invoice.is_some() {
        ""
    } else {
        " FORCE INDEX (`khitmee_si_co_ds_ret_date`)"
    };
    let sii_hint = if filters.warehouse.is_some() && filters.item_code.is_none() {
        " FORCE INDEX (`khitmee_sii_parent_warehouse`)"
    } else {
        ""
    };
    let where_sql = where_clauses.join(" AND ");

    format!(
        "SELECT COUNT(*) AS `input_rows` \
         FROM ( \
           SELECT `input_row` FROM ( \
             SELECT `sii`.`name` AS `input_row` \
             FROM `{tab_si}` AS `si`{si_hint} \
             STRAIGHT_JOIN `{tab_sii}` AS `sii`{sii_hint} ON `sii`.`parent` = `si`.`name` \
             STRAIGHT_JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code`{group_join_sql} \
             WHERE {where_sql} \
             UNION ALL \
             SELECT `pi`.`name` AS `input_row` \
             FROM `{tab_si}` AS `si`{si_hint} \
             STRAIGHT_JOIN `{tab_sii}` AS `sii`{sii_hint} ON `sii`.`parent` = `si`.`name` \
             STRAIGHT_JOIN `tabPacked Item` AS `pi` ON `pi`.`parent` = `si`.`name` \
               AND `pi`.`parenttype` = 'Sales Invoice' \
               AND `pi`.`parent_item` = `sii`.`item_code` \
               AND `pi`.`docstatus` = 1 \
             STRAIGHT_JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code`{group_join_sql} \
             WHERE {where_sql} \
           ) AS `khitmee_detail_input` \
           LIMIT {cap} \
         ) AS `khitmee_bounded_detail_input`",
        tab_si = schema_catalog::TAB_SALES_INVOICE,
        tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM,
        tab_item = schema_catalog::TAB_ITEM,
    )
}

pub async fn preflight_gross_profit_fallback(
    pool: &Pool<MySql>,
    filter_map: &Map<String, Value>,
) -> Result<GrossProfitFallbackPreflight, EngineError> {
    let Some(filters) = parse_preflight_filters(filter_map) else {
        return Ok(GrossProfitFallbackPreflight::NotApplicable);
    };
    let budget = GROSS_PROFIT_FALLBACK_SYNC_ROW_BUDGET;
    let sql = build_fallback_preflight_sql(&filters, budget + 1);
    let rows = raw_fetch_all_pool(pool, &sql).await?;
    let input_rows = rows
        .first()
        .map(|row| row_i64(row, "input_rows"))
        .unwrap_or(0);
    if input_rows > budget {
        Ok(GrossProfitFallbackPreflight::ExceedsBudget { input_rows, budget })
    } else {
        Ok(GrossProfitFallbackPreflight::WithinBudget { input_rows })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_filters() -> Map<String, Value> {
        let mut filters = Map::new();
        filters.insert("company".into(), json!("Khit Me Distribution"));
        filters.insert("from_date".into(), json!("2026-11-15"));
        filters.insert("to_date".into(), json!("2026-12-15"));
        filters.insert("group_by".into(), json!("Warehouse"));
        filters
    }

    #[test]
    fn fallback_preflight_is_bounded_and_ignores_stock_inert_customer_brand() {
        let mut map = base_filters();
        map.insert("warehouse".into(), json!("Shop 1 - KMD"));
        map.insert("customer".into(), json!("KM-CUST-0001"));
        map.insert("brand".into(), json!("Angkor Best"));
        let filters = parse_preflight_filters(&map).unwrap();
        let sql = build_fallback_preflight_sql(&filters, 35_001);

        assert!(sql.contains("LIMIT 35001"));
        assert!(sql.contains("UNION ALL"));
        assert!(sql.contains("STRAIGHT_JOIN `tabPacked Item` AS `pi`"));
        assert!(sql.contains("FROM `tabWarehouse` AS `parent`"));
        assert!(!sql.contains("`si`.`customer`"));
        assert!(!sql.contains("`sii`.`brand`"));
    }

    #[test]
    fn fallback_preflight_expands_sales_person_and_payment_term_in_base_and_packed_rows() {
        for (group_by, needle) in [
            ("Sales Person", "LEFT JOIN `tabSales Team` AS `st`"),
            ("Payment Term", "LEFT JOIN `tabPayment Schedule` AS `ps`"),
        ] {
            let mut map = base_filters();
            map.insert("group_by".into(), json!(group_by));
            let filters = parse_preflight_filters(&map).unwrap();
            let sql = build_fallback_preflight_sql(&filters, 35_001);
            assert_eq!(sql.matches(needle).count(), 2, "{group_by}: {sql}");
        }
    }

    #[test]
    fn fallback_preflight_applies_tree_and_multiselect_filters() {
        let mut map = base_filters();
        map.insert("item_group".into(), json!("Beverages"));
        map.insert("cost_center".into(), json!(["Main - KMD"]));
        map.insert("project".into(), json!("[\"Project A\", \"Project B\"]"));
        map.insert("sales_person".into(), json!("Sales Person A"));
        let filters = parse_preflight_filters(&map).unwrap();
        let sql = build_fallback_preflight_sql(&filters, 35_001);

        assert!(sql.contains("FROM `tabItem Group` AS `parent`"));
        assert!(sql.contains("FROM `tabCost Center` AS `parent`"));
        assert!(sql.contains("`sii`.`project` IN ('Project A', 'Project B')"));
        assert!(sql.contains("EXISTS (SELECT 1 FROM `tabSales Team` AS `st_f`"));
    }
}
