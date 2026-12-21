use std::collections::{HashMap, HashSet};
use std::time::Instant;

use chrono::{Datelike, Days, NaiveDate};
use futures_util::TryStreamExt;
use khitmee_proto::wire::{QueryReportRequest, QueryReportResponse};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, RoundingMethod,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Map, Value};
use sqlx::mysql::MySqlRow;
use sqlx::{Executor, MySql, MySqlConnection, Pool, Row};

use crate::rounding::flt;
use crate::sql_batch::{raw_fetch_all_conn, row_i64, sql_quote, sql_quote_date};
use crate::stock_balance::{
    begin_repeatable_read_ro, doctype_grants, filter_string, json_float, link_titles_may_apply,
    parse_cint, py_truthy, string_opt, string_val,
};

pub const PNL_REPORT_NAME: &str = "Profit and Loss Statement";
pub const BALANCE_SHEET_REPORT_NAME: &str = "Balance Sheet";
pub const CASH_FLOW_REPORT_NAME: &str = "Cash Flow";

const OTHER_BALANCE_SHEET_ACCOUNTS: &str = "Other Balance Sheet Accounts";
const FS_LINK_DOCTYPES: &[&str] = &["Account", "Currency"];
const MONTH_ABBRS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const GL_PERMISSION_QUERY_SCRIPT_SQL: &str = "SELECT COUNT(*) FROM `tabServer Script`          WHERE `disabled` = 0 AND `script_type` = 'Permission Query'            AND `reference_doctype` IN ('GL Entry', 'Account')";

const BS_ACCOUNT_CLOSING_BALANCE_PROBE_SQL: &str = "SELECT COUNT(*) FROM `tabPeriod Closing Voucher` WHERE `docstatus` = 1 AND `company` = ? AND `period_end_date` < ?";

fn default_finance_book_fallback_required(
    filter_map: &Map<String, Value>,
    default_finance_book: Option<&str>,
) -> bool {
    py_truthy(filter_map.get("include_default_book_entries"))
        && default_finance_book.is_some_and(|fb| !fb.is_empty())
}

fn balance_sheet_pcv_fallback_required(
    ignore_account_closing_balance: bool,
    pcv_count: i64,
) -> bool {
    !ignore_account_closing_balance && pcv_count > 0
}

const UNSUPPORTED_FILTER_KEYS: &[&str] = &[
    "cost_center",
    "project",
    "finance_book",
    "presentation_currency",
    "report_template",
    "group_by_dimension",
    "accumulated_in_group_company",
    "prepared_report_name",
    "custom_columns",
    "js_filters",
    "translate_data",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKind {
    ProfitAndLoss,
    BalanceSheet,
    CashFlow,
}

impl StatementKind {
    pub fn from_report_name(report_name: &str) -> Option<Self> {
        match report_name {
            PNL_REPORT_NAME => Some(Self::ProfitAndLoss),
            BALANCE_SHEET_REPORT_NAME => Some(Self::BalanceSheet),
            CASH_FLOW_REPORT_NAME => Some(Self::CashFlow),
            _ => None,
        }
    }

    pub fn report_name(self) -> &'static str {
        match self {
            Self::ProfitAndLoss => PNL_REPORT_NAME,
            Self::BalanceSheet => BALANCE_SHEET_REPORT_NAME,
            Self::CashFlow => CASH_FLOW_REPORT_NAME,
        }
    }
}

pub fn is_financial_statement_report(report_name: &str) -> bool {
    StatementKind::from_report_name(report_name).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterBasedOn {
    FiscalYear,
    DateRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Periodicity {
    Monthly,
    Quarterly,
    HalfYearly,
    Yearly,
}

impl Periodicity {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "Monthly" => Some(Self::Monthly),
            "Quarterly" => Some(Self::Quarterly),
            "Half-Yearly" => Some(Self::HalfYearly),
            "Yearly" => Some(Self::Yearly),
            _ => None,
        }
    }

    fn months(self) -> i32 {
        match self {
            Self::Yearly => 12,
            Self::HalfYearly => 6,
            Self::Quarterly => 3,
            Self::Monthly => 1,
        }
    }
}

#[derive(Debug, Clone)]
struct FsFilters {
    company: String,
    filter_based_on: FilterBasedOn,
    from_fiscal_year: Option<String>,
    to_fiscal_year: Option<String>,
    period_start_date: Option<NaiveDate>,
    period_end_date: Option<NaiveDate>,
    periodicity: Periodicity,
    accumulated_values: bool,
    show_zero_values: bool,
    show_opening_and_closing_balance: bool,
}

#[derive(Debug, Clone)]
struct ReportMeta {
    ref_doctype: String,
    report_type: String,
    prepared_report: bool,
    add_total_row: i64,
    disabled: bool,
    snapshot_report: bool,
    custom_json: Option<String>,
}

#[derive(Debug, Clone)]
struct FiscalYearRow {
    name: String,
    year_start_date: NaiveDate,
    year_end_date: NaiveDate,
}

#[derive(Debug, Clone)]
struct PeriodBucket {
    from_date: NaiveDate,
    to_date: NaiveDate,
    to_date_fiscal_year: String,
    key: String,
    label: String,
    year_start_date: NaiveDate,
    year_end_date: NaiveDate,
}

const SHORT_WINDOW_INDEX_MAX_DAYS: i64 = 62;

#[derive(Debug, Clone)]
struct AccountRow {
    name: String,
    account_number: Option<String>,
    parent_account: Option<String>,
    lft: i64,
    rgt: i64,
    account_name: String,
    include_in_gross: i64,
    account_type: Option<String>,
    is_group: i64,
    indent: usize,
    period_values: HashMap<String, f64>,
    opening_balance: f64,
}

#[derive(Debug, Clone)]
struct GlBucketRow {
    account: String,
    bucket: i32,
    fiscal_year: String,
    is_cancelled: i64,
    is_pcv: i64,
    open_state: i64,
    sum_debit: Decimal,
    sum_credit: Decimal,
}

#[derive(Debug, Clone, Default)]
struct FsAccountAccum {
    period_values: HashMap<String, f64>,
    opening_balance: f64,
}

fn decimal_exact_val(row: &MySqlRow, col: &str) -> Decimal {
    if let Ok(value) = row.try_get::<Option<Decimal>, _>(col) {
        return value.unwrap_or(Decimal::ZERO);
    }
    row.try_get::<Option<f64>, _>(col)
        .ok()
        .flatten()
        .and_then(Decimal::from_f64_retain)
        .unwrap_or(Decimal::ZERO)
}

#[derive(Debug, Clone, Copy)]
struct NumericSettings {
    float_precision: i32,
    rounding_method: RoundingMethod,
}

#[derive(Debug, Clone, Copy)]
struct AccountsSettings {
    ignore_account_closing_balance: bool,
    ignore_is_opening_check_for_reporting: bool,
}

#[derive(Debug, Clone, Copy)]
enum CfAmount {
    Zero,
    Float(f64),
}

impl CfAmount {
    fn as_f64(self) -> f64 {
        match self {
            Self::Zero => 0.0,
            Self::Float(v) => v,
        }
    }

    fn to_json(self) -> Value {
        match self {
            Self::Zero => Value::from(0),
            Self::Float(v) => json_float(v),
        }
    }
}

fn parse_fs_filters(kind: StatementKind, filter_map: &Map<String, Value>) -> Option<FsFilters> {
    for key in UNSUPPORTED_FILTER_KEYS {
        if py_truthy(filter_map.get(*key)) {
            return None;
        }
    }
    for (key, value) in filter_map {
        let known = matches!(
            key.as_str(),
            "company"
                | "filter_based_on"
                | "from_fiscal_year"
                | "to_fiscal_year"
                | "period_start_date"
                | "period_end_date"
                | "periodicity"
                | "accumulated_values"
                | "include_default_book_entries"
                | "selected_view"
                | "show_zero_values"
        ) || (kind == StatementKind::BalanceSheet
            && key == "ignore_account_closing_balance")
            || (kind == StatementKind::CashFlow && key == "show_opening_and_closing_balance")
            || UNSUPPORTED_FILTER_KEYS.contains(&key.as_str());
        if !known && py_truthy(Some(value)) {
            return None;
        }
    }

    let company = filter_string(filter_map, "company")?;
    let filter_based_on = match filter_string(filter_map, "filter_based_on")?.as_str() {
        "Fiscal Year" => FilterBasedOn::FiscalYear,
        "Date Range" => FilterBasedOn::DateRange,
        _ => return None,
    };
    let periodicity = Periodicity::parse(&filter_string(filter_map, "periodicity")?)?;

    match filter_map.get("selected_view") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() || s == "Report" => {}
        _ => return None,
    }

    let (from_fiscal_year, to_fiscal_year, period_start_date, period_end_date) =
        match filter_based_on {
            FilterBasedOn::FiscalYear => {
                let from_fy = filter_string(filter_map, "from_fiscal_year")?;
                let to_fy = filter_string(filter_map, "to_fiscal_year")?;
                (Some(from_fy), Some(to_fy), None, None)
            }
            FilterBasedOn::DateRange => {
                let start_raw = filter_string(filter_map, "period_start_date")?;
                let end_raw = filter_string(filter_map, "period_end_date")?;
                let start = NaiveDate::parse_from_str(&start_raw, "%Y-%m-%d").ok()?;
                let end = NaiveDate::parse_from_str(&end_raw, "%Y-%m-%d").ok()?;
                if start > end {
                    return None;
                }
                (None, None, Some(start), Some(end))
            }
        };

    Some(FsFilters {
        company,
        filter_based_on,
        from_fiscal_year,
        to_fiscal_year,
        period_start_date,
        period_end_date,
        periodicity,
        accumulated_values: py_truthy(filter_map.get("accumulated_values")),
        show_zero_values: py_truthy(filter_map.get("show_zero_values")),
        show_opening_and_closing_balance: kind == StatementKind::CashFlow
            && py_truthy(filter_map.get("show_opening_and_closing_balance")),
    })
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn add_months(date: NaiveDate, months: i32) -> Option<NaiveDate> {
    let total = (date.year() * 12 + (date.month() as i32 - 1)) + months;
    let new_year = total.div_euclid(12);
    let new_month = (total.rem_euclid(12) + 1) as u32;
    let new_day = date.day().min(days_in_month(new_year, new_month));
    NaiveDate::from_ymd_opt(new_year, new_month, new_day)
}

fn first_day_of_month(date: NaiveDate) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1)
}

fn month_abbr(month: u32) -> &'static str {
    MONTH_ABBRS
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan")
}

fn format_mmm_yyyy(date: NaiveDate) -> String {
    format!("{} {:04}", month_abbr(date.month()), date.year())
}

fn format_mmm_yy(date: NaiveDate) -> String {
    format!(
        "{} {:02}",
        month_abbr(date.month()),
        date.year().rem_euclid(100)
    )
}

fn format_yyyy(date: NaiveDate) -> String {
    format!("{:04}", date.year())
}

fn format_period_key(date: NaiveDate) -> String {
    format!(
        "{}_{:04}",
        month_abbr(date.month()).to_ascii_lowercase(),
        date.year()
    )
}

fn get_months(start_date: NaiveDate, end_date: NaiveDate) -> i32 {
    (12 * end_date.year() + end_date.month() as i32)
        - (12 * start_date.year() + start_date.month() as i32)
        + 1
}

fn get_label(periodicity: Periodicity, from_date: NaiveDate, to_date: NaiveDate) -> String {
    if periodicity == Periodicity::Yearly {
        let from_y = format_yyyy(from_date);
        let to_y = format_yyyy(to_date);
        if from_y == to_y {
            from_y
        } else {
            format!("{from_y}-{to_y}")
        }
    } else {
        format!("{}-{}", format_mmm_yy(from_date), format_mmm_yy(to_date))
    }
}

fn find_fiscal_year<'a>(
    fiscal_years: &'a [FiscalYearRow],
    date: NaiveDate,
) -> Option<&'a FiscalYearRow> {
    fiscal_years
        .iter()
        .find(|fy| fy.year_start_date <= date && fy.year_end_date >= date)
}

fn build_period_list(
    year_start_date: NaiveDate,
    year_end_date: NaiveDate,
    filter_based_on: FilterBasedOn,
    periodicity: Periodicity,
    label_accumulated_values: bool,
    fiscal_years: &[FiscalYearRow],
) -> Option<Vec<PeriodBucket>> {
    if year_end_date < year_start_date {
        return None;
    }
    let months_to_add = periodicity.months();
    let months = get_months(year_start_date, year_end_date);
    if months <= 0 {
        return None;
    }
    let iterations = ((months as f64) / (months_to_add as f64)).ceil() as usize;
    let mut start_date = year_start_date;
    let mut periods = Vec::with_capacity(iterations);
    let mut seen_keys = HashSet::with_capacity(iterations);

    for i in 0..iterations {
        let next_start = if i == 0 && filter_based_on == FilterBasedOn::DateRange {
            add_months(first_day_of_month(start_date)?, months_to_add)?
        } else {
            add_months(start_date, months_to_add)?
        };
        let raw_to_date = next_start.checked_sub_days(Days::new(1))?;
        let to_date = if raw_to_date <= year_end_date {
            raw_to_date
        } else {
            year_end_date
        };
        let to_fy = find_fiscal_year(fiscal_years, to_date)?;
        let from_fy = find_fiscal_year(fiscal_years, start_date)?;

        let key = format_period_key(to_date).replace([' ', '-'], "_");
        if !seen_keys.insert(key.clone()) {
            return None;
        }
        let label = if periodicity == Periodicity::Monthly && !label_accumulated_values {
            format_mmm_yyyy(to_date)
        } else if !label_accumulated_values {
            get_label(periodicity, start_date, to_date)
        } else {
            let label_start = from_fy.year_start_date.max(year_start_date);
            get_label(periodicity, label_start, to_date)
        };

        periods.push(PeriodBucket {
            from_date: start_date,
            to_date,
            to_date_fiscal_year: to_fy.name.clone(),
            key,
            label,
            year_start_date,
            year_end_date,
        });

        start_date = next_start;
        if to_date == year_end_date {
            break;
        }
    }

    if periods.is_empty() {
        return None;
    }
    for pair in periods.windows(2) {
        let expected_next = pair[0].to_date.checked_add_days(Days::new(1))?;
        if pair[1].from_date != expected_next {
            return None;
        }
    }
    if periods.first()?.from_date != year_start_date || periods.last()?.to_date != year_end_date {
        return None;
    }
    Some(periods)
}

fn period_keys_for_total(period_list: &[PeriodBucket], accumulated_values: bool) -> Vec<String> {
    if period_list.is_empty() {
        return Vec::new();
    }
    if accumulated_values {
        return vec![period_list[period_list.len() - 1].key.clone()];
    }
    period_list.iter().map(|p| p.key.clone()).collect()
}

fn cf_total_keys(period_list: &[PeriodBucket], accumulated_values: bool) -> Vec<String> {
    if !accumulated_values {
        return period_keys_for_total(period_list, false);
    }
    let mut order: Vec<String> = Vec::new();
    let mut last_by_fy: HashMap<String, String> = HashMap::new();
    for p in period_list {
        if !last_by_fy.contains_key(&p.to_date_fiscal_year) {
            order.push(p.to_date_fiscal_year.clone());
        }
        last_by_fy.insert(p.to_date_fiscal_year.clone(), p.key.clone());
    }
    order
        .into_iter()
        .filter_map(|fy| last_by_fy.remove(&fy))
        .collect()
}

fn leading_word_is_digits(text: &str) -> bool {
    let first = text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or("");
    !first.is_empty() && first.chars().all(|c| c.is_ascii_digit())
}

fn ordered_dfs_accounts(
    raw_accounts: Vec<AccountRow>,
) -> Option<(Vec<AccountRow>, HashMap<String, String>)> {
    let mut accounts_by_name: HashMap<String, AccountRow> =
        HashMap::with_capacity(raw_accounts.len());
    let mut parent_children_names: HashMap<Option<String>, Vec<String>> = HashMap::new();
    let mut child_to_parent: HashMap<String, String> = HashMap::with_capacity(raw_accounts.len());

    for acc in raw_accounts {
        let parent_key = acc
            .parent_account
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref parent) = parent_key {
            child_to_parent.insert(acc.name.clone(), parent.clone());
        }
        parent_children_names
            .entry(parent_key)
            .or_default()
            .push(acc.name.clone());
        accounts_by_name.insert(acc.name.clone(), acc);
    }

    for parent in child_to_parent.values() {
        if !accounts_by_name.contains_key(parent) {
            return None;
        }
    }

    if let Some(roots) = parent_children_names.get(&None)
        && roots.len() > 1
        && roots.iter().any(|name| !leading_word_is_digits(name))
    {
        return None;
    }

    let mut filtered = Vec::with_capacity(accounts_by_name.len());

    fn dfs(
        parent: Option<&str>,
        level: usize,
        parent_children_names: &HashMap<Option<String>, Vec<String>>,
        accounts_by_name: &mut HashMap<String, AccountRow>,
        filtered: &mut Vec<AccountRow>,
    ) {
        if level >= 20 {
            return;
        }
        let key = parent.map(ToOwned::to_owned);
        let Some(mut children) = parent_children_names.get(&key).cloned() else {
            return;
        };
        children.sort();
        for child_name in children {
            if let Some(mut acc) = accounts_by_name.remove(&child_name) {
                acc.indent = level;
                let cname = acc.name.clone();
                filtered.push(acc);
                dfs(
                    Some(&cname),
                    level + 1,
                    parent_children_names,
                    accounts_by_name,
                    filtered,
                );
            }
        }
    }

    dfs(
        None,
        0,
        &parent_children_names,
        &mut accounts_by_name,
        &mut filtered,
    );
    if !accounts_by_name.is_empty() {
        return None;
    }
    Some((filtered, child_to_parent))
}

fn build_bucket_case_sql(period_list: &[PeriodBucket], include_pre_start: bool) -> String {
    let mut parts = Vec::with_capacity(period_list.len() + 2);
    parts.push("CASE".to_string());
    if include_pre_start {
        let start = period_list[0].year_start_date.format("%Y-%m-%d");
        parts.push(format!("WHEN `posting_date` < '{start}' THEN 0"));
    }
    for (idx, period) in period_list.iter().enumerate() {
        let to_date = period.to_date.format("%Y-%m-%d");
        parts.push(format!(
            "WHEN `posting_date` <= '{to_date}' THEN {}",
            idx + 1
        ));
    }
    parts.push("ELSE -1 END".to_string());
    parts.join(" ")
}

fn apply_fs_gl_row(
    accums: &mut HashMap<String, FsAccountAccum>,
    account: &str,
    posting_date: NaiveDate,
    fiscal_year: &str,
    debit: f64,
    credit: f64,
    period_list: &[PeriodBucket],
    accumulated_values: bool,
    ignore_accumulated_values_for_fy: bool,
) {
    let accum = accums.entry(account.to_owned()).or_default();
    for period in period_list {
        if posting_date <= period.to_date
            && (accumulated_values || posting_date >= period.from_date)
            && (!(accumulated_values && ignore_accumulated_values_for_fy)
                || fiscal_year == period.to_date_fiscal_year)
        {
            let current = accum.period_values.get(&period.key).copied().unwrap_or(0.0);
            accum
                .period_values
                .insert(period.key.clone(), (current + debit) - credit);
        }
    }
    if posting_date < period_list[0].year_start_date {
        accum.opening_balance = (accum.opening_balance + debit) - credit;
    }
}

fn compute_root_type_data(
    raw_accounts: Vec<AccountRow>,
    roots: &[(i64, i64)],
    root_type: &str,
    balance_must_be: &str,
    period_list: &[PeriodBucket],
    gl_accums: &HashMap<String, FsAccountAccum>,
    company_currency: &str,
    zero_cutoff: f64,
    accumulated_values: bool,
    show_zero_values: bool,
    rounding_method: RoundingMethod,
) -> Option<Vec<Value>> {
    if raw_accounts.is_empty() {
        return Some(Vec::new());
    }

    let (mut accounts, child_to_parent) = ordered_dfs_accounts(raw_accounts)?;
    let mut index_by_name: HashMap<String, usize> = HashMap::with_capacity(accounts.len());

    for (idx, acc) in accounts.iter_mut().enumerate() {
        index_by_name.insert(acc.name.clone(), idx);
        if acc.is_group == 0
            && roots
                .iter()
                .any(|&(lft, rgt)| acc.lft >= lft && acc.rgt <= rgt)
            && let Some(src) = gl_accums.get(&acc.name)
        {
            acc.period_values = src.period_values.clone();
            acc.opening_balance = src.opening_balance;
        }
    }

    for idx in (0..accounts.len()).rev() {
        let Some(parent_name) = accounts[idx]
            .parent_account
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        let Some(&pidx) = index_by_name.get(&parent_name) else {
            return None;
        };
        let child_ob = accounts[idx].opening_balance;
        let child_vals: Vec<(String, f64)> = period_list
            .iter()
            .map(|p| {
                (
                    p.key.clone(),
                    accounts[idx]
                        .period_values
                        .get(&p.key)
                        .copied()
                        .unwrap_or(0.0),
                )
            })
            .collect();
        accounts[pidx].opening_balance += child_ob;
        for (k, v) in child_vals {
            *accounts[pidx].period_values.entry(k).or_insert(0.0) += v;
        }
    }

    let year_start_str = period_list[0]
        .year_start_date
        .format("%Y-%m-%d")
        .to_string();
    let year_end_str = period_list[period_list.len() - 1]
        .year_end_date
        .format("%Y-%m-%d")
        .to_string();
    let total_keys = period_keys_for_total(period_list, accumulated_values);
    let sign = if balance_must_be == "Debit" {
        1.0
    } else {
        -1.0
    };

    let mut prepared: Vec<(String, bool, Value)> = Vec::with_capacity(accounts.len());
    for acc in &accounts {
        let mut has_value = false;
        let mut row = Map::new();
        row.insert("account".into(), Value::String(acc.name.clone()));
        row.insert(
            "parent_account".into(),
            Value::String(acc.parent_account.clone().unwrap_or_default()),
        );
        row.insert("indent".into(), json_float(acc.indent as f64));
        row.insert(
            "year_start_date".into(),
            Value::String(year_start_str.clone()),
        );
        row.insert("year_end_date".into(), Value::String(year_end_str.clone()));
        row.insert(
            "currency".into(),
            Value::String(company_currency.to_owned()),
        );
        row.insert("include_in_gross".into(), Value::from(acc.include_in_gross));
        row.insert(
            "account_type".into(),
            acc.account_type
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        row.insert("is_group".into(), Value::from(acc.is_group));
        row.insert(
            "opening_balance".into(),
            json_float(acc.opening_balance * sign),
        );
        let display_name = match acc.account_number.as_deref().filter(|s| !s.is_empty()) {
            Some(num) => format!("{num} - {}", acc.account_name),
            None => acc.account_name.clone(),
        };
        row.insert("account_name".into(), Value::String(display_name));
        row.insert("acc_name".into(), Value::String(acc.account_name.clone()));
        row.insert(
            "acc_number".into(),
            acc.account_number
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );

        let mut rounded_by_key: HashMap<String, f64> = HashMap::with_capacity(period_list.len());
        for period in period_list {
            let raw = acc.period_values.get(&period.key).copied().unwrap_or(0.0);
            let signed = if raw != 0.0 && balance_must_be == "Credit" {
                -raw
            } else {
                raw
            };
            let rounded = flt(signed, Some(3), rounding_method);
            row.insert(period.key.clone(), json_float(rounded));
            rounded_by_key.insert(period.key.clone(), rounded);
            if rounded.abs() >= zero_cutoff {
                has_value = true;
            }
        }
        row.insert("has_value".into(), Value::Bool(has_value));
        let total_sum = py_float_sum(
            total_keys
                .iter()
                .map(|k| rounded_by_key.get(k).copied().unwrap_or(0.0)),
        );
        row.insert(
            "total".into(),
            json_float(flt(total_sum, Some(3), rounding_method)),
        );
        prepared.push((acc.name.clone(), has_value, Value::Object(row)));
    }

    let mut accounts_to_show: HashSet<String> = HashSet::new();
    for (name, has_value, _) in &prepared {
        if show_zero_values || *has_value {
            accounts_to_show.insert(name.clone());
            let mut cur = name.as_str();
            while let Some(parent) = child_to_parent.get(cur) {
                accounts_to_show.insert(parent.clone());
                cur = parent.as_str();
            }
        }
    }

    let mut out: Vec<Value> = prepared
        .into_iter()
        .filter(|(name, _, _)| accounts_to_show.contains(name))
        .map(|(_, _, val)| val)
        .collect();

    if !out.is_empty() {
        let total_label = format!("'Total {root_type} ({balance_must_be})'");
        let mut total_row = Map::new();
        total_row.insert("account_name".into(), Value::String(total_label.clone()));
        total_row.insert("account".into(), Value::String(total_label));
        total_row.insert(
            "currency".into(),
            Value::String(company_currency.to_owned()),
        );
        total_row.insert("opening_balance".into(), json_float(0.0));

        let mut has_root = false;
        let mut period_totals: Vec<f64> = vec![0.0; period_list.len()];
        let mut grand_total = 0.0;
        let mut total_ob = 0.0;

        for row_val in &out {
            let Some(obj) = row_val.as_object() else {
                continue;
            };
            let parent = obj
                .get("parent_account")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !parent.is_empty() {
                continue;
            }
            has_root = true;
            for (idx, period) in period_list.iter().enumerate() {
                period_totals[idx] += obj.get(&period.key).and_then(Value::as_f64).unwrap_or(0.0);
            }
            grand_total += obj.get("total").and_then(Value::as_f64).unwrap_or(0.0);
            total_ob += obj
                .get("opening_balance")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
        }

        if has_root {
            total_row.insert("opening_balance".into(), json_float(total_ob));
            for (idx, period) in period_list.iter().enumerate() {
                total_row.insert(period.key.clone(), json_float(period_totals[idx]));
            }
            total_row.insert("total".into(), json_float(grand_total));
            out.push(Value::Object(total_row));
            out.push(Value::Object(Map::new()));
        }
    }

    Some(out)
}

fn py_float_sum<I: IntoIterator<Item = f64>>(values: I) -> f64 {
    let mut total = 0.0_f64;
    let mut comp = 0.0_f64;
    for x in values {
        let next = total + x;
        if total.abs() >= x.abs() {
            comp += (total - next) + x;
        } else {
            comp += (x - next) + total;
        }
        total = next;
    }
    total + comp
}

fn section_total_row(rows: &[Value]) -> Option<&Map<String, Value>> {
    if rows.len() >= 2
        && rows
            .last()
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
    {
        rows[rows.len() - 2].as_object()
    } else {
        rows.last().and_then(Value::as_object)
    }
}

fn section_has_blank_tail(rows: &[Value]) -> bool {
    rows.len() >= 2
        && rows
            .last()
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
}

fn build_columns(
    periodicity: Periodicity,
    period_list: &[PeriodBucket],
    accumulated_values: bool,
    cash_flow: bool,
) -> Vec<Value> {
    let mut columns = Vec::with_capacity(period_list.len() + 5);

    let mut first_col = Map::new();
    first_col.insert(
        "fieldname".into(),
        Value::String(if cash_flow { "section" } else { "account" }.to_owned()),
    );
    first_col.insert(
        "label".into(),
        Value::String(if cash_flow { "Section" } else { "Account" }.to_owned()),
    );
    first_col.insert("fieldtype".into(), Value::String("Link".to_owned()));
    first_col.insert("options".into(), Value::String("Account".to_owned()));
    first_col.insert("width".into(), Value::from(300));
    columns.push(Value::Object(first_col));

    if !cash_flow {
        let mut acc_name_col = Map::new();
        acc_name_col.insert("fieldname".into(), Value::String("acc_name".to_owned()));
        acc_name_col.insert("label".into(), Value::String("Account Name".to_owned()));
        acc_name_col.insert("fieldtype".into(), Value::String("Data".to_owned()));
        acc_name_col.insert("width".into(), Value::from(250));
        acc_name_col.insert("hidden".into(), Value::from(1));
        columns.push(Value::Object(acc_name_col));

        let mut acc_num_col = Map::new();
        acc_num_col.insert("fieldname".into(), Value::String("acc_number".to_owned()));
        acc_num_col.insert("label".into(), Value::String("Account Number".to_owned()));
        acc_num_col.insert("fieldtype".into(), Value::String("Data".to_owned()));
        acc_num_col.insert("width".into(), Value::from(120));
        acc_num_col.insert("hidden".into(), Value::from(1));
        columns.push(Value::Object(acc_num_col));
    }

    let mut curr_col = Map::new();
    curr_col.insert("fieldname".into(), Value::String("currency".to_owned()));
    curr_col.insert("label".into(), Value::String("Currency".to_owned()));
    curr_col.insert("fieldtype".into(), Value::String("Link".to_owned()));
    curr_col.insert("options".into(), Value::String("Currency".to_owned()));
    curr_col.insert("hidden".into(), Value::from(1));
    columns.push(Value::Object(curr_col));

    for period in period_list {
        let mut col = Map::new();
        col.insert("fieldname".into(), Value::String(period.key.clone()));
        col.insert("label".into(), Value::String(period.label.clone()));
        col.insert("fieldtype".into(), Value::String("Currency".to_owned()));
        col.insert("options".into(), Value::String("currency".to_owned()));
        col.insert("width".into(), Value::from(150));
        columns.push(Value::Object(col));
    }

    if periodicity != Periodicity::Yearly && !accumulated_values {
        let mut total_col = Map::new();
        total_col.insert("fieldname".into(), Value::String("total".to_owned()));
        total_col.insert("label".into(), Value::String("Total".to_owned()));
        total_col.insert("fieldtype".into(), Value::String("Currency".to_owned()));
        total_col.insert("width".into(), Value::from(150));
        total_col.insert("options".into(), Value::String("currency".to_owned()));
        columns.push(Value::Object(total_col));
    }

    columns
}

fn build_net_profit_loss(
    income: &[Value],
    expense: &[Value],
    period_list: &[PeriodBucket],
    currency: &str,
    accumulated_values: bool,
    rounding_method: RoundingMethod,
) -> Option<Map<String, Value>> {
    let mut row = Map::new();
    row.insert(
        "account_name".into(),
        Value::String("'Profit for the year'".to_owned()),
    );
    row.insert(
        "account".into(),
        Value::String("'Profit for the year'".to_owned()),
    );
    row.insert("warn_if_negative".into(), Value::Bool(true));
    row.insert("currency".into(), Value::String(currency.to_owned()));

    let mut has_value = false;
    let mut values_by_key: HashMap<String, f64> = HashMap::with_capacity(period_list.len());

    let income_tot = if income.len() >= 2 {
        income[income.len() - 2].as_object()
    } else {
        None
    };
    let expense_tot = if expense.len() >= 2 {
        expense[expense.len() - 2].as_object()
    } else {
        None
    };

    for period in period_list {
        let total_income = income_tot
            .and_then(|m| m.get(&period.key))
            .and_then(Value::as_f64)
            .map(|v| flt(v, Some(3), rounding_method))
            .unwrap_or(0.0);
        let total_expense = expense_tot
            .and_then(|m| m.get(&period.key))
            .and_then(Value::as_f64)
            .map(|v| flt(v, Some(3), rounding_method))
            .unwrap_or(0.0);
        let net = total_income - total_expense;
        if net != 0.0 {
            has_value = true;
        }
        values_by_key.insert(period.key.clone(), net);
        row.insert(period.key.clone(), json_float(net));
    }

    let total_keys = period_keys_for_total(period_list, accumulated_values);
    let total_val = py_float_sum(
        total_keys
            .iter()
            .map(|k| values_by_key.get(k).copied().unwrap_or(0.0)),
    );
    row.insert(
        "total".into(),
        json_float(flt(total_val, None, rounding_method)),
    );

    if has_value { Some(row) } else { None }
}

fn build_pnl_response(
    filters: &FsFilters,
    period_list: &[PeriodBucket],
    income: Vec<Value>,
    expense: Vec<Value>,
    currency: &str,
    rounding_method: RoundingMethod,
    started: Instant,
) -> QueryReportResponse {
    let net_profit_loss = build_net_profit_loss(
        &income,
        &expense,
        period_list,
        currency,
        filters.accumulated_values,
        rounding_method,
    );

    let mut data = Vec::with_capacity(income.len() + expense.len() + 1);
    data.extend(income.iter().cloned());
    data.extend(expense.iter().cloned());
    if let Some(ref npl) = net_profit_loss {
        data.push(Value::Object(npl.clone()));
    }

    let columns = build_columns(
        filters.periodicity,
        period_list,
        filters.accumulated_values,
        false,
    );

    let labels: Vec<Value> = period_list
        .iter()
        .map(|p| Value::String(p.label.clone()))
        .collect();
    let mut income_series = Vec::new();
    let mut expense_series = Vec::new();
    let mut net_series = Vec::new();
    for period in period_list {
        if income.len() >= 2 {
            income_series.push(
                income[income.len() - 2]
                    .as_object()
                    .and_then(|m| m.get(&period.key))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        if expense.len() >= 2 {
            expense_series.push(
                expense[expense.len() - 2]
                    .as_object()
                    .and_then(|m| m.get(&period.key))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        if let Some(ref npl) = net_profit_loss {
            net_series.push(npl.get(&period.key).cloned().unwrap_or(Value::Null));
        }
    }

    let mut datasets = Vec::new();
    if !income_series.is_empty() {
        let mut ds = Map::new();
        ds.insert("name".into(), Value::String("Income".to_owned()));
        ds.insert("values".into(), Value::Array(income_series));
        datasets.push(Value::Object(ds));
    }
    if !expense_series.is_empty() {
        let mut ds = Map::new();
        ds.insert("name".into(), Value::String("Expense".to_owned()));
        ds.insert("values".into(), Value::Array(expense_series));
        datasets.push(Value::Object(ds));
    }
    if !net_series.is_empty() {
        let mut ds = Map::new();
        ds.insert("name".into(), Value::String("Net Profit/Loss".to_owned()));
        ds.insert("values".into(), Value::Array(net_series));
        datasets.push(Value::Object(ds));
    }

    let mut chart_data = Map::new();
    chart_data.insert("labels".into(), Value::Array(labels));
    chart_data.insert("datasets".into(), Value::Array(datasets));

    let mut chart = Map::new();
    chart.insert("data".into(), Value::Object(chart_data));
    chart.insert(
        "type".into(),
        Value::String(
            if !filters.accumulated_values {
                "bar"
            } else {
                "line"
            }
            .to_owned(),
        ),
    );
    chart.insert("fieldtype".into(), Value::String("Currency".to_owned()));
    chart.insert("options".into(), Value::String("currency".to_owned()));
    chart.insert("currency".into(), Value::String(currency.to_owned()));

    let keys = period_keys_for_total(period_list, filters.accumulated_values);
    let mut net_income = 0.0;
    let mut net_expense = 0.0;
    let mut net_profit = 0.0;
    for key in &keys {
        if income.len() >= 2 {
            net_income += income[income.len() - 2]
                .as_object()
                .and_then(|m| m.get(key))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
        }
        if expense.len() >= 2 {
            net_expense += expense[expense.len() - 2]
                .as_object()
                .and_then(|m| m.get(key))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
        }
        if let Some(ref npl) = net_profit_loss {
            net_profit += npl.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        }
    }

    let (income_label, expense_label, profit_label) =
        if period_list.len() == 1 && filters.periodicity == Periodicity::Yearly {
            (
                "Total Income This Year",
                "Total Expense This Year",
                "Profit This Year",
            )
        } else {
            ("Total Income", "Total Expense", "Net Profit")
        };

    let mut card_income = Map::new();
    card_income.insert("value".into(), json_float(net_income));
    card_income.insert("label".into(), Value::String(income_label.to_owned()));
    card_income.insert("datatype".into(), Value::String("Currency".to_owned()));
    card_income.insert("currency".into(), Value::String(currency.to_owned()));

    let mut card_expense = Map::new();
    card_expense.insert("value".into(), json_float(net_expense));
    card_expense.insert("label".into(), Value::String(expense_label.to_owned()));
    card_expense.insert("datatype".into(), Value::String("Currency".to_owned()));
    card_expense.insert("currency".into(), Value::String(currency.to_owned()));

    let mut card_profit = Map::new();
    card_profit.insert("value".into(), json_float(net_profit));
    card_profit.insert(
        "indicator".into(),
        Value::String(if net_profit > 0.0 { "Green" } else { "Red" }.to_owned()),
    );
    card_profit.insert("label".into(), Value::String(profit_label.to_owned()));
    card_profit.insert("datatype".into(), Value::String("Currency".to_owned()));
    card_profit.insert("currency".into(), Value::String(currency.to_owned()));

    let skip_total_row = if net_profit != 0.0 {
        json_float(net_profit)
    } else {
        Value::from(0)
    };

    QueryReportResponse {
        result: data,
        columns,
        message: None,
        chart: Some(Value::Object(chart)),
        report_summary: Some(Value::Array(vec![
            Value::Object(card_income),
            Value::Object(card_expense),
            Value::Object(card_profit),
        ])),
        skip_total_row,
        status: None,
        execution_time: started.elapsed().as_secs_f64(),
        add_total_row: 0,
    }
}

fn set_provisional_labels(provisional: &mut Map<String, Value>, currency: &str) {
    provisional.insert(
        "account_name".into(),
        Value::String("'Provisional Profit / Loss (Credit)'".to_owned()),
    );
    provisional.insert(
        "account".into(),
        Value::String("'Provisional Profit / Loss (Credit)'".to_owned()),
    );
    provisional.insert("warn_if_negative".into(), Value::Bool(true));
    provisional.insert("currency".into(), Value::String(currency.to_owned()));
}

fn build_balance_sheet_response(
    filters: &FsFilters,
    period_list: &[PeriodBucket],
    asset: Vec<Value>,
    liability: Vec<Value>,
    equity: Vec<Value>,
    currency: &str,
    settings: NumericSettings,
    started: Instant,
) -> QueryReportResponse {
    let mut provisional_profit_loss: Map<String, Value> = Map::new();
    let mut total_credit: Map<String, Value> = Map::new();

    if !asset.is_empty() && asset.len() >= 2 {
        total_credit.insert(
            "account_name".into(),
            Value::String("'Total (Credit)'".to_owned()),
        );
        total_credit.insert(
            "account".into(),
            Value::String("'Total (Credit)'".to_owned()),
        );
        total_credit.insert("warn_if_negative".into(), Value::Bool(true));
        total_credit.insert("currency".into(), Value::String(currency.to_owned()));

        let mut has_value = false;
        let mut prov_vals: HashMap<String, f64> = HashMap::with_capacity(period_list.len());
        let mut tot_vals: HashMap<String, f64> = HashMap::with_capacity(period_list.len());

        let asset_tot = asset[asset.len() - 2].as_object();
        let liab_tot = if section_has_blank_tail(&liability) {
            liability[liability.len() - 2].as_object()
        } else {
            None
        };
        let eq_tot = if section_has_blank_tail(&equity) {
            equity[equity.len() - 2].as_object()
        } else {
            None
        };

        for period in period_list {
            let total_assets = asset_tot
                .and_then(|m| m.get(&period.key))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let mut effective_liability = 0.0;
            if let Some(m) = liab_tot {
                effective_liability += m.get(&period.key).and_then(Value::as_f64).unwrap_or(0.0);
            }
            if let Some(m) = eq_tot {
                effective_liability += m.get(&period.key).and_then(Value::as_f64).unwrap_or(0.0);
            }
            let prov = total_assets - effective_liability;
            let tot = prov + effective_liability;
            if prov != 0.0 {
                has_value = true;
            }
            prov_vals.insert(period.key.clone(), prov);
            tot_vals.insert(period.key.clone(), tot);
            provisional_profit_loss.insert(period.key.clone(), json_float(prov));
            total_credit.insert(period.key.clone(), json_float(tot));
        }

        let total_keys = period_keys_for_total(period_list, filters.accumulated_values);
        let prov_total = py_float_sum(
            total_keys
                .iter()
                .map(|k| prov_vals.get(k).copied().unwrap_or(0.0)),
        );
        let credit_total = py_float_sum(
            total_keys
                .iter()
                .map(|k| tot_vals.get(k).copied().unwrap_or(0.0)),
        );
        provisional_profit_loss.insert(
            "total".into(),
            json_float(flt(prov_total, None, settings.rounding_method)),
        );
        total_credit.insert(
            "total".into(),
            json_float(flt(credit_total, None, settings.rounding_method)),
        );

        if has_value {
            set_provisional_labels(&mut provisional_profit_loss, currency);
        }
    }

    let ob_prec = if settings.float_precision > 0 {
        settings.float_precision
    } else {
        2
    };
    let mut ob = 0.0;
    if let Some(m) = section_total_row(&asset) {
        ob = flt(
            m.get("opening_balance")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            Some(ob_prec),
            settings.rounding_method,
        );
    }
    if let Some(m) = section_total_row(&liability) {
        ob -= flt(
            m.get("opening_balance")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            Some(ob_prec),
            settings.rounding_method,
        );
    }
    if let Some(m) = section_total_row(&equity) {
        ob -= flt(
            m.get("opening_balance")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            Some(ob_prec),
            settings.rounding_method,
        );
    }
    ob = flt(ob, Some(ob_prec), settings.rounding_method);
    let (message, opening_balance) = if ob != 0.0 {
        (
            Some(Value::String(
                "Previous Financial Year is not closed".to_owned(),
            )),
            Some(ob),
        )
    } else {
        (None, None)
    };

    let mut data = Vec::with_capacity(asset.len() + liability.len() + equity.len() + 3);
    data.extend(asset.iter().cloned());
    data.extend(liability.iter().cloned());
    data.extend(equity.iter().cloned());

    if let Some(opening_bal) = opening_balance
        && filters.accumulated_values
    {
        let mut unclosed = Map::new();
        unclosed.insert(
            "account_name".into(),
            Value::String("'Unclosed Fiscal Years Profit / Loss (Credit)'".to_owned()),
        );
        unclosed.insert(
            "account".into(),
            Value::String("'Unclosed Fiscal Years Profit / Loss (Credit)'".to_owned()),
        );
        unclosed.insert("warn_if_negative".into(), Value::Bool(true));
        unclosed.insert("currency".into(), Value::String(currency.to_owned()));
        unclosed.insert("total".into(), json_float(opening_bal));

        for period in period_list {
            unclosed.insert(period.key.clone(), json_float(opening_bal));
            if !provisional_profit_loss.is_empty() {
                let prev = provisional_profit_loss
                    .get(&period.key)
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                provisional_profit_loss.insert(period.key.clone(), json_float(prev - opening_bal));
            }
        }
        if !provisional_profit_loss.is_empty() {
            let prev_total = provisional_profit_loss
                .get("total")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            provisional_profit_loss.insert("total".into(), json_float(prev_total - opening_bal));
            set_provisional_labels(&mut provisional_profit_loss, currency);
        }
        data.push(Value::Object(unclosed));
    }

    if !provisional_profit_loss.is_empty() {
        data.push(Value::Object(provisional_profit_loss.clone()));
    }
    if !total_credit.is_empty() {
        data.push(Value::Object(total_credit));
    }

    let columns = build_columns(
        filters.periodicity,
        period_list,
        filters.accumulated_values,
        false,
    );

    let labels: Vec<Value> = period_list
        .iter()
        .map(|p| Value::String(p.label.clone()))
        .collect();
    let mut asset_series = Vec::new();
    let mut liability_series = Vec::new();
    let mut equity_series = Vec::new();
    for period in period_list {
        if asset.len() >= 2 {
            asset_series.push(
                asset[asset.len() - 2]
                    .as_object()
                    .and_then(|m| m.get(&period.key))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        if liability.len() >= 2 {
            liability_series.push(
                liability[liability.len() - 2]
                    .as_object()
                    .and_then(|m| m.get(&period.key))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        if equity.len() >= 2 {
            equity_series.push(
                equity[equity.len() - 2]
                    .as_object()
                    .and_then(|m| m.get(&period.key))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
    }

    let mut datasets = Vec::new();
    if !asset_series.is_empty() {
        let mut ds = Map::new();
        ds.insert("name".into(), Value::String("Assets".to_owned()));
        ds.insert("values".into(), Value::Array(asset_series));
        datasets.push(Value::Object(ds));
    }
    if !liability_series.is_empty() {
        let mut ds = Map::new();
        ds.insert("name".into(), Value::String("Liabilities".to_owned()));
        ds.insert("values".into(), Value::Array(liability_series));
        datasets.push(Value::Object(ds));
    }
    if !equity_series.is_empty() {
        let mut ds = Map::new();
        ds.insert("name".into(), Value::String("Equity".to_owned()));
        ds.insert("values".into(), Value::Array(equity_series));
        datasets.push(Value::Object(ds));
    }

    let mut chart_data = Map::new();
    chart_data.insert("labels".into(), Value::Array(labels));
    chart_data.insert("datasets".into(), Value::Array(datasets));

    let mut chart = Map::new();
    chart.insert("data".into(), Value::Object(chart_data));
    chart.insert(
        "type".into(),
        Value::String(
            if !filters.accumulated_values {
                "bar"
            } else {
                "line"
            }
            .to_owned(),
        ),
    );
    chart.insert("fieldtype".into(), Value::String("Currency".to_owned()));
    chart.insert("options".into(), Value::String("currency".to_owned()));
    chart.insert("currency".into(), Value::String(currency.to_owned()));

    let keys = period_keys_for_total(period_list, filters.accumulated_values);
    let mut net_asset = 0.0;
    let mut net_liability = 0.0;
    let mut net_equity = 0.0;
    let mut net_prov = 0.0;
    for key in &keys {
        if asset.len() >= 2 {
            net_asset += asset[asset.len() - 2]
                .as_object()
                .and_then(|m| m.get(key))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
        }
        if section_has_blank_tail(&liability) {
            net_liability += liability[liability.len() - 2]
                .as_object()
                .and_then(|m| m.get(key))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
        }
        if section_has_blank_tail(&equity) {
            net_equity += equity[equity.len() - 2]
                .as_object()
                .and_then(|m| m.get(key))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
        }
        if !provisional_profit_loss.is_empty() {
            net_prov += provisional_profit_loss
                .get(key)
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
        }
    }

    let mut card_asset = Map::new();
    card_asset.insert("value".into(), json_float(net_asset));
    card_asset.insert("label".into(), Value::String("Total Asset".to_owned()));
    card_asset.insert("datatype".into(), Value::String("Currency".to_owned()));
    card_asset.insert("currency".into(), Value::String(currency.to_owned()));

    let mut card_liab = Map::new();
    card_liab.insert("value".into(), json_float(net_liability));
    card_liab.insert("label".into(), Value::String("Total Liability".to_owned()));
    card_liab.insert("datatype".into(), Value::String("Currency".to_owned()));
    card_liab.insert("currency".into(), Value::String(currency.to_owned()));

    let mut card_eq = Map::new();
    card_eq.insert("value".into(), json_float(net_equity));
    card_eq.insert("label".into(), Value::String("Total Equity".to_owned()));
    card_eq.insert("datatype".into(), Value::String("Currency".to_owned()));
    card_eq.insert("currency".into(), Value::String(currency.to_owned()));

    let mut card_prov = Map::new();
    card_prov.insert("value".into(), json_float(net_prov));
    card_prov.insert(
        "label".into(),
        Value::String("Provisional Profit / Loss (Credit)".to_owned()),
    );
    card_prov.insert(
        "indicator".into(),
        Value::String(if net_prov > 0.0 { "Green" } else { "Red" }.to_owned()),
    );
    card_prov.insert("datatype".into(), Value::String("Currency".to_owned()));
    card_prov.insert("currency".into(), Value::String(currency.to_owned()));

    let primitive_summary = net_asset - net_liability + net_equity;
    let skip_total_row = if primitive_summary != 0.0 {
        json_float(primitive_summary)
    } else {
        Value::from(0)
    };

    QueryReportResponse {
        result: data,
        columns,
        message,
        chart: Some(Value::Object(chart)),
        report_summary: Some(Value::Array(vec![
            Value::Object(card_asset),
            Value::Object(card_liab),
            Value::Object(card_eq),
            Value::Object(card_prov),
        ])),
        skip_total_row,
        status: None,
        execution_time: started.elapsed().as_secs_f64(),
        add_total_row: 0,
    }
}

struct CfSectionSpec {
    header: &'static str,
    footer: &'static str,
    account_types: &'static [(&'static str, &'static str)],
}

const CF_SECTIONS: &[CfSectionSpec] = &[
    CfSectionSpec {
        header: "Cash Flow from Operations",
        footer: "Net Cash from Operations",
        account_types: &[
            ("Depreciation", "Depreciation"),
            ("Receivable", "Net Change in Accounts Receivable"),
            ("Payable", "Net Change in Accounts Payable"),
            ("Stock", "Net Change in Inventory"),
            (
                OTHER_BALANCE_SHEET_ACCOUNTS,
                "Net Change in Other Balance Sheet Accounts",
            ),
        ],
    },
    CfSectionSpec {
        header: "Cash Flow from Investing",
        footer: "Net Cash from Investing",
        account_types: &[("Fixed Asset", "Net Change in Fixed Asset")],
    },
    CfSectionSpec {
        header: "Cash Flow from Financing",
        footer: "Net Cash from Financing",
        account_types: &[("Equity", "Net Change in Equity")],
    },
];

fn cf_period_start_date(
    period: &PeriodBucket,
    accumulated_values: bool,
    fiscal_years: &[FiscalYearRow],
) -> Option<NaiveDate> {
    if !accumulated_values {
        return Some(period.from_date);
    }
    let fy = find_fiscal_year(fiscal_years, period.to_date)?;
    Some(period.year_start_date.max(fy.year_start_date))
}

fn cf_validate_bucket_alignment(
    period_list: &[PeriodBucket],
    accumulated_values: bool,
    fiscal_years: &[FiscalYearRow],
) -> Option<Vec<usize>> {
    let mut start_indices = Vec::with_capacity(period_list.len());
    for (idx, period) in period_list.iter().enumerate() {
        let start_date = cf_period_start_date(period, accumulated_values, fiscal_years)?;
        let start_idx = period_list.iter().position(|p| p.from_date == start_date)?;
        if start_idx > idx {
            return None;
        }
        start_indices.push(start_idx);
    }
    Some(start_indices)
}

fn add_cf_total_row(
    out: &mut Vec<Value>,
    rows: &[Value],
    label: &str,
    period_list: &[PeriodBucket],
    currency: &str,
    summary_data: &mut Vec<(String, f64)>,
    accumulated_values: bool,
    add_blank_row: bool,
) -> Map<String, Value> {
    let quoted_label = format!("'{label}'");
    let mut total_row = Map::new();
    total_row.insert("section_name".into(), Value::String(quoted_label.clone()));
    total_row.insert("section".into(), Value::String(quoted_label));
    total_row.insert("currency".into(), Value::String(currency.to_owned()));

    let mut period_totals: Vec<f64> = vec![0.0; period_list.len()];
    let mut total_val = 0.0;
    let mut saw_child = false;

    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let has_parent = obj
            .get("parent_section")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !has_parent {
            continue;
        }
        saw_child = true;
        for (idx, period) in period_list.iter().enumerate() {
            period_totals[idx] += obj.get(&period.key).and_then(Value::as_f64).unwrap_or(0.0);
        }
        total_val += obj.get("total").and_then(Value::as_f64).unwrap_or(0.0);
    }

    if saw_child {
        for (idx, period) in period_list.iter().enumerate() {
            total_row.insert(period.key.clone(), json_float(period_totals[idx]));
        }
        total_row.insert("total".into(), json_float(total_val));
    }

    let summary_keys = cf_total_keys(period_list, accumulated_values);
    let summary_sum = py_float_sum(
        summary_keys
            .iter()
            .map(|k| total_row.get(k).and_then(Value::as_f64).unwrap_or(0.0)),
    );
    summary_data.push((label.to_owned(), summary_sum));

    out.push(Value::Object(total_row.clone()));
    if add_blank_row {
        out.push(Value::Object(Map::new()));
    }
    total_row
}

fn build_cash_flow_response(
    filters: &FsFilters,
    period_list: &[PeriodBucket],
    fiscal_years: &[FiscalYearRow],
    income: Vec<Value>,
    expense: Vec<Value>,
    gl_rows: &[GlBucketRow],
    row_accounts: &HashMap<&'static str, Vec<String>>,
    cash_bank_accounts: &HashSet<String>,
    accounts_settings: AccountsSettings,
    currency: &str,
    rounding_method: RoundingMethod,
    started: Instant,
) -> Option<QueryReportResponse> {
    let start_indices =
        cf_validate_bucket_alignment(period_list, filters.accumulated_values, fiscal_years)?;
    let total_keys = cf_total_keys(period_list, filters.accumulated_values);

    let mut net_profit_loss = build_net_profit_loss(
        &income,
        &expense,
        period_list,
        currency,
        filters.accumulated_values,
        rounding_method,
    );
    if let Some(ref mut npl) = net_profit_loss {
        let total_sum = py_float_sum(
            total_keys
                .iter()
                .map(|k| npl.get(k).and_then(Value::as_f64).unwrap_or(0.0)),
        );
        npl.insert("total".into(), json_float(total_sum));
    }

    let mut net_credit_by_account_bucket: HashMap<&str, Vec<(Decimal, bool)>> = HashMap::new();
    for row in gl_rows {
        if row.is_cancelled != 0 || row.bucket < 1 || row.is_pcv != 0 {
            continue;
        }
        if !accounts_settings.ignore_is_opening_check_for_reporting && row.open_state != 0 {
            continue;
        }
        let bidx = (row.bucket - 1) as usize;
        if bidx >= period_list.len() {
            continue;
        }
        let entry = net_credit_by_account_bucket
            .entry(row.account.as_str())
            .or_insert_with(|| vec![(Decimal::ZERO, false); period_list.len()]);
        entry[bidx].0 += row.sum_credit - row.sum_debit;
        entry[bidx].1 = true;
    }

    let mut data: Vec<Value> = Vec::new();
    let mut summary_data: Vec<(String, f64)> = Vec::new();

    for (sec_idx, section) in CF_SECTIONS.iter().enumerate() {
        let mut section_data: Vec<Value> = Vec::new();
        let mut header_row = Map::new();
        header_row.insert(
            "section_name".into(),
            Value::String(format!("'{}'", section.header)),
        );
        header_row.insert("parent_section".into(), Value::Null);
        header_row.insert("indent".into(), json_float(0.0));
        header_row.insert("section".into(), Value::String(section.header.to_owned()));
        header_row.insert("currency".into(), Value::String(currency.to_owned()));
        data.push(Value::Object(header_row));

        if sec_idx == 0
            && let Some(mut npl) = net_profit_loss.take()
        {
            let acc_label = npl
                .get("account")
                .cloned()
                .unwrap_or_else(|| Value::String("'Profit for the year'".to_owned()));
            npl.insert("indent".into(), Value::from(1));
            npl.insert(
                "parent_section".into(),
                Value::String(section.header.to_owned()),
            );
            npl.insert("section".into(), acc_label);
            let npl_val = Value::Object(npl);
            data.push(npl_val.clone());
            section_data.push(npl_val);
        }

        for &(acct_type, row_label) in section.account_types {
            let accounts = row_accounts.get(acct_type).cloned().unwrap_or_default();
            let mut row_map = Map::new();
            let mut amounts_by_key: HashMap<String, CfAmount> =
                HashMap::with_capacity(period_list.len());

            for (pidx, period) in period_list.iter().enumerate() {
                let sidx = start_indices[pidx];
                let mut sum_val = Decimal::ZERO;
                let mut any_row = false;
                for acc_name in &accounts {
                    if let Some(buckets) = net_credit_by_account_bucket.get(acc_name.as_str()) {
                        for &(delta, seen) in &buckets[sidx..=pidx] {
                            if seen {
                                sum_val += delta;
                                any_row = true;
                            }
                        }
                    }
                }
                let sum_f64 = sum_val.to_f64().unwrap_or(0.0);
                let mut amount = if any_row && sum_f64 != 0.0 {
                    CfAmount::Float(flt(sum_f64, None, rounding_method))
                } else {
                    CfAmount::Zero
                };
                if acct_type == "Depreciation"
                    && let CfAmount::Float(v) = amount
                    && v != 0.0
                {
                    amount = CfAmount::Float(-v);
                }
                row_map.insert(period.key.clone(), amount.to_json());
                amounts_by_key.insert(period.key.clone(), amount);
            }

            let any_float = total_keys
                .iter()
                .any(|k| matches!(amounts_by_key.get(k), Some(CfAmount::Float(_))));
            let total_sum = py_float_sum(total_keys.iter().map(|k| {
                amounts_by_key
                    .get(k)
                    .copied()
                    .unwrap_or(CfAmount::Zero)
                    .as_f64()
            }));
            row_map.insert(
                "total".into(),
                if any_float {
                    json_float(total_sum)
                } else {
                    Value::from(0)
                },
            );
            row_map.insert("section_name".into(), Value::String(row_label.to_owned()));
            row_map.insert("section".into(), Value::String(row_label.to_owned()));
            row_map.insert("indent".into(), Value::from(1));
            row_map.insert(
                "accounts".into(),
                Value::Array(accounts.into_iter().map(Value::String).collect()),
            );
            row_map.insert(
                "parent_section".into(),
                Value::String(section.header.to_owned()),
            );
            row_map.insert("currency".into(), Value::String(currency.to_owned()));

            let row_val = Value::Object(row_map);
            data.push(row_val.clone());
            section_data.push(row_val);
        }

        add_cf_total_row(
            &mut data,
            &section_data,
            section.footer,
            period_list,
            currency,
            &mut summary_data,
            filters.accumulated_values,
            true,
        );
    }

    let snapshot_before_net = data.clone();
    let net_change_in_cash = add_cf_total_row(
        &mut data,
        &snapshot_before_net,
        "Net Change in Cash",
        period_list,
        currency,
        &mut summary_data,
        filters.accumulated_values,
        false,
    );

    if filters.show_opening_and_closing_balance {
        let mut opening_sum = Decimal::ZERO;
        for row in gl_rows {
            if row.is_cancelled != 0 || !cash_bank_accounts.contains(&row.account) {
                continue;
            }
            let include = row.bucket == 0
                || (!accounts_settings.ignore_is_opening_check_for_reporting
                    && row.open_state == 1);
            if include {
                opening_sum += row.sum_debit - row.sum_credit;
            }
        }
        let mut opening = flt(opening_sum.to_f64().unwrap_or(0.0), None, rounding_method);
        let mut closing = opening;
        let mut movement_start: Option<NaiveDate> = None;

        let mut opening_row = Map::new();
        opening_row.insert("section_name".into(), Value::String("Opening".to_owned()));
        opening_row.insert("section".into(), Value::String("Opening".to_owned()));
        opening_row.insert("currency".into(), Value::String(currency.to_owned()));

        let mut closing_row = Map::new();
        closing_row.insert(
            "section_name".into(),
            Value::String("Closing (Opening + Total)".to_owned()),
        );
        closing_row.insert(
            "section".into(),
            Value::String("Closing (Opening + Total)".to_owned()),
        );
        closing_row.insert("currency".into(), Value::String(currency.to_owned()));

        let mut first_opening = opening;
        let mut last_closing = closing;
        for (idx, period) in period_list.iter().enumerate() {
            let start_date =
                cf_period_start_date(period, filters.accumulated_values, fiscal_years)?;
            if movement_start != Some(start_date) {
                opening = closing;
                movement_start = Some(start_date);
            }
            if idx == 0 {
                first_opening = opening;
            }
            opening_row.insert(period.key.clone(), json_float(opening));
            let delta = net_change_in_cash
                .get(&period.key)
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            closing = opening + delta;
            last_closing = closing;
            closing_row.insert(period.key.clone(), json_float(closing));
        }

        opening_row.insert("total".into(), json_float(first_opening));
        closing_row.insert("total".into(), json_float(last_closing));

        data.push(Value::Object(opening_row));
        data.push(Value::Object(net_change_in_cash));
        data.push(Value::Object(closing_row));
        data.push(Value::Object(Map::new()));
    }

    let columns = build_columns(
        filters.periodicity,
        period_list,
        filters.accumulated_values,
        true,
    );

    let labels: Vec<Value> = period_list
        .iter()
        .map(|p| Value::String(p.label.clone()))
        .collect();
    let mut datasets: Vec<Value> = data
        .iter()
        .filter_map(|row| {
            let obj = row.as_object()?;
            let parent_is_none = match obj.get("parent_section") {
                None | Some(Value::Null) => true,
                _ => false,
            };
            let has_currency = obj
                .get("currency")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if !parent_is_none || !has_currency {
                return None;
            }
            let name = obj
                .get("section")
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace('\'', "");
            let values: Vec<Value> = period_list
                .iter()
                .map(|p| obj.get(&p.key).cloned().unwrap_or(Value::Null))
                .collect();
            let mut ds = Map::new();
            ds.insert("name".into(), Value::String(name));
            ds.insert("values".into(), Value::Array(values));
            Some(Value::Object(ds))
        })
        .collect();
    if datasets.len() >= 2 {
        datasets.truncate(datasets.len() - 2);
    } else {
        datasets.clear();
    }

    let mut chart_data = Map::new();
    chart_data.insert("labels".into(), Value::Array(labels));
    chart_data.insert("datasets".into(), Value::Array(datasets));

    let mut chart = Map::new();
    chart.insert("data".into(), Value::Object(chart_data));
    chart.insert("type".into(), Value::String("bar".to_owned()));
    chart.insert("fieldtype".into(), Value::String("Currency".to_owned()));
    chart.insert("options".into(), Value::String("currency".to_owned()));
    chart.insert("currency".into(), Value::String(currency.to_owned()));

    let report_summary: Vec<Value> = summary_data
        .into_iter()
        .map(|(label, value)| {
            let mut card = Map::new();
            card.insert("value".into(), json_float(value));
            card.insert("label".into(), Value::String(label));
            card.insert("datatype".into(), Value::String("Currency".to_owned()));
            card.insert("currency".into(), Value::String(currency.to_owned()));
            Value::Object(card)
        })
        .collect();

    Some(QueryReportResponse {
        result: data,
        columns,
        message: None,
        chart: Some(Value::Object(chart)),
        report_summary: Some(Value::Array(report_summary)),
        skip_total_row: Value::from(0),
        status: None,
        execution_time: started.elapsed().as_secs_f64(),
        add_total_row: 0,
    })
}

async fn load_report_meta(
    pool: &Pool<MySql>,
    report_name: &str,
) -> Result<Option<ReportMeta>, EngineError> {
    let row = sqlx::query(
        "SELECT `ref_doctype`, `report_type`, `prepared_report`, `add_total_row`, `disabled`, `snapshot_report`, `json` \
         FROM `tabReport` WHERE `name` = ? LIMIT 1",
    )
    .bind(report_name)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| ReportMeta {
        ref_doctype: string_val(&row, "ref_doctype"),
        report_type: string_val(&row, "report_type"),
        prepared_report: row_i64(&row, "prepared_report") != 0,
        add_total_row: row_i64(&row, "add_total_row"),
        disabled: row_i64(&row, "disabled") != 0,
        snapshot_report: row_i64(&row, "snapshot_report") != 0,
        custom_json: string_opt(&row, "json"),
    }))
}

async fn accounting_dimensions_empty(pool: &Pool<MySql>) -> Result<bool, EngineError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM `tabAccounting Dimension`")
        .fetch_one(pool)
        .await?;
    Ok(count == 0)
}

async fn language_is_us_english(
    pool: &Pool<MySql>,
    auth: &AuthContext,
) -> Result<bool, EngineError> {
    let user_language: Option<String> =
        sqlx::query_scalar("SELECT `language` FROM `tabUser` WHERE `name` = ? LIMIT 1")
            .bind(&auth.user)
            .fetch_optional(pool)
            .await?
            .flatten();
    let system_language: Option<String> = sqlx::query_scalar(
        "SELECT `value` FROM `tabSingles` WHERE `doctype` = 'System Settings' AND `field` = 'language' LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    .flatten();
    let language = user_language
        .filter(|s| !s.trim().is_empty())
        .or(system_language)
        .unwrap_or_else(|| "en".to_string());
    Ok(matches!(language.as_str(), "en" | "en-US"))
}

async fn role_rows_for_report(
    pool: &Pool<MySql>,
    report_name: &str,
) -> Result<Result<Vec<String>, FallbackReason>, EngineError> {
    let custom_names: Vec<String> =
        sqlx::query_scalar("SELECT `name` FROM `tabCustom Role` WHERE `report` = ? LIMIT 2")
            .bind(report_name)
            .fetch_all(pool)
            .await?;
    if custom_names.len() > 1 {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }
    if let Some(custom_name) = custom_names.first() {
        let custom_roles: Vec<String> = sqlx::query_scalar(
            "SELECT `role` FROM `tabHas Role` WHERE `parent` = ? AND `parenttype` = 'Custom Role' ORDER BY `idx`",
        )
        .bind(custom_name)
        .fetch_all(pool)
        .await?;
        if !custom_roles.is_empty() {
            return Ok(Ok(custom_roles));
        }
    }
    Ok(Ok(sqlx::query_scalar(
        "SELECT `role` FROM `tabHas Role` WHERE `parent` = ? ORDER BY `creation` DESC",
    )
    .bind(report_name)
    .fetch_all(pool)
    .await?))
}

async fn validate_link_filter_doctype(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    doctype: &str,
) -> Result<Result<(), FallbackReason>, EngineError> {
    if doctype.is_empty() {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }
    let grants = doctype_grants(pool, auth, doctype).await?;
    if grants.owner_only || (!grants.read && !grants.select) {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }
    Ok(Ok(()))
}

async fn authorize_financial_statement(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    report_name: &str,
    filter_map: &Map<String, Value>,
    js_filters: Option<&Value>,
) -> Result<Result<(), FallbackReason>, EngineError> {
    if auth.is_guest() || !auth.enabled {
        return Err(EngineError::Permission("Not permitted".to_string()));
    }
    let permission_query_scripts: i64 = sqlx::query_scalar(GL_PERMISSION_QUERY_SCRIPT_SQL)
        .fetch_one(pool)
        .await?;
    if permission_query_scripts > 0 {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }
    if auth.is_administrator() {
        return Ok(Ok(()));
    }
    if auth.is_restricted || !auth.user_permissions.is_empty() {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }

    let masked_field_rows: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM `tabDocField` WHERE `parent` = 'GL Entry' AND `mask` = 1) \
         + (SELECT COUNT(*) FROM `tabCustom Field` WHERE `dt` = 'GL Entry' AND `mask` = 1) \
         + (SELECT COUNT(*) FROM `tabProperty Setter` WHERE `doc_type` = 'GL Entry' \
            AND `doctype_or_field` = 'DocField' AND `property` = 'mask')",
    )
    .fetch_one(pool)
    .await?;
    if masked_field_rows > 0 {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    let docshare_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM `tabDocShare` WHERE `share_doctype` = 'GL Entry' AND (`user` = ? OR `everyone` = 1)",
    )
    .bind(&auth.user)
    .fetch_one(pool)
    .await?;
    if docshare_rows > 0 {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }

    let perm_query_scripts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM `tabServer Script` \
         WHERE `disabled` = 0 AND `script_type` = 'Permission Query' \
           AND `reference_doctype` = 'GL Entry'",
    )
    .fetch_one(pool)
    .await?;
    if perm_query_scripts > 0 {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }

    let allowed_roles = match role_rows_for_report(pool, report_name).await? {
        Ok(roles) => roles,
        Err(reason) => return Ok(Err(reason)),
    };
    if !allowed_roles.is_empty() && !allowed_roles.iter().any(|r| auth.roles.contains(r)) {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    let gl_grants = doctype_grants(pool, auth, "GL Entry").await?;
    if gl_grants.owner_only {
        return Ok(Err(FallbackReason::RestrictedUserPermissions));
    }
    if !gl_grants.report {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }

    let filter_rows = sqlx::query(
        "SELECT `fieldname`, `fieldtype`, `options` FROM `tabReport Filter` WHERE `parent` = ? ORDER BY `idx`",
    )
    .bind(report_name)
    .fetch_all(pool)
    .await?;
    for row in filter_rows {
        let fieldname = string_val(&row, "fieldname");
        if string_val(&row, "fieldtype") != "Link" || !filter_map.contains_key(&fieldname) {
            continue;
        }
        let doctype = string_val(&row, "options");
        if let Err(reason) = validate_link_filter_doctype(pool, auth, &doctype).await? {
            return Ok(Err(reason));
        }
    }

    if let Some(js_val) = js_filters {
        let Some(items) = js_val.as_array() else {
            return Ok(Err(FallbackReason::UnsupportedEndpoint));
        };
        for item in items {
            let Some(obj) = item.as_object() else {
                return Ok(Err(FallbackReason::UnsupportedEndpoint));
            };
            let fieldtype = obj.get("fieldtype").and_then(Value::as_str).unwrap_or("");
            if fieldtype != "Link" {
                continue;
            }
            let fieldname = obj.get("fieldname").and_then(Value::as_str).unwrap_or("");
            if !filter_map.contains_key(fieldname) {
                continue;
            }
            let doctype = obj.get("options").and_then(Value::as_str).unwrap_or("");
            if let Err(reason) = validate_link_filter_doctype(pool, auth, doctype).await? {
                return Ok(Err(reason));
            }
        }
    }

    Ok(Ok(()))
}

async fn load_numeric_settings_on_conn(
    conn: &mut MySqlConnection,
) -> Result<Option<NumericSettings>, EngineError> {
    let rows = sqlx::query(
        "SELECT `field`, `value` FROM `tabSingles` \
         WHERE `doctype` = 'System Settings' AND `field` IN ('float_precision', 'rounding_method')",
    )
    .fetch_all(conn)
    .await?;
    let mut float_raw: Option<String> = None;
    let mut rounding_raw: Option<String> = None;
    for row in rows {
        match string_val(&row, "field").as_str() {
            "float_precision" => float_raw = string_opt(&row, "value"),
            "rounding_method" => rounding_raw = string_opt(&row, "value"),
            _ => {}
        }
    }
    if let Some(raw) = rounding_raw.as_deref().map(str::trim).filter(|v| !v.is_empty())
        && !matches!(
            raw,
            "Banker's Rounding (legacy)" | "Banker's Rounding" | "Commercial Rounding"
        )
    {
        return Ok(None);
    }
    Ok(Some(NumericSettings {
        float_precision: parse_cint(float_raw.as_deref()),
        rounding_method: RoundingMethod::from_erpnext_str(rounding_raw.as_deref()),
    }))
}

async fn load_accounts_settings_on_conn(
    conn: &mut MySqlConnection,
) -> Result<AccountsSettings, EngineError> {
    let rows = sqlx::query(
        "SELECT `field`, `value` FROM `tabSingles` \
         WHERE `doctype` = 'Accounts Settings' \
           AND `field` IN ('ignore_account_closing_balance', 'ignore_is_opening_check_for_reporting')",
    )
    .fetch_all(conn)
    .await?;
    let mut ignore_closing = false;
    let mut ignore_opening = false;
    for row in rows {
        let truthy = parse_cint(string_opt(&row, "value").as_deref()) != 0;
        match string_val(&row, "field").as_str() {
            "ignore_account_closing_balance" => ignore_closing = truthy,
            "ignore_is_opening_check_for_reporting" => ignore_opening = truthy,
            _ => {}
        }
    }
    Ok(AccountsSettings {
        ignore_account_closing_balance: ignore_closing,
        ignore_is_opening_check_for_reporting: ignore_opening,
    })
}

async fn load_company_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
) -> Result<Option<(String, Option<String>)>, EngineError> {
    let row = sqlx::query(
        "SELECT `default_currency`, `default_finance_book` FROM `tabCompany` WHERE `name` = ? LIMIT 1",
    )
    .bind(company)
    .fetch_optional(conn)
    .await?;
    Ok(row.and_then(|r| {
        let currency = string_val(&r, "default_currency");
        if currency.is_empty() {
            return None;
        }
        let fb = string_opt(&r, "default_finance_book").filter(|s| !s.is_empty());
        Some((currency, fb))
    }))
}

async fn load_zero_cutoff_on_conn(
    conn: &mut MySqlConnection,
    currency: &str,
) -> Result<Option<f64>, EngineError> {
    let row = sqlx::query("SELECT `fraction_units` FROM `tabCurrency` WHERE `name` = ? LIMIT 1")
        .bind(currency)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(|r| {
        let units = row_i64(&r, "fraction_units");
        let denom = if units > 0 { units as f64 } else { 1.0 };
        0.5 / denom
    }))
}

async fn load_fiscal_years_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
) -> Result<Vec<FiscalYearRow>, EngineError> {
    let rows = sqlx::query(
        "SELECT `fy`.`name`, `fy`.`year_start_date`, `fy`.`year_end_date` \
         FROM `tabFiscal Year` AS `fy` \
         WHERE `fy`.`disabled` = 0 \
           AND (NOT EXISTS (SELECT 1 FROM `tabFiscal Year Company` AS `fyc` WHERE `fyc`.`parent` = `fy`.`name`) \
                OR EXISTS (SELECT 1 FROM `tabFiscal Year Company` AS `fyc2` WHERE `fyc2`.`parent` = `fy`.`name` AND `fyc2`.`company` = ?)) \
         ORDER BY CASE WHEN EXISTS (SELECT 1 FROM `tabFiscal Year Company` AS `fyc3` WHERE `fyc3`.`parent` = `fy`.`name` AND `fyc3`.`company` = ?) THEN 0 ELSE 1 END, \
                  `fy`.`year_start_date` DESC",
    )
    .bind(company)
    .bind(company)
    .fetch_all(conn)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let name = string_val(&row, "name");
        let Ok(start) = row.try_get::<NaiveDate, _>("year_start_date") else {
            continue;
        };
        let Ok(end) = row.try_get::<NaiveDate, _>("year_end_date") else {
            continue;
        };
        out.push(FiscalYearRow {
            name,
            year_start_date: start,
            year_end_date: end,
        });
    }
    Ok(out)
}

async fn resolve_fiscal_year_range_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
    from_fy: &str,
    to_fy: &str,
) -> Result<Option<(NaiveDate, NaiveDate)>, EngineError> {
    let fy_scope = "`fy`.`disabled` = 0 AND (\
        NOT EXISTS (SELECT 1 FROM `tabFiscal Year Company` AS `fyc` WHERE `fyc`.`parent` = `fy`.`name`) \
        OR EXISTS (SELECT 1 FROM `tabFiscal Year Company` AS `fyc` WHERE `fyc`.`parent` = `fy`.`name` AND `fyc`.`company` = ?)\
    )";
    let from_sql = format!(
        "SELECT `fy`.`year_start_date` FROM `tabFiscal Year` AS `fy` WHERE `fy`.`name` = ? AND {fy_scope} LIMIT 1"
    );
    let from_start: Option<NaiveDate> = sqlx::query_scalar(&from_sql)
        .bind(from_fy)
        .bind(company)
        .fetch_optional(&mut *conn)
        .await?
        .flatten();
    let to_sql = format!(
        "SELECT `fy`.`year_end_date` FROM `tabFiscal Year` AS `fy` WHERE `fy`.`name` = ? AND {fy_scope} LIMIT 1"
    );
    let to_end: Option<NaiveDate> = sqlx::query_scalar(&to_sql)
        .bind(to_fy)
        .bind(company)
        .fetch_optional(&mut *conn)
        .await?
        .flatten();
    let (Some(start), Some(end)) = (from_start, to_end) else {
        return Ok(None);
    };
    let range_sql = format!(
        "SELECT MIN(`fy`.`year_start_date`) AS `min_start`, MAX(`fy`.`year_end_date`) AS `max_end` \
         FROM `tabFiscal Year` AS `fy` \
         WHERE `fy`.`year_start_date` >= ? AND `fy`.`year_end_date` <= ? AND {fy_scope}"
    );
    let row = sqlx::query(&range_sql)
        .bind(start)
        .bind(end)
        .bind(company)
        .fetch_one(conn)
        .await?;
    let min_start = row
        .try_get::<Option<NaiveDate>, _>("min_start")
        .ok()
        .flatten();
    let max_end = row
        .try_get::<Option<NaiveDate>, _>("max_end")
        .ok()
        .flatten();
    match (min_start, max_end) {
        (Some(s), Some(e)) if e >= s => Ok(Some((s, e))),
        _ => Ok(None),
    }
}

async fn load_accounts_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
    root_type: &str,
) -> Result<Vec<AccountRow>, EngineError> {
    let rows = sqlx::query(
        "SELECT `name`, `account_number`, `parent_account`, `lft`, `rgt`, \
                `account_name`, `include_in_gross`, `account_type`, `is_group` \
         FROM `tabAccount` \
         WHERE `company` = ? AND `root_type` = ? \
         ORDER BY `lft`",
    )
    .bind(company)
    .bind(root_type)
    .fetch_all(conn)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| AccountRow {
            name: string_val(&r, "name"),
            account_number: string_opt(&r, "account_number"),
            parent_account: string_opt(&r, "parent_account"),
            lft: row_i64(&r, "lft"),
            rgt: row_i64(&r, "rgt"),
            account_name: string_val(&r, "account_name"),
            include_in_gross: row_i64(&r, "include_in_gross"),
            account_type: string_opt(&r, "account_type"),
            is_group: row_i64(&r, "is_group"),
            indent: 0,
            period_values: HashMap::new(),
            opening_balance: 0.0,
        })
        .collect())
}

async fn load_roots_on_conn(
    conn: &mut MySqlConnection,
    root_type: &str,
) -> Result<Vec<(i64, i64)>, EngineError> {
    let rows = sqlx::query(
        "SELECT `lft`, `rgt` FROM `tabAccount` WHERE `root_type` = ? AND IFNULL(`parent_account`, '') = ''",
    )
    .bind(root_type)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (row_i64(&r, "lft"), row_i64(&r, "rgt")))
        .collect())
}

async fn has_unmapped_gl_accounts_under_roots(
    conn: &mut MySqlConnection,
    company: &str,
    root_type: &str,
    roots: &[(i64, i64)],
    known_accounts: &HashSet<String>,
) -> Result<bool, EngineError> {
    for &(lft, rgt) in roots {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT `name` FROM `tabAccount` \
             WHERE `is_group` = 0 AND `root_type` = ? AND `lft` >= ? AND `rgt` <= ? AND `company` != ?",
        )
        .bind(root_type)
        .bind(lft)
        .bind(rgt)
        .bind(company)
        .fetch_all(&mut *conn)
        .await?;
        if names.iter().any(|n| !known_accounts.contains(n)) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn load_cf_row_accounts_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
) -> Result<HashMap<&'static str, Vec<String>>, EngineError> {
    let mut out: HashMap<&'static str, Vec<String>> = HashMap::new();
    for section in CF_SECTIONS {
        for &(acct_type, _) in section.account_types {
            let names: Vec<String> = if acct_type != OTHER_BALANCE_SHEET_ACCOUNTS {
                sqlx::query_scalar(
                    "SELECT `name` FROM `tabAccount` \
                     WHERE `is_group` = 0 AND `company` = ? AND `account_type` = ?",
                )
                .bind(company)
                .bind(acct_type)
                .fetch_all(&mut *conn)
                .await?
            } else {
                sqlx::query_scalar(
                    "SELECT `name` FROM `tabAccount` \
                     WHERE `is_group` = 0 AND `company` = ? \
                       AND ((`root_type` IN ('Asset', 'Liability', 'Equity') \
                             AND IFNULL(`account_type`, '') NOT IN ('Depreciation', 'Receivable', 'Payable', 'Stock', 'Fixed Asset', 'Equity', 'Cash', 'Bank')) \
                            OR `account_type` = 'Depreciation')",
                )
                .bind(company)
                .fetch_all(&mut *conn)
                .await?
            };
            out.insert(acct_type, names);
        }
    }
    Ok(out)
}

async fn load_cash_bank_accounts_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
) -> Result<HashSet<String>, EngineError> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT `name` FROM `tabAccount` \
         WHERE `company` = ? AND `is_group` = 0 AND `account_type` IN ('Cash', 'Bank')",
    )
    .bind(company)
    .fetch_all(conn)
    .await?;
    Ok(names.into_iter().collect())
}

fn build_fs_gl_scan_sql(
    company: &str,
    period_list: &[PeriodBucket],
    from_date: Option<NaiveDate>,
    ignore_closing_entries: bool,
) -> String {
    let company_sql = sql_quote(company);
    let end_sql = sql_quote_date(period_list[period_list.len() - 1].to_date);
    let start_clause = from_date
        .map(|d| format!("AND `posting_date` >= {}\n          ", sql_quote_date(d)))
        .unwrap_or_default();
    let closing_clause = if ignore_closing_entries {
        "AND `voucher_type` != 'Period Closing Voucher'\n          "
    } else {
        ""
    };
    format!(
        "SELECT `account`, `posting_date`, `debit`, `credit`, `fiscal_year` \
         FROM `tabGL Entry` FORCE INDEX (`posting_date_company_index`) \
         WHERE `company` = {company_sql} \
           AND `is_cancelled` = 0 \
           AND `posting_date` <= {end_sql} \
           {start_clause}{closing_clause}AND (`finance_book` = '' OR `finance_book` IS NULL)"
    )
}

fn explain_string(row: &MySqlRow, col: &str) -> String {
    string_opt(row, col)
        .or_else(|| string_opt(row, &col.to_ascii_uppercase()))
        .unwrap_or_default()
}

async fn fs_gl_scan_order_proven_on_conn(
    conn: &mut MySqlConnection,
    sql: &str,
) -> Result<bool, EngineError> {
    let rows = raw_fetch_all_conn(conn, &format!("EXPLAIN {sql}")).await?;
    if rows.len() != 1 {
        return Ok(false);
    }
    let row = &rows[0];
    let key = explain_string(row, "key");
    let access = explain_string(row, "type");
    let extra = explain_string(row, "Extra");
    Ok(key == "posting_date_company_index"
        && matches!(access.as_str(), "range" | "index" | "ref")
        && !extra.contains("Using filesort"))
}

fn decimal_py_float(value: Decimal) -> f64 {
    value
        .to_string()
        .parse::<f64>()
        .unwrap_or_else(|_| value.to_f64().unwrap_or(0.0))
}

fn decimal_py_float_val(row: &MySqlRow, col: &str) -> f64 {
    if let Ok(Some(value)) = row.try_get::<Option<Decimal>, _>(col) {
        return decimal_py_float(value);
    }
    if let Ok(Some(value)) = row.try_get::<Option<f64>, _>(col) {
        return value;
    }
    row.try_get::<Option<String>, _>(col)
        .ok()
        .flatten()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0)
}

async fn scan_fs_gl_accumulators_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
    period_list: &[PeriodBucket],
    target_accounts: &HashSet<String>,
    from_date: Option<NaiveDate>,
    ignore_closing_entries: bool,
    accumulated_values: bool,
    ignore_accumulated_values_for_fy: bool,
) -> Result<Option<HashMap<String, FsAccountAccum>>, EngineError> {
    let sql = build_fs_gl_scan_sql(company, period_list, from_date, ignore_closing_entries);
    if !fs_gl_scan_order_proven_on_conn(&mut *conn, &sql).await? {
        return Ok(None);
    }

    let mut accums = HashMap::with_capacity(target_accounts.len());
    let mut stream = conn.fetch(sqlx::raw_sql(sql.as_str()));
    while let Some(row) = stream.try_next().await? {
        let account = string_val(&row, "account");
        if !target_accounts.contains(&account) {
            continue;
        }
        let posting_date = row.try_get::<NaiveDate, _>("posting_date")?;
        let fiscal_year = string_val(&row, "fiscal_year");
        let debit = decimal_py_float_val(&row, "debit");
        let credit = decimal_py_float_val(&row, "credit");
        apply_fs_gl_row(
            &mut accums,
            &account,
            posting_date,
            &fiscal_year,
            debit,
            credit,
            period_list,
            accumulated_values,
            ignore_accumulated_values_for_fy,
        );
    }
    drop(stream);
    Ok(Some(accums))
}

fn leaf_names_under_roots(accounts: &[AccountRow], roots: &[(i64, i64)]) -> HashSet<String> {
    accounts
        .iter()
        .filter(|acc| {
            acc.is_group == 0
                && roots
                    .iter()
                    .any(|&(lft, rgt)| acc.lft >= lft && acc.rgt <= rgt)
        })
        .map(|acc| acc.name.clone())
        .collect()
}

fn build_cf_gl_sql(
    company: &str,
    period_list: &[PeriodBucket],
    show_opening_and_closing: bool,
    ignore_is_opening: bool,
) -> String {
    let case_sql = build_bucket_case_sql(period_list, show_opening_and_closing);
    let company_sql = sql_quote(company);
    let start_date = period_list[0].year_start_date;
    let end_date = period_list[period_list.len() - 1].to_date;
    let start_sql = sql_quote_date(start_date);
    let end_sql = sql_quote_date(end_date);
    let index_hint = if !show_opening_and_closing
        && (end_date - start_date).num_days() <= SHORT_WINDOW_INDEX_MAX_DAYS
    {
        " FORCE INDEX (`posting_date_company_index`)"
    } else {
        ""
    };
    let where_dates = if show_opening_and_closing {
        if ignore_is_opening {
            format!("`posting_date` <= {end_sql}")
        } else {
            format!("(`posting_date` <= {end_sql} OR `is_opening` = 'Yes')")
        }
    } else {
        format!("`posting_date` >= {start_sql} AND `posting_date` <= {end_sql}")
    };
    format!(
        "SELECT `account`, {case_sql} AS `bucket`, `fiscal_year`, `is_cancelled`, \
                CASE WHEN `voucher_type` = 'Period Closing Voucher' THEN 1 ELSE 0 END AS `is_pcv`, \
                CASE WHEN `is_opening` = 'Yes' THEN 1 WHEN `is_opening` IS NULL THEN 2 ELSE 0 END AS `open_state`, \
                SUM(`debit`) AS `sum_debit`, SUM(`credit`) AS `sum_credit` \
         FROM `tabGL Entry`{index_hint} \
         WHERE `company` = {company_sql} \
           AND `is_cancelled` = 0 \
           AND {where_dates} \
           AND (`finance_book` = '' OR `finance_book` IS NULL) \
         GROUP BY `account`, `bucket`, `fiscal_year`, `is_cancelled`, `is_pcv`, `open_state` \
         ORDER BY NULL"
    )
}

async fn load_gl_buckets_cf_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
    period_list: &[PeriodBucket],
    show_opening_and_closing: bool,
    ignore_is_opening: bool,
) -> Result<Vec<GlBucketRow>, EngineError> {
    let sql = build_cf_gl_sql(
        company,
        period_list,
        show_opening_and_closing,
        ignore_is_opening,
    );
    let rows = raw_fetch_all_conn(conn, &sql).await?;

    Ok(rows
        .into_iter()
        .map(|r| GlBucketRow {
            account: string_val(&r, "account"),
            bucket: row_i64(&r, "bucket") as i32,
            fiscal_year: string_val(&r, "fiscal_year"),
            is_cancelled: row_i64(&r, "is_cancelled"),
            is_pcv: row_i64(&r, "is_pcv"),
            open_state: row_i64(&r, "open_state"),
            sum_debit: decimal_exact_val(&r, "sum_debit"),
            sum_credit: decimal_exact_val(&r, "sum_credit"),
        })
        .collect())
}

pub async fn run_financial_statement_report(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    req: &QueryReportRequest,
) -> EngineResult<QueryReportResponse> {
    let started = Instant::now();
    let Some(kind) = StatementKind::from_report_name(&req.report_name) else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let Some(filter_map) = req.filters.as_object() else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let Some(filters) = parse_fs_filters(kind, filter_map) else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let Some(meta) = load_report_meta(pool, kind.report_name()).await? else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    if meta.ref_doctype != "GL Entry"
        || meta.report_type != "Script Report"
        || meta.disabled
        || meta.snapshot_report
        || meta.add_total_row != 0
        || meta
            .custom_json
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || (meta.prepared_report && !req.ignore_prepared_report)
    {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if !accounting_dimensions_empty(pool).await?
        || !language_is_us_english(pool, auth).await?
        || link_titles_may_apply(pool, FS_LINK_DOCTYPES).await?
    {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    if let Err(reason) = authorize_financial_statement(
        pool,
        auth,
        kind.report_name(),
        filter_map,
        req.js_filters.as_ref(),
    )
    .await?
    {
        return Ok(EngineOutcome::fallback(reason));
    }

    let mut tx = begin_repeatable_read_ro(pool).await?;

    let Some((currency, default_fb)) = load_company_on_conn(&mut *tx, &filters.company).await?
    else {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    if default_finance_book_fallback_required(filter_map, default_fb.as_deref()) {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    }
    let Some(zero_cutoff) = load_zero_cutoff_on_conn(&mut *tx, &currency).await? else {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let Some(settings) = load_numeric_settings_on_conn(&mut *tx).await? else {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    let accounts_settings = load_accounts_settings_on_conn(&mut *tx).await?;
    let fiscal_years = load_fiscal_years_on_conn(&mut *tx, &filters.company).await?;

    let date_range = match filters.filter_based_on {
        FilterBasedOn::FiscalYear => {
            resolve_fiscal_year_range_on_conn(
                &mut *tx,
                &filters.company,
                filters.from_fiscal_year.as_deref().unwrap_or(""),
                filters.to_fiscal_year.as_deref().unwrap_or(""),
            )
            .await?
        }
        FilterBasedOn::DateRange => match (filters.period_start_date, filters.period_end_date) {
            (Some(s), Some(e)) => Some((s, e)),
            _ => None,
        },
    };
    let Some((year_start_date, year_end_date)) = date_range else {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };

    let label_accumulated = match kind {
        StatementKind::CashFlow => filters.accumulated_values,
        StatementKind::ProfitAndLoss | StatementKind::BalanceSheet => false,
    };
    let Some(period_list) = build_period_list(
        year_start_date,
        year_end_date,
        filters.filter_based_on,
        filters.periodicity,
        label_accumulated,
        &fiscal_years,
    ) else {
        tx.rollback().await?;
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };

    if kind == StatementKind::BalanceSheet && !accounts_settings.ignore_account_closing_balance {
        let pcv_count: i64 = sqlx::query_scalar(BS_ACCOUNT_CLOSING_BALANCE_PROBE_SQL)
            .bind(&filters.company)
            .bind(period_list[0].year_start_date)
            .fetch_one(&mut *tx)
            .await?;
        if balance_sheet_pcv_fallback_required(
            accounts_settings.ignore_account_closing_balance,
            pcv_count,
        ) {
            tx.rollback().await?;
            return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
        }
    }

    let response = match kind {
        StatementKind::ProfitAndLoss => {
            let income_accounts =
                load_accounts_on_conn(&mut *tx, &filters.company, "Income").await?;
            let expense_accounts =
                load_accounts_on_conn(&mut *tx, &filters.company, "Expense").await?;
            let income_roots = load_roots_on_conn(&mut *tx, "Income").await?;
            let expense_roots = load_roots_on_conn(&mut *tx, "Expense").await?;
            let income_names: HashSet<String> =
                income_accounts.iter().map(|a| a.name.clone()).collect();
            let expense_names: HashSet<String> =
                expense_accounts.iter().map(|a| a.name.clone()).collect();
            if has_unmapped_gl_accounts_under_roots(
                &mut *tx,
                &filters.company,
                "Income",
                &income_roots,
                &income_names,
            )
            .await?
                || has_unmapped_gl_accounts_under_roots(
                    &mut *tx,
                    &filters.company,
                    "Expense",
                    &expense_roots,
                    &expense_names,
                )
                .await?
            {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            }
            let mut scan_targets = leaf_names_under_roots(&income_accounts, &income_roots);
            scan_targets.extend(leaf_names_under_roots(&expense_accounts, &expense_roots));
            let Some(gl_accums) = scan_fs_gl_accumulators_on_conn(
                &mut *tx,
                &filters.company,
                &period_list,
                &scan_targets,
                Some(period_list[0].year_start_date),
                true,
                filters.accumulated_values,
                false,
            )
            .await?
            else {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            tx.rollback().await?;

            let Some(income) = compute_root_type_data(
                income_accounts,
                &income_roots,
                "Income",
                "Credit",
                &period_list,
                &gl_accums,
                &currency,
                zero_cutoff,
                filters.accumulated_values,
                filters.show_zero_values,
                settings.rounding_method,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            let Some(expense) = compute_root_type_data(
                expense_accounts,
                &expense_roots,
                "Expense",
                "Debit",
                &period_list,
                &gl_accums,
                &currency,
                zero_cutoff,
                filters.accumulated_values,
                filters.show_zero_values,
                settings.rounding_method,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            build_pnl_response(
                &filters,
                &period_list,
                income,
                expense,
                &currency,
                settings.rounding_method,
                started,
            )
        }
        StatementKind::BalanceSheet => {
            let asset_accounts = load_accounts_on_conn(&mut *tx, &filters.company, "Asset").await?;
            let liability_accounts =
                load_accounts_on_conn(&mut *tx, &filters.company, "Liability").await?;
            let equity_accounts =
                load_accounts_on_conn(&mut *tx, &filters.company, "Equity").await?;
            let asset_roots = load_roots_on_conn(&mut *tx, "Asset").await?;
            let liability_roots = load_roots_on_conn(&mut *tx, "Liability").await?;
            let equity_roots = load_roots_on_conn(&mut *tx, "Equity").await?;
            let asset_names: HashSet<String> =
                asset_accounts.iter().map(|a| a.name.clone()).collect();
            let liability_names: HashSet<String> =
                liability_accounts.iter().map(|a| a.name.clone()).collect();
            let equity_names: HashSet<String> =
                equity_accounts.iter().map(|a| a.name.clone()).collect();
            if has_unmapped_gl_accounts_under_roots(
                &mut *tx,
                &filters.company,
                "Asset",
                &asset_roots,
                &asset_names,
            )
            .await?
                || has_unmapped_gl_accounts_under_roots(
                    &mut *tx,
                    &filters.company,
                    "Liability",
                    &liability_roots,
                    &liability_names,
                )
                .await?
                || has_unmapped_gl_accounts_under_roots(
                    &mut *tx,
                    &filters.company,
                    "Equity",
                    &equity_roots,
                    &equity_names,
                )
                .await?
            {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            }
            let mut scan_targets = leaf_names_under_roots(&asset_accounts, &asset_roots);
            scan_targets.extend(leaf_names_under_roots(
                &liability_accounts,
                &liability_roots,
            ));
            scan_targets.extend(leaf_names_under_roots(&equity_accounts, &equity_roots));
            let Some(gl_accums) = scan_fs_gl_accumulators_on_conn(
                &mut *tx,
                &filters.company,
                &period_list,
                &scan_targets,
                None,
                false,
                filters.accumulated_values,
                false,
            )
            .await?
            else {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            tx.rollback().await?;

            let Some(asset) = compute_root_type_data(
                asset_accounts,
                &asset_roots,
                "Asset",
                "Debit",
                &period_list,
                &gl_accums,
                &currency,
                zero_cutoff,
                filters.accumulated_values,
                filters.show_zero_values,
                settings.rounding_method,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            let Some(liability) = compute_root_type_data(
                liability_accounts,
                &liability_roots,
                "Liability",
                "Credit",
                &period_list,
                &gl_accums,
                &currency,
                zero_cutoff,
                filters.accumulated_values,
                filters.show_zero_values,
                settings.rounding_method,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            let Some(equity) = compute_root_type_data(
                equity_accounts,
                &equity_roots,
                "Equity",
                "Credit",
                &period_list,
                &gl_accums,
                &currency,
                zero_cutoff,
                filters.accumulated_values,
                filters.show_zero_values,
                settings.rounding_method,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            build_balance_sheet_response(
                &filters,
                &period_list,
                asset,
                liability,
                equity,
                &currency,
                settings,
                started,
            )
        }
        StatementKind::CashFlow => {
            if cf_validate_bucket_alignment(&period_list, filters.accumulated_values, &fiscal_years)
                .is_none()
            {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            }
            let income_accounts =
                load_accounts_on_conn(&mut *tx, &filters.company, "Income").await?;
            let expense_accounts =
                load_accounts_on_conn(&mut *tx, &filters.company, "Expense").await?;
            let income_roots = load_roots_on_conn(&mut *tx, "Income").await?;
            let expense_roots = load_roots_on_conn(&mut *tx, "Expense").await?;
            let income_names: HashSet<String> =
                income_accounts.iter().map(|a| a.name.clone()).collect();
            let expense_names: HashSet<String> =
                expense_accounts.iter().map(|a| a.name.clone()).collect();
            if has_unmapped_gl_accounts_under_roots(
                &mut *tx,
                &filters.company,
                "Income",
                &income_roots,
                &income_names,
            )
            .await?
                || has_unmapped_gl_accounts_under_roots(
                    &mut *tx,
                    &filters.company,
                    "Expense",
                    &expense_roots,
                    &expense_names,
                )
                .await?
            {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            }
            let mut scan_targets = leaf_names_under_roots(&income_accounts, &income_roots);
            scan_targets.extend(leaf_names_under_roots(&expense_accounts, &expense_roots));
            let Some(gl_accums) = scan_fs_gl_accumulators_on_conn(
                &mut *tx,
                &filters.company,
                &period_list,
                &scan_targets,
                Some(period_list[0].year_start_date),
                true,
                filters.accumulated_values,
                true,
            )
            .await?
            else {
                tx.rollback().await?;
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            let row_accounts = load_cf_row_accounts_on_conn(&mut *tx, &filters.company).await?;
            let cash_bank_accounts = if filters.show_opening_and_closing_balance {
                load_cash_bank_accounts_on_conn(&mut *tx, &filters.company).await?
            } else {
                HashSet::new()
            };
            let gl_rows = load_gl_buckets_cf_on_conn(
                &mut *tx,
                &filters.company,
                &period_list,
                filters.show_opening_and_closing_balance,
                accounts_settings.ignore_is_opening_check_for_reporting,
            )
            .await?;
            tx.rollback().await?;

            let Some(income) = compute_root_type_data(
                income_accounts,
                &income_roots,
                "Income",
                "Credit",
                &period_list,
                &gl_accums,
                &currency,
                zero_cutoff,
                filters.accumulated_values,
                filters.show_zero_values,
                settings.rounding_method,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            let Some(expense) = compute_root_type_data(
                expense_accounts,
                &expense_roots,
                "Expense",
                "Debit",
                &period_list,
                &gl_accums,
                &currency,
                zero_cutoff,
                filters.accumulated_values,
                filters.show_zero_values,
                settings.rounding_method,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            let Some(resp) = build_cash_flow_response(
                &filters,
                &period_list,
                &fiscal_years,
                income,
                expense,
                &gl_rows,
                &row_accounts,
                &cash_bank_accounts,
                accounts_settings,
                &currency,
                settings.rounding_method,
                started,
            ) else {
                return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
            };
            resp
        }
    };

    Ok(EngineOutcome::handled(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_fiscal_years() -> Vec<FiscalYearRow> {
        vec![
            FiscalYearRow {
                name: "2026".to_owned(),
                year_start_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
                year_end_date: NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
            },
            FiscalYearRow {
                name: "2025".to_owned(),
                year_start_date: NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
                year_end_date: NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
            },
        ]
    }

    fn make_acc(
        name: &str,
        parent: Option<&str>,
        lft: i64,
        rgt: i64,
        _root_type: &str,
        _report_type: &str,
        is_group: i64,
        account_type: Option<&str>,
    ) -> AccountRow {
        AccountRow {
            name: name.to_owned(),
            account_number: None,
            parent_account: parent.map(ToOwned::to_owned),
            lft,
            rgt,
            account_name: name.trim_end_matches(" - KMD").to_owned(),
            include_in_gross: 0,
            account_type: account_type.map(ToOwned::to_owned),
            is_group,
            indent: 0,
            period_values: HashMap::new(),
            opening_balance: 0.0,
        }
    }

    fn test_gl_accums(
        rows: &[(&str, NaiveDate, &str, f64, f64)],
        periods: &[PeriodBucket],
        accumulated_values: bool,
        ignore_accumulated_values_for_fy: bool,
    ) -> HashMap<String, FsAccountAccum> {
        let mut out = HashMap::new();
        for &(account, posting_date, fiscal_year, debit, credit) in rows {
            apply_fs_gl_row(
                &mut out,
                account,
                posting_date,
                fiscal_year,
                debit,
                credit,
                periods,
                accumulated_values,
                ignore_accumulated_values_for_fy,
            );
        }
        out
    }

    #[test]
    fn filter_parser_accepts_certified_shapes_and_rejects_unsupported() {
        let ok_pnl = json!({
            "company": "Khit Me Distribution",
            "filter_based_on": "Fiscal Year",
            "from_fiscal_year": "2026",
            "to_fiscal_year": "2026",
            "periodicity": "Yearly",
            "accumulated_values": 0,
            "include_default_book_entries": 1,
            "selected_view": "Report"
        });
        assert!(
            parse_fs_filters(StatementKind::ProfitAndLoss, ok_pnl.as_object().unwrap()).is_some()
        );

        for (key, val) in [
            ("cost_center", json!(["Main - KMD"])),
            ("project", json!(["PROJ-1"])),
            ("finance_book", json!("IFRS")),
            ("presentation_currency", json!("MMK")),
            ("report_template", json!("Custom Template")),
            ("group_by_dimension", json!("Cost Center")),
            ("selected_view", json!("Growth")),
            ("selected_view", json!("Margin")),
            ("custom_dim", json!("Branch-A")),
        ] {
            let mut m = ok_pnl.as_object().unwrap().clone();
            m.insert(key.to_owned(), val);
            assert!(
                parse_fs_filters(StatementKind::ProfitAndLoss, &m).is_none(),
                "expected fallback for {key}"
            );
        }
    }

    #[test]
    fn period_list_matches_yearly_monthly_and_accumulated_labels() {
        let fys = sample_fiscal_years();
        let y_start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let y_end = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();

        let monthly = build_period_list(
            y_start,
            y_end,
            FilterBasedOn::FiscalYear,
            Periodicity::Monthly,
            false,
            &fys,
        )
        .unwrap();
        assert_eq!(monthly.len(), 12);
        assert_eq!(monthly[0].key, "jan_2026");
        assert_eq!(monthly[0].label, "Jan 2026");
        assert_eq!(monthly[8].key, "sep_2026");
        assert_eq!(monthly[8].label, "Sep 2026");
        assert_eq!(monthly[11].key, "dec_2026");
        assert_eq!(monthly[11].label, "Dec 2026");

        let cf_acc = build_period_list(
            y_start,
            y_end,
            FilterBasedOn::FiscalYear,
            Periodicity::Monthly,
            true,
            &fys,
        )
        .unwrap();
        assert_eq!(cf_acc[0].label, "Jan 26-Jan 26");
        assert_eq!(cf_acc[9].label, "Jan 26-Oct 26");

        let yearly = build_period_list(
            NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 31).unwrap(),
            FilterBasedOn::DateRange,
            Periodicity::Yearly,
            false,
            &fys,
        )
        .unwrap();
        assert_eq!(yearly.len(), 1);
        assert_eq!(yearly[0].key, "oct_2026");
        assert_eq!(yearly[0].label, "2026");
    }

    #[test]
    fn pnl_math_and_wire_shape_match_erpnext() {
        let fys = sample_fiscal_years();
        let periods = build_period_list(
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
            FilterBasedOn::FiscalYear,
            Periodicity::Yearly,
            false,
            &fys,
        )
        .unwrap();

        let income_accs = vec![
            make_acc(
                "Income - KMD",
                None,
                1,
                4,
                "Income",
                "Profit and Loss",
                1,
                None,
            ),
            make_acc(
                "Sales - KMD",
                Some("Income - KMD"),
                2,
                3,
                "Income",
                "Profit and Loss",
                0,
                Some("Income Account"),
            ),
        ];
        let expense_accs = vec![
            make_acc(
                "Expenses - KMD",
                None,
                5,
                8,
                "Expense",
                "Profit and Loss",
                1,
                None,
            ),
            make_acc(
                "COGS - KMD",
                Some("Expenses - KMD"),
                6,
                7,
                "Expense",
                "Profit and Loss",
                0,
                Some("Cost of Goods Sold"),
            ),
        ];
        let gl_accums = test_gl_accums(
            &[
                (
                    "Sales - KMD",
                    NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(),
                    "2026",
                    0.0,
                    1000.0,
                ),
                (
                    "COGS - KMD",
                    NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(),
                    "2026",
                    650.25,
                    0.0,
                ),
            ],
            &periods,
            false,
            false,
        );

        let income = compute_root_type_data(
            income_accs,
            &[(1, 4)],
            "Income",
            "Credit",
            &periods,
            &gl_accums,
            "USD",
            0.005,
            false,
            false,
            RoundingMethod::BankersLegacy,
        )
        .unwrap();
        let expense = compute_root_type_data(
            expense_accs,
            &[(5, 8)],
            "Expense",
            "Debit",
            &periods,
            &gl_accums,
            "USD",
            0.005,
            false,
            false,
            RoundingMethod::BankersLegacy,
        )
        .unwrap();
        let filters = FsFilters {
            company: "Khit Me Distribution".to_owned(),
            filter_based_on: FilterBasedOn::FiscalYear,
            from_fiscal_year: Some("2026".to_owned()),
            to_fiscal_year: Some("2026".to_owned()),
            period_start_date: None,
            period_end_date: None,
            periodicity: Periodicity::Yearly,
            accumulated_values: false,
            show_zero_values: false,
            show_opening_and_closing_balance: false,
        };
        let resp = build_pnl_response(
            &filters,
            &periods,
            income,
            expense,
            "USD",
            RoundingMethod::BankersLegacy,
            Instant::now(),
        );

        assert_eq!(resp.skip_total_row, json!(349.75));
        assert_eq!(resp.result.len(), 9);
        assert_eq!(resp.result[8]["account"], "'Profit for the year'");
        assert_eq!(resp.result[8]["dec_2026"], 349.75);
        assert_eq!(
            resp.report_summary.as_ref().unwrap()[2]["label"],
            "Profit This Year"
        );
        assert_eq!(
            resp.report_summary.as_ref().unwrap()[2]["indicator"],
            "Green"
        );
    }

    #[test]
    fn balance_sheet_unclosed_profit_loss_mutates_provisional_before_summary() {
        let fys = sample_fiscal_years();
        let periods = build_period_list(
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
            FilterBasedOn::FiscalYear,
            Periodicity::Yearly,
            false,
            &fys,
        )
        .unwrap();
        let assets = vec![
            make_acc(
                "Assets - KMD",
                None,
                1,
                4,
                "Asset",
                "Balance Sheet",
                1,
                None,
            ),
            make_acc(
                "Cash - KMD",
                Some("Assets - KMD"),
                2,
                3,
                "Asset",
                "Balance Sheet",
                0,
                Some("Cash"),
            ),
        ];
        let liabs = vec![
            make_acc(
                "Liabilities - KMD",
                None,
                5,
                8,
                "Liability",
                "Balance Sheet",
                1,
                None,
            ),
            make_acc(
                "Creditors - KMD",
                Some("Liabilities - KMD"),
                6,
                7,
                "Liability",
                "Balance Sheet",
                0,
                Some("Payable"),
            ),
        ];
        let eqs = vec![make_acc(
            "Equity - KMD",
            None,
            9,
            10,
            "Equity",
            "Balance Sheet",
            1,
            None,
        )];
        let gl_accums = test_gl_accums(
            &[
                (
                    "Cash - KMD",
                    NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                    "2025",
                    200.0,
                    0.0,
                ),
                (
                    "Cash - KMD",
                    NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(),
                    "2026",
                    300.0,
                    0.0,
                ),
                (
                    "Creditors - KMD",
                    NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                    "2025",
                    0.0,
                    50.0,
                ),
            ],
            &periods,
            true,
            false,
        );

        let asset_rows = compute_root_type_data(
            assets,
            &[(1, 4)],
            "Asset",
            "Debit",
            &periods,
            &gl_accums,
            "USD",
            0.005,
            true,
            false,
            RoundingMethod::BankersLegacy,
        )
        .unwrap();
        let liab_rows = compute_root_type_data(
            liabs,
            &[(5, 8)],
            "Liability",
            "Credit",
            &periods,
            &gl_accums,
            "USD",
            0.005,
            true,
            false,
            RoundingMethod::BankersLegacy,
        )
        .unwrap();
        let eq_rows = compute_root_type_data(
            eqs,
            &[(9, 10)],
            "Equity",
            "Credit",
            &periods,
            &gl_accums,
            "USD",
            0.005,
            true,
            false,
            RoundingMethod::BankersLegacy,
        )
        .unwrap();
        let filters = FsFilters {
            company: "Khit Me Distribution".to_owned(),
            filter_based_on: FilterBasedOn::FiscalYear,
            from_fiscal_year: Some("2026".to_owned()),
            to_fiscal_year: Some("2026".to_owned()),
            period_start_date: None,
            period_end_date: None,
            periodicity: Periodicity::Yearly,
            accumulated_values: true,
            show_zero_values: false,
            show_opening_and_closing_balance: false,
        };
        let resp = build_balance_sheet_response(
            &filters,
            &periods,
            asset_rows,
            liab_rows,
            eq_rows,
            "USD",
            NumericSettings {
                float_precision: 2,
                rounding_method: RoundingMethod::BankersLegacy,
            },
            Instant::now(),
        );

        assert_eq!(
            resp.message,
            Some(json!("Previous Financial Year is not closed"))
        );
        assert_eq!(resp.report_summary.as_ref().unwrap()[3]["value"], 300.0);
        assert_eq!(resp.skip_total_row, json!(450.0));
        assert!(resp.result.iter().any(|r| {
            r.get("account").and_then(Value::as_str)
                == Some("'Unclosed Fiscal Years Profit / Loss (Credit)'")
                && r.get("dec_2026").and_then(Value::as_f64) == Some(150.0)
        }));
    }

    #[test]
    fn cash_flow_sign_flip_depreciation_and_chart_slice_match_erpnext() {
        let fys = sample_fiscal_years();
        let periods = build_period_list(
            NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 31).unwrap(),
            FilterBasedOn::DateRange,
            Periodicity::Yearly,
            false,
            &fys,
        )
        .unwrap();
        let mut row_accounts: HashMap<&'static str, Vec<String>> = HashMap::new();
        row_accounts.insert("Depreciation", vec!["Dep - KMD".to_owned()]);
        row_accounts.insert("Receivable", vec!["Debtors - KMD".to_owned()]);
        row_accounts.insert("Payable", vec![]);
        row_accounts.insert("Stock", vec![]);
        row_accounts.insert(OTHER_BALANCE_SHEET_ACCOUNTS, vec!["Dep - KMD".to_owned()]);
        row_accounts.insert("Fixed Asset", vec![]);
        row_accounts.insert("Equity", vec![]);

        let gl = vec![
            GlBucketRow {
                account: "Dep - KMD".to_owned(),
                bucket: 1,
                fiscal_year: "2026".to_owned(),
                is_cancelled: 0,
                is_pcv: 0,
                open_state: 0,
                sum_debit: Decimal::new(2500, 2),
                sum_credit: Decimal::ZERO,
            },
            GlBucketRow {
                account: "Debtors - KMD".to_owned(),
                bucket: 1,
                fiscal_year: "2026".to_owned(),
                is_cancelled: 0,
                is_pcv: 0,
                open_state: 0,
                sum_debit: Decimal::new(10000, 2),
                sum_credit: Decimal::new(4000, 2),
            },
        ];
        let filters = FsFilters {
            company: "Khit Me Distribution".to_owned(),
            filter_based_on: FilterBasedOn::DateRange,
            from_fiscal_year: None,
            to_fiscal_year: None,
            period_start_date: Some(NaiveDate::from_ymd_opt(2026, 10, 1).unwrap()),
            period_end_date: Some(NaiveDate::from_ymd_opt(2026, 10, 31).unwrap()),
            periodicity: Periodicity::Yearly,
            accumulated_values: false,
            show_zero_values: false,
            show_opening_and_closing_balance: false,
        };
        let resp = build_cash_flow_response(
            &filters,
            &periods,
            &fys,
            Vec::new(),
            Vec::new(),
            &gl,
            &row_accounts,
            &HashSet::new(),
            AccountsSettings {
                ignore_account_closing_balance: false,
                ignore_is_opening_check_for_reporting: false,
            },
            "USD",
            RoundingMethod::BankersLegacy,
            Instant::now(),
        )
        .unwrap();

        assert_eq!(resp.skip_total_row, json!(0));
        let dep_row = resp
            .result
            .iter()
            .find(|r| r.get("section") == Some(&json!("Depreciation")))
            .unwrap();
        assert_eq!(dep_row["oct_2026"], 25.0);
        let other_row = resp
            .result
            .iter()
            .find(|r| {
                r.get("section") == Some(&json!("Net Change in Other Balance Sheet Accounts"))
            })
            .unwrap();
        assert_eq!(other_row["oct_2026"], -25.0);
        let payable_row = resp
            .result
            .iter()
            .find(|r| r.get("section") == Some(&json!("Net Change in Accounts Payable")))
            .unwrap();
        assert_eq!(payable_row["oct_2026"], json!(0));
        assert!(payable_row["oct_2026"].is_i64());
        assert_eq!(
            resp.chart.as_ref().unwrap()["data"]["datasets"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
    }

    #[test]
    fn fs_scan_sql_forces_index_and_clean_date_bounds() {
        let fys = sample_fiscal_years();
        let periods = build_period_list(
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 3, 31).unwrap(),
            FilterBasedOn::DateRange,
            Periodicity::Monthly,
            false,
            &fys,
        )
        .unwrap();
        let sql = build_bucket_case_sql(&periods, true);
        assert!(sql.contains("WHEN `posting_date` < '2026-01-01' THEN 0"));
        assert!(sql.contains("WHEN `posting_date` <= '2026-01-31' THEN 1"));
        assert!(sql.contains("WHEN `posting_date` <= '2026-02-28' THEN 2"));
        assert!(sql.contains("WHEN `posting_date` <= '2026-03-31' THEN 3"));

        let scan_sql = build_fs_gl_scan_sql(
            "Khit Me Distribution",
            &periods,
            Some(periods[0].year_start_date),
            true,
        );
        assert!(scan_sql.contains("`posting_date` >= '2026-01-01'"));
        assert!(scan_sql.contains("`posting_date` <= '2026-03-31'"));
        assert!(scan_sql.contains("FORCE INDEX (`posting_date_company_index`)"));
        assert!(!scan_sql.contains("ORDER BY"));

        let cf_sql = build_cf_gl_sql("Khit Me Distribution", &periods, false, false);
        assert!(cf_sql.contains("`posting_date` >= '2026-01-01'"));
        assert!(cf_sql.contains("`posting_date` <= '2026-03-31'"));
        assert!(!cf_sql.contains("FORCE INDEX"));

        let short_periods = build_period_list(
            NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 10, 31).unwrap(),
            FilterBasedOn::DateRange,
            Periodicity::Yearly,
            false,
            &fys,
        )
        .unwrap();
        let short_scan_sql = build_fs_gl_scan_sql(
            "Khit Me Distribution",
            &short_periods,
            Some(short_periods[0].year_start_date),
            true,
        );
        assert!(short_scan_sql.contains("FORCE INDEX (`posting_date_company_index`)"));
        let short_cf_sql = build_cf_gl_sql("Khit Me Distribution", &short_periods, false, false);
        assert!(short_cf_sql.contains("FORCE INDEX (`posting_date_company_index`)"));
        let short_cf_open_sql =
            build_cf_gl_sql("Khit Me Distribution", &short_periods, true, false);
        assert!(!short_cf_open_sql.contains("FORCE INDEX"));
    }

    #[test]
    fn finance_book_and_pcv_fallback_guards_match_oracle_cases() {
        let mut filters = Map::new();
        filters.insert("include_default_book_entries".into(), json!(1));
        assert!(default_finance_book_fallback_required(
            &filters,
            Some("Default FB")
        ));
        assert!(!default_finance_book_fallback_required(&filters, None));
        filters.insert("include_default_book_entries".into(), json!(0));
        assert!(!default_finance_book_fallback_required(
            &filters,
            Some("Default FB")
        ));
        filters.remove("include_default_book_entries");
        assert!(!default_finance_book_fallback_required(
            &filters,
            Some("Default FB")
        ));

        assert!(balance_sheet_pcv_fallback_required(false, 1));
        assert!(!balance_sheet_pcv_fallback_required(false, 0));
        assert!(!balance_sheet_pcv_fallback_required(true, 1));
        assert!(BS_ACCOUNT_CLOSING_BALANCE_PROBE_SQL.contains("`docstatus` = 1"));
        assert!(BS_ACCOUNT_CLOSING_BALANCE_PROBE_SQL.contains("`company` = ?"));
        assert!(BS_ACCOUNT_CLOSING_BALANCE_PROBE_SQL.contains("`period_end_date` < ?"));
    }

    #[test]
    fn permission_query_probe_is_disabled_aware_and_scoped_to_gl_account() {
        assert!(GL_PERMISSION_QUERY_SCRIPT_SQL.contains("`disabled` = 0"));
        assert!(GL_PERMISSION_QUERY_SCRIPT_SQL.contains("`script_type` = 'Permission Query'"));
        assert!(GL_PERMISSION_QUERY_SCRIPT_SQL.contains("'GL Entry'"));
        assert!(GL_PERMISSION_QUERY_SCRIPT_SQL.contains("'Account'"));
    }

    #[test]
    fn opening_balance_uses_left_to_right_row_float_accumulation() {
        let fys = sample_fiscal_years();
        let periods = build_period_list(
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 12, 31).unwrap(),
            FilterBasedOn::FiscalYear,
            Periodicity::Yearly,
            false,
            &fys,
        )
        .unwrap();
        let pre_fy = NaiveDate::from_ymd_opt(2025, 6, 1).unwrap();
        let accums = test_gl_accums(
            &[
                ("Cash - KMD", pre_fy, "2025", 1.0, 0.0),
                ("Cash - KMD", pre_fy, "2025", 1.0e16, 0.0),
                ("Cash - KMD", pre_fy, "2025", 0.0, 1.0e16),
            ],
            &periods,
            false,
            false,
        );
        assert_eq!(
            accums["Cash - KMD"].opening_balance.to_bits(),
            0.0_f64.to_bits()
        );
    }

    #[test]
    fn py_float_sum_matches_cpython_compensated_sum() {
        let monthly_net_profits = [
            3_821_424.88_f64,
            3_699_113.37_f64,
            3_919_449.769_999_999_6_f64,
            3_901_466.54_f64,
            4_056_827.71_f64,
            4_064_555.77_f64,
            3_981_103.690_000_000_4_f64,
            3_900_545.33_f64,
            3_834_187.949_999_999_7_f64,
            3_767_207.7_f64,
            7_602_412.379_999_999_f64,
        ];
        let naive: f64 = monthly_net_profits.iter().copied().sum();
        assert_eq!(naive.to_bits(), 46_548_295.09_f64.to_bits());
        assert_eq!(
            py_float_sum(monthly_net_profits).to_bits(),
            46_548_295.089_999_996_f64.to_bits()
        );
    }
}
