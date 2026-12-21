use chrono::NaiveDate;
use serde_json::{Map, Value};
use sqlx::{MySql, Pool, Row};

use khitmee_proto::{EngineError, schema_catalog};

use crate::sql_batch::{raw_fetch_all_pool, row_i64, sql_in_str_list, sql_quote, sql_quote_date};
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
    customer: Option<String>,
    item_code: Option<String>,
    brand: Option<String>,
    item_group: Option<String>,
    sales_person: Option<String>,
    cost_center: Vec<String>,
    project: Vec<String>,
    accounting_dimensions: Vec<AccountingDimensionFilter>,
}

#[derive(Debug, Clone)]
struct AccountingDimension {
    fieldname: String,
    document_type: String,
    is_tree: bool,
}

#[derive(Debug, Clone)]
struct AccountingDimensionFilter {
    fieldname: String,
    document_type: String,
    is_tree: bool,
    values: Vec<String>,
}

fn dedupe_strings(values: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        if !out.iter().any(|existing| existing == &value) {
            out.push(value);
        }
    }
    out
}

fn scalar_filter_values(raw: &str, split_commas: bool) -> Vec<String> {
    if split_commas {
        raw.split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .collect()
    } else if raw.is_empty() {
        Vec::new()
    } else {
        vec![raw.to_string()]
    }
}

fn string_list_filter(map: &Map<String, Value>, key: &str, split_commas: bool) -> Vec<String> {
    fn array_values(items: &[Value]) -> Vec<String> {
        items
            .iter()
            .filter_map(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .collect()
    }

    let values = match map.get(key) {
        Some(Value::Array(items)) => array_values(items),
        Some(Value::String(raw)) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Array(items)) => array_values(&items),
            Ok(Value::String(parsed)) => scalar_filter_values(&parsed, split_commas),
            Ok(_) => Vec::new(),
            Err(_) => scalar_filter_values(raw, split_commas),
        },
        _ => Vec::new(),
    };
    dedupe_strings(values)
}

fn parse_preflight_filters(
    map: &Map<String, Value>,
    dimensions: &[AccountingDimension],
    report_name: &str,
) -> Option<FallbackPreflightFilters> {
    let company = get_filter_str(map, "company")?;
    let from_date = parse_iso_date(&get_filter_str(map, "from_date")?).ok()?;
    let to_date = parse_iso_date(&get_filter_str(map, "to_date")?).ok()?;
    let accounting_dimensions = dimensions
        .iter()
        .filter(|dimension| valid_column_name(&dimension.fieldname))
        .filter_map(|dimension| {
            let values = string_list_filter(map, &dimension.fieldname, false);
            (!values.is_empty()).then(|| AccountingDimensionFilter {
                fieldname: dimension.fieldname.clone(),
                document_type: dimension.document_type.clone(),
                is_tree: dimension.is_tree,
                values,
            })
        })
        .collect();
    let fast_report_filters = report_name == crate::authz::PROFIT_REPORT_NAME;
    Some(FallbackPreflightFilters {
        company,
        from_date,
        to_date,
        group_by: get_filter_str(map, "group_by").unwrap_or_default(),
        warehouse: get_filter_str(map, "warehouse"),
        sales_invoice: get_filter_str(map, "sales_invoice"),
        customer: fast_report_filters
            .then(|| get_filter_str(map, "customer"))
            .flatten(),
        item_code: get_filter_str(map, "item_code"),
        brand: fast_report_filters
            .then(|| get_filter_str(map, "brand"))
            .flatten(),
        item_group: get_filter_str(map, "item_group"),
        sales_person: get_filter_str(map, "sales_person"),
        cost_center: string_list_filter(map, "cost_center", true),
        project: string_list_filter(map, "project", false),
        accounting_dimensions,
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

fn valid_column_name(fieldname: &str) -> bool {
    let mut chars = fieldname.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn safe_doctype_table(doctype: &str) -> Option<String> {
    if doctype.is_empty() || doctype.contains('`') || doctype.contains('\0') {
        None
    } else {
        Some(format!("tab{doctype}"))
    }
}

fn in_condition(column_sql: &str, values: &[String]) -> String {
    const IN_CHUNK_SIZE: usize = 1000;
    let mut clauses = Vec::new();
    for chunk in values.chunks(IN_CHUNK_SIZE) {
        clauses.push(format!("{column_sql} IN ({})", quoted_list(chunk)));
    }
    if clauses.len() == 1 {
        clauses.pop().unwrap_or_default()
    } else {
        format!("({})", clauses.join(" OR "))
    }
}

#[derive(Debug)]
struct FallbackPreflightBranchSql {
    base: String,
    packed: String,
    returns: String,
}

fn build_fallback_preflight_branch_sql(
    filters: &FallbackPreflightFilters,
) -> FallbackPreflightBranchSql {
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
    if let Some(ref customer) = filters.customer {
        where_clauses.push(format!("`si`.`customer` = {}", sql_quote(customer)));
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
    if let Some(ref brand) = filters.brand {
        where_clauses.push(format!("`sii`.`brand` = {}", sql_quote(brand)));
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
        where_clauses.push(in_condition("`sii`.`project`", &filters.project));
    }
    for dimension in &filters.accounting_dimensions {
        let column = format!("`sii`.`{}`", dimension.fieldname);
        if dimension.is_tree
            && let Some(table) = safe_doctype_table(&dimension.document_type)
        {
            where_clauses.push(nested_set_condition(&table, &column, &dimension.values));
        } else {
            where_clauses.push(in_condition(&column, &dimension.values));
        }
    }

    let group_by = filters.group_by.to_ascii_lowercase();
    let mut group_joins = Vec::new();
    if group_by == "sales person" {
        group_joins
            .push("LEFT JOIN `tabSales Team` AS `st` ON `st`.`parent` = `si`.`name`".to_string());
    }
    if group_by == "payment term" {
        group_joins.push(
            "LEFT JOIN `tabPayment Schedule` AS `ps` ON `ps`.`parent` = `si`.`name` \
             AND `si`.`is_return` = 0"
                .to_string(),
        );
    }
    let group_join_sql = if group_joins.is_empty() {
        String::new()
    } else {
        format!("\n             {}", group_joins.join("\n             "))
    };

    let si_hint = if filters.sales_invoice.is_some() || filters.customer.is_some() {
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
    let tab_si = schema_catalog::TAB_SALES_INVOICE;
    let tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM;
    let tab_item = schema_catalog::TAB_ITEM;

    let base = format!(
        "SELECT `sii`.`name` AS `input_row` \
         FROM `{tab_si}` AS `si`{si_hint} \
         STRAIGHT_JOIN `{tab_sii}` AS `sii`{sii_hint} ON `sii`.`parent` = `si`.`name` \
         STRAIGHT_JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code`{group_join_sql} \
         WHERE {where_sql}"
    );
    let packed = format!(
        "SELECT `pi`.`name` AS `input_row` \
         FROM `{tab_si}` AS `si`{si_hint} \
         STRAIGHT_JOIN `{tab_sii}` AS `sii`{sii_hint} ON `sii`.`parent` = `si`.`name` \
         STRAIGHT_JOIN `tabPacked Item` AS `pi` ON `pi`.`parent` = `si`.`name` \
           AND `pi`.`parenttype` = 'Sales Invoice' \
           AND ((COALESCE(`pi`.`parent_detail_docname`, '') != '' AND `pi`.`parent_detail_docname` = `sii`.`name`) \
                OR (COALESCE(`pi`.`parent_detail_docname`, '') = '' AND `pi`.`parent_item` = `sii`.`item_code`)) \
           AND `pi`.`docstatus` = 1 \
         STRAIGHT_JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code` \
         WHERE {where_sql}"
    );
    let returns = format!(
        "SELECT `rii`.`name` AS `input_row` \
         FROM `{tab_si}` AS `ri`{si_hint} \
         STRAIGHT_JOIN `{tab_sii}` AS `rii` ON `rii`.`parent` = `ri`.`name` \
         WHERE `ri`.`company` = {co_q} \
           AND `ri`.`docstatus` = 1 \
           AND `ri`.`is_return` = 1 \
           AND `ri`.`posting_date` BETWEEN {from_q} AND {to_q} \
           AND COALESCE(`ri`.`return_against`, '') != '' \
           AND EXISTS ( \
             SELECT 1 \
             FROM `{tab_si}` AS `si` \
             STRAIGHT_JOIN `{tab_sii}` AS `sii`{sii_hint} ON `sii`.`parent` = `si`.`name` \
             STRAIGHT_JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code` \
             WHERE `si`.`name` = `ri`.`return_against` AND {where_sql} \
           )"
    );

    FallbackPreflightBranchSql {
        base,
        packed,
        returns,
    }
}

fn bounded_input_count_sql(branch_sql: &str, cap: i64) -> String {
    format!(
        "SELECT COUNT(*) AS `input_rows` \
         FROM ( \
           SELECT `input_row` FROM ( \
             {branch_sql} \
           ) AS `khitmee_detail_input` \
           LIMIT {cap} \
         ) AS `khitmee_bounded_detail_input`"
    )
}

#[cfg(test)]
fn build_fallback_preflight_sql(filters: &FallbackPreflightFilters, cap: i64) -> String {
    let branches = build_fallback_preflight_branch_sql(filters);
    format!(
        "SELECT COUNT(*) AS `input_rows` \
         FROM ( \
           SELECT `input_row` FROM ( \
             {} \
             UNION ALL \
             {} \
             UNION ALL \
             {} \
           ) AS `khitmee_detail_input` \
           LIMIT {cap} \
         ) AS `khitmee_bounded_detail_input`",
        branches.base, branches.packed, branches.returns
    )
}

async fn load_accounting_dimensions(
    pool: &Pool<MySql>,
) -> Result<Vec<AccountingDimension>, EngineError> {
    let rows = raw_fetch_all_pool(
        pool,
        "SELECT `ad`.`fieldname` AS `fieldname`, \
                `ad`.`document_type` AS `document_type`, \
                COALESCE(`dt`.`is_tree`, 0) AS `is_tree` \
         FROM `tabAccounting Dimension` AS `ad` \
         LEFT JOIN `tabDocType` AS `dt` ON `dt`.`name` = `ad`.`document_type` \
         WHERE `ad`.`disabled` = 0",
    )
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let fieldname = row.try_get::<String, _>("fieldname").unwrap_or_default();
            let document_type = row
                .try_get::<String, _>("document_type")
                .unwrap_or_default();
            valid_column_name(&fieldname).then(|| AccountingDimension {
                fieldname,
                document_type,
                is_tree: row_i64(&row, "is_tree") != 0,
            })
        })
        .collect())
}

async fn count_bounded_input_rows(
    pool: &Pool<MySql>,
    branch_sql: &str,
    cap: i64,
) -> Result<i64, EngineError> {
    let rows = raw_fetch_all_pool(pool, &bounded_input_count_sql(branch_sql, cap)).await?;
    Ok(rows
        .first()
        .map(|row| row_i64(row, "input_rows"))
        .unwrap_or(0))
}

async fn has_active_packed_items(pool: &Pool<MySql>) -> Result<bool, EngineError> {
    let rows = raw_fetch_all_pool(
        pool,
        "SELECT 1 AS `packed_item` FROM `tabPacked Item` \
         WHERE `parenttype` = 'Sales Invoice' AND `docstatus` = 1 LIMIT 1",
    )
    .await?;
    Ok(!rows.is_empty())
}

pub async fn preflight_gross_profit_fallback(
    pool: &Pool<MySql>,
    report_name: &str,
    filter_map: &Map<String, Value>,
) -> Result<GrossProfitFallbackPreflight, EngineError> {
    let dimensions = load_accounting_dimensions(pool).await?;
    let Some(filters) = parse_preflight_filters(filter_map, &dimensions, report_name) else {
        return Ok(GrossProfitFallbackPreflight::NotApplicable);
    };
    let budget = GROSS_PROFIT_FALLBACK_SYNC_ROW_BUDGET;
    let cap = budget + 1;
    let branches = build_fallback_preflight_branch_sql(&filters);

    let mut input_rows = count_bounded_input_rows(pool, &branches.base, cap).await?;
    if input_rows > budget {
        return Ok(GrossProfitFallbackPreflight::ExceedsBudget { input_rows, budget });
    }
    if input_rows == 0 {
        return Ok(GrossProfitFallbackPreflight::WithinBudget { input_rows });
    }

    if has_active_packed_items(pool).await? {
        input_rows += count_bounded_input_rows(pool, &branches.packed, cap - input_rows).await?;
        if input_rows > budget {
            return Ok(GrossProfitFallbackPreflight::ExceedsBudget { input_rows, budget });
        }
    }

    input_rows += count_bounded_input_rows(pool, &branches.returns, cap - input_rows).await?;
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
        let filters =
            parse_preflight_filters(&map, &[], crate::authz::STOCK_GROSS_PROFIT_REPORT_NAME)
                .unwrap();
        let sql = build_fallback_preflight_sql(&filters, 35_001);

        assert!(sql.contains("LIMIT 35001"));
        assert_eq!(sql.matches("UNION ALL").count(), 2);
        assert!(sql.contains("STRAIGHT_JOIN `tabPacked Item` AS `pi`"));
        assert!(sql.contains("SELECT `rii`.`name` AS `input_row`"));
        assert!(sql.contains("COALESCE(`ri`.`return_against`, '') != ''"));
        assert!(sql.contains("WHERE `si`.`name` = `ri`.`return_against` AND"));
        assert!(sql.contains("FROM `tabWarehouse` AS `parent`"));
        assert!(!sql.contains("`si`.`customer`"));
        assert!(!sql.contains("`sii`.`brand`"));
    }

    #[test]
    fn fallback_preflight_branches_are_independently_bounded() {
        let mut map = base_filters();
        map.insert("group_by".into(), json!("Sales Person"));
        let filters =
            parse_preflight_filters(&map, &[], crate::authz::STOCK_GROSS_PROFIT_REPORT_NAME)
                .unwrap();
        let branches = build_fallback_preflight_branch_sql(&filters);

        assert!(branches.base.contains("LEFT JOIN `tabSales Team` AS `st`"));
        assert!(!branches.base.contains("tabPacked Item"));
        assert!(
            branches
                .packed
                .contains("STRAIGHT_JOIN `tabPacked Item` AS `pi`")
        );
        assert!(
            !branches
                .packed
                .contains("LEFT JOIN `tabSales Team` AS `st`")
        );
        assert!(
            branches
                .returns
                .contains("COALESCE(`ri`.`return_against`, '') != ''")
        );
        assert!(!branches.returns.contains("tabPacked Item"));

        let bounded = bounded_input_count_sql(&branches.base, 101);
        assert!(bounded.contains("LIMIT 101"));
        assert!(bounded.contains("SELECT COUNT(*) AS `input_rows`"));
    }

    #[test]
    fn fallback_preflight_applies_fast_customer_and_brand_filters() {
        let mut map = base_filters();
        map.insert("customer".into(), json!("CUST-1"));
        map.insert("brand".into(), json!("BRAND-1"));
        let filters = parse_preflight_filters(&map, &[], crate::authz::PROFIT_REPORT_NAME).unwrap();
        let sql = build_fallback_preflight_sql(&filters, 35_001);

        assert!(sql.contains("`si`.`customer` = 'CUST-1'"));
        assert!(sql.contains("`sii`.`brand` = 'BRAND-1'"));
        assert!(!sql.contains("FORCE INDEX (`khitmee_si_co_ds_ret_date`)"));
    }

    #[test]
    fn fallback_preflight_expands_sales_person_and_payment_term_only_in_base_rows() {
        for (group_by, needle) in [
            ("Sales Person", "LEFT JOIN `tabSales Team` AS `st`"),
            ("Payment Term", "LEFT JOIN `tabPayment Schedule` AS `ps`"),
        ] {
            let mut map = base_filters();
            map.insert("group_by".into(), json!(group_by));
            let filters =
                parse_preflight_filters(&map, &[], crate::authz::STOCK_GROSS_PROFIT_REPORT_NAME)
                    .unwrap();
            let sql = build_fallback_preflight_sql(&filters, 35_001);
            assert_eq!(sql.matches(needle).count(), 1, "{group_by}: {sql}");
            let join_pos = sql.find(needle).unwrap();
            let packed_pos = sql.find("SELECT `pi`.`name` AS `input_row`").unwrap();
            assert!(join_pos < packed_pos, "{group_by}: {sql}");
        }
    }

    #[test]
    fn fallback_preflight_applies_tree_and_multiselect_filters() {
        let mut map = base_filters();
        map.insert("item_group".into(), json!("Beverages"));
        map.insert("cost_center".into(), json!(["Main - KMD"]));
        map.insert("project".into(), json!("[\"Project A\", \"Project B\"]"));
        map.insert("sales_person".into(), json!("Sales Person A"));
        let filters =
            parse_preflight_filters(&map, &[], crate::authz::STOCK_GROSS_PROFIT_REPORT_NAME)
                .unwrap();
        let sql = build_fallback_preflight_sql(&filters, 35_001);

        assert!(sql.contains("FROM `tabItem Group` AS `parent`"));
        assert!(sql.contains("FROM `tabCost Center` AS `parent`"));
        assert!(sql.contains("`sii`.`project` IN ('Project A', 'Project B')"));
        assert!(sql.contains("EXISTS (SELECT 1 FROM `tabSales Team` AS `st_f`"));
    }

    #[test]
    fn fallback_preflight_applies_accounting_dimensions() {
        let dimensions = vec![
            AccountingDimension {
                fieldname: "branch".to_string(),
                document_type: "Branch".to_string(),
                is_tree: true,
            },
            AccountingDimension {
                fieldname: "region".to_string(),
                document_type: "Region".to_string(),
                is_tree: false,
            },
            AccountingDimension {
                fieldname: "bad-field".to_string(),
                document_type: "Branch".to_string(),
                is_tree: false,
            },
        ];
        let mut map = base_filters();
        map.insert("branch".into(), json!(["Branch Root"]));
        map.insert("region".into(), json!("[\"North\", \"South\"]"));
        map.insert("bad-field".into(), json!("invalid"));
        let filters = parse_preflight_filters(
            &map,
            &dimensions,
            crate::authz::STOCK_GROSS_PROFIT_REPORT_NAME,
        )
        .unwrap();
        let sql = build_fallback_preflight_sql(&filters, 35_001);

        assert!(sql.contains("`sii`.`branch` IN ("));
        assert!(sql.contains("FROM `tabBranch` AS `parent`"));
        assert!(sql.contains("`sii`.`region` IN ('North', 'South')"));
        assert!(!sql.contains("`sii`.`bad-field`"));
    }
}
