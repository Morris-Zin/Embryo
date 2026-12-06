//! Clean-day `Fast Gross Profit` summary reader (`Warehouse` & `Monthly`).
//!
//! Strictly enforces ADR-0001 and every guard in `query.py` / `store.py` / `eligibility.py` / `budget.py`:
//! - `ALLOWED_SUMMARY_FILTER_KEYS` only (any extra non-empty filter -> fail-closed Fallback).
//! - Uncached live `information_schema.TRIGGERS` verification of all 3 `Repost Item Valuation` triggers.
//! - Exact `REPEATABLE READ` snapshot checking `tabRepost Item Valuation` blocking reposts,
//!   cumulative completed-repost `(count, max_modified, BIT_XOR(CRC32))` signatures,
//!   `tabKhitmee Profit Dirty Range`, every day in `tabKhitmee Profit Day State`,
//!   and zero `tabKhitmee Profit Replay Candidate` rows in `[from_date..=to_date]`.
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
use sqlx::{MySql, MySqlConnection, Pool, Row};

use crate::authz::{ProfitAuthOutcome, authorize_profit_request, collect_link_filters};
use crate::invoice_detail::{detect_cross_voucher_sle_ties, fetch_exact_predecessor_stock_value};
use crate::rounding::{
    SUMMARY_STORAGE_SCALE, SiteProfitFlags, flt, flt_decimal, is_rounding_ambiguous,
    load_site_profit_flags, max_safe_abs_sum, site_now,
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
        Some(Value::String(s)) => {
            !matches!(s.trim().to_ascii_lowercase().as_str(), "" | "0" | "false" | "no" | "off")
        }
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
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
/// - not covered by any blocking repost or active dirty range
/// - AND zero Set B replay candidates exist in `[from_date..=to_date]`.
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
    has_replay_candidates: bool,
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
    if has_replay_candidates {
        return Err(FallbackReason::SetBReplayRequired);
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
            merge_first_seen_key(&mut group.first_seen_key, row.normal_first_seen_key.as_deref());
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
        merge_first_seen_key(&mut group.first_seen_key, Some(contrib.first_seen_key.as_str()));
    }

    let qty_cap = max_safe_abs_sum(float_precision);
    let money_cap = max_safe_abs_sum(currency_precision);
    let cap_exceeded = groups.values().any(|g| {
        g.abs_qty_sum > qty_cap || g.abs_base_sum.max(g.abs_buying_sum) > money_cap
    });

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

/// Exact port of `query.py::format_summary_groups` matching ERPNext Oracle JSON byte-for-byte.
pub fn format_summary_groups(
    groups: &BTreeMap<String, SummaryGroup>,
    group_by: SummaryGroupBy,
    currency: Option<&str>,
    currency_precision: i32,
    float_precision: i32,
    rounding_method: RoundingMethod,
) -> Vec<Value> {
    let group_field = group_by.fieldname();
    let mut ordered: Vec<&SummaryGroup> = groups.values().collect();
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
            flt(selling_val / qty_val, Some(float_precision), rounding_method)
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
        row.insert(group_field.to_string(), Value::String(group.group_id.clone()));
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
            "fieldname": "warehouse",
            "label": "Warehouse",
            "fieldtype": "Link",
            "options": "Warehouse",
            "width": 100
        }),
        SummaryGroupBy::Monthly => json!({
            "fieldname": "monthly",
            "label": "Monthly",
            "fieldtype": "Data",
            "width": 100
        }),
    };

    vec![
        group_col,
        json!({
            "fieldname": "qty",
            "label": "Qty",
            "fieldtype": "Float",
            "width": 80
        }),
        json!({
            "fieldname": "avg._selling_rate",
            "label": "Avg. Selling Rate",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "fieldname": "valuation_rate",
            "label": "Valuation Rate",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "fieldname": "selling_amount",
            "label": "Selling Amount",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "fieldname": "buying_amount",
            "label": "Buying Amount",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "fieldname": "gross_profit",
            "label": "Gross Profit",
            "fieldtype": "Currency",
            "options": "currency",
            "width": 100
        }),
        json!({
            "fieldname": "gross_profit_%",
            "label": "Gross Profit Percent",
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
pub async fn verify_repost_triggers_installed(pool: &Pool<MySql>) -> Result<bool, EngineError> {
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
    .fetch_all(pool)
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

/// Expand a warehouse filter to all nested-set descendants (`lft >= lft AND rgt <= rgt`).
pub async fn expand_warehouse_scope(
    conn: &mut MySqlConnection,
    warehouse: &str,
) -> Result<Vec<String>, EngineError> {
    let bounds = sqlx::query(&format!(
        "SELECT `lft`, `rgt` FROM `{}` WHERE `name` = ? LIMIT 1",
        schema_catalog::TAB_WAREHOUSE
    ))
    .bind(warehouse)
    .fetch_optional(&mut *conn)
    .await?;

    let Some(bounds_row) = bounds else {
        return Ok(vec![warehouse.to_string()]);
    };
    let lft: i32 = bounds_row.try_get("lft").unwrap_or(0);
    let rgt: i32 = bounds_row.try_get("rgt").unwrap_or(0);

    let rows = sqlx::query(&format!(
        "SELECT `name` FROM `{}` WHERE `lft` >= ? AND `rgt` <= ? ORDER BY `name` ASC",
        schema_catalog::TAB_WAREHOUSE
    ))
    .bind(lft)
    .bind(rgt)
    .fetch_all(&mut *conn)
    .await?;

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

    // 1. Authorization & fail-closed permission check (including Report + link-filter read perms).
    let from_str = filters.from_date.format("%Y-%m-%d").to_string();
    let to_str = filters.to_date.format("%Y-%m-%d").to_string();
    let link_filters = collect_link_filters(filter_map);
    match authorize_profit_request(
        pool,
        auth,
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

    // 2. Uncached active-database repost trigger check.
    if !verify_repost_triggers_installed(pool).await? {
        return Ok(EngineOutcome::fallback(FallbackReason::BlockingRepostActive));
    }

    // 3. Load precision & rounding defaults (`tabDefaultValue`).
    let flags = load_site_profit_flags(pool).await?;
    if max_precision_exceeds_storage(&flags) {
        return Ok(EngineOutcome::fallback(
            FallbackReason::PrecisionEnvelopeExceeded,
        ));
    }

    // 4. Resolve currency (default to Company.default_currency).
    let currency = match &filters.currency {
        Some(c) => Some(c.clone()),
        None => {
            sqlx::query_scalar::<_, Option<String>>(&format!(
                "SELECT `default_currency` FROM `{}` WHERE `name` = ? LIMIT 1",
                schema_catalog::TAB_COMPANY
            ))
            .bind(&filters.company)
            .fetch_optional(pool)
            .await?
            .flatten()
            .filter(|s| !s.is_empty())
        }
    };

    // 5. Site timezone today check before opening snapshot.
    let (_site_dt, site_today) = site_now(pool).await?;
    if filters.to_date >= site_today {
        return Ok(EngineOutcome::fallback(
            FallbackReason::MissingOrDirtyProfitDays,
        ));
    }

    // 6. Open a single REPEATABLE READ read-only snapshot on one dedicated connection.
    let mut conn = pool.acquire().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *conn)
        .await?;
    sqlx::query("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
        .execute(&mut *conn)
        .await?;

    let outcome = execute_summary_in_snapshot(
        &mut conn,
        &filters,
        site_today,
        &flags,
        currency.as_deref(),
        started,
    )
    .await;

    // Always close the read-only snapshot cleanly.
    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
    outcome
}

async fn execute_summary_in_snapshot(
    conn: &mut MySqlConnection,
    filters: &SummaryFilters,
    site_today: NaiveDate,
    flags: &SiteProfitFlags,
    currency: Option<&str>,
    started: Instant,
) -> EngineResult<QueryReportResponse> {
    // A. Check blocking Repost Item Valuation.
    let min_blocking: Option<NaiveDate> = sqlx::query_scalar(&format!(
        "SELECT MIN(`posting_date`) \
         FROM `{}` \
         WHERE `company` = ? \
           AND `docstatus` = 1 \
           AND `status` IN ('Queued', 'In Progress', 'Failed') \
           AND `posting_date` <= ?",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .bind(&filters.company)
    .bind(filters.to_date)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();

    if min_blocking.is_some() {
        return Ok(EngineOutcome::fallback(FallbackReason::BlockingRepostActive));
    }

    // B. Check active Dirty Ranges covering any day up to `to_date`.
    let min_dirty_eff: Option<NaiveDate> = sqlx::query_scalar(&format!(
        "SELECT MIN(COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`)) \
         FROM `{}` \
         WHERE `company` = ? \
           AND `processed` = 0 \
           AND COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`) <= ?",
        schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
    ))
    .bind(&filters.company)
    .bind(filters.to_date)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();

    // C. Load day states in `[from_date..=to_date]`.
    let state_rows = sqlx::query(&format!(
        "SELECT `posting_date`, `status`, `dirty_generation`, `built_generation`, \
                `calc_version`, `currency_precision`, `float_precision`, `rounding_method`, \
                `is_additive_safe`, `repost_completed_count`, `repost_watermark`, `repost_set_digest` \
         FROM `{}` \
         WHERE `company` = ? AND `posting_date` BETWEEN ? AND ? \
         ORDER BY `posting_date` ASC",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(&filters.company)
    .bind(filters.from_date)
    .bind(filters.to_date)
    .fetch_all(&mut *conn)
    .await?;

    let mut day_states = HashMap::with_capacity(state_rows.len());
    for row in state_rows {
        let posting_date: NaiveDate = row.try_get("posting_date")?;
        let record = DayStateRecord {
            posting_date,
            status: row.try_get::<String, _>("status").unwrap_or_default(),
            dirty_generation: row.try_get::<Option<i64>, _>("dirty_generation")?.unwrap_or(0),
            built_generation: row.try_get::<Option<i64>, _>("built_generation")?.unwrap_or(0),
            calc_version: row.try_get::<i32, _>("calc_version").unwrap_or(0),
            currency_precision: row.try_get::<i32, _>("currency_precision").unwrap_or(0),
            float_precision: row.try_get::<i32, _>("float_precision").unwrap_or(0),
            rounding_method: row
                .try_get::<Option<String>, _>("rounding_method")
                .ok()
                .flatten()
                .unwrap_or_default(),
            is_additive_safe: row.try_get::<i8, _>("is_additive_safe").unwrap_or(0) != 0,
            repost_completed_count: row.try_get::<i32, _>("repost_completed_count").unwrap_or(0),
            repost_watermark: row
                .try_get::<Option<NaiveDateTime>, _>("repost_watermark")
                .ok()
                .flatten(),
            repost_set_digest: row.try_get::<u64, _>("repost_set_digest").unwrap_or(0),
        };
        day_states.insert(posting_date, record);
    }

    let expected_days = (filters.to_date - filters.from_date).num_days() as usize + 1;
    if day_states.len() != expected_days {
        return Ok(EngineOutcome::fallback(
            FallbackReason::MissingOrDirtyProfitDays,
        ));
    }

    // D. Compute cumulative completed repost signatures in 1 query (exact match to `store.py`).
    let repost_sigs =
        load_completed_repost_signatures(conn, &filters.company, filters.from_date, filters.to_date)
            .await?;

    // E. Evaluate strict ADR-0001 clean-day gate (all days in range must be clean past days).
    if let Err(reason) = verify_all_days_clean(
        filters.from_date,
        filters.to_date,
        site_today,
        flags,
        &day_states,
        &repost_sigs,
        min_blocking,
        min_dirty_eff,
        false,
    ) {
        return Ok(EngineOutcome::fallback(reason));
    }

    // F. Load Set B Replay Candidate IDs in `[from_date..=to_date]` (bounded by `DEFAULT_MAX_REPLAY_INVOICES`).
    let replay_ids: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT DISTINCT `sales_invoice` \
         FROM `{}` \
         WHERE `company` = ? AND `posting_date` BETWEEN ? AND ? \
           AND `sales_invoice` IS NOT NULL AND `sales_invoice` != '' \
         ORDER BY `sales_invoice` ASC \
         LIMIT ?",
        schema_catalog::TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE
    ))
    .bind(&filters.company)
    .bind(filters.from_date)
    .bind(filters.to_date)
    .bind((DEFAULT_MAX_REPLAY_INVOICES + 1) as i64)
    .fetch_all(&mut *conn)
    .await?;

    if replay_ids.len() > DEFAULT_MAX_REPLAY_INVOICES {
        return Ok(EngineOutcome::fallback(FallbackReason::SetBReplayRequired));
    }

    // G. Expand warehouse filter (nested set `lft..rgt`) if specified.
    let warehouse_scope = match &filters.warehouse {
        Some(wh) => Some(expand_warehouse_scope(conn, wh).await?),
        None => None,
    };

    // H. Replay Set B candidates natively when all visible replay rows use positive SLE / bundle SLE
    //    and non-legacy linked returns; fail closed to ERPNext Oracle on any other Set B case!
    let replay_contributions = if replay_ids.is_empty() {
        Vec::new()
    } else {
        match replay_set_b_contributions_in_snapshot(
            conn,
            filters,
            warehouse_scope.as_deref(),
            &replay_ids,
            flags,
        )
        .await?
        {
            Ok(contribs) => contribs,
            Err(reason) => return Ok(EngineOutcome::fallback(reason)),
        }
    };

    // Check largest replay family row budget (`budget.py::DEFAULT_MAX_REPLAY_FAMILY_ROWS`).
    let mut family_counts: HashMap<&str, usize> = HashMap::new();
    for c in &replay_contributions {
        let count = family_counts.entry(c.sales_invoice.as_str()).or_insert(0);
        *count += 1;
        if *count > DEFAULT_MAX_REPLAY_FAMILY_ROWS {
            return Ok(EngineOutcome::fallback(FallbackReason::SetBReplayRequired));
        }
    }

    // I. Aggregate directly from `tabDaily Profit by Shop` + replayed Set B contributions!
    let stored_rows = load_shop_day_groups(
        conn,
        &filters.company,
        filters.from_date,
        filters.to_date,
        filters.group_by,
        warehouse_scope.as_deref(),
        filters.include_returned_invoices,
    )
    .await?;

    let aggregation = aggregate_stored_and_replay_rows(
        &stored_rows,
        &replay_contributions,
        filters.group_by,
        filters.include_returned_invoices,
        warehouse_scope.as_deref(),
        flags.currency_precision,
        flags.float_precision,
        true,
    );

    if aggregation.cap_exceeded || aggregation.estimated_output_rows > filters.max_output_rows {
        return Ok(EngineOutcome::fallback(
            FallbackReason::PrecisionEnvelopeExceeded,
        ));
    }

    let columns = summary_columns(filters.group_by);
    let result = format_summary_groups(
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
        skip_total_row: 0,
        prepared_report: false,
        execution_time: started.elapsed().as_secs_f64(),
    }))
}

async fn load_completed_repost_signatures(
    conn: &mut MySqlConnection,
    company: &str,
    from_date: NaiveDate,
    to_date: NaiveDate,
) -> Result<HashMap<NaiveDate, RepostSignature>, EngineError> {
    let rows = sqlx::query(&format!(
        "SELECT `posting_date`, `modified`, \
                CRC32(CONCAT(`name`, '|', UNIX_TIMESTAMP(`modified`))) AS `entry_crc` \
         FROM `{}` \
         WHERE `company` = ? \
           AND `docstatus` = 1 \
           AND `status` = 'Completed' \
           AND `posting_date` <= ? \
         ORDER BY `posting_date` ASC",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .bind(company)
    .bind(to_date)
    .fetch_all(&mut *conn)
    .await?;

    let mut sigs = HashMap::new();
    let mut count: i32 = 0;
    let mut max_modified: Option<NaiveDateTime> = None;
    let mut xor_digest: u64 = 0;
    let mut idx = 0usize;
    let total = rows.len();

    let mut current = from_date;
    while current <= to_date {
        while idx < total {
            let row = &rows[idx];
            let row_date: NaiveDate = row.try_get("posting_date")?;
            if row_date > current {
                break;
            }
            let modified: Option<NaiveDateTime> =
                row.try_get::<Option<NaiveDateTime>, _>("modified").ok().flatten();
            let entry_crc: u64 = row
                .try_get::<Option<u64>, _>("entry_crc")
                .ok()
                .flatten()
                .unwrap_or(0);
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

    Ok(sigs)
}

async fn load_shop_day_groups(
    conn: &mut MySqlConnection,
    company: &str,
    from_date: NaiveDate,
    to_date: NaiveDate,
    group_by: SummaryGroupBy,
    warehouse_scope: Option<&[String]>,
    include_returns: bool,
) -> Result<Vec<StoredShopGroupRow>, EngineError> {
    if let Some(scope) = warehouse_scope
        && scope.is_empty()
    {
        return Ok(Vec::new());
    }

    let (group_key, warehouse_col) = match group_by {
        SummaryGroupBy::Warehouse => ("CAST(`warehouse` AS BINARY)", "MIN(`warehouse`)"),
        SummaryGroupBy::Monthly => ("EXTRACT(YEAR_MONTH FROM `posting_date`)", "''"),
    };

    let mut conditions = vec![
        "`company` = ?".to_string(),
        "`posting_date` BETWEEN ? AND ?".to_string(),
    ];

    if include_returns {
        conditions.push("(`normal_has_rows` <> 0 OR `unlinked_return_has_rows` <> 0)".to_string());
    } else {
        conditions.push("`normal_has_rows` <> 0".to_string());
    }

    if group_by == SummaryGroupBy::Warehouse {
        conditions.push("CHAR_LENGTH(`warehouse`) > 0".to_string());
    }

    if let Some(scope) = warehouse_scope {
        let placeholders = vec!["?"; scope.len()].join(", ");
        conditions.push(format!("CAST(`warehouse` AS BINARY) IN ({placeholders})"));
    }

    let sql = format!(
        "SELECT \
            MIN(`posting_date`) AS `posting_date`, \
            {warehouse_col} AS `warehouse`, \
            COUNT(CASE WHEN `normal_has_rows` <> 0 THEN 1 END) AS `normal_has_rows`, \
            CAST(COALESCE(SUM(CASE WHEN `normal_has_rows` <> 0 THEN `normal_qty` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `normal_qty`, \
            CAST(COALESCE(SUM(CASE WHEN `normal_has_rows` <> 0 THEN `normal_base_amount` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `normal_base_amount`, \
            CAST(COALESCE(SUM(CASE WHEN `normal_has_rows` <> 0 THEN `normal_buying_amount` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `normal_buying_amount`, \
            CAST(COALESCE(SUM(CASE WHEN `normal_has_rows` <> 0 THEN `normal_abs_qty_sum` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `normal_abs_qty_sum`, \
            CAST(COALESCE(SUM(CASE WHEN `normal_has_rows` <> 0 THEN `normal_abs_base_sum` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `normal_abs_base_sum`, \
            CAST(COALESCE(SUM(CASE WHEN `normal_has_rows` <> 0 THEN `normal_abs_buying_sum` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `normal_abs_buying_sum`, \
            MIN(CASE WHEN `normal_has_rows` <> 0 THEN NULLIF(`normal_first_seen_key`, '') END) AS `normal_first_seen_key`, \
            COUNT(CASE WHEN `unlinked_return_has_rows` <> 0 THEN 1 END) AS `unlinked_return_has_rows`, \
            CAST(COALESCE(SUM(CASE WHEN `unlinked_return_has_rows` <> 0 THEN `unlinked_return_qty` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `unlinked_return_qty`, \
            CAST(COALESCE(SUM(CASE WHEN `unlinked_return_has_rows` <> 0 THEN `unlinked_return_base_amount` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `unlinked_return_base_amount`, \
            CAST(COALESCE(SUM(CASE WHEN `unlinked_return_has_rows` <> 0 THEN `unlinked_return_buying_amount` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `unlinked_return_buying_amount`, \
            CAST(COALESCE(SUM(CASE WHEN `unlinked_return_has_rows` <> 0 THEN `unlinked_return_abs_qty_sum` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `unlinked_return_abs_qty_sum`, \
            CAST(COALESCE(SUM(CASE WHEN `unlinked_return_has_rows` <> 0 THEN `unlinked_return_abs_base_sum` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `unlinked_return_abs_base_sum`, \
            CAST(COALESCE(SUM(CASE WHEN `unlinked_return_has_rows` <> 0 THEN `unlinked_return_abs_buying_sum` ELSE 0 END), 0) AS DECIMAL(24, 6)) AS `unlinked_return_abs_buying_sum`, \
            MIN(CASE WHEN `unlinked_return_has_rows` <> 0 THEN NULLIF(`unlinked_return_first_seen_key`, '') END) AS `unlinked_return_first_seen_key` \
         FROM `{}` \
         WHERE {} \
         GROUP BY {group_key}",
        schema_catalog::TAB_DAILY_PROFIT_BY_SHOP,
        conditions.join(" AND ")
    );

    let mut q = sqlx::query(&sql)
        .bind(company)
        .bind(from_date)
        .bind(to_date);
    if let Some(scope) = warehouse_scope {
        for wh in scope {
            q = q.bind(wh);
        }
    }

    let rows = q.fetch_all(&mut *conn).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(StoredShopGroupRow {
            posting_date: row.try_get("posting_date")?,
            warehouse: row
                .try_get::<Option<String>, _>("warehouse")
                .ok()
                .flatten()
                .unwrap_or_default(),
            normal_has_rows: row.try_get::<i64, _>("normal_has_rows").unwrap_or(0),
            normal_qty: row.try_get("normal_qty").unwrap_or(Decimal::ZERO),
            normal_base_amount: row.try_get("normal_base_amount").unwrap_or(Decimal::ZERO),
            normal_buying_amount: row.try_get("normal_buying_amount").unwrap_or(Decimal::ZERO),
            normal_abs_qty_sum: row.try_get("normal_abs_qty_sum").unwrap_or(Decimal::ZERO),
            normal_abs_base_sum: row.try_get("normal_abs_base_sum").unwrap_or(Decimal::ZERO),
            normal_abs_buying_sum: row.try_get("normal_abs_buying_sum").unwrap_or(Decimal::ZERO),
            normal_first_seen_key: row
                .try_get::<Option<String>, _>("normal_first_seen_key")
                .ok()
                .flatten(),
            unlinked_return_has_rows: row
                .try_get::<i64, _>("unlinked_return_has_rows")
                .unwrap_or(0),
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
        });
    }
    Ok(out)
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
    query_phase: u8,
}

#[derive(Debug, Clone)]
struct ReplayPackedComp {
    parent_detail_docname: String,
    item_code: String,
    warehouse: Option<String>,
    qty: f64,
}

#[derive(Debug, Clone)]
struct ReplaySle {
    stock_value: f64,
    stock_value_difference: f64,
    actual_qty: f64,
    posting_datetime: NaiveDateTime,
    creation: NaiveDateTime,
}

/// Exact port of `replay.collect_replay_contributions` + `fast_gross_profit.py::collect_profit_contributions`
/// for Set B candidates whose visible rows are positive-SLE (plain or Product Bundle) and
/// non-legacy linked returns. Any non-SLE / legacy-return / zero-predecessor / tie / dropship /
/// non-update-stock row fails closed (`Ok(Err(FallbackReason::SetBReplayRequired))`) to ERPNext Oracle!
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

    let id_ph = vec!["?"; replay_ids.len()].join(", ");

    // 1. Load all candidate invoice lines (Phase 1: normal + optional unlinked returns;
    //    Phase 0: linked returns) in ONE bounded query, then split into Phase 1 / Phase 0
    //    matching `fast_gross_profit.py:1960-1994`.
    let mut where_parts = vec![
        "`si`.`company` = ?".to_string(),
        "`si`.`docstatus` = 1".to_string(),
        "`si`.`is_opening` != 'Yes'".to_string(),
        "`si`.`posting_date` BETWEEN ? AND ?".to_string(),
        format!("`si`.`name` IN ({id_ph})"),
    ];
    if filters.include_returned_invoices {
        where_parts.push("`si`.`is_return` IN (0, 1)".to_string());
    } else {
        // When `include_returned_invoices == false`, unlinked returns (`is_return=1 AND return_against IS NULL`)
        // are NEVER included in ERPNext Gross Profit (`fast_gross_profit.py:1960-1994`).
        where_parts.push(
            "(`si`.`is_return` = 0 OR (`si`.`is_return` = 1 AND `si`.`return_against` IS NOT NULL))"
                .to_string(),
        );
    }
    if let Some(scope) = warehouse_scope {
        let wp = vec!["?"; scope.len()].join(", ");
        where_parts.push(format!("`sii`.`warehouse` IN ({wp})"));
    }

    let line_sql = format!(
        "SELECT \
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
            COALESCE(`item`.`is_stock_item`, 1) AS `is_stock_item` \
         FROM `{}` AS `si` \
         INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name` \
         LEFT JOIN `{}` AS `item` ON `item`.`name` = `sii`.`item_code` \
         WHERE {} \
         ORDER BY `si`.`posting_date` DESC, COALESCE(`si`.`posting_time`, '00:00:00') DESC, \
                  `si`.`name` ASC, `sii`.`idx` ASC",
        schema_catalog::TAB_SALES_INVOICE,
        schema_catalog::TAB_SALES_INVOICE_ITEM,
        schema_catalog::TAB_ITEM,
        where_parts.join(" AND ")
    );

    let mut q = sqlx::query(&line_sql)
        .bind(&filters.company)
        .bind(filters.from_date)
        .bind(filters.to_date);
    for id in replay_ids {
        q = q.bind(id);
    }
    if let Some(scope) = warehouse_scope {
        for wh in scope {
            q = q.bind(wh);
        }
    }

    let raw_rows = q.fetch_all(&mut *conn).await?;
    if raw_rows.is_empty() {
        return Ok(Ok(Vec::new()));
    }

    // Load `tabPacked Item` for any visible invoices so bundle parents (`is_stock_item = 0`) are recognized.
    let raw_parents: Vec<String> = {
        let mut set = HashSet::new();
        raw_rows
            .iter()
            .filter_map(|r| r.try_get::<String, _>("parent").ok())
            .filter(|p| set.insert(p.clone()))
            .collect()
    };
    let mut packed_by_parent_item: HashMap<(String, String), Vec<ReplayPackedComp>> =
        HashMap::new();
    if !raw_parents.is_empty() {
        let pph = vec!["?"; raw_parents.len()].join(", ");
        let psql = format!(
            "SELECT `parent`, COALESCE(`parent_item`, '') AS `parent_item`, \
                    COALESCE(`parent_detail_docname`, '') AS `parent_detail_docname`, \
                    COALESCE(`item_code`, '') AS `item_code`, `warehouse`, `qty`, `serial_and_batch_bundle` \
             FROM `tabPacked Item` \
             WHERE `docstatus` = 1 AND `parenttype` = 'Sales Invoice' AND `parent` IN ({pph}) \
             ORDER BY `parent` ASC, `idx` ASC"
        );
        let mut pq = sqlx::query(&psql);
        for p in &raw_parents {
            pq = pq.bind(p);
        }
        for prow in pq.fetch_all(&mut *conn).await? {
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
            packed_by_parent_item
                .entry((parent, parent_item))
                .or_default()
                .push(ReplayPackedComp {
                    parent_detail_docname: prow
                        .try_get("parent_detail_docname")
                        .unwrap_or_default(),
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
                });
        }
    }

    // Split into Phase 1 (normal + optional unlinked return) vs Phase 0 (linked return).
    let mut phase1_lines: Vec<ReplayRawLine> = Vec::new();
    let mut phase0_candidates: Vec<ReplayRawLine> = Vec::new();
    let mut phase1_parents: HashSet<String> = HashSet::new();

    for row in raw_rows {
        let parent: String = row.try_get("parent")?;
        let is_return: i8 = row.try_get("is_return").unwrap_or(0);
        let return_against: Option<String> = row
            .try_get::<Option<String>, _>("return_against")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty());
        let update_stock: i8 = row.try_get("update_stock").unwrap_or(0);
        let is_debit_note: i8 = row.try_get("is_debit_note").unwrap_or(0);
        let delivered_by_supplier: i8 = row.try_get("delivered_by_supplier").unwrap_or(0);
        let dn_detail: String = row.try_get("dn_detail").unwrap_or_default();
        let is_stock_item: i8 = row.try_get("is_stock_item").unwrap_or(1);
        let item_code: String = row.try_get("item_code").unwrap_or_default();
        let warehouse: String = row.try_get("warehouse").unwrap_or_default();
        let is_bundle = packed_by_parent_item.contains_key(&(parent.clone(), item_code.clone()));

        if update_stock != 1
            || is_debit_note != 0
            || delivered_by_supplier != 0
            || !dn_detail.is_empty()
            || (!is_bundle && is_stock_item != 1)
            || item_code.is_empty()
            || warehouse.is_empty()
        {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        }

        let is_phase0 = is_return == 1 && return_against.is_some();
        let line = ReplayRawLine {
            parent: parent.clone(),
            item_row: row.try_get("item_row")?,
            posting_date: row.try_get("posting_date")?,
            posting_time: row
                .try_get::<Option<NaiveTime>, _>("posting_time")
                .ok()
                .flatten()
                .unwrap_or_else(|| NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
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
            query_phase: if is_phase0 { 0 } else { 1 },
        };
        if is_phase0 {
            phase0_candidates.push(line);
        } else {
            phase1_parents.insert(parent);
            phase1_lines.push(line);
        }
    }

    // Suppress Phase 0 linked returns whose original invoice is already in Phase 1 (`vouchers_to_ignore`),
    // matching `fast_gross_profit.py:1978-1993`!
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

    // 2. Load linked returns for all visible `phase1_parents` (`get_returned_invoice_items`).
    let visible_parents: Vec<String> = {
        let mut set = HashSet::new();
        all_lines
            .iter()
            .map(|l| l.parent.clone())
            .filter(|p| set.insert(p.clone()))
            .collect()
    };
    let mut returned_by_parent_item: HashMap<(String, String), Vec<LinkedReturnEntry>> =
        HashMap::new();
    if !visible_parents.is_empty() {
        let vph = vec!["?"; visible_parents.len()].join(", ");
        let ret_sql = format!(
            "SELECT `si`.`return_against`, `sii`.`sales_invoice_item`, \
                    `sii`.`stock_qty` AS `qty`, `sii`.`base_net_amount` AS `base_amount` \
             FROM `{}` AS `si` \
             INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name` \
             WHERE `si`.`company` = ? \
               AND `si`.`docstatus` = 1 \
               AND `si`.`is_return` = 1 \
               AND `si`.`posting_date` BETWEEN ? AND ? \
               AND `si`.`return_against` IN ({vph})",
            schema_catalog::TAB_SALES_INVOICE,
            schema_catalog::TAB_SALES_INVOICE_ITEM
        );
        let mut rq = sqlx::query(&ret_sql)
            .bind(&filters.company)
            .bind(filters.from_date)
            .bind(filters.to_date);
        for p in &visible_parents {
            rq = rq.bind(p);
        }
        for rrow in rq.fetch_all(&mut *conn).await? {
            let return_against: String = rrow
                .try_get::<Option<String>, _>("return_against")
                .ok()
                .flatten()
                .unwrap_or_default();
            let si_item: Option<String> = rrow
                .try_get::<Option<String>, _>("sales_invoice_item")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty());
            // Fail closed on legacy returns lacking `sales_invoice_item` (requires legacy allocation).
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
    }

    // 3. Batch fetch SLEs + full cross-voucher timestamp tie check for `visible_parents`.
    let vph = vec!["?"; visible_parents.len()].join(", ");
    let sle_sql = format!(
        "SELECT `item_code`, `warehouse`, `voucher_no`, `voucher_detail_no`, \
                `stock_value`, `stock_value_difference`, `actual_qty`, \
                `posting_datetime`, `creation` \
         FROM `{}` \
         WHERE `voucher_no` IN ({vph}) \
           AND `voucher_type` = 'Sales Invoice' \
           AND `company` = ? \
           AND `is_cancelled` = 0",
        schema_catalog::TAB_STOCK_LEDGER_ENTRY
    );
    let mut sq = sqlx::query(&sle_sql);
    for p in &visible_parents {
        sq = sq.bind(p);
    }
    sq = sq.bind(&filters.company);
    let sle_rows = sq.fetch_all(&mut *conn).await?;

    type SleKey = (String, String, String, String);
    let mut latest_sle: HashMap<SleKey, ReplaySle> = HashMap::with_capacity(sle_rows.len());
    let mut seen_orderings: HashMap<(String, String), HashSet<(NaiveDateTime, NaiveDateTime)>> =
        HashMap::new();
    let mut tie_pairs: HashSet<(String, String)> = HashSet::new();

    for row in sle_rows {
        let ic: String = row.try_get::<Option<String>, _>("item_code").ok().flatten().unwrap_or_default();
        let wh: String = row.try_get::<Option<String>, _>("warehouse").ok().flatten().unwrap_or_default();
        let vno: String = row.try_get::<Option<String>, _>("voucher_no").ok().flatten().unwrap_or_default();
        let vdet: String = row.try_get::<Option<String>, _>("voucher_detail_no").ok().flatten().unwrap_or_default();
        let Some(pdt) = row.try_get::<Option<NaiveDateTime>, _>("posting_datetime").ok().flatten() else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };
        let Some(cr) = row.try_get::<Option<NaiveDateTime>, _>("creation").ok().flatten() else {
            return Ok(Err(FallbackReason::SetBReplayRequired));
        };
        let pair = (ic.clone(), wh.clone());
        if !seen_orderings.entry(pair.clone()).or_default().insert((pdt, cr)) {
            tie_pairs.insert(pair);
        }
        let entry = ReplaySle {
            stock_value: row.try_get::<Decimal, _>("stock_value").unwrap_or(Decimal::ZERO).to_f64().unwrap_or(0.0),
            stock_value_difference: row.try_get::<Decimal, _>("stock_value_difference").unwrap_or(Decimal::ZERO).to_f64().unwrap_or(0.0),
            actual_qty: row.try_get::<Decimal, _>("actual_qty").unwrap_or(Decimal::ZERO).to_f64().unwrap_or(0.0),
            posting_datetime: pdt,
            creation: cr,
        };
        let key = (ic, wh, vno, vdet);
        match latest_sle.get(&key) {
            Some(prev) if (prev.posting_datetime, prev.creation) >= (entry.posting_datetime, entry.creation) => {}
            _ => {
                latest_sle.insert(key, entry);
            }
        }
    }

    let matched_tuples: Vec<(String, String, NaiveDateTime, NaiveDateTime)> = latest_sle
        .iter()
        .map(|((ic, wh, _, _), e)| (ic.clone(), wh.clone(), e.posting_datetime, e.creation))
        .collect();
    tie_pairs.extend(detect_cross_voucher_sle_ties(conn, &filters.company, &matched_tuples).await?);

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
                    conn,
                    &filters.company,
                    &comp.item_code,
                    comp_wh,
                    &line.parent,
                    &line.item_row,
                    comp.qty,
                    &latest_sle,
                    &tie_pairs,
                    flags.currency_precision,
                )
                .await?
                else {
                    return Ok(Err(FallbackReason::SetBReplayRequired));
                };
                sum += v;
            }
            flt(sum, Some(flags.currency_precision), flags.rounding_method)
        } else {
            let Some(v) = resolve_replay_sle_buying_raw(
                conn,
                &filters.company,
                &line.item_code,
                &line.warehouse,
                &line.parent,
                &line.item_row,
                qty,
                &latest_sle,
                &tie_pairs,
                flags.currency_precision,
            )
            .await?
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
            || flt(base_amount, Some(flags.currency_precision), flags.rounding_method) != base_amount
            || flt(buying_amount, Some(flags.currency_precision), flags.rounding_method)
                != buying_amount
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

#[allow(clippy::too_many_arguments)]
async fn resolve_replay_sle_buying_raw(
    conn: &mut MySqlConnection,
    company: &str,
    item_code: &str,
    warehouse: &str,
    voucher_no: &str,
    voucher_detail_no: &str,
    qty: f64,
    latest_sle: &HashMap<(String, String, String, String), ReplaySle>,
    tie_pairs: &HashSet<(String, String)>,
    currency_precision: i32,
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
    if sle.actual_qty == 0.0 {
        return Ok(None);
    }
    let derived_prev = sle.stock_value - sle.stock_value_difference;
    let prev_sv = if derived_prev.abs() < 1e-4
        || is_rounding_ambiguous(sle.stock_value_difference, Some(currency_precision))
    {
        match fetch_exact_predecessor_stock_value(
            conn,
            company,
            item_code,
            warehouse,
            sle.posting_datetime,
            sle.creation,
        )
        .await?
        {
            Some(v) if v != 0.0 => v,
            _ => return Ok(None),
        }
    } else {
        (derived_prev * 1e9).round_ties_even() / 1e9
    };

    Ok(Some(
        (prev_sv - sle.stock_value).abs() * qty / sle.actual_qty.abs(),
    ))
}
