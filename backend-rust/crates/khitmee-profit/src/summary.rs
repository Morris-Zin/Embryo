//! Clean-day `Fast Gross Profit` summary reader (`Warehouse` & `Monthly`).
//!
//! Strictly enforces ADR-0001 and every guard in `query.py` / `store.py` / `eligibility.py` / `budget.py`:
//! - `ALLOWED_SUMMARY_FILTER_KEYS` only (any extra non-empty filter -> fail-closed Fallback).
//! - Uncached live `information_schema.TRIGGERS` verification of all 3 `Repost Item Valuation` triggers.
//! - Exact `REPEATABLE READ` snapshot checking `tabRepost Item Valuation` blocking reposts,
//!   cumulative completed-repost `(count, max_modified, BIT_XOR(CRC32))` signatures,
//!   `tabKhitmee Profit Dirty Range`, and every day in `tabKhitmee Profit Day State`.
//!   Requested days are partitioned exactly as `query.py::partition_request_days`: verified
//!   clean past days read stored rows, while dirty, missing, current, and future days are
//!   recomputed live in the same snapshot. Visible clean-day replay candidates remain bounded.
//! - Exact `rust_decimal::Decimal` accumulation from `tabDaily Profit by Shop` with
//!   `MAX_SAFE_ABS_SUM` envelope check, `expand_warehouse_scope` (`lft..rgt`),
//!   blank warehouse exclusion for `Warehouse` ONLY (included for `Monthly`),
//!   and exact `format_summary_groups` math & deterministic `first_seen_key` ordering.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::time::Instant;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, RoundingMethod,
    schema_catalog,
    wire::{QueryReportRequest, QueryReportResponse},
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{Map, Value, json};
use sqlx::mysql::MySqlRow;
use sqlx::{MySql, MySqlConnection, Pool, Row};

use crate::authz::{ProfitAuthOutcome, authorize_profit_request_for_report, collect_link_filters};
use crate::invoice_detail::{
    InvoiceFilters, InvoiceLineOrder, InvoiceOutput, LinkedReturnMode,
    UnabsorbedPhase0LinkedReturnKey, detect_cross_voucher_sle_ties, fetch_all_day_invoice_keys,
    fetch_unabsorbed_phase0_linked_return_keys, render_invoice_batch,
};
use crate::rounding::{
    SUMMARY_STORAGE_SCALE, SiteProfitFlags, flt, flt_decimal, is_rounding_ambiguous,
    max_safe_abs_sum, normalize_currency_zero, parse_site_profit_flags_checked,
    resolve_site_now_fast,
};
use crate::sql_batch::{
    raw_execute_conn, raw_fetch_all_conn, row_i64, row_naive_time, row_rs_tag, row_u64,
    sql_in_list, sql_quote, sql_quote_date, sql_quote_datetime,
};

pub const REQUIRED_RIV_TRIGGERS: [&str; 3] = [
    "khitmee_riv_after_insert_dirty_range",
    "khitmee_riv_after_update_dirty_range",
    "khitmee_riv_before_delete_dirty_range",
];

pub const ALLOWED_SUMMARY_FILTER_KEYS: [&str; 7] = [
    "company",
    "from_date",
    "to_date",
    "group_by",
    "warehouse",
    "include_returned_invoices",
    "currency",
];

const DEFAULT_MAX_OUTPUT_ROWS: usize = 40_000;
const DEFAULT_MAX_REPLAY_INVOICES: usize = 1_000;
const DEFAULT_MAX_REPLAY_FAMILY_ROWS: usize = 5_000;
const LIVE_SUMMARY_INVOICE_BATCH_SIZE: usize = 100;
const DEFAULT_MAX_LIVE_SUMMARY_ROWS: usize = 200_000;

const MONTH_ABBREVIATIONS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryGroupBy {
    Warehouse,
    Monthly,
}

impl SummaryGroupBy {
    pub fn from_str(raw: &str) -> Option<Self> {
        match raw {
            "Warehouse" => Some(Self::Warehouse),
            "Monthly" => Some(Self::Monthly),
            _ => None,
        }
    }

    pub fn fieldname(self) -> &'static str {
        match self {
            Self::Warehouse => "warehouse",
            Self::Monthly => "monthly",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SummaryFilters {
    pub company: String,
    pub from_date: NaiveDate,
    pub to_date: NaiveDate,
    pub group_by: SummaryGroupBy,
    pub warehouse: Option<String>,
    pub include_returned_invoices: bool,
    pub currency: Option<String>,
    pub max_output_rows: usize,
}

/// Pure representation of one `tabKhitmee Profit Day State` row for clean-day gate evaluation.
#[derive(Debug, Clone)]
pub struct DayStateRecord {
    pub posting_date: NaiveDate,
    pub status: String,
    pub dirty_generation: i64,
    pub built_generation: i64,
    pub calc_version: i32,
    pub currency_precision: i32,
    pub float_precision: i32,
    pub rounding_method: String,
    pub is_additive_safe: bool,
    pub repost_completed_count: i32,
    pub repost_watermark: Option<NaiveDateTime>,
    pub repost_set_digest: u64,
}

/// Cumulative completed repost signature `(count, max_modified, xor_crc32_digest)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RepostSignature {
    pub completed_count: i32,
    pub watermark: Option<NaiveDateTime>,
    pub set_digest: u64,
}

/// Pure representation of one aggregated `tabDaily Profit by Shop` row (stored or SQL-grouped).
#[derive(Debug, Clone)]
pub struct StoredShopGroupRow {
    pub posting_date: NaiveDate,
    pub warehouse: String,
    pub normal_has_rows: i64,
    pub normal_qty: Decimal,
    pub normal_base_amount: Decimal,
    pub normal_buying_amount: Decimal,
    pub normal_abs_qty_sum: Decimal,
    pub normal_abs_base_sum: Decimal,
    pub normal_abs_buying_sum: Decimal,
    pub normal_first_seen_key: Option<String>,
    pub unlinked_return_has_rows: i64,
    pub unlinked_return_qty: Decimal,
    pub unlinked_return_base_amount: Decimal,
    pub unlinked_return_buying_amount: Decimal,
    pub unlinked_return_abs_qty_sum: Decimal,
    pub unlinked_return_abs_base_sum: Decimal,
    pub unlinked_return_abs_buying_sum: Decimal,
    pub unlinked_return_first_seen_key: Option<String>,
}

/// Exact `Decimal` accumulator for one summary group (`Warehouse` or `Monthly`).
#[derive(Debug, Clone)]
pub struct SummaryGroup {
    pub group_id: String,
    pub qty: Decimal,
    pub base_amount: Decimal,
    pub buying_amount: Decimal,
    pub abs_qty_sum: Decimal,
    pub abs_base_sum: Decimal,
    pub abs_buying_sum: Decimal,
    pub first_seen_key: Option<String>,
}

impl SummaryGroup {
    pub fn new(group_id: String) -> Self {
        Self {
            group_id,
            qty: Decimal::ZERO,
            base_amount: Decimal::ZERO,
            buying_amount: Decimal::ZERO,
            abs_qty_sum: Decimal::ZERO,
            abs_base_sum: Decimal::ZERO,
            abs_buying_sum: Decimal::ZERO,
            first_seen_key: None,
        }
    }
}

/// Result of aggregating stored clean-day shop rows.
#[derive(Debug, Clone)]
pub struct SummaryAggregation {
    pub groups: BTreeMap<String, SummaryGroup>,
    pub cap_exceeded: bool,
    pub estimated_output_rows: usize,
}

/// Parse filters from `QueryReportRequest` (supports both JSON object and stringified JSON).
pub fn normalize_filter_map(raw: &Value) -> Result<Map<String, Value>, EngineError> {
    match raw {
        Value::Object(map) => Ok(map.clone()),
        Value::String(s) if !s.trim().is_empty() => {
            let parsed: Value = serde_json::from_str(s)
                .map_err(|e| EngineError::Validation(format!("Invalid filters JSON: {e}")))?;
            match parsed {
                Value::Object(map) => Ok(map),
                _ => Ok(Map::new()),
            }
        }
        Value::Null | Value::String(_) => Ok(Map::new()),
        _ => Err(EngineError::Validation(
            "filters must be a JSON object".to_string(),
        )),
    }
}

/// Matches `eligibility.py::_empty_filter_value`.
pub fn is_empty_filter_value(val: &Value) -> bool {
    match val {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::Number(n) => n.as_i64() == Some(0) || n.as_f64() == Some(0.0),
    }
}

pub fn value_is_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0 || n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        ),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

pub fn has_padded_string_filter(map: &Map<String, Value>) -> bool {
    map.values()
        .any(|value| matches!(value, Value::String(s) if s.trim() != s))
}

pub fn get_filter_str(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(|v| match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    })
}

/// Parse & check summary filter eligibility. Returns `Ok(None)` when filters are ineligible for
/// the clean-day summary path (e.g. extra filter keys, unsupported `group_by`) so caller falls back.
pub fn parse_summary_filters(
    map: &Map<String, Value>,
) -> Result<Result<SummaryFilters, FallbackReason>, EngineError> {
    if has_padded_string_filter(map) {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    }
    let group_by_raw = get_filter_str(map, "group_by").unwrap_or_default();
    let Some(group_by) = SummaryGroupBy::from_str(&group_by_raw) else {
        return Ok(Err(FallbackReason::UnsupportedEndpoint));
    };

    // Per `query.py:840`, `invoice_page` is popped when `group_by != "Invoice"`.
    // Every other non-empty key outside `ALLOWED_SUMMARY_FILTER_KEYS` fails closed to Oracle!
    for (key, value) in map {
        if key == "invoice_page" {
            continue;
        }
        if !ALLOWED_SUMMARY_FILTER_KEYS.contains(&key.as_str()) && !is_empty_filter_value(value) {
            return Ok(Err(FallbackReason::UnsupportedEndpoint));
        }
    }

    let company = get_filter_str(map, "company").ok_or_else(|| {
        EngineError::Validation("Missing required profit filter: company".to_string())
    })?;
    let from_str = get_filter_str(map, "from_date").ok_or_else(|| {
        EngineError::Validation("Missing required profit filter: from_date".to_string())
    })?;
    let to_str = get_filter_str(map, "to_date").ok_or_else(|| {
        EngineError::Validation("Missing required profit filter: to_date".to_string())
    })?;

    let from_date = parse_iso_date(&from_str)?;
    let to_date = parse_iso_date(&to_str)?;
    if from_date > to_date {
        return Err(EngineError::Validation(
            "From Date cannot be greater than To Date".to_string(),
        ));
    }

    let max_output_rows = map
        .get("max_output_rows")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_OUTPUT_ROWS);

    Ok(Ok(SummaryFilters {
        company,
        from_date,
        to_date,
        group_by,
        warehouse: get_filter_str(map, "warehouse"),
        include_returned_invoices: value_is_truthy(map.get("include_returned_invoices")),
        currency: get_filter_str(map, "currency"),
        max_output_rows,
    }))
}

pub fn parse_iso_date(raw: &str) -> Result<NaiveDate, EngineError> {
    let prefix = raw.get(..10).unwrap_or(raw);
    NaiveDate::parse_from_str(prefix, "%Y-%m-%d")
        .map_err(|_| EngineError::Validation(format!("Invalid date: {raw}")))
}

pub fn month_label(posting_date: NaiveDate) -> String {
    let abbr = MONTH_ABBREVIATIONS[(posting_date.month() - 1) as usize];
    format!("{abbr} {:04}", posting_date.year())
}

pub fn non_english_language_fallback(language_is_english: bool) -> Option<FallbackReason> {
    if language_is_english {
        None
    } else {
        Some(FallbackReason::UnknownEdgeCase(
            "non_english_language".to_owned(),
        ))
    }
}

/// Pure clean-day gate matching `query.py::partition_request_days`.
///
/// Returns `Ok(())` ONLY when EVERY single day in `[from_date..=to_date]` is:
/// - strictly `< site_today` (past day)
/// - present in `day_states`
/// - `status == "clean"`
/// - `built_generation == dirty_generation`
/// - matching `calc_version`, `currency_precision`, `float_precision`, `rounding_method`
/// - `is_additive_safe == true`
/// - matching cumulative `RepostSignature`
/// - not covered by any blocking repost or active dirty range.
#[allow(clippy::too_many_arguments)]
pub fn verify_all_days_clean(
    from_date: NaiveDate,
    to_date: NaiveDate,
    site_today: NaiveDate,
    expected_flags: &SiteProfitFlags,
    day_states: &HashMap<NaiveDate, DayStateRecord>,
    repost_sigs: &HashMap<NaiveDate, RepostSignature>,
    min_blocking_repost_date: Option<NaiveDate>,
    min_dirty_range_effective_date: Option<NaiveDate>,
) -> Result<(), FallbackReason> {
    if max_precision_exceeds_storage(expected_flags) {
        return Err(FallbackReason::PrecisionEnvelopeExceeded);
    }
    if let Some(blocking_date) = min_blocking_repost_date
        && blocking_date <= to_date
    {
        return Err(FallbackReason::BlockingRepostActive);
    }
    if to_date >= site_today {
        return Err(FallbackReason::MissingOrDirtyProfitDays);
    }
    let expected_rounding = expected_flags.rounding_method.as_erpnext_str();
    let mut current = from_date;
    while current <= to_date {
        if let Some(dirty_eff) = min_dirty_range_effective_date
            && current >= dirty_eff
        {
            return Err(FallbackReason::MissingOrDirtyProfitDays);
        }
        let Some(state) = day_states.get(&current) else {
            return Err(FallbackReason::MissingOrDirtyProfitDays);
        };
        let current_sig = repost_sigs.get(&current).cloned().unwrap_or_default();
        let stored_sig = RepostSignature {
            completed_count: state.repost_completed_count,
            watermark: state.repost_watermark,
            set_digest: state.repost_set_digest,
        };

        let is_clean = state.status == "clean"
            && state.built_generation == state.dirty_generation
            && state.calc_version == expected_flags.calc_version
            && state.currency_precision == expected_flags.currency_precision
            && state.float_precision == expected_flags.float_precision
            && state.rounding_method == expected_rounding
            && state.is_additive_safe
            && stored_sig == current_sig;

        if !is_clean {
            return Err(FallbackReason::MissingOrDirtyProfitDays);
        }
        current += Duration::days(1);
    }

    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct SummaryDayPartition {
    pub clean_past_days: Vec<NaiveDate>,
    pub dirty_past_days: Vec<NaiveDate>,
    pub missing_days: Vec<NaiveDate>,
    pub live_days: Vec<NaiveDate>,
}

/// Split a request into certified clean past days and days that must be evaluated live.
pub fn partition_summary_days(
    from_date: NaiveDate,
    to_date: NaiveDate,
    site_today: NaiveDate,
    expected_flags: &SiteProfitFlags,
    day_states: &HashMap<NaiveDate, DayStateRecord>,
    repost_sigs: &HashMap<NaiveDate, RepostSignature>,
    min_dirty_range_effective_date: Option<NaiveDate>,
) -> SummaryDayPartition {
    let expected_rounding = expected_flags.rounding_method.as_erpnext_str();
    let mut partition = SummaryDayPartition::default();
    let mut current = from_date;
    while current <= to_date {
        if current >= site_today {
            partition.live_days.push(current);
            current += Duration::days(1);
            continue;
        }

        let Some(state) = day_states.get(&current) else {
            partition.missing_days.push(current);
            partition.live_days.push(current);
            current += Duration::days(1);
            continue;
        };
        let current_sig = repost_sigs.get(&current).cloned().unwrap_or_default();
        let stored_sig = RepostSignature {
            completed_count: state.repost_completed_count,
            watermark: state.repost_watermark,
            set_digest: state.repost_set_digest,
        };
        let covered_by_dirty_range = min_dirty_range_effective_date.is_some_and(|d| current >= d);
        let is_clean = state.status == "clean"
            && state.built_generation == state.dirty_generation
            && state.calc_version == expected_flags.calc_version
            && state.currency_precision == expected_flags.currency_precision
            && state.float_precision == expected_flags.float_precision
            && state.rounding_method == expected_rounding
            && state.is_additive_safe
            && stored_sig == current_sig
            && !covered_by_dirty_range;

        if is_clean {
            partition.clean_past_days.push(current);
        } else {
            partition.dirty_past_days.push(current);
            partition.live_days.push(current);
        }
        current += Duration::days(1);
    }
    partition
}

pub fn max_precision_exceeds_storage(flags: &SiteProfitFlags) -> bool {
    flags.currency_precision.max(flags.float_precision) > SUMMARY_STORAGE_SCALE
}

/// One live-replayed Set B invoice line contribution matching `query.py::RowContribution`.
#[derive(Debug, Clone)]
pub struct ReplayContribution {
    pub sales_invoice: String,
    pub posting_date: NaiveDate,
    pub warehouse: String,
    pub qty: Decimal,
    pub base_amount: Decimal,
    pub buying_amount: Decimal,
    pub first_seen_key: String,
}

/// Stateful linked-return line used by `apply_linked_return_fold` (`gross_profit.py::update_return_invoices`).
#[derive(Debug, Clone)]
pub struct LinkedReturnEntry {
    pub qty: f64,
    pub base_amount: f64,
}

/// Exact port of ERPNext `GrossProfitGenerator.update_return_invoices`.
pub fn apply_linked_return_fold(
    row_qty: &mut f64,
    row_base_amount: &mut f64,
    row_buying_amount: &mut f64,
    row_buying_rate: f64,
    returned_rows: &mut [LinkedReturnEntry],
    currency_precision: i32,
    rounding_method: RoundingMethod,
) {
    if returned_rows.is_empty() {
        return;
    }
    for ret in returned_rows.iter_mut() {
        if ret.qty != 0.0 {
            if *row_qty >= ret.qty.abs() {
                *row_qty += ret.qty;
                *row_base_amount += flt(ret.base_amount, Some(currency_precision), rounding_method);
                ret.qty = 0.0;
                ret.base_amount = 0.0;
            } else {
                ret.qty += *row_qty;
                ret.base_amount += *row_base_amount;
                *row_qty = 0.0;
                *row_base_amount = 0.0;
            }
        }
    }
    *row_buying_amount = flt(
        *row_qty * row_buying_rate,
        Some(currency_precision),
        rounding_method,
    );
}

/// Format `{phase}|YYYY-MM-DD|HHMMSSffffff` canonical first-seen key (`fast_gross_profit.py:187`).
pub fn make_phase_first_seen_key(
    query_phase: u8,
    posting_date: NaiveDate,
    posting_time: NaiveTime,
) -> String {
    let micros = posting_time.nanosecond() / 1_000;
    format!(
        "{query_phase}|{}|{:02}{:02}{:02}{:06}",
        posting_date.format("%Y-%m-%d"),
        posting_time.hour(),
        posting_time.minute(),
        posting_time.second(),
        micros
    )
}

/// Pure `Decimal` summary aggregation matching `query.py::aggregate_summary_rows`
/// (stored clean-day shop rows + live Set B replay contributions).
///
/// Enforces:
/// - Blank warehouse `""` excluded for `Warehouse`, INCLUDED for `Monthly`.
/// - Warehouse scope filtering (`expand_warehouse_scope`) when `warehouse_scope` is `Some`.
/// - `unlinked_return_*` included ONLY when `include_returned_invoices` is true.
/// - `MAX_SAFE_ABS_SUM(float_precision)` & `MAX_SAFE_ABS_SUM(currency_precision)` check.
pub fn aggregate_stored_rows(
    rows: &[StoredShopGroupRow],
    group_by: SummaryGroupBy,
    include_returned_invoices: bool,
    warehouse_scope: Option<&[String]>,
    currency_precision: i32,
    float_precision: i32,
    rows_already_filtered: bool,
) -> SummaryAggregation {
    aggregate_stored_and_replay_rows(
        rows,
        &[],
        group_by,
        include_returned_invoices,
        warehouse_scope,
        currency_precision,
        float_precision,
        rows_already_filtered,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn aggregate_stored_and_replay_rows(
    rows: &[StoredShopGroupRow],
    replay_contributions: &[ReplayContribution],
    group_by: SummaryGroupBy,
    include_returned_invoices: bool,
    warehouse_scope: Option<&[String]>,
    currency_precision: i32,
    float_precision: i32,
    rows_already_filtered: bool,
) -> SummaryAggregation {
    let mut groups: BTreeMap<String, SummaryGroup> = BTreeMap::new();

    for row in rows {
        if !rows_already_filtered {
            if group_by == SummaryGroupBy::Warehouse && row.warehouse.is_empty() {
                continue;
            }
            if let Some(scope) = warehouse_scope
                && !scope.iter().any(|w| w == &row.warehouse)
            {
                continue;
            }
        }

        let group_id = match group_by {
            SummaryGroupBy::Warehouse => row.warehouse.clone(),
            SummaryGroupBy::Monthly => month_label(row.posting_date),
        };

        // Normal bucket
        if row.normal_has_rows != 0 {
            let group = groups
                .entry(group_id.clone())
                .or_insert_with(|| SummaryGroup::new(group_id.clone()));
            group.qty += row.normal_qty;
            group.base_amount += row.normal_base_amount;
            group.buying_amount += row.normal_buying_amount;
            group.abs_qty_sum += row.normal_abs_qty_sum;
            group.abs_base_sum += row.normal_abs_base_sum;
            group.abs_buying_sum += row.normal_abs_buying_sum;
            merge_first_seen_key(
                &mut group.first_seen_key,
                row.normal_first_seen_key.as_deref(),
            );
        }

        // Unlinked return bucket
        if include_returned_invoices && row.unlinked_return_has_rows != 0 {
            let group = groups
                .entry(group_id.clone())
                .or_insert_with(|| SummaryGroup::new(group_id.clone()));
            group.qty += row.unlinked_return_qty;
            group.base_amount += row.unlinked_return_base_amount;
            group.buying_amount += row.unlinked_return_buying_amount;
            group.abs_qty_sum += row.unlinked_return_abs_qty_sum;
            group.abs_base_sum += row.unlinked_return_abs_base_sum;
            group.abs_buying_sum += row.unlinked_return_abs_buying_sum;
            merge_first_seen_key(
                &mut group.first_seen_key,
                row.unlinked_return_first_seen_key.as_deref(),
            );
        }
    }

    // Fold live-replayed Set B contributions (`query.py:480-502`).
    for contrib in replay_contributions {
        if group_by == SummaryGroupBy::Warehouse && contrib.warehouse.is_empty() {
            continue;
        }
        if let Some(scope) = warehouse_scope
            && !scope.iter().any(|w| w == &contrib.warehouse)
        {
            continue;
        }
        let group_id = match group_by {
            SummaryGroupBy::Warehouse => contrib.warehouse.clone(),
            SummaryGroupBy::Monthly => month_label(contrib.posting_date),
        };
        let group = groups
            .entry(group_id.clone())
            .or_insert_with(|| SummaryGroup::new(group_id));
        group.qty += contrib.qty;
        group.base_amount += contrib.base_amount;
        group.buying_amount += contrib.buying_amount;
        group.abs_qty_sum += contrib.qty.abs();
        group.abs_base_sum += contrib.base_amount.abs();
        group.abs_buying_sum += contrib.buying_amount.abs();
        merge_first_seen_key(
            &mut group.first_seen_key,
            Some(contrib.first_seen_key.as_str()),
        );
    }

    let qty_cap = max_safe_abs_sum(float_precision);
    let money_cap = max_safe_abs_sum(currency_precision);
    let cap_exceeded = groups
        .values()
        .any(|g| g.abs_qty_sum > qty_cap || g.abs_base_sum.max(g.abs_buying_sum) > money_cap);

    let estimated_output_rows = groups.len() + 1;
    SummaryAggregation {
        groups,
        cap_exceeded,
        estimated_output_rows,
    }
}

fn merge_first_seen_key(slot: &mut Option<String>, candidate: Option<&str>) {
    let Some(cand) = candidate.filter(|s| !s.is_empty()) else {
        return;
    };
    match slot {
        None => *slot = Some(cand.to_string()),
        Some(existing) if cand < existing.as_str() => *existing = cand.to_string(),
        _ => {}
    }
}

fn merge_owned_first_seen_key(slot: &mut Option<String>, candidate: Option<String>) {
    let Some(cand) = candidate.filter(|s| !s.is_empty()) else {
        return;
    };
    match slot {
        None => *slot = Some(cand),
        Some(existing) if cand.as_str() < existing.as_str() => *existing = cand,
        _ => {}
    }
}

struct SqlGroupedSummaryAggregation {
    groups: Vec<SummaryGroup>,
    cap_exceeded: bool,
    estimated_output_rows: usize,
}

fn aggregate_sql_grouped_rows(
    rows: Vec<StoredShopGroupRow>,
    group_by: SummaryGroupBy,
    include_returned_invoices: bool,
    currency_precision: i32,
    float_precision: i32,
) -> SqlGroupedSummaryAggregation {
    let mut groups = Vec::with_capacity(rows.len());

    for row in rows {
        let normal_present = row.normal_has_rows != 0;
        let unlinked_present = include_returned_invoices && row.unlinked_return_has_rows != 0;
        if !normal_present && !unlinked_present {
            continue;
        }

        let group_id = match group_by {
            SummaryGroupBy::Warehouse => row.warehouse,
            SummaryGroupBy::Monthly => month_label(row.posting_date),
        };
        let mut group = SummaryGroup::new(group_id);

        if normal_present {
            group.qty = row.normal_qty;
            group.base_amount = row.normal_base_amount;
            group.buying_amount = row.normal_buying_amount;
            group.abs_qty_sum = row.normal_abs_qty_sum;
            group.abs_base_sum = row.normal_abs_base_sum;
            group.abs_buying_sum = row.normal_abs_buying_sum;
            merge_owned_first_seen_key(&mut group.first_seen_key, row.normal_first_seen_key);
        }

        if unlinked_present {
            group.qty += row.unlinked_return_qty;
            group.base_amount += row.unlinked_return_base_amount;
            group.buying_amount += row.unlinked_return_buying_amount;
            group.abs_qty_sum += row.unlinked_return_abs_qty_sum;
            group.abs_base_sum += row.unlinked_return_abs_base_sum;
            group.abs_buying_sum += row.unlinked_return_abs_buying_sum;
            merge_owned_first_seen_key(
                &mut group.first_seen_key,
                row.unlinked_return_first_seen_key,
            );
        }

        groups.push(group);
    }

    let qty_cap = max_safe_abs_sum(float_precision);
    let money_cap = max_safe_abs_sum(currency_precision);
    let cap_exceeded = groups
        .iter()
        .any(|g| g.abs_qty_sum > qty_cap || g.abs_base_sum.max(g.abs_buying_sum) > money_cap);

    let estimated_output_rows = groups.len() + 1;
    SqlGroupedSummaryAggregation {
        groups,
        cap_exceeded,
        estimated_output_rows,
    }
}

/// Exact port of `query.py::format_summary_groups` matching ERPNext Oracle JSON byte-for-byte.
pub fn format_summary_groups(
    groups: &BTreeMap<String, SummaryGroup>,
    group_by: SummaryGroupBy,
    currency: Option<&str>,
    currency_precision: i32,
    float_precision: i32,
    rounding_method: RoundingMethod,
) -> Vec<Value> {
    format_ordered_summary_groups(
        groups.values().collect(),
        group_by,
        currency,
        currency_precision,
        float_precision,
        rounding_method,
    )
}

fn format_summary_group_slice(
    groups: &[SummaryGroup],
    group_by: SummaryGroupBy,
    currency: Option<&str>,
    currency_precision: i32,
    float_precision: i32,
    rounding_method: RoundingMethod,
) -> Vec<Value> {
    format_ordered_summary_groups(
        groups.iter().collect(),
        group_by,
        currency,
        currency_precision,
        float_precision,
        rounding_method,
    )
}

fn format_ordered_summary_groups(
    mut ordered: Vec<&SummaryGroup>,
    group_by: SummaryGroupBy,
    currency: Option<&str>,
    currency_precision: i32,
    float_precision: i32,
    rounding_method: RoundingMethod,
) -> Vec<Value> {
    let group_field = group_by.fieldname();
    ordered.sort_by(|a, b| {
        let ka = a
            .first_seen_key
            .as_deref()
            .unwrap_or("9|9999-12-31|999999999999");
        let kb = b
            .first_seen_key
            .as_deref()
            .unwrap_or("9|9999-12-31|999999999999");
        (ka, a.group_id.as_str()).cmp(&(kb, b.group_id.as_str()))
    });

    let mut data = Vec::with_capacity(ordered.len() + 1);
    let mut total_base = 0.0_f64;
    let mut total_buying = 0.0_f64;
    let mut has_any_group = false;

    for group in ordered {
        has_any_group = true;
        let gross_profit = if group.buying_amount.is_sign_negative() {
            group.base_amount + group.buying_amount.abs()
        } else {
            group.base_amount - group.buying_amount
        };

        let qty_val = flt_decimal(group.qty, float_precision, rounding_method);
        let selling_val = flt_decimal(group.base_amount, currency_precision, rounding_method);
        let buying_val = flt_decimal(group.buying_amount, currency_precision, rounding_method);
        let gross_profit_val = flt_decimal(gross_profit, currency_precision, rounding_method);

        let avg_selling_rate = if qty_val != 0.0 {
            flt(
                selling_val / qty_val,
                Some(float_precision),
                rounding_method,
            )
        } else {
            0.0
        };
        let valuation_rate = if qty_val != 0.0 {
            flt(buying_val / qty_val, Some(float_precision), rounding_method)
        } else {
            0.0
        };
        let gross_profit_pct = if selling_val != 0.0 {
            flt(
                (gross_profit_val / selling_val.abs()) * 100.0,
                Some(currency_precision),
                rounding_method,
            )
        } else {
            0.0
        };

        let mut row = Map::new();
        row.insert(
            group_field.to_string(),
            Value::String(group.group_id.clone()),
        );
        row.insert("qty".to_string(), json!(qty_val));
        row.insert("avg._selling_rate".to_string(), json!(avg_selling_rate));
        row.insert("valuation_rate".to_string(), json!(valuation_rate));
        row.insert("selling_amount".to_string(), json!(selling_val));
        row.insert("buying_amount".to_string(), json!(buying_val));
        row.insert("gross_profit".to_string(), json!(gross_profit_val));
        row.insert("gross_profit_%".to_string(), json!(gross_profit_pct));
        row.insert(
            "currency".to_string(),
            currency.map_or(Value::Null, |c| Value::String(c.to_string())),
        );
        data.push(Value::Object(row));

        total_base += selling_val;
        total_buying += buying_val;
    }

    let total_base = normalize_currency_zero(total_base, currency_precision, rounding_method);
    let total_buying = normalize_currency_zero(total_buying, currency_precision, rounding_method);
    let total_gross = flt(
        if total_buying < 0.0 {
            total_base + total_buying.abs()
        } else {
            total_base - total_buying
        },
        None,
        rounding_method,
    );
    let total_gp_pct = if total_base != 0.0 {
        flt(
            (total_gross / total_base.abs()) * 100.0,
            Some(currency_precision),
            rounding_method,
        )
    } else {
        0.0
    };

    let mut total_row = Map::new();
    total_row.insert(group_field.to_string(), Value::String("Total".to_string()));
    total_row.insert("qty".to_string(), Value::Null);
    total_row.insert("avg._selling_rate".to_string(), Value::Null);
    total_row.insert("valuation_rate".to_string(), Value::Null);
    if has_any_group {
        total_row.insert("selling_amount".to_string(), json!(total_base));
        total_row.insert("buying_amount".to_string(), json!(total_buying));
    } else {
        // Stock Gross Profit emits integer 0 totals when zero groups contribute.
        total_row.insert("selling_amount".to_string(), json!(0));
        total_row.insert("buying_amount".to_string(), json!(0));
    }
    total_row.insert("gross_profit".to_string(), json!(total_gross));
    total_row.insert("gross_profit_%".to_string(), json!(total_gp_pct));
    total_row.insert(
        "currency".to_string(),
        currency.map_or(Value::Null, |c| Value::String(c.to_string())),
    );
    data.push(Value::Object(total_row));

    data
}

/// Exact ERPNext v16 `standard_gross_profit.get_columns` output verified against `oracle_vectors.json`.
pub fn summary_columns(group_by: SummaryGroupBy) -> Vec<Value> {
    let group_col = match group_by {
        SummaryGroupBy::Warehouse => json!({
            "label": "Warehouse",
            "fieldname": "warehouse",
            "fieldtype": "Link",
            "options": "Warehouse",
            "width": 100
        }),
        SummaryGroupBy::Monthly => json!({
            "label": "Monthly",
            "fieldname": "monthly",
            "fieldtype": "Data",
            "width": 100
        }),
    };

    vec![
        group_col,
        json!({
            "label": "Qty",
            "fieldname": "qty",
            "fieldtype": "Float",
            "width": 80
        }),
        json!({
            "label": "Avg. Selling Rate",
            "fieldname": "avg._selling_rate",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Valuation Rate",
            "fieldname": "valuation_rate",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Selling Amount",
            "fieldname": "selling_amount",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Buying Amount",
            "fieldname": "buying_amount",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Gross Profit",
            "fieldname": "gross_profit",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "label": "Gross Profit Percent",
            "fieldname": "gross_profit_%",
            "fieldtype": "Percent",
            "width": 100
        }),
        json!({
            "fieldname": "currency",
            "label": "Currency",
            "fieldtype": "Link",
            "options": "Currency",
            "hidden": 1
        }),
    ]
}

/// Uncached active-database check matching `setup/indexes.py::verify_repost_triggers_installed`.
pub async fn verify_repost_triggers_installed_on_conn(
    conn: &mut MySqlConnection,
) -> Result<bool, EngineError> {
    let rows = sqlx::query(
        "SELECT `TRIGGER_NAME` \
         FROM `information_schema`.`TRIGGERS` \
         WHERE `TRIGGER_SCHEMA` = DATABASE() \
           AND `EVENT_OBJECT_TABLE` = 'tabRepost Item Valuation' \
           AND `TRIGGER_NAME` IN (?, ?, ?)",
    )
    .bind(REQUIRED_RIV_TRIGGERS[0])
    .bind(REQUIRED_RIV_TRIGGERS[1])
    .bind(REQUIRED_RIV_TRIGGERS[2])
    .fetch_all(&mut *conn)
    .await?;

    let mut found = 0usize;
    for row in rows {
        let name: String = row.try_get("TRIGGER_NAME").unwrap_or_default();
        if REQUIRED_RIV_TRIGGERS.contains(&name.as_str()) {
            found += 1;
        }
    }
    Ok(found == REQUIRED_RIV_TRIGGERS.len())
}

/// Uncached active-database check matching `setup/indexes.py::verify_repost_triggers_installed`.
pub async fn verify_repost_triggers_installed(pool: &Pool<MySql>) -> Result<bool, EngineError> {
    let mut conn = pool.acquire().await?;
    verify_repost_triggers_installed_on_conn(&mut conn).await
}

/// Expand a warehouse filter to all nested-set descendants (`lft >= lft AND rgt <= rgt`) in 1 RTT.
pub async fn expand_warehouse_scope(
    conn: &mut MySqlConnection,
    warehouse: &str,
) -> Result<Vec<String>, EngineError> {
    let wh_q = sql_quote(warehouse);
    let sql = format!(
        "SELECT `child`.`name` \
         FROM `{tab}` AS `parent` \
         INNER JOIN `{tab}` AS `child` \
           ON `child`.`lft` >= `parent`.`lft` AND `child`.`rgt` <= `parent`.`rgt` \
         WHERE `parent`.`name` = {wh_q} \
         ORDER BY `child`.`name` ASC",
        tab = schema_catalog::TAB_WAREHOUSE
    );
    let rows = raw_fetch_all_conn(conn, &sql).await?;

    let mut scope: Vec<String> = rows
        .into_iter()
        .filter_map(|r| r.try_get::<String, _>("name").ok())
        .filter(|s| !s.is_empty())
        .collect();
    if scope.is_empty() {
        scope.push(warehouse.to_string());
    }
    Ok(scope)
}

/// Entrypoint for `Fast Gross Profit` Clean-Day Summary (`Warehouse` & `Monthly`).
///
/// Executes preflight metadata (`information_schema.TRIGGERS`, site precision/rounding flags,
/// timezone/currency), `REPEATABLE READ` snapshot open, ADR-0001 clean-day proof (blocking reposts,
/// dirty ranges, day states, completed repost signatures, Set B replay candidates), optional
/// warehouse nested-set expansion, and `tabDaily Profit by Shop` aggregation in ONE single
/// multi-statement MariaDB roundtrip!
pub async fn run_summary_report(
    pool: &Pool<MySql>,
    auth: &AuthContext,
    req: &QueryReportRequest,
    filter_map: &Map<String, Value>,
) -> EngineResult<QueryReportResponse> {
    let started = Instant::now();
    let _ = req;

    let filters = match parse_summary_filters(filter_map)? {
        Ok(f) => f,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };
    if let Some(reason) =
        non_english_language_fallback(crate::stock_balance::language_is_english(pool, auth).await?)
    {
        return Ok(EngineOutcome::fallback(reason));
    }
    if crate::stock_balance::link_titles_may_apply(
        pool,
        crate::stock_balance::GP_SUMMARY_LINK_DOCTYPES,
    )
    .await?
    {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "report_link_titles".to_owned(),
        )));
    }

    // 1. Authorization & fail-closed permission check (0 RTT for Admin, 1 batched RTT otherwise).
    let from_str = filters.from_date.format("%Y-%m-%d").to_string();
    let to_str = filters.to_date.format("%Y-%m-%d").to_string();
    let link_filters = collect_link_filters(filter_map);
    match authorize_profit_request_for_report(
        pool,
        auth,
        &req.report_name,
        &filters.company,
        &from_str,
        &to_str,
        &link_filters,
        false,
    )
    .await?
    {
        ProfitAuthOutcome::Unrestricted | ProfitAuthOutcome::CompanyOnlySafe => {}
        ProfitAuthOutcome::Fallback(reason) => return Ok(EngineOutcome::fallback(reason)),
    }

    // 2. Acquire 1 connection and execute ALL preflight + snapshot + clean-day gate + aggregation
    //    queries in ONE single multi-statement `raw_sql` roundtrip!
    let mut conn = pool.acquire().await?;
    let outcome = execute_summary_batched(&mut conn, &filters, started).await;
    let _ = raw_execute_conn(&mut conn, "ROLLBACK").await;
    outcome
}

fn shop_bucket_columns(bucket: &str, filtered_to_present: bool) -> String {
    let mut columns = Vec::with_capacity(9);
    if filtered_to_present {
        columns.push(format!("COUNT(*) AS `{bucket}_has_rows`"));
        for suffix in [
            "qty",
            "base_amount",
            "buying_amount",
            "abs_qty_sum",
            "abs_base_sum",
            "abs_buying_sum",
        ] {
            columns.push(format!(
                "CAST(COALESCE(SUM(`{bucket}_{suffix}`), 0) AS DECIMAL(24, 6)) AS `{bucket}_{suffix}`"
            ));
        }
        columns.push(format!(
            "MIN(NULLIF(`{bucket}_first_seen_key`, '')) AS `{bucket}_first_seen_key`"
        ));
    } else {
        let present = format!("`{bucket}_has_rows` <> 0");
        columns.push(format!(
            "COUNT(CASE WHEN {present} THEN 1 END) AS `{bucket}_has_rows`"
        ));
        for suffix in [
            "qty",
            "base_amount",
            "buying_amount",
            "abs_qty_sum",
            "abs_base_sum",
            "abs_buying_sum",
        ] {
            columns.push(format!(
                "CAST(COALESCE(SUM(CASE WHEN {present} THEN `{bucket}_{suffix}` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `{bucket}_{suffix}`"
            ));
        }
        columns.push(format!(
            "MIN(CASE WHEN {present} THEN NULLIF(`{bucket}_first_seen_key`, '') END) AS `{bucket}_first_seen_key`"
        ));
    }
    columns.join(", ")
}

fn build_shop_day_groups_sql(
    company_q: &str,
    clean_days: &[NaiveDate],
    group_by: SummaryGroupBy,
    warehouse_filter_q: Option<&str>,
    include_returns: bool,
) -> String {
    let (group_key, warehouse_col) = match group_by {
        SummaryGroupBy::Warehouse => ("CAST(`warehouse` AS BINARY)", "MIN(`warehouse`)"),
        SummaryGroupBy::Monthly => ("EXTRACT(YEAR_MONTH FROM `posting_date`)", "''"),
    };

    let date_in = clean_days
        .iter()
        .map(|day| sql_quote_date(*day))
        .collect::<Vec<_>>()
        .join(", ");
    let mut conditions = vec![
        format!("`company` = {company_q}"),
        format!("`posting_date` IN ({date_in})"),
    ];

    if include_returns {
        conditions.push("(`normal_has_rows` <> 0 OR `unlinked_return_has_rows` <> 0)".to_string());
    } else {
        conditions.push("`normal_has_rows` <> 0".to_string());
    }

    if group_by == SummaryGroupBy::Warehouse {
        conditions.push("CHAR_LENGTH(`warehouse`) > 0".to_string());
    }

    if let Some(wh_q) = warehouse_filter_q {
        conditions.push(format!(
            "(CAST(`warehouse` AS BINARY) IN ( \
                SELECT CAST(`c`.`name` AS BINARY) \
                FROM `{tab_wh}` AS `p` \
                INNER JOIN `{tab_wh}` AS `c` \
                  ON `c`.`lft` >= `p`.`lft` AND `c`.`rgt` <= `p`.`rgt` \
                WHERE `p`.`name` = {wh_q} \
             ) OR CAST(`warehouse` AS BINARY) = CAST({wh_q} AS BINARY))",
            tab_wh = schema_catalog::TAB_WAREHOUSE
        ));
    }

    let normal_columns = shop_bucket_columns("normal", !include_returns);
    let unlinked_columns = if include_returns {
        format!(", {}", shop_bucket_columns("unlinked_return", false))
    } else {
        String::new()
    };

    format!(
        "SELECT 10 AS `_rs`, \
            MIN(`posting_date`) AS `posting_date`, \
            {warehouse_col} AS `warehouse`, \
            {normal_columns}{unlinked_columns} \
         FROM `{}` \
         WHERE {} \
         GROUP BY {group_key}",
        schema_catalog::TAB_DAILY_PROFIT_BY_SHOP,
        conditions.join(" AND ")
    )
}

fn parse_stored_shop_group_row(row: &MySqlRow) -> Result<StoredShopGroupRow, EngineError> {
    Ok(StoredShopGroupRow {
        posting_date: row.try_get("posting_date")?,
        warehouse: row
            .try_get::<Option<String>, _>("warehouse")
            .ok()
            .flatten()
            .unwrap_or_default(),
        normal_has_rows: row_i64(row, "normal_has_rows"),
        normal_qty: row.try_get("normal_qty").unwrap_or(Decimal::ZERO),
        normal_base_amount: row.try_get("normal_base_amount").unwrap_or(Decimal::ZERO),
        normal_buying_amount: row.try_get("normal_buying_amount").unwrap_or(Decimal::ZERO),
        normal_abs_qty_sum: row.try_get("normal_abs_qty_sum").unwrap_or(Decimal::ZERO),
        normal_abs_base_sum: row.try_get("normal_abs_base_sum").unwrap_or(Decimal::ZERO),
        normal_abs_buying_sum: row
            .try_get("normal_abs_buying_sum")
            .unwrap_or(Decimal::ZERO),
        normal_first_seen_key: row
            .try_get::<Option<String>, _>("normal_first_seen_key")
            .ok()
            .flatten(),
        unlinked_return_has_rows: row_i64(row, "unlinked_return_has_rows"),
        unlinked_return_qty: row.try_get("unlinked_return_qty").unwrap_or(Decimal::ZERO),
        unlinked_return_base_amount: row
            .try_get("unlinked_return_base_amount")
            .unwrap_or(Decimal::ZERO),
        unlinked_return_buying_amount: row
            .try_get("unlinked_return_buying_amount")
            .unwrap_or(Decimal::ZERO),
        unlinked_return_abs_qty_sum: row
            .try_get("unlinked_return_abs_qty_sum")
            .unwrap_or(Decimal::ZERO),
        unlinked_return_abs_base_sum: row
            .try_get("unlinked_return_abs_base_sum")
            .unwrap_or(Decimal::ZERO),
        unlinked_return_abs_buying_sum: row
            .try_get("unlinked_return_abs_buying_sum")
            .unwrap_or(Decimal::ZERO),
        unlinked_return_first_seen_key: row
            .try_get::<Option<String>, _>("unlinked_return_first_seen_key")
            .ok()
            .flatten(),
    })
}

fn decimal_from_rendered_float(value: f64) -> Option<Decimal> {
    if !value.is_finite() {
        return None;
    }
    let rendered = value.to_string();
    Decimal::from_str(&rendered)
        .ok()
        .or_else(|| Decimal::from_scientific(&rendered).ok())
}

fn rendered_amounts_precision_safe(
    qty: f64,
    base_amount: f64,
    buying_amount: f64,
    flags: &SiteProfitFlags,
) -> bool {
    flt(qty, Some(flags.float_precision), flags.rounding_method) == qty
        && flt(
            base_amount,
            Some(flags.currency_precision),
            flags.rounding_method,
        ) == base_amount
        && flt(
            buying_amount,
            Some(flags.currency_precision),
            flags.rounding_method,
        ) == buying_amount
}

fn standalone_linked_return_touches_live_day(
    keys: &[UnabsorbedPhase0LinkedReturnKey],
    live_days: &[NaiveDate],
) -> bool {
    keys.iter()
        .any(|key| live_days.contains(&key.posting_date))
}

async fn collect_live_summary_contributions(
    conn: &mut MySqlConnection,
    filters: &SummaryFilters,
    warehouse_scope: Option<&[String]>,
    live_days: &[NaiveDate],
    flags: &SiteProfitFlags,
) -> Result<Result<Vec<ReplayContribution>, FallbackReason>, EngineError> {
    if live_days.is_empty() {
        return Ok(Ok(Vec::new()));
    }
    if let Some(scope) = warehouse_scope
        && scope.is_empty()
    {
        return Ok(Ok(Vec::new()));
    }

    let invoice_filters = InvoiceFilters {
        company: filters.company.clone(),
        from_date: filters.from_date,
        to_date: filters.to_date,
        warehouse: filters.warehouse.clone(),
        include_returned_invoices: filters.include_returned_invoices,
        customer: None,
        item_code: None,
        brand: None,
        sales_invoice: None,
        currency: filters.currency.clone(),
        invoice_page: None,
    };
    let standalone_linked_returns =
        fetch_unabsorbed_phase0_linked_return_keys(conn, &invoice_filters, warehouse_scope).await?;
    if standalone_linked_return_touches_live_day(&standalone_linked_returns, live_days) {
        return Ok(Err(FallbackReason::ReturnOrDebitNote));
    }

    let mut contributions = Vec::new();

    for day in live_days {
        let invoice_keys =
            fetch_all_day_invoice_keys(conn, &invoice_filters, warehouse_scope, *day).await?;
        for chunk in invoice_keys.chunks(LIVE_SUMMARY_INVOICE_BATCH_SIZE) {
            let invoice_names: Vec<String> = chunk.iter().map(|(name, _)| name.clone()).collect();
            let mut posting_times: HashMap<String, NaiveTime> = HashMap::with_capacity(chunk.len());
            for (name, posting_time) in chunk {
                posting_times.insert(name.clone(), *posting_time);
            }

            let rendered = match render_invoice_batch(
                conn,
                &invoice_filters,
                warehouse_scope,
                &invoice_names,
                flags,
                filters.currency.as_deref(),
                LinkedReturnMode::Reject,
                InvoiceOutput::ReportTree(InvoiceLineOrder::Export),
            )
            .await?
            {
                Ok(rows) => rows,
                Err(reason) => return Ok(Err(reason)),
            };

            for row in rendered {
                if row.indent == Some(2.0) {
                    return Ok(Err(FallbackReason::ProductBundle));
                }
                if row.indent != Some(1.0) {
                    continue;
                }
                let Some(qty) = row.qty else {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                };
                if !rendered_amounts_precision_safe(
                    qty,
                    row.selling_amount,
                    row.buying_amount,
                    flags,
                ) {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                }
                let (Some(qty_decimal), Some(base_decimal), Some(buying_decimal)) = (
                    decimal_from_rendered_float(qty),
                    decimal_from_rendered_float(row.selling_amount),
                    decimal_from_rendered_float(row.buying_amount),
                ) else {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                };
                let Some(invoice_name) = row.parent_invoice.as_ref() else {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                };
                let Some(posting_time) = posting_times.get(invoice_name) else {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                };

                contributions.push(ReplayContribution {
                    sales_invoice: invoice_name.clone(),
                    posting_date: *day,
                    warehouse: row.warehouse.clone().unwrap_or_default(),
                    qty: qty_decimal,
                    base_amount: base_decimal,
                    buying_amount: buying_decimal,
                    first_seen_key: make_phase_first_seen_key(1, *day, *posting_time),
                });
                if contributions.len() > DEFAULT_MAX_LIVE_SUMMARY_ROWS {
                    return Ok(Err(FallbackReason::UnknownEdgeCase(
                        "live_summary_row_budget_exceeded".to_owned(),
                    )));
                }
            }
        }
    }

    Ok(Ok(contributions))
}

async fn execute_summary_batched(
    conn: &mut MySqlConnection,
    filters: &SummaryFilters,
    started: Instant,
) -> EngineResult<QueryReportResponse> {
    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);
    let wh_q = filters.warehouse.as_deref().map(sql_quote);
    let replay_limit = DEFAULT_MAX_REPLAY_INVOICES + 1;

    let wh_stmt = match &wh_q {
        Some(wq) => format!(
            "SELECT 9 AS `_rs`, `child`.`name` \
             FROM `{tab}` AS `parent` \
             INNER JOIN `{tab}` AS `child` \
               ON `child`.`lft` >= `parent`.`lft` AND `child`.`rgt` <= `parent`.`rgt` \
             WHERE `parent`.`name` = {wq} \
             ORDER BY `child`.`name` ASC; ",
            tab = schema_catalog::TAB_WAREHOUSE
        ),
        None => String::new(),
    };

    let batch_sql = format!(
        "SELECT 1 AS `_rs`, CAST(COUNT(DISTINCT `TRIGGER_NAME`) AS SIGNED) AS `cnt` \
           FROM `information_schema`.`TRIGGERS` \
           WHERE `TRIGGER_SCHEMA` = DATABASE() \
             AND `EVENT_OBJECT_TABLE` = 'tabRepost Item Valuation' \
             AND `TRIGGER_NAME` IN ('{t0}', '{t1}', '{t2}'); \
         SELECT 2 AS `_rs`, `defkey`, `defvalue` \
           FROM `tabDefaultValue` \
           WHERE `parent` = '__default' \
             AND `defkey` IN ('currency_precision', 'float_precision', 'rounding_method'); \
         SELECT 3 AS `_rs`, `field`, `value` \
           FROM `{tab_singles}` \
           WHERE `doctype` = 'System Settings' \
             AND `field` IN ('currency_precision', 'float_precision', 'rounding_method', 'time_zone'); \
         SELECT 4 AS `_rs`, \
             (SELECT `default_currency` FROM `{tab_co}` WHERE `name` = {co_q} LIMIT 1) AS `default_currency`, \
             CAST(UTC_TIMESTAMP(6) AS DATETIME(6)) AS `utc_now`, \
             CAST(NOW(6) AS DATETIME(6)) AS `db_now`; \
         SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; \
         START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY; \
         SELECT 5 AS `_rs`, \
             (SELECT MIN(`posting_date`) FROM `{tab_riv}` \
              WHERE `company` = {co_q} AND `docstatus` = 1 \
                AND `status` IN ('Queued', 'In Progress', 'Failed') \
                AND `posting_date` <= {to_q}) AS `min_blocking`, \
             (SELECT MIN(COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`)) \
              FROM `{tab_dirty}` \
              WHERE `company` = {co_q} AND `processed` = 0 \
                AND COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`) <= {to_q}) AS `min_dirty_eff`; \
         SELECT 6 AS `_rs`, `posting_date`, `status`, `dirty_generation`, `built_generation`, \
                `calc_version`, `currency_precision`, `float_precision`, `rounding_method`, \
                `is_additive_safe`, `repost_completed_count`, `repost_watermark`, `repost_set_digest` \
           FROM `{tab_day}` \
           WHERE `company` = {co_q} AND `posting_date` BETWEEN {from_q} AND {to_q} \
           ORDER BY `posting_date` ASC; \
         SELECT 7 AS `_rs`, `posting_date`, `modified`, \
                CRC32(CONCAT(`name`, '|', UNIX_TIMESTAMP(`modified`))) AS `entry_crc` \
           FROM `{tab_riv}` \
           WHERE `company` = {co_q} AND `docstatus` = 1 AND `status` = 'Completed' \
             AND `posting_date` <= {to_q} \
           ORDER BY `posting_date` ASC; \
         {wh_stmt}\
",
        t0 = REQUIRED_RIV_TRIGGERS[0],
        t1 = REQUIRED_RIV_TRIGGERS[1],
        t2 = REQUIRED_RIV_TRIGGERS[2],
        tab_singles = schema_catalog::TAB_SINGLES,
        tab_co = schema_catalog::TAB_COMPANY,
        tab_riv = schema_catalog::TAB_REPOST_ITEM_VALUATION,
        tab_dirty = schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE,
        tab_day = schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE,
    );

    let rows = raw_fetch_all_conn(conn, &batch_sql).await?;

    let mut triggers_found: i64 = 0;
    let mut default_pairs: Vec<(String, Option<String>)> = Vec::new();
    let mut single_pairs: Vec<(String, Option<String>)> = Vec::new();
    let mut tz_name: Option<String> = None;
    let mut company_currency: Option<String> = None;
    let mut utc_now: Option<NaiveDateTime> = None;
    let mut db_now: Option<NaiveDateTime> = None;
    let mut min_blocking: Option<NaiveDate> = None;
    let mut min_dirty_eff: Option<NaiveDate> = None;
    let mut day_states: HashMap<NaiveDate, DayStateRecord> = HashMap::new();
    let mut completed_reposts: Vec<(NaiveDate, Option<NaiveDateTime>, u64)> = Vec::new();
    let mut all_replay_count: usize = 0;
    let mut visible_replay_ids: Vec<String> = Vec::new();
    let mut wh_scope_rows: Vec<String> = Vec::new();
    let mut stored_rows: Vec<StoredShopGroupRow> = Vec::new();

    for row in rows {
        match row_rs_tag(&row) {
            1 => {
                triggers_found = row_i64(&row, "cnt");
            }
            2 => {
                let k: String = row.try_get("defkey").unwrap_or_default();
                let v: Option<String> = row.try_get("defvalue").ok().flatten();
                default_pairs.push((k, v));
            }
            3 => {
                let k: String = row.try_get("field").unwrap_or_default();
                let v: Option<String> = row.try_get("value").ok().flatten();
                if k == "time_zone" {
                    tz_name = v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                } else {
                    single_pairs.push((k, v));
                }
            }
            4 => {
                company_currency = row
                    .try_get::<Option<String>, _>("default_currency")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty());
                utc_now = row
                    .try_get::<Option<NaiveDateTime>, _>("utc_now")
                    .ok()
                    .flatten();
                db_now = row
                    .try_get::<Option<NaiveDateTime>, _>("db_now")
                    .ok()
                    .flatten();
            }
            5 => {
                min_blocking = row
                    .try_get::<Option<NaiveDate>, _>("min_blocking")
                    .ok()
                    .flatten();
                min_dirty_eff = row
                    .try_get::<Option<NaiveDate>, _>("min_dirty_eff")
                    .ok()
                    .flatten();
            }
            6 => {
                let posting_date: NaiveDate = row.try_get("posting_date")?;
                let record = DayStateRecord {
                    posting_date,
                    status: row.try_get::<String, _>("status").unwrap_or_default(),
                    dirty_generation: row
                        .try_get::<Option<i64>, _>("dirty_generation")?
                        .unwrap_or(0),
                    built_generation: row
                        .try_get::<Option<i64>, _>("built_generation")?
                        .unwrap_or(0),
                    calc_version: row_i64(&row, "calc_version") as i32,
                    currency_precision: row_i64(&row, "currency_precision") as i32,
                    float_precision: row_i64(&row, "float_precision") as i32,
                    rounding_method: row
                        .try_get::<Option<String>, _>("rounding_method")
                        .ok()
                        .flatten()
                        .unwrap_or_default(),
                    is_additive_safe: row_i64(&row, "is_additive_safe") != 0,
                    repost_completed_count: row_i64(&row, "repost_completed_count") as i32,
                    repost_watermark: row
                        .try_get::<Option<NaiveDateTime>, _>("repost_watermark")
                        .ok()
                        .flatten(),
                    repost_set_digest: row_u64(&row, "repost_set_digest"),
                };
                day_states.insert(posting_date, record);
            }
            7 => {
                let row_date: NaiveDate = row.try_get("posting_date")?;
                let modified = row
                    .try_get::<Option<NaiveDateTime>, _>("modified")
                    .ok()
                    .flatten();
                let entry_crc = row_u64(&row, "entry_crc");
                completed_reposts.push((row_date, modified, entry_crc));
            }
            9 => {
                if let Ok(name) = row.try_get::<String, _>("name")
                    && !name.is_empty()
                {
                    wh_scope_rows.push(name);
                }
            }
            _ => {}
        }
    }

    // Gate 1: Uncached active-database repost trigger check.
    if triggers_found as usize != REQUIRED_RIV_TRIGGERS.len() {
        return Ok(EngineOutcome::fallback(
            FallbackReason::BlockingRepostActive,
        ));
    }

    // Gate 2: Precision envelope.
    let Some(flags) = parse_site_profit_flags_checked(&default_pairs, &single_pairs) else {
        return Ok(EngineOutcome::fallback(FallbackReason::UnsupportedEndpoint));
    };
    if max_precision_exceeds_storage(&flags) {
        return Ok(EngineOutcome::fallback(
            FallbackReason::PrecisionEnvelopeExceeded,
        ));
    }

    // Gate 3: Resolve site_today (0 extra RTT for fixed-offset IANA zones like Asia/Yangon).
    let (Some(utc_dt), Some(db_dt)) = (utc_now, db_now) else {
        return Ok(EngineOutcome::fallback(
            FallbackReason::MissingOrDirtyProfitDays,
        ));
    };
    let site_today = match resolve_site_now_fast(tz_name.as_deref(), utc_dt, db_dt) {
        Some((_, today)) => today,
        None => {
            if let Some(ref tz) = tz_name
                && let Ok(Some(row)) = sqlx::query(
                    "SELECT CAST(CONVERT_TZ(UTC_TIMESTAMP(6), '+00:00', ?) AS DATETIME(6)) AS `local_now`",
                )
                .bind(tz)
                .fetch_optional(&mut *conn)
                .await
                && let Ok(Some(dt)) = row.try_get::<Option<NaiveDateTime>, _>("local_now")
            {
                dt.date()
            } else {
                // Unresolved configured timezone: never certify against a guessed date.
                return Ok(EngineOutcome::fallback(
                    FallbackReason::MissingOrDirtyProfitDays,
                ));
            }
        }
    };
    if min_blocking.is_some() {
        return Ok(EngineOutcome::fallback(
            FallbackReason::BlockingRepostActive,
        ));
    }

    let repost_sigs =
        build_cumulative_repost_signatures(&completed_reposts, filters.from_date, filters.to_date);
    let partition = partition_summary_days(
        filters.from_date,
        filters.to_date,
        site_today,
        &flags,
        &day_states,
        &repost_sigs,
        min_dirty_eff,
    );

    if partition.dirty_past_days.len() + partition.missing_days.len() > 7 {
        return Ok(EngineOutcome::fallback(
            FallbackReason::MissingOrDirtyProfitDays,
        ));
    }

    if !partition.clean_past_days.is_empty() {
        let date_in = partition
            .clean_past_days
            .iter()
            .map(|day| sql_quote_date(*day))
            .collect::<Vec<_>>()
            .join(", ");
        let replay_sql = format!(
            "SELECT 8 AS `_rs`, `rc`.`sales_invoice`,                     COALESCE(`si`.`is_return`, 0) AS `is_return`,                     CASE WHEN `si`.`return_against` IS NOT NULL AND `si`.`return_against` != '' THEN 1 ELSE 0 END AS `has_return_against`              FROM (                SELECT DISTINCT `sales_invoice`                FROM `{tab_rc}`                WHERE `company` = {co_q} AND `posting_date` IN ({date_in})                  AND `sales_invoice` IS NOT NULL AND `sales_invoice` != ''                ORDER BY `sales_invoice` ASC                LIMIT {replay_limit}              ) AS `rc`              LEFT JOIN `{tab_si}` AS `si` ON `si`.`name` = `rc`.`sales_invoice`",
            tab_rc = schema_catalog::TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE,
            tab_si = schema_catalog::TAB_SALES_INVOICE,
        );
        let shop_agg_sql = build_shop_day_groups_sql(
            &co_q,
            &partition.clean_past_days,
            filters.group_by,
            wh_q.as_deref(),
            filters.include_returned_invoices,
        );
        let certified_rows =
            raw_fetch_all_conn(conn, &format!("{replay_sql}; {shop_agg_sql}")).await?;
        for row in certified_rows {
            match row_rs_tag(&row) {
                8 => {
                    let si_name: String = row.try_get("sales_invoice").unwrap_or_default();
                    if !si_name.is_empty() {
                        all_replay_count += 1;
                        let is_return = row_i64(&row, "is_return") != 0;
                        let has_return_against = row_i64(&row, "has_return_against") != 0;
                        let visible =
                            filters.include_returned_invoices || !is_return || has_return_against;
                        if visible {
                            visible_replay_ids.push(si_name);
                        }
                    }
                }
                10 => stored_rows.push(parse_stored_shop_group_row(&row)?),
                _ => {}
            }
        }
    }

    // Gate 6: Replay invoice budget check (`DEFAULT_MAX_REPLAY_INVOICES`).
    if all_replay_count > DEFAULT_MAX_REPLAY_INVOICES {
        return Ok(EngineOutcome::fallback(FallbackReason::SetBReplayRequired));
    }

    if filters.warehouse.is_some() && wh_scope_rows.is_empty() {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "warehouse_not_found".to_owned(),
        )));
    }
    let warehouse_scope = filters.warehouse.as_ref().map(|_| wh_scope_rows);

    // Gate 7: Replay ONLY visible Set B candidates (0 extra SQL RTTs when all candidates are
    //         excluded unlinked returns under `include_returned_invoices=0`!).
    let replay_contributions = if visible_replay_ids.is_empty() {
        Vec::new()
    } else {
        match replay_set_b_contributions_in_snapshot(
            conn,
            filters,
            warehouse_scope.as_deref(),
            &visible_replay_ids,
            &flags,
        )
        .await?
        {
            Ok(contribs) => contribs,
            Err(reason) => return Ok(EngineOutcome::fallback(reason)),
        }
    };

    let live_contributions = match collect_live_summary_contributions(
        conn,
        filters,
        warehouse_scope.as_deref(),
        &partition.live_days,
        &flags,
    )
    .await?
    {
        Ok(contribs) => contribs,
        Err(reason) => return Ok(EngineOutcome::fallback(reason)),
    };

    let mut all_contributions = replay_contributions;
    all_contributions.extend(live_contributions);

    if all_contributions.len() > DEFAULT_MAX_LIVE_SUMMARY_ROWS {
        return Ok(EngineOutcome::fallback(FallbackReason::UnknownEdgeCase(
            "combined_live_rows_exceeds_sync_row_budget".to_owned(),
        )));
    }

    let mut family_counts: HashMap<&str, usize> = HashMap::new();
    for c in &all_contributions {
        let count = family_counts.entry(c.sales_invoice.as_str()).or_insert(0);
        *count += 1;
        if *count > DEFAULT_MAX_REPLAY_FAMILY_ROWS {
            return Ok(EngineOutcome::fallback(FallbackReason::SetBReplayRequired));
        }
    }

    let aggregation = if all_contributions.is_empty() {
        aggregate_sql_grouped_rows(
            stored_rows,
            filters.group_by,
            filters.include_returned_invoices,
            flags.currency_precision,
            flags.float_precision,
        )
    } else {
        let SummaryAggregation {
            groups,
            cap_exceeded,
            estimated_output_rows,
        } = aggregate_stored_and_replay_rows(
            &stored_rows,
            &all_contributions,
            filters.group_by,
            filters.include_returned_invoices,
            warehouse_scope.as_deref(),
            flags.currency_precision,
            flags.float_precision,
            true,
        );
        SqlGroupedSummaryAggregation {
            groups: groups.into_values().collect(),
            cap_exceeded,
            estimated_output_rows,
        }
    };

    if aggregation.cap_exceeded || aggregation.estimated_output_rows > filters.max_output_rows {
        return Ok(EngineOutcome::fallback(
            FallbackReason::PrecisionEnvelopeExceeded,
        ));
    }

    let currency = company_currency.as_deref();
    let columns = summary_columns(filters.group_by);
    let result = format_summary_group_slice(
        &aggregation.groups,
        filters.group_by,
        currency,
        flags.currency_precision,
        flags.float_precision,
        flags.rounding_method,
    );

    Ok(EngineOutcome::handled(QueryReportResponse {
        result,
        columns,
        message: None,
        chart: None,
        report_summary: None,
        skip_total_row: Value::from(0),
        status: None,
        execution_time: started.elapsed().as_secs_f64(),
        add_total_row: 0,
    }))
}

/// Compute cumulative completed repost signatures per day from pre-sorted
/// `(posting_date, modified, entry_crc)` tuples (exact match to `store.py`).
pub fn build_cumulative_repost_signatures(
    completed_rows: &[(NaiveDate, Option<NaiveDateTime>, u64)],
    from_date: NaiveDate,
    to_date: NaiveDate,
) -> HashMap<NaiveDate, RepostSignature> {
    let mut sigs = HashMap::new();
    let mut count: i32 = 0;
    let mut max_modified: Option<NaiveDateTime> = None;
    let mut xor_digest: u64 = 0;
    let mut idx = 0usize;
    let total = completed_rows.len();

    let mut current = from_date;
    while current <= to_date {
        while idx < total {
            let (row_date, modified, entry_crc) = completed_rows[idx];
            if row_date > current {
                break;
            }
            count += 1;
            if let Some(m) = modified
                && max_modified.is_none_or(|cur| m > cur)
            {
                max_modified = Some(m);
            }
            xor_digest ^= entry_crc;
            idx += 1;
        }
        sigs.insert(
            current,
            RepostSignature {
                completed_count: count,
                watermark: max_modified,
                set_digest: xor_digest,
            },
        );
        current += Duration::days(1);
    }

    sigs
}

#[derive(Debug, Clone)]
struct ReplayRawLine {
    parent: String,
    item_row: String,
    posting_date: NaiveDate,
    posting_time: NaiveTime,
    return_against: Option<String>,
    item_code: String,
    warehouse: String,
    stock_qty: f64,
    base_net_amount: f64,
    item_valuation_rate: f64,
    item_standard_rate: f64,
    valuation_method: String,
    query_phase: u8,
}

#[derive(Debug, Clone)]
struct ReplayPackedComp {
    parent_detail_docname: String,
    item_code: String,
    warehouse: Option<String>,
    qty: f64,
    item_valuation_rate: f64,
    item_standard_rate: f64,
    valuation_method: String,
}

#[derive(Debug, Clone)]
struct ReplaySle {
    name: String,
    stock_value: f64,
    stock_value_difference: f64,
    actual_qty: f64,
    posting_datetime: NaiveDateTime,
    creation: NaiveDateTime,
}

pub(crate) type ReplaySleKey = (String, String, String, String);

/// Exact port of `replay.collect_replay_contributions` + `fast_gross_profit.py::collect_profit_contributions`
/// for Set B candidates whose visible rows are positive-SLE (plain or Product Bundle) and
/// non-legacy linked returns. Zero-predecessor rows use ERPNext's exact boundary-SLE,
/// last-valuation-rate, then item-master fallback chain where those inputs are available. Any other
/// non-SLE / legacy-return / unresolved zero-predecessor / tie / dropship / non-update-stock row fails closed
/// (`Ok(Err(FallbackReason::SetBReplayRequired))`) to ERPNext Oracle!
async fn replay_set_b_contributions_in_snapshot(
    conn: &mut MySqlConnection,
    filters: &SummaryFilters,
    warehouse_scope: Option<&[String]>,
    replay_ids: &[String],
    flags: &SiteProfitFlags,
) -> Result<Result<Vec<ReplayContribution>, FallbackReason>, EngineError> {
    if replay_ids.is_empty() {
        return Ok(Ok(Vec::new()));
    }
    if let Some(scope) = warehouse_scope
        && scope.is_empty()
    {
        return Ok(Ok(Vec::new()));
    }

    let co_q = sql_quote(&filters.company);
    let from_q = sql_quote_date(filters.from_date);
    let to_q = sql_quote_date(filters.to_date);
    let ids_in = sql_in_list(replay_ids);

    // Collapse ALL 4 Set B replay reads (`SI+SII+Item`, `tabPacked Item`, linked returns, `SLE`)
    // into ONE single multi-statement `raw_sql` roundtrip!
    let mut where_parts = vec![
        format!("`si`.`company` = {co_q}"),
        "`si`.`docstatus` = 1".to_string(),
        "COALESCE(`si`.`is_opening`, 'No') != 'Yes'".to_string(),
        format!("`si`.`posting_date` BETWEEN {from_q} AND {to_q}"),
        format!("`si`.`name` IN ({ids_in})"),
    ];
    if filters.include_returned_invoices {
        where_parts.push("`si`.`is_return` IN (0, 1)".to_string());
    } else {
        where_parts.push(
            "(`si`.`is_return` = 0 OR (`si`.`is_return` = 1 AND COALESCE(`si`.`return_against`, '') != ''))"
                .to_string(),
        );
    }
    if let Some(scope) = warehouse_scope {
        let wh_in = sql_in_list(scope);
        where_parts.push(format!("`sii`.`warehouse` IN ({wh_in})"));
    }

    let batch_sql = format!(
        "SELECT 1 AS `_rs`, \
            `si`.`name` AS `parent`, \
            `sii`.`name` AS `item_row`, \
            `si`.`posting_date`, \
            COALESCE(`si`.`posting_time`, '00:00:00') AS `posting_time`, \
            `si`.`is_return`, \
            `si`.`return_against`, \
            `si`.`update_stock`, \
            COALESCE(`si`.`is_debit_note`, 0) AS `is_debit_note`, \
            COALESCE(`sii`.`delivered_by_supplier`, 0) AS `delivered_by_supplier`, \
            COALESCE(`sii`.`dn_detail`, '') AS `dn_detail`, \
            COALESCE(`sii`.`item_code`, '') AS `item_code`, \
            COALESCE(`sii`.`warehouse`, '') AS `warehouse`, \
            `sii`.`stock_qty`, \
            `sii`.`base_net_amount`, \
            COALESCE(`item`.`is_stock_item`, 1) AS `is_stock_item`, \
            COALESCE(`item`.`name`, '') AS `item_master_name`, \
            COALESCE(`sii`.`serial_and_batch_bundle`, '') AS `serial_and_batch_bundle`, \
            COALESCE(`sii`.`serial_no`, '') AS `serial_no`, \
            COALESCE(`sii`.`batch_no`, '') AS `batch_no`, \
            COALESCE(`item`.`has_serial_no`, 0) AS `has_serial_no`, \
            COALESCE(`item`.`has_batch_no`, 0) AS `has_batch_no`, \
            COALESCE(`item`.`valuation_rate`, 0) AS `item_valuation_rate`, \
            COALESCE(`item`.`standard_rate`, 0) AS `item_standard_rate`, \
            COALESCE(\
                NULLIF(`item`.`valuation_method`, ''), \
                NULLIF(`company_valuation`.`valuation_method`, ''), \
                NULLIF(`stock_valuation`.`value`, ''), \
                'FIFO'\
            ) AS `valuation_method` \
         FROM `{tab_si}` AS `si` \
         INNER JOIN `{tab_sii}` AS `sii` ON `sii`.`parent` = `si`.`name` \
         LEFT JOIN `{tab_item}` AS `item` ON `item`.`name` = `sii`.`item_code` \
         LEFT JOIN `tabCompany` AS `company_valuation` ON `company_valuation`.`name` = {co_q} \
         LEFT JOIN `tabSingles` AS `stock_valuation` \
           ON `stock_valuation`.`doctype` = 'Stock Settings' \
          AND `stock_valuation`.`field` = 'valuation_method' \
         WHERE {line_where} \
         ORDER BY `si`.`posting_date` DESC, COALESCE(`si`.`posting_time`, '00:00:00') DESC, \
                  `si`.`name` ASC, `sii`.`idx` ASC; \
         SELECT 2 AS `_rs`, `packed`.`parent`, COALESCE(`packed`.`parent_item`, '') AS `parent_item`, \
                COALESCE(`packed`.`parent_detail_docname`, '') AS `parent_detail_docname`, \
                COALESCE(`packed`.`item_code`, '') AS `item_code`, `packed`.`warehouse`, `packed`.`qty`, \
                `packed`.`serial_and_batch_bundle`, \
                COALESCE(`packed_item`.`name`, '') AS `item_master_name`, \
                COALESCE(`packed_item`.`valuation_rate`, 0) AS `item_valuation_rate`, \
                COALESCE(`packed_item`.`standard_rate`, 0) AS `item_standard_rate`, \
                COALESCE(\
                    NULLIF(`packed_item`.`valuation_method`, ''), \
                    NULLIF(`company_valuation`.`valuation_method`, ''), \
                    NULLIF(`stock_valuation`.`value`, ''), \
                    'FIFO'\
                ) AS `valuation_method` \
         FROM `tabPacked Item` AS `packed` \
         LEFT JOIN `{tab_item}` AS `packed_item` ON `packed_item`.`name` = `packed`.`item_code` \
         LEFT JOIN `tabCompany` AS `company_valuation` ON `company_valuation`.`name` = {co_q} \
         LEFT JOIN `tabSingles` AS `stock_valuation` \
           ON `stock_valuation`.`doctype` = 'Stock Settings' \
          AND `stock_valuation`.`field` = 'valuation_method' \
         WHERE `packed`.`docstatus` = 1 AND `packed`.`parenttype` = 'Sales Invoice' AND `packed`.`parent` IN ({ids_in}) \
         ORDER BY `packed`.`parent` ASC, `packed`.`idx` ASC; \
         SELECT 3 AS `_rs`, `si`.`return_against`, `sii`.`sales_invoice_item`, \
                `sii`.`stock_qty` AS `qty`, `sii`.`base_net_amount` AS `base_amount` \
         FROM `{tab_si}` AS `si` \
         INNER JOIN `{tab_sii}` AS `sii` ON `sii`.`parent` = `si`.`name` \
         WHERE `si`.`company` = {co_q} \
           AND `si`.`docstatus` = 1 \
           AND `si`.`is_return` = 1 \
           AND COALESCE(`si`.`is_opening`, 'No') != 'Yes' \
           AND `si`.`posting_date` BETWEEN {from_q} AND {to_q} \
           AND `si`.`return_against` IN ({ids_in}) \
         ORDER BY `si`.`posting_date` DESC, COALESCE(`si`.`posting_time`, '00:00:00') DESC, \
                  `si`.`name` ASC, `sii`.`idx` ASC; \
         SELECT 4 AS `_rs`, `name`, `item_code`, `warehouse`, `voucher_no`, `voucher_detail_no`, \
                `stock_value`, `stock_value_difference`, `actual_qty`, \
                `posting_datetime`, `creation` \
         FROM `{tab_sle}` \
         WHERE `voucher_no` IN ({ids_in}) \
           AND `voucher_type` = 'Sales Invoice' \
           AND `company` = {co_q} \
           AND `is_cancelled` = 0",
        tab_si = schema_catalog::TAB_SALES_INVOICE,
        tab_sii = schema_catalog::TAB_SALES_INVOICE_ITEM,
        tab_item = schema_catalog::TAB_ITEM,
        tab_sle = schema_catalog::TAB_STOCK_LEDGER_ENTRY,
        line_where = where_parts.join(" AND "),
    );

    let initial_batch_started = Instant::now();
    let batch_rows = raw_fetch_all_conn(conn, &batch_sql).await?;
    tracing::debug!(
        elapsed_ms = initial_batch_started.elapsed().as_secs_f64() * 1000.0,
        rows = batch_rows.len(),
        "set-b replay initial batch"
    );

    let mut raw_line_rows = Vec::new();
    let mut packed_rows = Vec::new();
    let mut return_rows = Vec::new();
    let mut sle_rows = Vec::new();
    for row in batch_rows {
        match row_rs_tag(&row) {
            1 => raw_line_rows.push(row),
            2 => packed_rows.push(row),
            3 => return_rows.push(row),
            4 => sle_rows.push(row),
            _ => {}
        }
    }

    if raw_line_rows.is_empty() {
        return Ok(Ok(Vec::new()));
    }

    let mut packed_by_parent_item: HashMap<(String, String), Vec<ReplayPackedComp>> =
        HashMap::new();
    for prow in packed_rows {
        let sbb: Option<String> = prow
            .try_get::<Option<String>, _>("serial_and_batch_bundle")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty());
        let item_code: String = prow.try_get("item_code").unwrap_or_default();
        if sbb.is_some() || item_code.is_empty() {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        }
        let parent: String = prow.try_get("parent")?;
        let parent_item: String = prow.try_get("parent_item").unwrap_or_default();
        let item_master_name: String = prow.try_get("item_master_name").unwrap_or_default();
        let item_valuation_rate = prow
            .try_get::<Decimal, _>("item_valuation_rate")
            .unwrap_or(Decimal::ZERO)
            .to_f64()
            .unwrap_or(0.0);
        let item_standard_rate = prow
            .try_get::<Decimal, _>("item_standard_rate")
            .unwrap_or(Decimal::ZERO)
            .to_f64()
            .unwrap_or(0.0);
        let valuation_method: String = prow.try_get("valuation_method").unwrap_or_default();
        if item_master_name.is_empty()
            || !item_valuation_rate.is_finite()
            || !item_standard_rate.is_finite()
            || valuation_method.is_empty()
        {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        }
        packed_by_parent_item
            .entry((parent, parent_item))
            .or_default()
            .push(ReplayPackedComp {
                parent_detail_docname: prow.try_get("parent_detail_docname").unwrap_or_default(),
                item_code,
                warehouse: prow
                    .try_get::<Option<String>, _>("warehouse")
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty()),
                qty: prow
                    .try_get::<Decimal, _>("qty")
                    .unwrap_or(Decimal::ZERO)
                    .to_f64()
                    .unwrap_or(0.0),
                item_valuation_rate,
                item_standard_rate,
                valuation_method,
            });
    }

    // Split into Phase 1 (normal + optional unlinked return) vs Phase 0 (linked return).
    let mut phase1_lines: Vec<ReplayRawLine> = Vec::new();
    let mut phase0_candidates: Vec<ReplayRawLine> = Vec::new();
    let mut phase1_parents: HashSet<String> = HashSet::new();

    for row in raw_line_rows {
        let parent: String = row.try_get("parent")?;
        let is_return = row_i64(&row, "is_return");
        let return_against: Option<String> = row
            .try_get::<Option<String>, _>("return_against")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty());
        let update_stock = row_i64(&row, "update_stock");
        let is_debit_note = row_i64(&row, "is_debit_note");
        let delivered_by_supplier = row_i64(&row, "delivered_by_supplier");
        let dn_detail: String = row.try_get("dn_detail").unwrap_or_default();
        let is_stock_item = row_i64(&row, "is_stock_item");
        let item_code: String = row.try_get("item_code").unwrap_or_default();
        let warehouse: String = row.try_get("warehouse").unwrap_or_default();
        let item_master_name: String = row.try_get("item_master_name").unwrap_or_default();
        let serial_and_batch_bundle: String =
            row.try_get("serial_and_batch_bundle").unwrap_or_default();
        let serial_no: String = row.try_get("serial_no").unwrap_or_default();
        let batch_no: String = row.try_get("batch_no").unwrap_or_default();
        let has_serial_no = row_i64(&row, "has_serial_no");
        let has_batch_no = row_i64(&row, "has_batch_no");
        let item_valuation_rate = row
            .try_get::<Decimal, _>("item_valuation_rate")
            .unwrap_or(Decimal::ZERO)
            .to_f64()
            .unwrap_or(0.0);
        let item_standard_rate = row
            .try_get::<Decimal, _>("item_standard_rate")
            .unwrap_or(Decimal::ZERO)
            .to_f64()
            .unwrap_or(0.0);
        let valuation_method: String = row.try_get("valuation_method").unwrap_or_default();
        let is_bundle = packed_by_parent_item.contains_key(&(parent.clone(), item_code.clone()));

        if update_stock != 1
            || is_debit_note != 0
            || delivered_by_supplier != 0
            || !dn_detail.is_empty()
            || (!is_bundle && is_stock_item != 1)
            || item_code.is_empty()
            || warehouse.is_empty()
            || item_master_name.is_empty()
            || !item_valuation_rate.is_finite()
            || !item_standard_rate.is_finite()
            || valuation_method.is_empty()
            || !serial_and_batch_bundle.is_empty()
            || !serial_no.is_empty()
            || !batch_no.is_empty()
            || has_serial_no != 0
            || has_batch_no != 0
        {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        }

        let is_phase0 = is_return == 1 && return_against.is_some();
        let line = ReplayRawLine {
            parent: parent.clone(),
            item_row: row.try_get("item_row")?,
            posting_date: row.try_get("posting_date")?,
            posting_time: row_naive_time(&row, "posting_time"),
            return_against,
            item_code,
            warehouse,
            stock_qty: row
                .try_get::<Decimal, _>("stock_qty")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            base_net_amount: row
                .try_get::<Decimal, _>("base_net_amount")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            item_valuation_rate,
            item_standard_rate,
            valuation_method,
            query_phase: if is_phase0 { 0 } else { 1 },
        };
        if is_phase0 {
            phase0_candidates.push(line);
        } else {
            phase1_parents.insert(parent);
            phase1_lines.push(line);
        }
    }

    // Suppress Phase 0 linked returns whose original invoice is already in Phase 1 (`vouchers_to_ignore`).
    let mut all_lines = phase1_lines;
    for line in phase0_candidates {
        if let Some(ref ra) = line.return_against
            && phase1_parents.contains(ra)
        {
            continue;
        }
        all_lines.push(line);
    }

    if all_lines.is_empty() {
        return Ok(Ok(Vec::new()));
    }

    let visible_parents: HashSet<&str> = all_lines.iter().map(|l| l.parent.as_str()).collect();
    let mut returned_by_parent_item: HashMap<(String, String), Vec<LinkedReturnEntry>> =
        HashMap::new();
    for rrow in return_rows {
        let return_against: String = rrow
            .try_get::<Option<String>, _>("return_against")
            .ok()
            .flatten()
            .unwrap_or_default();
        if !visible_parents.contains(return_against.as_str()) {
            continue;
        }
        let si_item: Option<String> = rrow
            .try_get::<Option<String>, _>("sales_invoice_item")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty());
        let Some(si_item) = si_item else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };
        returned_by_parent_item
            .entry((return_against, si_item))
            .or_default()
            .push(LinkedReturnEntry {
                qty: rrow
                    .try_get::<Decimal, _>("qty")
                    .unwrap_or(Decimal::ZERO)
                    .to_f64()
                    .unwrap_or(0.0),
                base_amount: rrow
                    .try_get::<Decimal, _>("base_amount")
                    .unwrap_or(Decimal::ZERO)
                    .to_f64()
                    .unwrap_or(0.0),
            });
    }

    let mut latest_sle: HashMap<ReplaySleKey, ReplaySle> = HashMap::with_capacity(sle_rows.len());
    let mut seen_orderings: HashMap<(String, String), HashSet<(NaiveDateTime, NaiveDateTime)>> =
        HashMap::new();
    let mut tie_pairs: HashSet<(String, String)> = HashSet::new();

    for row in sle_rows {
        let vno: String = row
            .try_get::<Option<String>, _>("voucher_no")
            .ok()
            .flatten()
            .unwrap_or_default();
        if !visible_parents.contains(vno.as_str()) {
            continue;
        }
        let ic: String = row
            .try_get::<Option<String>, _>("item_code")
            .ok()
            .flatten()
            .unwrap_or_default();
        let wh: String = row
            .try_get::<Option<String>, _>("warehouse")
            .ok()
            .flatten()
            .unwrap_or_default();
        let vdet: String = row
            .try_get::<Option<String>, _>("voucher_detail_no")
            .ok()
            .flatten()
            .unwrap_or_default();
        let Some(pdt) = row
            .try_get::<Option<NaiveDateTime>, _>("posting_datetime")
            .ok()
            .flatten()
        else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };
        let Some(cr) = row
            .try_get::<Option<NaiveDateTime>, _>("creation")
            .ok()
            .flatten()
        else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };
        let pair = (ic.clone(), wh.clone());
        if !seen_orderings
            .entry(pair.clone())
            .or_default()
            .insert((pdt, cr))
        {
            tie_pairs.insert(pair);
        }
        let entry = ReplaySle {
            name: row.try_get::<String, _>("name").unwrap_or_default(),
            stock_value: row
                .try_get::<Decimal, _>("stock_value")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            stock_value_difference: row
                .try_get::<Decimal, _>("stock_value_difference")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            actual_qty: row
                .try_get::<Decimal, _>("actual_qty")
                .unwrap_or(Decimal::ZERO)
                .to_f64()
                .unwrap_or(0.0),
            posting_datetime: pdt,
            creation: cr,
        };
        let key = (ic, wh, vno, vdet);
        match latest_sle.get(&key) {
            Some(prev)
                if (prev.posting_datetime, prev.creation)
                    >= (entry.posting_datetime, entry.creation) => {}
            _ => {
                latest_sle.insert(key, entry);
            }
        }
    }

    let matched_tuples: Vec<(String, String, NaiveDateTime, NaiveDateTime)> = latest_sle
        .iter()
        .map(|((ic, wh, _, _), e)| (ic.clone(), wh.clone(), e.posting_datetime, e.creation))
        .collect();
    let tie_started = Instant::now();
    tie_pairs.extend(detect_cross_voucher_sle_ties(conn, &filters.company, &matched_tuples).await?);
    tracing::debug!(
        elapsed_ms = tie_started.elapsed().as_secs_f64() * 1000.0,
        tuples = matched_tuples.len(),
        "set-b replay tie detection"
    );

    let mut zero_predecessor_specs: HashMap<ReplaySleKey, ZeroPredecessorContextSpec> =
        HashMap::new();
    for line in &all_lines {
        let line_posting_datetime = line.posting_date.and_time(line.posting_time);
        let bundle_key = (line.parent.clone(), line.item_code.clone());
        if let Some(comps) = packed_by_parent_item.get(&bundle_key) {
            for comp in comps {
                if comp.parent_detail_docname != line.item_row {
                    continue;
                }
                let comp_wh = comp.warehouse.as_deref().unwrap_or(&line.warehouse);
                if let Some((key, spec)) = zero_predecessor_spec_if_needed(
                    &tie_pairs,
                    &latest_sle,
                    &comp.item_code,
                    comp_wh,
                    &line.parent,
                    &line.item_row,
                    flags.currency_precision,
                    line_posting_datetime,
                    comp.qty,
                    &comp.valuation_method,
                ) {
                    zero_predecessor_specs.entry(key).or_insert(spec);
                }
            }
        } else if let Some((key, spec)) = zero_predecessor_spec_if_needed(
            &tie_pairs,
            &latest_sle,
            &line.item_code,
            &line.warehouse,
            &line.parent,
            &line.item_row,
            flags.currency_precision,
            line_posting_datetime,
            line.stock_qty,
            &line.valuation_method,
        ) {
            zero_predecessor_specs.entry(key).or_insert(spec);
        }
    }
    let zero_context_started = Instant::now();
    let zero_predecessor_contexts =
        fetch_zero_predecessor_contexts(conn, &filters.company, zero_predecessor_specs).await?;
    tracing::debug!(
        elapsed_ms = zero_context_started.elapsed().as_secs_f64() * 1000.0,
        contexts = zero_predecessor_contexts.len(),
        "set-b replay zero-predecessor contexts"
    );

    // 4. Process rows in `reversed` order (`fast_gross_profit.py:1736`) and fold linked returns!
    let mut contributions = Vec::with_capacity(all_lines.len());
    for line in all_lines.iter().rev() {
        let mut qty = line.stock_qty;
        let mut base_amount = flt(
            line.base_net_amount,
            Some(flags.currency_precision),
            flags.rounding_method,
        );

        let bundle_key = (line.parent.clone(), line.item_code.clone());
        let buying_raw = if let Some(comps) = packed_by_parent_item.get(&bundle_key) {
            let mut sum = 0.0_f64;
            for comp in comps {
                if comp.parent_detail_docname != line.item_row {
                    continue;
                }
                let comp_wh = comp.warehouse.as_deref().unwrap_or(&line.warehouse);
                let Some(v) = resolve_replay_sle_buying_raw(
                    &comp.item_code,
                    comp_wh,
                    &line.parent,
                    &line.item_row,
                    comp.qty,
                    &latest_sle,
                    &tie_pairs,
                    &zero_predecessor_contexts,
                    flags.currency_precision,
                    if comp.item_valuation_rate != 0.0 {
                        Some(comp.item_valuation_rate)
                    } else if comp.item_standard_rate != 0.0 {
                        Some(comp.item_standard_rate)
                    } else {
                        None
                    },
                    Some(comp.valuation_method.as_str()),
                )?
                else {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                };
                sum += v;
            }
            flt(sum, Some(flags.currency_precision), flags.rounding_method)
        } else {
            let Some(v) = resolve_replay_sle_buying_raw(
                &line.item_code,
                &line.warehouse,
                &line.parent,
                &line.item_row,
                qty,
                &latest_sle,
                &tie_pairs,
                &zero_predecessor_contexts,
                flags.currency_precision,
                if line.item_valuation_rate != 0.0 {
                    Some(line.item_valuation_rate)
                } else if line.item_standard_rate != 0.0 {
                    Some(line.item_standard_rate)
                } else {
                    None
                },
                Some(line.valuation_method.as_str()),
            )?
            else {
                return Ok(Err(FallbackReason::SetBReplayRequired));
            };
            v
        };

        let mut buying_amount = flt(
            buying_raw,
            Some(flags.currency_precision),
            flags.rounding_method,
        );
        let buying_rate = if qty != 0.0 {
            flt(
                buying_amount / qty,
                Some(flags.float_precision),
                flags.rounding_method,
            )
        } else {
            0.0
        };

        if let Some(ret_rows) =
            returned_by_parent_item.get_mut(&(line.parent.clone(), line.item_row.clone()))
        {
            apply_linked_return_fold(
                &mut qty,
                &mut base_amount,
                &mut buying_amount,
                buying_rate,
                ret_rows,
                flags.currency_precision,
                flags.rounding_method,
            );
        }

        // Precision safety check matching `query.py:488-493`.
        if flt(qty, Some(flags.float_precision), flags.rounding_method) != qty
            || flt(
                base_amount,
                Some(flags.currency_precision),
                flags.rounding_method,
            ) != base_amount
            || flt(
                buying_amount,
                Some(flags.currency_precision),
                flags.rounding_method,
            ) != buying_amount
        {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        }

        let (Ok(qd), Ok(bd), Ok(cd)) = (
            Decimal::from_str(&qty.to_string()),
            Decimal::from_str(&base_amount.to_string()),
            Decimal::from_str(&buying_amount.to_string()),
        ) else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };

        contributions.push(ReplayContribution {
            sales_invoice: line.parent.clone(),
            posting_date: line.posting_date,
            warehouse: line.warehouse.clone(),
            qty: qd,
            base_amount: bd,
            buying_amount: cd,
            first_seen_key: make_phase_first_seen_key(
                line.query_phase,
                line.posting_date,
                line.posting_time,
            ),
        });
    }

    Ok(Ok(contributions))
}

#[derive(Clone)]
pub(crate) struct ReplayAverageSle {
    valuation_rate: f64,
    stock_queue: String,
    voucher_type: String,
    voucher_no: String,
}

pub(crate) struct ZeroPredecessorContext {
    pub(crate) predecessor_stock_value: Option<f64>,
    pub(crate) boundary_sle: Option<ReplayAverageSle>,
    pub(crate) last_valuation_rate: Option<f64>,
}

pub(crate) struct ZeroPredecessorContextSpec {
    pub(crate) posting_datetime: NaiveDateTime,
    pub(crate) creation: NaiveDateTime,
    pub(crate) line_posting_datetime: NaiveDateTime,
    pub(crate) qty: f64,
    pub(crate) valuation_method: String,
}

fn zero_predecessor_spec_if_needed(
    tie_pairs: &HashSet<(String, String)>,
    latest_sle: &HashMap<ReplaySleKey, ReplaySle>,
    item_code: &str,
    warehouse: &str,
    voucher_no: &str,
    voucher_detail_no: &str,
    currency_precision: i32,
    line_posting_datetime: NaiveDateTime,
    qty: f64,
    valuation_method: &str,
) -> Option<(ReplaySleKey, ZeroPredecessorContextSpec)> {
    if tie_pairs.contains(&(item_code.to_string(), warehouse.to_string())) {
        return None;
    }
    let key = (
        item_code.to_string(),
        warehouse.to_string(),
        voucher_no.to_string(),
        voucher_detail_no.to_string(),
    );
    let sle = latest_sle.get(&key)?;
    if sle.actual_qty == 0.0 || sle.name.is_empty() {
        return None;
    }
    let derived_prev = sle.stock_value - sle.stock_value_difference;
    if derived_prev.abs() < 1e-4
        || is_rounding_ambiguous(sle.stock_value_difference, Some(currency_precision))
    {
        Some((
            key,
            ZeroPredecessorContextSpec {
                posting_datetime: sle.posting_datetime,
                creation: sle.creation,
                line_posting_datetime,
                qty,
                valuation_method: valuation_method.to_string(),
            },
        ))
    } else {
        None
    }
}

struct ReplayPredecessorRow {
    stock_value: f64,
    valuation_rate: f64,
    stock_queue: String,
    voucher_type: String,
    voucher_no: String,
    posting_datetime: NaiveDateTime,
}

pub(crate) async fn fetch_zero_predecessor_contexts(
    conn: &mut MySqlConnection,
    company: &str,
    specs: HashMap<ReplaySleKey, ZeroPredecessorContextSpec>,
) -> Result<HashMap<ReplaySleKey, ZeroPredecessorContext>, EngineError> {
    if specs.is_empty() {
        return Ok(HashMap::new());
    }
    let entries: Vec<(ReplaySleKey, ZeroPredecessorContextSpec)> = specs.into_iter().collect();
    let company_q = sql_quote(company);

    let mut predecessor_statements = Vec::new();
    for (chunk_idx, chunk) in entries.chunks(100).enumerate() {
        let chunk_offset = chunk_idx * 100;
        let mut branches = Vec::with_capacity(chunk.len());
        for (local_idx, (key, spec)) in chunk.iter().enumerate() {
            let idx = chunk_offset + local_idx;
            let item_q = sql_quote(&key.0);
            let warehouse_q = sql_quote(&key.1);
            let posting_q = sql_quote_datetime(spec.posting_datetime);
            let creation_q = sql_quote_datetime(spec.creation);
            branches.push(format!(
                "(SELECT 1 AS `_rs`, {idx} AS `context_key`, `stock_value`, \
                        `valuation_rate`, COALESCE(`stock_queue`, '') AS `stock_queue`, \
                        COALESCE(`voucher_type`, '') AS `voucher_type`, COALESCE(`voucher_no`, '') AS `voucher_no`, `posting_datetime` \
                 FROM `{tab_sle}` \
                 WHERE `company` = {company_q} \
                   AND `item_code` = {item_q} \
                   AND `warehouse` = {warehouse_q} \
                   AND `is_cancelled` = 0 \
                   AND (`posting_datetime` < {posting_q} \
                        OR (`posting_datetime` = {posting_q} AND `creation` < {creation_q})) \
                 ORDER BY `posting_datetime` DESC, `creation` DESC \
                 LIMIT 1)",
                tab_sle = schema_catalog::TAB_STOCK_LEDGER_ENTRY,
            ));
        }
        predecessor_statements.push(branches.join(" UNION ALL "));
    }

    let rows = raw_fetch_all_conn(conn, &predecessor_statements.join("; ")).await?;
    let mut predecessor_rows: HashMap<usize, ReplayPredecessorRow> = HashMap::new();
    for row in rows {
        if row_rs_tag(&row) != 1 {
            continue;
        }
        let context_idx = row.try_get::<i64, _>("context_key")?;
        let Ok(context_idx) = usize::try_from(context_idx) else {
            continue;
        };
        let stock_value = row
            .try_get::<Option<Decimal>, _>("stock_value")
            .ok()
            .flatten()
            .and_then(|d| d.to_f64());
        let valuation_rate = row
            .try_get::<Option<Decimal>, _>("valuation_rate")
            .ok()
            .flatten()
            .and_then(|d| d.to_f64())
            .unwrap_or(0.0);
        let stock_queue = row
            .try_get::<Option<String>, _>("stock_queue")
            .ok()
            .flatten()
            .unwrap_or_default();
        let voucher_type = row
            .try_get::<Option<String>, _>("voucher_type")
            .ok()
            .flatten()
            .unwrap_or_default();
        let voucher_no = row
            .try_get::<Option<String>, _>("voucher_no")
            .ok()
            .flatten()
            .unwrap_or_default();
        let posting_datetime = row
            .try_get::<Option<NaiveDateTime>, _>("posting_datetime")
            .ok()
            .flatten();
        if let (Some(stock_value), Some(posting_datetime)) = (stock_value, posting_datetime) {
            predecessor_rows.insert(
                context_idx,
                ReplayPredecessorRow {
                    stock_value,
                    valuation_rate,
                    stock_queue,
                    voucher_type,
                    voucher_no,
                    posting_datetime,
                },
            );
        }
    }

    let mut boundary_indices = Vec::new();
    let mut derived_boundaries: HashMap<usize, Option<ReplayAverageSle>> = HashMap::new();
    for (idx, (_, spec)) in entries.iter().enumerate() {
        let predecessor = predecessor_rows.get(&idx);
        let average_rate_needed = predecessor
            .map(|row| row.stock_value == 0.0)
            .unwrap_or(true);
        if !average_rate_needed {
            derived_boundaries.insert(idx, None);
            continue;
        }
        if spec.posting_datetime > spec.line_posting_datetime {
            let boundary = predecessor.and_then(|row| {
                (row.posting_datetime <= spec.line_posting_datetime).then(|| ReplayAverageSle {
                    valuation_rate: row.valuation_rate,
                    stock_queue: row.stock_queue.clone(),
                    voucher_type: row.voucher_type.clone(),
                    voucher_no: row.voucher_no.clone(),
                })
            });
            derived_boundaries.insert(idx, boundary);
        } else {
            boundary_indices.push(idx);
        }
    }

    let mut fetched_boundaries: HashMap<usize, ReplayAverageSle> = HashMap::new();
    if !boundary_indices.is_empty() {
        let mut boundary_statements = Vec::new();
        for chunk in boundary_indices.chunks(100) {
            let mut branches = Vec::with_capacity(chunk.len());
            for idx in chunk {
                let (key, spec) = &entries[*idx];
                let item_q = sql_quote(&key.0);
                let warehouse_q = sql_quote(&key.1);
                let line_posting_q = sql_quote_datetime(spec.line_posting_datetime);
                branches.push(format!(
                    "(SELECT 2 AS `_rs`, {idx} AS `context_key`, \
                            `valuation_rate`, COALESCE(`stock_queue`, '') AS `stock_queue`, \
                            COALESCE(`voucher_type`, '') AS `voucher_type`, COALESCE(`voucher_no`, '') AS `voucher_no` \
                     FROM `{tab_sle}` \
                     WHERE `company` = {company_q} \
                       AND `item_code` = {item_q} \
                       AND `warehouse` = {warehouse_q} \
                       AND `is_cancelled` = 0 \
                       AND `posting_datetime` <= {line_posting_q} \
                     ORDER BY `posting_datetime` DESC, `creation` DESC \
                     LIMIT 1)",
                    tab_sle = schema_catalog::TAB_STOCK_LEDGER_ENTRY,
                ));
            }
            boundary_statements.push(branches.join(" UNION ALL "));
        }
        let rows = raw_fetch_all_conn(conn, &boundary_statements.join("; ")).await?;
        for row in rows {
            if row_rs_tag(&row) != 2 {
                continue;
            }
            let context_idx = row.try_get::<i64, _>("context_key")?;
            let Ok(context_idx) = usize::try_from(context_idx) else {
                continue;
            };
            let valuation_rate = row
                .try_get::<Option<Decimal>, _>("valuation_rate")
                .ok()
                .flatten()
                .and_then(|d| d.to_f64())
                .unwrap_or(0.0);
            let stock_queue = row
                .try_get::<Option<String>, _>("stock_queue")
                .ok()
                .flatten()
                .unwrap_or_default();
            let voucher_type = row
                .try_get::<Option<String>, _>("voucher_type")
                .ok()
                .flatten()
                .unwrap_or_default();
            let voucher_no = row
                .try_get::<Option<String>, _>("voucher_no")
                .ok()
                .flatten()
                .unwrap_or_default();
            fetched_boundaries.insert(
                context_idx,
                ReplayAverageSle {
                    valuation_rate,
                    stock_queue,
                    voucher_type,
                    voucher_no,
                },
            );
        }
    }

    let boundary_for_idx = |idx: usize| {
        if boundary_indices.contains(&idx) {
            fetched_boundaries.get(&idx).cloned()
        } else {
            derived_boundaries.get(&idx).cloned().flatten()
        }
    };

    let mut last_valuation_indices = Vec::new();
    let mut last_valuation_rates: HashMap<usize, f64> = HashMap::new();
    for (idx, (key, spec)) in entries.iter().enumerate() {
        let predecessor_stock_value = predecessor_rows.get(&idx).map(|row| row.stock_value);
        if matches!(predecessor_stock_value, Some(value) if value != 0.0) {
            continue;
        }
        let boundary = boundary_for_idx(idx);
        let boundary_rate = boundary.as_ref().and_then(|boundary| {
            average_rate_from_boundary(boundary, spec.qty, &spec.valuation_method)
        });
        if boundary_rate.is_some() {
            continue;
        }
        let Some(boundary) = boundary else {
            continue;
        };
        let same_voucher = boundary.voucher_no == key.2 && boundary.voucher_type == "Sales Invoice";
        if !same_voucher && boundary.valuation_rate.is_finite() && boundary.valuation_rate >= 0.0 {
            last_valuation_rates.insert(idx, boundary.valuation_rate);
        } else {
            last_valuation_indices.push(idx);
        }
    }

    if !last_valuation_indices.is_empty() {
        let mut last_valuation_statements = Vec::new();
        for chunk in last_valuation_indices.chunks(100) {
            let mut branches = Vec::with_capacity(chunk.len());
            for idx in chunk {
                let (key, spec) = &entries[*idx];
                let item_q = sql_quote(&key.0);
                let warehouse_q = sql_quote(&key.1);
                let voucher_no_q = sql_quote(&key.2);
                let line_posting_q = sql_quote_datetime(spec.line_posting_datetime);
                branches.push(format!(
                    "(SELECT 3 AS `_rs`, {idx} AS `context_key`, `valuation_rate` \
                     FROM `{tab_sle}` \
                     WHERE `item_code` = {item_q} \
                       AND `warehouse` = {warehouse_q} \
                       AND `valuation_rate` >= 0 \
                       AND `is_cancelled` = 0 \
                       AND NOT (`voucher_no` = {voucher_no_q} AND `voucher_type` = 'Sales Invoice') \
                       AND `posting_datetime` <= {line_posting_q} \
                     ORDER BY `posting_datetime` DESC, `creation` DESC \
                     LIMIT 1)",
                    tab_sle = schema_catalog::TAB_STOCK_LEDGER_ENTRY,
                ));
            }
            last_valuation_statements.push(branches.join(" UNION ALL "));
        }
        let rows = raw_fetch_all_conn(conn, &last_valuation_statements.join("; ")).await?;
        for row in rows {
            if row_rs_tag(&row) != 3 {
                continue;
            }
            let context_idx = row.try_get::<i64, _>("context_key")?;
            let Ok(context_idx) = usize::try_from(context_idx) else {
                continue;
            };
            if let Some(rate) = row
                .try_get::<Option<Decimal>, _>("valuation_rate")
                .ok()
                .flatten()
                .and_then(|d| d.to_f64())
                .filter(|rate| rate.is_finite())
            {
                last_valuation_rates.insert(context_idx, rate);
            }
        }
    }

    let mut out = HashMap::with_capacity(entries.len());
    for (idx, (key, _)) in entries.into_iter().enumerate() {
        let boundary_sle = if boundary_indices.contains(&idx) {
            fetched_boundaries.remove(&idx)
        } else {
            derived_boundaries.remove(&idx).flatten()
        };
        out.insert(
            key,
            ZeroPredecessorContext {
                predecessor_stock_value: predecessor_rows.get(&idx).map(|row| row.stock_value),
                boundary_sle,
                last_valuation_rate: last_valuation_rates.get(&idx).copied(),
            },
        );
    }
    Ok(out)
}

fn round_off_if_near_zero(value: f64) -> f64 {
    if value.abs() < 1e-7 { 0.0 } else { value }
}

fn fifo_lifo_stock_queue_rate(raw_queue: &str, qty: f64, valuation_method: &str) -> Option<f64> {
    let value: Value = serde_json::from_str(raw_queue).ok()?;
    let layers = value.as_array()?;
    let mut bins = Vec::with_capacity(layers.len());
    for layer in layers {
        let pair = layer.as_array()?;
        if pair.len() != 2 {
            return None;
        }
        let layer_qty = pair[0].as_f64()?;
        let rate = pair[1].as_f64()?;
        if !layer_qty.is_finite() || !rate.is_finite() {
            return None;
        }
        bins.push((layer_qty, rate));
    }

    if qty >= 0.0 {
        let total_qty = round_off_if_near_zero(bins.iter().map(|(layer_qty, _)| layer_qty).sum());
        let total_value =
            round_off_if_near_zero(bins.iter().map(|(layer_qty, rate)| layer_qty * rate).sum());
        return Some(if total_qty != 0.0 {
            total_value / total_qty
        } else {
            0.0
        });
    }

    let lifo = valuation_method == "LIFO";
    let mut remaining = qty.abs();
    let mut consumed_qty = 0.0_f64;
    let mut consumed_value = 0.0_f64;
    while remaining != 0.0 {
        let position = if bins.is_empty() {
            None
        } else if lifo {
            bins.len().checked_sub(1)
        } else {
            Some(0)
        };
        let Some(position) = position else {
            consumed_qty += remaining;
            break;
        };
        let (layer_qty, rate) = bins[position];
        if layer_qty <= 0.0 {
            return None;
        }
        let take = remaining.min(layer_qty);
        consumed_qty += take;
        consumed_value += take * rate;
        remaining = round_off_if_near_zero(remaining - take);
        if take == layer_qty {
            bins.remove(position);
        } else {
            bins[position].0 = round_off_if_near_zero(layer_qty - take);
        }
    }
    let consumed_qty = round_off_if_near_zero(consumed_qty);
    let consumed_value = round_off_if_near_zero(consumed_value);
    Some(if consumed_qty != 0.0 {
        consumed_value / consumed_qty
    } else {
        0.0
    })
}

pub(crate) fn average_rate_from_boundary(
    boundary: &ReplayAverageSle,
    qty: f64,
    valuation_method: &str,
) -> Option<f64> {
    match valuation_method {
        "FIFO" | "LIFO" => {
            let has_layers = serde_json::from_str::<Value>(&boundary.stock_queue)
                .ok()
                .and_then(|value| value.as_array().map(|layers| !layers.is_empty()))
                .unwrap_or(false);
            if !has_layers {
                None
            } else {
                fifo_lifo_stock_queue_rate(&boundary.stock_queue, qty, valuation_method)
            }
        }
        "Moving Average" if boundary.valuation_rate.is_finite() => Some(boundary.valuation_rate),
        _ => None,
    }
    .filter(|rate| *rate != 0.0)
}

#[allow(clippy::too_many_arguments)]
fn resolve_replay_sle_buying_raw(
    item_code: &str,
    warehouse: &str,
    voucher_no: &str,
    voucher_detail_no: &str,
    qty: f64,
    latest_sle: &HashMap<ReplaySleKey, ReplaySle>,
    tie_pairs: &HashSet<(String, String)>,
    zero_predecessor_contexts: &HashMap<ReplaySleKey, ZeroPredecessorContext>,
    currency_precision: i32,
    item_fallback_rate: Option<f64>,
    valuation_method: Option<&str>,
) -> Result<Option<f64>, EngineError> {
    if tie_pairs.contains(&(item_code.to_string(), warehouse.to_string())) {
        return Ok(None);
    }
    let key = (
        item_code.to_string(),
        warehouse.to_string(),
        voucher_no.to_string(),
        voucher_detail_no.to_string(),
    );
    let Some(sle) = latest_sle.get(&key) else {
        return Ok(None);
    };
    if sle.actual_qty == 0.0 || sle.name.is_empty() {
        return Ok(None);
    }
    let derived_prev = sle.stock_value - sle.stock_value_difference;
    let prev_sv = if derived_prev.abs() < 1e-4
        || is_rounding_ambiguous(sle.stock_value_difference, Some(currency_precision))
    {
        let Some(context) = zero_predecessor_contexts.get(&key) else {
            return Ok(None);
        };
        match context.predecessor_stock_value {
            Some(v) if v != 0.0 => v,
            _ => {
                let boundary_rate = context.boundary_sle.as_ref().and_then(|boundary| {
                    valuation_method
                        .and_then(|method| average_rate_from_boundary(boundary, qty, method))
                });
                let average_rate = boundary_rate
                    .or(context.last_valuation_rate.filter(|rate| *rate != 0.0))
                    .or(item_fallback_rate);
                return Ok(average_rate.map(|rate| qty * rate));
            }
        }
    } else {
        (derived_prev * 1e9).round_ties_even() / 1e9
    };

    Ok(Some(
        (prev_sv - sle.stock_value).abs() * qty / sle.actual_qty.abs(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql_grouped_row(
        posting_date: NaiveDate,
        warehouse: &str,
        index: i64,
        normal_has_rows: i64,
        unlinked_return_has_rows: i64,
    ) -> StoredShopGroupRow {
        let normal_qty = Decimal::new(1_000 + index * 37, 2);
        let normal_base = Decimal::new(1_000_000 + index * 331, 4);
        let normal_buying = if index % 4 == 3 {
            Decimal::new(-(600_000 + index * 127), 4)
        } else {
            Decimal::new(600_000 + index * 127, 4)
        };
        let unlinked_qty = Decimal::new(-(100 + index), 2);
        let unlinked_base = Decimal::new(-(100_000 + index * 29), 4);
        let unlinked_buying = Decimal::new(-(60_000 + index * 19), 4);
        let key_date = posting_date.format("%Y-%m-%d");
        StoredShopGroupRow {
            posting_date,
            warehouse: warehouse.to_string(),
            normal_has_rows,
            normal_qty,
            normal_base_amount: normal_base,
            normal_buying_amount: normal_buying,
            normal_abs_qty_sum: normal_qty.abs(),
            normal_abs_base_sum: normal_base.abs(),
            normal_abs_buying_sum: normal_buying.abs(),
            normal_first_seen_key: match index % 5 {
                0 => None,
                1 => Some(String::new()),
                _ => Some(format!("1|{key_date}|{:012}", 200_000 + index)),
            },
            unlinked_return_has_rows,
            unlinked_return_qty: unlinked_qty,
            unlinked_return_base_amount: unlinked_base,
            unlinked_return_buying_amount: unlinked_buying,
            unlinked_return_abs_qty_sum: unlinked_qty.abs(),
            unlinked_return_abs_base_sum: unlinked_base.abs(),
            unlinked_return_abs_buying_sum: unlinked_buying.abs(),
            unlinked_return_first_seen_key: if unlinked_return_has_rows == 0 || index % 4 == 1 {
                None
            } else {
                Some(format!("1|{key_date}|{:012}", 100_000 + index))
            },
        }
    }

    fn sql_grouped_fixture(group_by: SummaryGroupBy) -> Vec<StoredShopGroupRow> {
        match group_by {
            SummaryGroupBy::Warehouse => vec![
                sql_grouped_row(d(2026, 1, 10), "WH-Z", 4, 30, 2),
                sql_grouped_row(d(2026, 1, 10), "WH-A", 1, 30, 0),
                sql_grouped_row(d(2026, 1, 10), "WH-M", 3, 30, 1),
                sql_grouped_row(d(2026, 1, 10), "WH-B", 2, 0, 2),
            ],
            SummaryGroupBy::Monthly => vec![
                sql_grouped_row(d(2026, 2, 20), "WH-Z", 4, 30, 2),
                sql_grouped_row(d(2025, 12, 15), "WH-A", 1, 30, 0),
                sql_grouped_row(d(2026, 1, 10), "", 3, 30, 1),
                sql_grouped_row(d(2026, 3, 5), "WH-B", 2, 0, 2),
            ],
        }
    }

    fn d(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn assert_same_groups(expected: &BTreeMap<String, SummaryGroup>, actual: &[SummaryGroup]) {
        assert_eq!(expected.len(), actual.len());
        let actual_by_id: BTreeMap<&str, &SummaryGroup> = actual
            .iter()
            .map(|group| (group.group_id.as_str(), group))
            .collect();
        for (group_id, expected_group) in expected {
            let actual_group = actual_by_id
                .get(group_id.as_str())
                .unwrap_or_else(|| panic!("missing group {group_id}"));
            assert_eq!(actual_group.qty, expected_group.qty, "{group_id} qty");
            assert_eq!(
                actual_group.base_amount, expected_group.base_amount,
                "{group_id} base_amount"
            );
            assert_eq!(
                actual_group.buying_amount, expected_group.buying_amount,
                "{group_id} buying_amount"
            );
            assert_eq!(
                actual_group.abs_qty_sum, expected_group.abs_qty_sum,
                "{group_id} abs_qty_sum"
            );
            assert_eq!(
                actual_group.abs_base_sum, expected_group.abs_base_sum,
                "{group_id} abs_base_sum"
            );
            assert_eq!(
                actual_group.abs_buying_sum, expected_group.abs_buying_sum,
                "{group_id} abs_buying_sum"
            );
            assert_eq!(
                actual_group.first_seen_key, expected_group.first_seen_key,
                "{group_id} first_seen_key"
            );
        }
    }

    #[test]
    fn sql_grouped_fast_path_matches_reference_grouping_order_and_rounding() {
        for group_by in [SummaryGroupBy::Warehouse, SummaryGroupBy::Monthly] {
            let mut rows = sql_grouped_fixture(group_by);
            if group_by == SummaryGroupBy::Warehouse {
                rows[0].normal_first_seen_key = Some("1|2026-01-10|000000000001".to_string());
                rows[1].normal_first_seen_key = Some("1|2026-01-10|000000000001".to_string());
            }
            for include_returns in [false, true] {
                let reference = aggregate_stored_and_replay_rows(
                    &rows,
                    &[],
                    group_by,
                    include_returns,
                    None,
                    3,
                    2,
                    true,
                );
                let fast =
                    aggregate_sql_grouped_rows(rows.clone(), group_by, include_returns, 3, 2);

                assert_eq!(fast.cap_exceeded, reference.cap_exceeded);
                assert_eq!(fast.estimated_output_rows, reference.estimated_output_rows);
                assert_same_groups(&reference.groups, &fast.groups);

                for rounding_method in [
                    RoundingMethod::BankersLegacy,
                    RoundingMethod::Bankers,
                    RoundingMethod::Commercial,
                ] {
                    let expected_rows = format_summary_groups(
                        &reference.groups,
                        group_by,
                        Some("MMK"),
                        3,
                        2,
                        rounding_method,
                    );
                    let actual_rows = format_summary_group_slice(
                        &fast.groups,
                        group_by,
                        Some("MMK"),
                        3,
                        2,
                        rounding_method,
                    );
                    assert_eq!(actual_rows, expected_rows);
                }
            }
        }
    }

    #[test]
    fn shop_group_sql_projects_only_buckets_visible_to_the_response() {
        let clean_days: Vec<NaiveDate> = (0..31)
            .map(|offset| d(2026, 1, 1) + Duration::days(offset))
            .collect();
        let without_returns = build_shop_day_groups_sql(
            "'Company'",
            &clean_days,
            SummaryGroupBy::Warehouse,
            None,
            false,
        );
        assert!(without_returns.contains("COUNT(*) AS `normal_has_rows`"));
        assert!(without_returns.contains("SUM(`normal_qty`)"));
        assert!(!without_returns.contains("SUM(CASE WHEN `normal_has_rows`"));
        assert!(!without_returns.contains("unlinked_return"));
        assert!(without_returns.contains("CHAR_LENGTH(`warehouse`) > 0"));
        assert!(without_returns.contains("GROUP BY CAST(`warehouse` AS BINARY)"));

        let with_returns = build_shop_day_groups_sql(
            "'Company'",
            &clean_days,
            SummaryGroupBy::Monthly,
            None,
            true,
        );
        assert!(with_returns.contains(
            "COUNT(CASE WHEN `unlinked_return_has_rows` <> 0 THEN 1 END) AS `unlinked_return_has_rows`"
        ));
        assert!(with_returns.contains(
            "CAST(COALESCE(SUM(CASE WHEN `unlinked_return_has_rows` <> 0 THEN `unlinked_return_qty` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `unlinked_return_qty`"
        ));
        assert!(
            with_returns.contains("(`normal_has_rows` <> 0 OR `unlinked_return_has_rows` <> 0)")
        );
        assert!(with_returns.contains("GROUP BY EXTRACT(YEAR_MONTH FROM `posting_date`)"));
        assert!(!with_returns.contains("CHAR_LENGTH(`warehouse`) > 0"));
        assert!(without_returns.len() < with_returns.len());
    }

    fn clean_day_state(posting_date: NaiveDate, flags: &SiteProfitFlags) -> DayStateRecord {
        DayStateRecord {
            posting_date,
            status: "clean".to_string(),
            dirty_generation: 7,
            built_generation: 7,
            calc_version: flags.calc_version,
            currency_precision: flags.currency_precision,
            float_precision: flags.float_precision,
            rounding_method: flags.rounding_method.as_erpnext_str().to_string(),
            is_additive_safe: true,
            repost_completed_count: 0,
            repost_watermark: None,
            repost_set_digest: 0,
        }
    }

    #[test]
    fn partition_summary_days_splits_clean_dirty_missing_and_today() {
        let flags = SiteProfitFlags::default();
        let mut states = HashMap::new();
        states.insert(d(2026, 1, 1), clean_day_state(d(2026, 1, 1), &flags));
        let mut dirty = clean_day_state(d(2026, 1, 2), &flags);
        dirty.built_generation = 6;
        states.insert(d(2026, 1, 2), dirty);

        let partition = partition_summary_days(
            d(2026, 1, 1),
            d(2026, 1, 4),
            d(2026, 1, 4),
            &flags,
            &states,
            &HashMap::new(),
            None,
        );

        assert_eq!(partition.clean_past_days, vec![d(2026, 1, 1)]);
        assert_eq!(partition.dirty_past_days, vec![d(2026, 1, 2)]);
        assert_eq!(partition.missing_days, vec![d(2026, 1, 3)]);
        assert_eq!(
            partition.live_days,
            vec![d(2026, 1, 2), d(2026, 1, 3), d(2026, 1, 4)]
        );
    }

    #[test]
    fn partition_summary_days_treats_dirty_range_coverage_as_live() {
        let flags = SiteProfitFlags::default();
        let mut states = HashMap::new();
        for day in [d(2026, 1, 1), d(2026, 1, 2), d(2026, 1, 3)] {
            states.insert(day, clean_day_state(day, &flags));
        }

        let partition = partition_summary_days(
            d(2026, 1, 1),
            d(2026, 1, 3),
            d(2026, 1, 4),
            &flags,
            &states,
            &HashMap::new(),
            Some(d(2026, 1, 2)),
        );

        assert_eq!(partition.clean_past_days, vec![d(2026, 1, 1)]);
        assert_eq!(partition.live_days, vec![d(2026, 1, 2), d(2026, 1, 3)]);
    }

    #[test]
    fn partition_summary_days_treats_repost_signature_mismatch_as_live() {
        let flags = SiteProfitFlags::default();
        let day = d(2026, 1, 1);
        let mut states = HashMap::new();
        states.insert(day, clean_day_state(day, &flags));
        let mut signatures = HashMap::new();
        signatures.insert(
            day,
            RepostSignature {
                completed_count: 1,
                watermark: None,
                set_digest: 9,
            },
        );

        let partition =
            partition_summary_days(day, day, d(2026, 1, 2), &flags, &states, &signatures, None);

        assert!(partition.clean_past_days.is_empty());
        assert_eq!(partition.live_days, vec![day]);
    }

    #[test]
    fn rendered_float_decimal_conversion_accepts_python_scientific_shape() {
        assert_eq!(decimal_from_rendered_float(1e-7), Some(Decimal::new(1, 7)));
        assert_eq!(decimal_from_rendered_float(f64::NAN), None);
    }

    #[test]
    fn standalone_linked_return_on_live_day_is_detected() {
        let live_day = d(2026, 1, 3);
        let original_before_range = "ACC-SINV-2025-00001";
        let standalone_return = UnabsorbedPhase0LinkedReturnKey {
            name: "ACC-SINV-RET-2026-00001".to_string(),
            return_against: original_before_range.to_string(),
            posting_date: live_day,
        };

        assert!(standalone_linked_return_touches_live_day(
            &[standalone_return.clone()],
            &[live_day]
        ));
        assert!(!standalone_linked_return_touches_live_day(
            &[standalone_return],
            &[d(2026, 1, 4)]
        ));
    }

    #[test]
    fn fifo_lifo_stock_queue_rate_matches_bin_consumption_order() {
        let queue = "[[2.0, 10.0], [2.0, 20.0]]";
        let fifo = fifo_lifo_stock_queue_rate(queue, -3.0, "FIFO").unwrap();
        let lifo = fifo_lifo_stock_queue_rate(queue, -3.0, "LIFO").unwrap();
        let positive = fifo_lifo_stock_queue_rate(queue, 1.0, "FIFO").unwrap();
        assert!((fifo - (40.0 / 3.0)).abs() < 1e-9);
        assert!((lifo - (50.0 / 3.0)).abs() < 1e-9);
        assert!((positive - 15.0).abs() < 1e-9);
    }

    #[test]
    fn fifo_stock_queue_rate_dilutes_unsatisfied_qty_like_erpnext() {
        let rate = fifo_lifo_stock_queue_rate("[[2.0, 10.0], [2.0, 20.0]]", -5.0, "FIFO").unwrap();
        assert!((rate - 12.0).abs() < 1e-9);
        assert_eq!(
            fifo_lifo_stock_queue_rate("[[-2.0, 10.0]]", -1.0, "FIFO"),
            None
        );
        assert_eq!(fifo_lifo_stock_queue_rate("not-json", -1.0, "FIFO"), None);
    }

    #[test]
    fn fifo_stock_queue_rate_rounds_near_zero_totals_like_erpnext() {
        assert_eq!(
            fifo_lifo_stock_queue_rate("[[0.00000009, 10.0]]", 1.0, "FIFO"),
            Some(0.0)
        );
        assert_eq!(
            fifo_lifo_stock_queue_rate("[[1.0, 10.0]]", -1.00000009, "FIFO"),
            Some(10.0)
        );
    }

    #[test]
    fn empty_fifo_boundary_queue_defers_to_last_valuation_fallback_chain() {
        let boundary = ReplayAverageSle {
            valuation_rate: 12.5,
            stock_queue: "[]".to_string(),
            voucher_type: "Stock Entry".to_string(),
            voucher_no: "STE-0001".to_string(),
        };
        assert_eq!(average_rate_from_boundary(&boundary, 1.0, "FIFO"), None);
        assert_eq!(
            average_rate_from_boundary(&boundary, 1.0, "Moving Average"),
            Some(12.5)
        );
    }

    #[test]
    fn zero_boundary_rates_defer_to_the_last_valuation() {
        let boundary = ReplayAverageSle {
            valuation_rate: 0.0,
            stock_queue: "[[2, 0]]".to_string(),
            voucher_type: "Sales Invoice".to_string(),
            voucher_no: "HARBOR-01".to_string(),
        };
        for method in ["FIFO", "LIFO", "Moving Average"] {
            assert_eq!(
                average_rate_from_boundary(&boundary, 2.0, method),
                None,
                "{method}"
            );
        }
    }

    #[test]
    fn zero_last_valuation_uses_item_rate_in_replayed_profit() {
        let key: ReplaySleKey = ("Pen".into(), "Harbor".into(), "H-1".into(), "Line".into());
        let posting = d(2026, 1, 1).and_hms_opt(10, 0, 0).unwrap();
        let entry = ReplaySle {
            name: "SLE-1".into(),
            stock_value: 0.0,
            stock_value_difference: 0.0,
            actual_qty: -2.0,
            posting_datetime: posting,
            creation: posting,
        };
        let latest = HashMap::from([(key.clone(), entry)]);
        let context = ZeroPredecessorContext {
            predecessor_stock_value: Some(0.0),
            boundary_sle: Some(ReplayAverageSle {
                valuation_rate: 0.0,
                stock_queue: "[[2, 0]]".into(),
                voucher_type: "Sales Invoice".into(),
                voucher_no: "H-1".into(),
            }),
            last_valuation_rate: Some(0.0),
        };
        let contexts = HashMap::from([(key, context)]);
        let cost = resolve_replay_sle_buying_raw(
            "Pen",
            "Harbor",
            "H-1",
            "Line",
            2.0,
            &latest,
            &HashSet::new(),
            &contexts,
            2,
            Some(7.50),
            Some("FIFO"),
        )
        .unwrap();
        assert_eq!(cost, Some(15.0));
    }

    #[test]
    fn grouped_report_wire_shape_matches_erpnext_key_order() {
        let column = serde_json::to_string(&summary_columns(SummaryGroupBy::Monthly)[0]).unwrap();
        assert_eq!(
            column,
            r#"{"label":"Monthly","fieldname":"monthly","fieldtype":"Data","width":100}"#
        );
        let response = QueryReportResponse {
            result: Vec::new(),
            columns: Vec::new(),
            message: None,
            chart: None,
            report_summary: None,
            skip_total_row: Value::from(0),
            status: None,
            execution_time: 0.0,
            add_total_row: 0,
        };
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"result":[],"columns":[],"message":null,"chart":null,"report_summary":null,"skip_total_row":0,"status":null,"execution_time":0.0,"add_total_row":0}"#
        );
    }
}
