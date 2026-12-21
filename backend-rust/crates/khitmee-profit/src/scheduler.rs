//! Tokio Background Scheduler replacing the 96 MiB Python `scheduler` container.
//!
//! Drives all 5 `hooks.py` periodic tasks + `#22` §6 `Repost Item Valuation` queued monitor:
//! 1. `dispatch_pending_sales` (`* * * * *`)
//! 2. `repost_item_valuation` queued check (`#22` §6, every 60s)
//! 3. `process_dirty_slices_scheduled`: expands dirty ranges AND natively rebuilds dirty past
//!    days via the exact ADR-0001 3-transaction CAS protocol (Clean Set A -> `tabDaily Profit by Shop`,
//!    Set B -> `tabKhitmee Profit Replay Candidate`) (`*/10 * * * *`)
//! 4. `cleanup_expired_exports` (hourly)
//! 5. `enqueue_yesterday_rollover` + `register_missing_history` (`00:05` site time)
//! 6. `nightly_reconcile` (`02:40` site time)

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use khitmee_proto::{EngineError, schema_catalog};
use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use sqlx::{MySql, MySqlConnection, Pool, Row};
use tokio::sync::Mutex;

use crate::ProfitConfig;
use crate::export::{
    EXPORT_TIMEOUT_SECONDS, generate_uuid_v4, remove_file_quietly, resolve_export_paths,
};
use crate::invoice_detail::{detect_cross_voucher_sle_ties, fetch_exact_predecessor_stock_value};
use crate::rounding::{
    SUMMARY_STORAGE_SCALE, SiteProfitFlags, flt, is_rounding_ambiguous, load_site_profit_flags,
    max_safe_abs_sum, site_now,
};
use crate::sql_batch::row_u64;
use crate::summary::{RepostSignature, verify_repost_triggers_installed};

pub const SINGLE_FLIGHT_LOCK_NAME: &str = "khitmee_profit_summary_rebuilder";
pub const EXPANSION_RANGE_LIMIT: i64 = 200;
pub const EXPANSION_BATCH_DAYS: i64 = 30;
pub const SCHEDULED_MAX_SLICES: usize = 50;
pub const SCHEDULED_TIME_BUDGET_SECONDS: u64 = 120;
pub const STOCK_SNAPSHOT_TIME_BUDGET_SECONDS: u64 = 30;
pub const RECONCILE_LOOKBACK_DAYS: i64 = 35;

/// Tracks last execution timestamps so `tick_dirty_rebuilder` cleanly schedules
/// minute / 10-minute / hourly / daily cron duties without duplicate runs.
#[derive(Debug, Default)]
pub struct SchedulerState {
    pub last_minute_check: Option<Instant>,
    pub last_dirty_expand: Option<Instant>,
    pub last_export_cleanup: Option<Instant>,
    pub last_rollover_date: Option<NaiveDate>,
    pub last_reconcile_date: Option<NaiveDate>,
}

/// Summary of work performed during one scheduler tick.
#[derive(Debug, Default, Clone)]
pub struct SchedulerTickReport {
    pub expanded_days: u64,
    pub expired_claims_reset: u64,
    pub rebuilt_days: u64,
    pub expired_exports_cleaned: u64,
    pub rollover_companies: u64,
    pub missing_history_days_registered: u64,
    pub reconciled_drifts: u64,
    pub queued_reposts_seen: u64,
    pub pending_sales_seen: u64,
    pub stock_snapshots_built: u64,
}

impl SchedulerTickReport {
    pub fn total_work_units(&self) -> u64 {
        self.expanded_days
            + self.expired_claims_reset
            + self.rebuilt_days
            + self.expired_exports_cleaned
            + self.rollover_companies
            + self.missing_history_days_registered
            + self.reconciled_drifts
            + self.queued_reposts_seen
            + self.pending_sales_seen
            + self.stock_snapshots_built
    }
}

/// Execute one unified scheduler tick (invoked by `ProfitEngine::tick_dirty_rebuilder`
/// or by `spawn_scheduler`).
pub async fn run_scheduler_tick(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    http_client: &reqwest::Client,
    state: &Arc<Mutex<SchedulerState>>,
) -> Result<SchedulerTickReport, EngineError> {
    let mut report = SchedulerTickReport::default();
    let now_mono = Instant::now();
    let (site_dt, site_today) = site_now(pool).await?;

    let (run_minute, run_dirty_slices, run_cleanup, run_rollover, run_reconcile) = {
        let guard = state.lock().await;
        let run_minute = guard
            .last_minute_check
            .is_none_or(|t| now_mono.duration_since(t) >= StdDuration::from_secs(60));
        let run_dirty_slices = guard
            .last_dirty_expand
            .is_none_or(|t| now_mono.duration_since(t) >= StdDuration::from_secs(600));
        let run_cleanup = guard
            .last_export_cleanup
            .is_none_or(|t| now_mono.duration_since(t) >= StdDuration::from_secs(3600));
        let run_rollover = guard.last_rollover_date != Some(site_today)
            && (site_dt.hour() > 0 || site_dt.minute() >= 5);
        let run_reconcile = guard.last_reconcile_date != Some(site_today)
            && (site_dt.hour() > 2 || (site_dt.hour() == 2 && site_dt.minute() >= 40));

        (
            run_minute,
            run_dirty_slices,
            run_cleanup,
            run_rollover,
            run_reconcile,
        )
    };

    // Independent lanes: a failure in one lane neither blocks nor consumes the watermark of
    // any other lane; the first error is reported after all due lanes have run.
    let mut first_error: Option<EngineError> = None;

    if run_dirty_slices {
        if let Some((expanded, reset, rebuilt)) = run_due_lane(
            "dirty_slices",
            &mut first_error,
            process_dirty_slices_scheduled_with_config(
                pool,
                Some(config),
                site_today,
                SCHEDULED_MAX_SLICES,
                StdDuration::from_secs(SCHEDULED_TIME_BUDGET_SECONDS),
            ),
        )
        .await
        {
            report.expanded_days = expanded;
            report.expired_claims_reset = reset;
            report.rebuilt_days = rebuilt;
            state.lock().await.last_dirty_expand = Some(now_mono);
        }
        if let Some(built) = run_due_lane(
            "stock_snapshots",
            &mut first_error,
            crate::stock_balance::maintain_stock_balance_snapshots(
                pool,
                config,
                site_today,
                StdDuration::from_secs(STOCK_SNAPSHOT_TIME_BUDGET_SECONDS),
            ),
        )
        .await
        {
            report.stock_snapshots_built = built;
        }
    }

    if run_cleanup {
        if let Some(cleaned) =
            run_due_lane("export_cleanup", &mut first_error, cleanup_expired_exports(pool, config, site_dt))
                .await
        {
            report.expired_exports_cleaned = cleaned;
            state.lock().await.last_export_cleanup = Some(now_mono);
        }
    }

    if run_rollover {
        if let Some((companies, registered)) =
            run_due_lane("rollover", &mut first_error, enqueue_yesterday_rollover(pool, site_today)).await
        {
            report.rollover_companies = companies;
            report.missing_history_days_registered = registered;
            state.lock().await.last_rollover_date = Some(site_today);
        }
    }

    if run_reconcile {
        if let Some(drifts) =
            run_due_lane("reconcile", &mut first_error, nightly_reconcile(pool, site_today)).await
        {
            report.reconciled_drifts = drifts;
            state.lock().await.last_reconcile_date = Some(site_today);
        }
    }

    if run_minute {
        // Both minute jobs are attempted regardless of individual failures; the minute
        // watermark is only consumed when BOTH succeed.
        let reposts = run_due_lane(
            "queued_reposts",
            &mut first_error,
            check_queued_reposts(pool, config, http_client),
        )
        .await;
        let pending = run_due_lane(
            "pending_sales",
            &mut first_error,
            check_pending_sales(pool, config, http_client),
        )
        .await;
        if let Some(n) = reposts {
            report.queued_reposts_seen = n;
        }
        if let Some(n) = pending {
            report.pending_sales_seen = n;
        }
        if reposts.is_some() && pending.is_some() {
            state.lock().await.last_minute_check = Some(now_mono);
        }
    }

    first_error.map_or(Ok(report), Err)
}

/// Execute one independent scheduler lane: on success yield the result, on failure log the
/// lane + error (never secrets or response bodies) and record the first error for the caller.
async fn run_due_lane<T, Fut>(
    lane: &'static str,
    first_error: &mut Option<EngineError>,
    work: Fut,
) -> Option<T>
where
    Fut: std::future::Future<Output = Result<T, EngineError>>,
{
    match work.await {
        Ok(result) => Some(result),
        Err(e) => {
            tracing::warn!(lane, error = %e, "scheduled work failed");
            first_error.get_or_insert(e);
            None
        }
    }
}

/// Spawn a standalone Tokio background loop driving `run_scheduler_tick` every 60s.
pub fn spawn_scheduler_loop(
    pool: Pool<MySql>,
    config: ProfitConfig,
    http_client: reqwest::Client,
    state: Arc<Mutex<SchedulerState>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(StdDuration::from_secs(60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            match run_scheduler_tick(&pool, &config, &http_client, &state).await {
                Ok(report) if report.total_work_units() > 0 => {
                    tracing::info!(
                        expanded_days = report.expanded_days,
                        expired_claims_reset = report.expired_claims_reset,
                        rebuilt_days = report.rebuilt_days,
                        expired_exports_cleaned = report.expired_exports_cleaned,
                        rollover_companies = report.rollover_companies,
                        missing_history_days_registered = report.missing_history_days_registered,
                        reconciled_drifts = report.reconciled_drifts,
                        queued_reposts_seen = report.queued_reposts_seen,
                        pending_sales_seen = report.pending_sales_seen,
                        "khitmee-profit scheduler tick completed"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "khitmee-profit scheduler tick error");
                }
            }
        }
    })
}

/// Single-flight dirty range expansion + native ADR-0001 3-transaction dirty-day rebuild loop,
/// matching `rebuilder.py::process_dirty_slices_scheduled`.
pub async fn process_dirty_slices_scheduled(
    pool: &Pool<MySql>,
    site_today: NaiveDate,
    max_slices: usize,
    time_budget: StdDuration,
) -> Result<(u64, u64, u64), EngineError> {
    process_dirty_slices_scheduled_with_config(pool, None, site_today, max_slices, time_budget)
        .await
}

pub async fn process_dirty_slices_scheduled_with_config(
    pool: &Pool<MySql>,
    config: Option<&ProfitConfig>,
    site_today: NaiveDate,
    max_slices: usize,
    time_budget: StdDuration,
) -> Result<(u64, u64, u64), EngineError> {
    let mut lock_conn = pool.acquire().await?;
    let locked: Option<i64> = sqlx::query_scalar("SELECT GET_LOCK(?, 0)")
        .bind(SINGLE_FLIGHT_LOCK_NAME)
        .fetch_one(&mut *lock_conn)
        .await?;
    if locked != Some(1) {
        return Ok((0, 0, 0));
    }

    let deadline = Instant::now() + time_budget;
    let work_res = async {
        // 1. Expire stale rebuilding claims + expand unprocessed dirty ranges.
        let (expanded, reset) =
            expand_dirty_ranges_and_reset_claims_inner(pool, config, site_today, deadline).await?;

        // 2. Claim & rebuild up to `max_slices` dirty past days within `time_budget`.
        let mut rebuilt: u64 = 0;
        let triggers_ok = verify_repost_triggers_installed(pool).await?;
        if triggers_ok {
            while (rebuilt as usize) < max_slices && Instant::now() < deadline {
                let Some(claim) = claim_next_dirty_day(pool, site_today).await? else {
                    break;
                };
                match rebuild_claimed_day(pool, &claim).await {
                    Ok(published) => {
                        if published {
                            rebuilt += 1;
                            if let Some(cfg) = config {
                                crate::segment_store::invalidate_day_segments(
                                    cfg,
                                    &cfg.site_name,
                                    &claim.company,
                                    claim.posting_date,
                                );
                                crate::stock_snapshot::invalidate_company_snapshots_from(
                                    cfg,
                                    &cfg.site_name,
                                    &claim.company,
                                    claim.posting_date,
                                );
                            }
                        } else {
                            let _ = release_uncompleted_claim(pool, &claim).await;
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            company = %claim.company,
                            posting_date = %claim.posting_date,
                            error = %err,
                            "dirty day rebuild failed; marking claim failed"
                        );
                        let _ = mark_claim_failed(pool, &claim, &err.to_string()).await;
                    }
                }
            }
        }

        Ok::<(u64, u64, u64), EngineError>((expanded, reset, rebuilt))
    }
    .await;

    let _ = sqlx::query("SELECT RELEASE_LOCK(?)")
        .bind(SINGLE_FLIGHT_LOCK_NAME)
        .execute(&mut *lock_conn)
        .await;

    work_res
}

async fn expand_dirty_ranges_and_reset_claims_inner(
    pool: &Pool<MySql>,
    config: Option<&ProfitConfig>,
    site_today: NaiveDate,
    deadline: Instant,
) -> Result<(u64, u64), EngineError> {
    let mut conn = pool.acquire().await?;

    // 1. Expire stale rebuilding claims (`claim_expires_at < NOW(6)`).
    let reset = sqlx::query(&format!(
        "UPDATE `{}` \
         SET `status` = 'dirty', `claim_token` = NULL, `claim_expires_at` = NULL, `modified` = NOW(6) \
         WHERE (`status` = 'rebuilding' AND `claim_expires_at` < NOW(6)) \
            OR (`status` = 'failed' AND `modified` < DATE_SUB(NOW(6), INTERVAL 300 SECOND))",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .execute(&mut *conn)
    .await?
    .rows_affected();

    // 2. Expand unprocessed dirty ranges in ascending cursor batches of 30 days.
    let flags = load_site_profit_flags(pool).await?;
    let yesterday = site_today - Duration::days(1);
    let ranges = sqlx::query(&format!(
        "SELECT `name`, `company`, `from_date`, `cursor_date` \
         FROM `{}` \
         WHERE `processed` = 0 \
         ORDER BY `company` ASC, `from_date` ASC, `name` ASC \
         LIMIT ?",
        schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
    ))
    .bind(EXPANSION_RANGE_LIMIT)
    .fetch_all(&mut *conn)
    .await?;

    let mut expanded: u64 = 0;
    for row in ranges {
        if Instant::now() >= deadline {
            break;
        }
        let range_name: String = row.try_get("name")?;
        let company: String = row
            .try_get::<Option<String>, _>("company")
            .ok()
            .flatten()
            .unwrap_or_default();
        let Some(from_date) = row
            .try_get::<Option<NaiveDate>, _>("from_date")
            .ok()
            .flatten()
        else {
            continue;
        };
        let cursor_date: Option<NaiveDate> = row
            .try_get::<Option<NaiveDate>, _>("cursor_date")
            .ok()
            .flatten();

        let start = match cursor_date {
            Some(c) => c + Duration::days(1),
            None => from_date,
        };
        if start > yesterday {
            if cursor_date.is_none() && from_date == site_today {
                sqlx::query("START TRANSACTION").execute(&mut *conn).await?;
                let tx_res = async {
                    bump_dirty_days_ordered_on_conn(
                        &mut conn,
                        &[(company.clone(), site_today)],
                        &flags,
                    )
                    .await?;
                    sqlx::query(&format!(
                        "UPDATE `{}` \
                         SET `cursor_date` = ?, `processed` = 1, `modified` = NOW(6) \
                         WHERE `name` = ? AND `processed` = 0 AND `cursor_date` IS NULL",
                        schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
                    ))
                    .bind(site_today)
                    .bind(&range_name)
                    .execute(&mut *conn)
                    .await?;
                    Ok::<(), EngineError>(())
                }
                .await;
                match tx_res {
                    Ok(()) => {
                        sqlx::query("COMMIT").execute(&mut *conn).await?;
                        if let Some(cfg) = config {
                            crate::stock_snapshot::invalidate_company_snapshots_from(
                                cfg,
                                &cfg.site_name,
                                &company,
                                site_today,
                            );
                        }
                        expanded += 1;
                    }
                    Err(err) => {
                        let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                        return Err(err);
                    }
                }
            } else if let Some(c) = cursor_date
                && c >= yesterday
            {
                sqlx::query(&format!(
                    "UPDATE `{}` \
                     SET `cursor_date` = ?, `processed` = 1, `modified` = NOW(6) \
                     WHERE `name` = ? AND `processed` = 0",
                    schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
                ))
                .bind(c)
                .bind(&range_name)
                .execute(&mut *conn)
                .await?;
            }
            continue;
        }

        let end = (start + Duration::days(EXPANSION_BATCH_DAYS - 1)).min(yesterday);
        let mut keys: Vec<(String, NaiveDate)> = Vec::new();
        let mut cur = start;
        while cur <= end {
            keys.push((company.clone(), cur));
            cur += Duration::days(1);
        }

        sqlx::query("START TRANSACTION").execute(&mut *conn).await?;
        let tx_res = async {
            bump_dirty_days_ordered_on_conn(&mut conn, &keys, &flags).await?;
            let processed_flag: i8 = if end >= yesterday { 1 } else { 0 };
            sqlx::query(&format!(
                "UPDATE `{}` \
                 SET `cursor_date` = ?, `processed` = ?, `modified` = NOW(6) \
                 WHERE `name` = ? AND `processed` = 0 \
                   AND (`cursor_date` IS NULL OR `cursor_date` < ? OR (`cursor_date` = ? AND ? = 1))",
                schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
            ))
            .bind(end)
            .bind(processed_flag)
            .bind(&range_name)
            .bind(end)
            .bind(end)
            .bind(processed_flag)
            .execute(&mut *conn)
            .await?;
            Ok::<(), EngineError>(())
        }
        .await;

        match tx_res {
            Ok(()) => {
                sqlx::query("COMMIT").execute(&mut *conn).await?;
                if let Some(cfg) = config {
                    crate::stock_snapshot::invalidate_company_snapshots_from(
                        cfg,
                        &cfg.site_name,
                        &company,
                        start,
                    );
                }
                expanded += keys.len() as u64;
            }
            Err(err) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                return Err(err);
            }
        }
    }

    Ok((expanded, reset))
}

#[derive(Debug, Clone)]
struct DayClaim {
    company: String,
    posting_date: NaiveDate,
    claim_token: String,
}

async fn release_uncompleted_claim(pool: &Pool<MySql>, claim: &DayClaim) -> Result<(), EngineError> {
    sqlx::query(&format!(
        "UPDATE `{}` \
         SET `status` = 'dirty', `claim_token` = NULL, `claim_expires_at` = NULL, `modified` = NOW(6) \
         WHERE `company` = ? AND `posting_date` = ? AND `status` = 'rebuilding' AND `claim_token` = ?",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .bind(&claim.claim_token)
    .execute(pool)
    .await?;
    Ok(())
}

/// Tx 1 of ADR-0001 rebuilder: lock and claim one unblocked dirty past day (`store.py::claim_next_dirty_day`).
async fn claim_next_dirty_day(
    pool: &Pool<MySql>,
    site_today: NaiveDate,
) -> Result<Option<DayClaim>, EngineError> {
    let mut tx = pool.begin().await?;
    let candidate = sqlx::query(&format!(
        "SELECT `pd`.`company`, `pd`.`posting_date` \
         FROM `{}` AS `pd` \
         WHERE `pd`.`posting_date` < ? \
           AND `pd`.`status` = 'dirty' \
           AND NOT EXISTS ( \
               SELECT 1 FROM `{}` AS `riv` \
               WHERE `riv`.`company` = `pd`.`company` \
                 AND `riv`.`docstatus` = 1 \
                 AND `riv`.`status` IN ('Queued', 'In Progress', 'Failed') \
                 AND `riv`.`posting_date` <= `pd`.`posting_date` \
           ) \
         ORDER BY `pd`.`company` ASC, `pd`.`posting_date` ASC \
         LIMIT 1 FOR UPDATE",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE,
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .bind(site_today)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(row) = candidate else {
        tx.commit().await?;
        return Ok(None);
    };
    let company: String = row.try_get("company")?;
    let posting_date: NaiveDate = row.try_get("posting_date")?;
    let claim_token = generate_uuid_v4();

    let updated = sqlx::query(&format!(
        "UPDATE `{}` \
         SET `status` = 'rebuilding', \
             `claim_token` = ?, \
             `claim_expires_at` = DATE_ADD(NOW(6), INTERVAL 5 MINUTE), \
             `modified` = NOW(6) \
         WHERE `company` = ? AND `posting_date` = ? AND `status` = 'dirty'",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(&claim_token)
    .bind(&company)
    .bind(posting_date)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    if updated.rows_affected() != 1 {
        return Ok(None);
    }

    Ok(Some(DayClaim {
        company,
        posting_date,
        claim_token,
    }))
}

#[derive(Debug, Clone, Default)]
struct BucketAccumulator {
    has_rows: i8,
    qty: Decimal,
    base_amount: Decimal,
    buying_amount: Decimal,
    abs_qty_sum: Decimal,
    abs_base_sum: Decimal,
    abs_buying_sum: Decimal,
    first_seen_key: Option<String>,
}

impl BucketAccumulator {
    fn add(
        &mut self,
        qty: Decimal,
        base_amount: Decimal,
        buying_amount: Decimal,
        first_seen_key: &str,
    ) {
        self.has_rows = 1;
        self.qty += qty;
        self.base_amount += base_amount;
        self.buying_amount += buying_amount;
        self.abs_qty_sum += qty.abs();
        self.abs_base_sum += base_amount.abs();
        self.abs_buying_sum += buying_amount.abs();
        match &mut self.first_seen_key {
            None => self.first_seen_key = Some(first_seen_key.to_string()),
            Some(cur) if first_seen_key < cur.as_str() => *cur = first_seen_key.to_string(),
            _ => {}
        }
    }
}

/// Format `1|YYYY-MM-DD|HHMMSSffffff` canonical stored first-seen key (`rebuilder.py:64-81`).
pub fn canonical_stored_first_seen_key(posting_date: NaiveDate, posting_time: NaiveTime) -> String {
    let micros = posting_time.nanosecond() / 1_000;
    format!(
        "1|{}|{:02}{:02}{:02}{:06}",
        posting_date.format("%Y-%m-%d"),
        posting_time.hour(),
        posting_time.minute(),
        posting_time.second(),
        micros
    )
}

/// Tx 2 (`REPEATABLE READ` snapshot) + Tx 3 (conditional CAS publish) of ADR-0001 rebuilder.
///
/// Certifies EVERY invoice on `(company, posting_date)` strictly per `rebuilder.py`:
/// - Clean Set A positive-SLE invoices accumulate into `tabDaily Profit by Shop`.
/// - Any invoice with linked returns (global or same-day), `update_stock != 1`, `delivered_by_supplier != 0`,
///   `is_debit_note != 0`, non-stock item, packed bundle, missing SLE, cross-voucher SLE tie,
///   zero-predecessor SLE, or precision mismatch is recorded in `tabKhitmee Profit Replay Candidate`
///   with its exact Set B reason so queries replay it whole through the ERPNext Oracle!
async fn rebuild_claimed_day(pool: &Pool<MySql>, claim: &DayClaim) -> Result<bool, EngineError> {
    if !verify_repost_triggers_installed(pool).await? {
        return Ok(false);
    }

    let flags = load_site_profit_flags(pool).await?;

    // --- Tx 2: REPEATABLE READ read-only snapshot ---
    let mut snap = pool.acquire().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *snap)
        .await?;
    sqlx::query("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
        .execute(&mut *snap)
        .await?;

    let snapshot_result = compute_day_snapshot_in_tx(&mut snap, claim, &flags).await;
    let _ = sqlx::query("ROLLBACK").execute(&mut *snap).await;
    drop(snap);

    let Some((target_gen, repost_sig, shop_rows, replay_rows, is_additive_safe)) = snapshot_result?
    else {
        return Ok(false);
    };

    // --- Tx 3: Conditional CAS publish (`store.py::_publish_day_snapshot_once`) ---
    let mut tx = pool.begin().await?;
    let state_row = sqlx::query(&format!(
        "SELECT `dirty_generation`, `claim_token` \
         FROM `{}` WHERE `company` = ? AND `posting_date` = ? FOR UPDATE",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(row) = state_row else {
        tx.rollback().await?;
        return Ok(false);
    };
    let stored_token: Option<String> = row.try_get("claim_token").ok().flatten();
    if stored_token.as_deref() != Some(claim.claim_token.as_str()) {
        tx.rollback().await?;
        return Ok(false);
    }
    let current_dirty_gen: i64 = row.try_get::<Option<i64>, _>("dirty_generation")?.unwrap_or(0);

    let blocked: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` \
         WHERE `company` = ? AND `docstatus` = 1 \
           AND `status` IN ('Queued', 'In Progress', 'Failed') \
           AND `posting_date` <= ? \
         LIMIT 1",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .fetch_optional(&mut *tx)
    .await?;
    if blocked.is_some() || !crate::summary::verify_repost_triggers_installed_on_conn(&mut tx).await? {
        tx.rollback().await?;
        return Ok(false);
    }

    sqlx::query(&format!(
        "DELETE FROM `{}` WHERE `company` = ? AND `posting_date` = ?",
        schema_catalog::TAB_DAILY_PROFIT_BY_SHOP
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .execute(&mut *tx)
    .await?;

    sqlx::query(&format!(
        "DELETE FROM `{}` WHERE `company` = ? AND `posting_date` = ?",
        schema_catalog::TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .execute(&mut *tx)
    .await?;

    for (warehouse, (normal, unlinked)) in &shop_rows {
        sqlx::query(&format!(
            "INSERT INTO `{}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `company`, `posting_date`, `warehouse`, \
                `normal_has_rows`, `normal_qty`, `normal_base_amount`, `normal_buying_amount`, \
                `normal_abs_qty_sum`, `normal_abs_base_sum`, `normal_abs_buying_sum`, `normal_first_seen_key`, \
                `unlinked_return_has_rows`, `unlinked_return_qty`, `unlinked_return_base_amount`, `unlinked_return_buying_amount`, \
                `unlinked_return_abs_qty_sum`, `unlinked_return_abs_base_sum`, `unlinked_return_abs_buying_sum`, `unlinked_return_first_seen_key` \
             ) VALUES ( \
                ?, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, \
                ?, ?, ?, \
                ?, ?, ?, ?, ?, ?, ?, ?, \
                ?, ?, ?, ?, ?, ?, ?, ? \
             )",
            schema_catalog::TAB_DAILY_PROFIT_BY_SHOP
        ))
        .bind(generate_uuid_v4())
        .bind(&claim.company)
        .bind(claim.posting_date)
        .bind(warehouse)
        .bind(normal.has_rows)
        .bind(normal.qty)
        .bind(normal.base_amount)
        .bind(normal.buying_amount)
        .bind(normal.abs_qty_sum)
        .bind(normal.abs_base_sum)
        .bind(normal.abs_buying_sum)
        .bind(&normal.first_seen_key)
        .bind(unlinked.has_rows)
        .bind(unlinked.qty)
        .bind(unlinked.base_amount)
        .bind(unlinked.buying_amount)
        .bind(unlinked.abs_qty_sum)
        .bind(unlinked.abs_base_sum)
        .bind(unlinked.abs_buying_sum)
        .bind(&unlinked.first_seen_key)
        .execute(&mut *tx)
        .await?;
    }

    for (invoice, reason) in &replay_rows {
        sqlx::query(&format!(
            "INSERT INTO `{}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `company`, `posting_date`, `sales_invoice`, `reason` \
             ) VALUES (?, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, ?, ?, ?, ?)",
            schema_catalog::TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE
        ))
        .bind(generate_uuid_v4())
        .bind(&claim.company)
        .bind(claim.posting_date)
        .bind(invoice)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
    }

    let covered: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` \
         WHERE `company` = ? AND `processed` = 0 \
           AND ? >= COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`) \
         LIMIT 1",
        schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .fetch_optional(&mut *tx)
    .await?;

    let final_status = if current_dirty_gen == target_gen && covered.is_none() {
        "clean"
    } else {
        "dirty"
    };

    sqlx::query(&format!(
        "UPDATE `{}` \
         SET `built_generation` = ?, \
             `repost_completed_count` = ?, \
             `repost_watermark` = ?, \
             `repost_set_digest` = ?, \
             `calc_version` = ?, \
             `currency_precision` = ?, \
             `float_precision` = ?, \
             `rounding_method` = ?, \
             `is_additive_safe` = ?, \
             `claim_token` = NULL, \
             `claim_expires_at` = NULL, \
             `status` = ?, \
             `last_error` = NULL, \
             `rebuilt_at` = NOW(6), \
             `modified` = NOW(6) \
         WHERE `company` = ? AND `posting_date` = ?",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(target_gen)
    .bind(repost_sig.completed_count)
    .bind(repost_sig.watermark)
    .bind(repost_sig.set_digest)
    .bind(flags.calc_version)
    .bind(flags.currency_precision)
    .bind(flags.float_precision)
    .bind(flags.rounding_method.as_erpnext_str())
    .bind(if is_additive_safe { 1_i8 } else { 0_i8 })
    .bind(final_status)
    .bind(&claim.company)
    .bind(claim.posting_date)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(true)
}

#[allow(clippy::type_complexity)]
async fn compute_day_snapshot_in_tx(
    conn: &mut MySqlConnection,
    claim: &DayClaim,
    flags: &SiteProfitFlags,
) -> Result<
    Option<(
        i64,
        RepostSignature,
        BTreeMap<String, (BucketAccumulator, BucketAccumulator)>,
        BTreeMap<String, String>,
        bool,
    )>,
    EngineError,
> {
    let target_gen: Option<i64> = sqlx::query_scalar(&format!(
        "SELECT `dirty_generation` FROM `{}` WHERE `company` = ? AND `posting_date` = ? LIMIT 1",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    let Some(target_gen) = target_gen else {
        return Ok(None);
    };

    let blocked: Option<i32> = sqlx::query_scalar(&format!(
        "SELECT 1 FROM `{}` \
         WHERE `company` = ? AND `docstatus` = 1 \
           AND `status` IN ('Queued', 'In Progress', 'Failed') \
           AND `posting_date` <= ? \
         LIMIT 1",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .fetch_optional(&mut *conn)
    .await?;
    if blocked.is_some() {
        return Ok(None);
    }

    let sig_row = sqlx::query(&format!(
        "SELECT \
            COUNT(*) AS `completed_count`, \
            MAX(`modified`) AS `watermark`, \
            COALESCE(BIT_XOR(CRC32(CONCAT(`name`, '|', UNIX_TIMESTAMP(`modified`)))), 0) AS `set_digest` \
         FROM `{}` \
         WHERE `company` = ? AND `docstatus` = 1 AND `status` = 'Completed' AND `posting_date` <= ?",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .fetch_one(&mut *conn)
    .await?;
    let repost_sig = RepostSignature {
        completed_count: sig_row.try_get::<i64, _>("completed_count").unwrap_or(0) as i32,
        watermark: sig_row
            .try_get::<Option<NaiveDateTime>, _>("watermark")
            .ok()
            .flatten(),
        set_digest: row_u64(&sig_row, "set_digest"),
    };

    // Load all submitted non-opening invoice lines on `claim.posting_date`.
    let line_rows = sqlx::query(&format!(
        "SELECT \
            `si`.`name` AS `invoice`, \
            `si`.`posting_time`, \
            `si`.`is_return`, \
            `si`.`return_against`, \
            `si`.`update_stock`, \
            COALESCE(`si`.`is_debit_note`, 0) AS `is_debit_note`, \
            `sii`.`name` AS `item_row`, \
            COALESCE(`sii`.`item_code`, '') AS `item_code`, \
            COALESCE(`sii`.`warehouse`, '') AS `warehouse`, \
            COALESCE(`sii`.`delivered_by_supplier`, 0) AS `delivered_by_supplier`, \
            COALESCE(`sii`.`dn_detail`, '') AS `dn_detail`, \
            `sii`.`stock_qty`, \
            `sii`.`base_net_amount`, \
            COALESCE(`item`.`is_stock_item`, 1) AS `is_stock_item` \
         FROM `{}` AS `si` \
         INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name` \
         LEFT JOIN `{}` AS `item` ON `item`.`name` = `sii`.`item_code` \
         WHERE `si`.`company` = ? \
           AND `si`.`docstatus` = 1 \
           AND `si`.`is_opening` != 'Yes' \
           AND `si`.`posting_date` = ? \
         ORDER BY `si`.`name` ASC, `sii`.`idx` ASC",
        schema_catalog::TAB_SALES_INVOICE,
        schema_catalog::TAB_SALES_INVOICE_ITEM,
        schema_catalog::TAB_ITEM
    ))
    .bind(&claim.company)
    .bind(claim.posting_date)
    .fetch_all(&mut *conn)
    .await?;

    if line_rows.is_empty() {
        let safe = flags.currency_precision <= SUMMARY_STORAGE_SCALE
            && flags.float_precision <= SUMMARY_STORAGE_SCALE;
        return Ok(Some((
            target_gen,
            repost_sig,
            BTreeMap::new(),
            BTreeMap::new(),
            safe,
        )));
    }

    #[derive(Debug)]
    struct DayLine {
        invoice: String,
        posting_time: NaiveTime,
        is_return: i8,
        return_against: Option<String>,
        update_stock: i8,
        is_debit_note: i8,
        item_row: String,
        item_code: String,
        warehouse: String,
        delivered_by_supplier: i8,
        dn_detail: String,
        stock_qty: f64,
        base_net_amount: f64,
        is_stock_item: i8,
    }

    let mut lines_by_invoice: BTreeMap<String, Vec<DayLine>> = BTreeMap::new();
    for row in line_rows {
        let inv: String = row.try_get("invoice")?;
        let line = DayLine {
            invoice: inv.clone(),
            posting_time: row
                .try_get::<Option<NaiveTime>, _>("posting_time")
                .ok()
                .flatten()
                .unwrap_or_else(|| NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
            is_return: row.try_get("is_return").unwrap_or(0),
            return_against: row
                .try_get::<Option<String>, _>("return_against")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty()),
            update_stock: row.try_get("update_stock").unwrap_or(0),
            is_debit_note: row.try_get("is_debit_note").unwrap_or(0),
            item_row: row.try_get("item_row")?,
            item_code: row.try_get("item_code").unwrap_or_default(),
            warehouse: row.try_get("warehouse").unwrap_or_default(),
            delivered_by_supplier: row.try_get("delivered_by_supplier").unwrap_or(0),
            dn_detail: row.try_get("dn_detail")?,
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
            is_stock_item: row.try_get("is_stock_item").unwrap_or(1),
        };
        lines_by_invoice.entry(inv).or_default().push(line);
    }

    let all_invoices: Vec<String> = lines_by_invoice.keys().cloned().collect();

    // Global linked-return originals + packed-bundle invoices in chunks of 1000.
    let mut linked_originals: HashSet<String> = HashSet::new();
    let mut packed_invoices: HashSet<String> = HashSet::new();
    for chunk in all_invoices.chunks(1000) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let lo_sql = format!(
            "SELECT DISTINCT `return_against` FROM `{}` \
             WHERE `company` = ? AND `docstatus` = 1 AND `is_return` = 1 \
               AND `return_against` IN ({ph})",
            schema_catalog::TAB_SALES_INVOICE
        );
        let mut lq = sqlx::query_scalar::<_, String>(&lo_sql).bind(&claim.company);
        for inv in chunk {
            lq = lq.bind(inv);
        }
        linked_originals.extend(lq.fetch_all(&mut *conn).await?);

        let pi_sql = format!(
            "SELECT DISTINCT `parent` FROM `tabPacked Item` \
             WHERE `docstatus` = 1 AND `parenttype` = 'Sales Invoice' AND `parent` IN ({ph})"
        );
        let mut pq = sqlx::query_scalar::<_, String>(&pi_sql);
        for inv in chunk {
            pq = pq.bind(inv);
        }
        packed_invoices.extend(pq.fetch_all(&mut *conn).await?);
    }

    // Load SLEs for candidate Set A invoices + cross-voucher timestamp tie detection.
    type SleKey = (String, String, String, String);
    #[derive(Debug, Clone)]
    struct DaySle {
        stock_value: f64,
        stock_value_difference: f64,
        actual_qty: f64,
        posting_datetime: NaiveDateTime,
        creation: NaiveDateTime,
    }
    let mut latest_sle: HashMap<SleKey, DaySle> = HashMap::new();
    let mut tie_pairs: HashSet<(String, String)> = HashSet::new();

    for chunk in all_invoices.chunks(500) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let sle_sql = format!(
            "SELECT `item_code`, `warehouse`, `voucher_no`, `voucher_detail_no`, \
                    `stock_value`, `stock_value_difference`, `actual_qty`, \
                    `posting_datetime`, `creation` \
             FROM `{}` \
             WHERE `voucher_no` IN ({ph}) \
               AND `voucher_type` = 'Sales Invoice' \
               AND `company` = ? \
               AND `is_cancelled` = 0",
            schema_catalog::TAB_STOCK_LEDGER_ENTRY
        );
        let mut sq = sqlx::query(&sle_sql);
        for inv in chunk {
            sq = sq.bind(inv);
        }
        sq = sq.bind(&claim.company);
        let sle_rows = sq.fetch_all(&mut *conn).await?;

        let mut chunk_tuples = Vec::with_capacity(sle_rows.len());
        for row in sle_rows {
            let ic: String = row.try_get::<Option<String>, _>("item_code").ok().flatten().unwrap_or_default();
            let wh: String = row.try_get::<Option<String>, _>("warehouse").ok().flatten().unwrap_or_default();
            let vno: String = row.try_get::<Option<String>, _>("voucher_no").ok().flatten().unwrap_or_default();
            let vdet: String = row.try_get::<Option<String>, _>("voucher_detail_no").ok().flatten().unwrap_or_default();
            let Some(pdt) = row.try_get::<Option<NaiveDateTime>, _>("posting_datetime").ok().flatten() else {
                continue;
            };
            let Some(cr) = row.try_get::<Option<NaiveDateTime>, _>("creation").ok().flatten() else {
                continue;
            };
            chunk_tuples.push((ic.clone(), wh.clone(), pdt, cr));
            let entry = DaySle {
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
        tie_pairs.extend(detect_cross_voucher_sle_ties(conn, &claim.company, &chunk_tuples).await?);
    }

    // Partition every invoice strictly into Clean Set A shop rows vs Set B replay rows.
    let mut shop_rows: BTreeMap<String, (BucketAccumulator, BucketAccumulator)> = BTreeMap::new();
    let mut replay_rows: BTreeMap<String, String> = BTreeMap::new();

    for (invoice, lines) in &lines_by_invoice {
        if linked_originals.contains(invoice) {
            replay_rows.insert(invoice.clone(), "linked_return_original".to_string());
            continue;
        }
        if lines[0].is_return == 1 && lines[0].return_against.is_some() {
            replay_rows.insert(invoice.clone(), "linked_return".to_string());
            continue;
        }
        if lines.iter().any(|l| l.update_stock != 1) {
            replay_rows.insert(invoice.clone(), "non_update_stock".to_string());
            continue;
        }
        if lines.iter().any(|l| l.delivered_by_supplier != 0) {
            replay_rows.insert(invoice.clone(), "dropship".to_string());
            continue;
        }
        if packed_invoices.contains(invoice)
            || lines
                .iter()
                .any(|l| l.is_debit_note != 0 || l.is_stock_item != 1 || l.item_code.is_empty() || l.warehouse.is_empty() || !l.dn_detail.is_empty())
        {
            replay_rows.insert(invoice.clone(), "request_dependent_valuation".to_string());
            continue;
        }

        // Compute exact SLE buying amounts for every line of this invoice; any missing SLE,
        // cross-voucher tie, or zero-predecessor marks the entire invoice Set B!
        let mut computed_lines: Vec<(&DayLine, Decimal, Decimal, Decimal)> =
            Vec::with_capacity(lines.len());
        let mut set_b_reason: Option<&'static str> = None;

        for line in lines {
            if tie_pairs.contains(&(line.item_code.clone(), line.warehouse.clone())) {
                set_b_reason = Some("request_dependent_valuation");
                break;
            }
            let key = (
                line.item_code.clone(),
                line.warehouse.clone(),
                line.invoice.clone(),
                line.item_row.clone(),
            );
            let Some(sle) = latest_sle.get(&key) else {
                set_b_reason = Some("missing_sle_zero");
                break;
            };
            if sle.actual_qty == 0.0 {
                set_b_reason = Some("request_dependent_valuation");
                break;
            }
            let derived_prev = sle.stock_value - sle.stock_value_difference;
            let prev_sv = if derived_prev.abs() < 1e-4
                || is_rounding_ambiguous(sle.stock_value_difference, Some(flags.currency_precision))
            {
                match fetch_exact_predecessor_stock_value(
                    conn,
                    &claim.company,
                    &line.item_code,
                    &line.warehouse,
                    sle.posting_datetime,
                    sle.creation,
                )
                .await?
                {
                    Some(v) if v != 0.0 => v,
                    _ => {
                        set_b_reason = Some("request_dependent_valuation");
                        break;
                    }
                }
            } else {
                (derived_prev * 1e9).round_ties_even() / 1e9
            };

            let buying_raw =
                (prev_sv - sle.stock_value).abs() * line.stock_qty / sle.actual_qty.abs();
            let qty_r = flt(line.stock_qty, Some(flags.float_precision), flags.rounding_method);
            let base_r = flt(
                line.base_net_amount,
                Some(flags.currency_precision),
                flags.rounding_method,
            );
            let buying_r = flt(
                buying_raw,
                Some(flags.currency_precision),
                flags.rounding_method,
            );
            if qty_r != line.stock_qty {
                set_b_reason = Some("request_dependent_valuation");
                break;
            }
            let (Some(qd), Some(bd), Some(cd)) = (
                Decimal::from_f64(qty_r),
                Decimal::from_f64(base_r),
                Decimal::from_f64(buying_r),
            ) else {
                set_b_reason = Some("request_dependent_valuation");
                break;
            };
            computed_lines.push((line, qd, bd, cd));
        }

        if let Some(reason) = set_b_reason {
            replay_rows.insert(invoice.clone(), reason.to_string());
            continue;
        }

        for (line, qd, bd, cd) in computed_lines {
            let entry = shop_rows.entry(line.warehouse.clone()).or_default();
            let key = canonical_stored_first_seen_key(claim.posting_date, line.posting_time);
            if line.is_return == 1 && line.return_against.is_none() {
                entry.1.add(qd, bd, cd, &key);
            } else {
                entry.0.add(qd, bd, cd, &key);
            }
        }
    }

    // Add same-day linked returns of replayed originals (`rebuilder.py::add_same_day_linked_return_candidates`).
    let orig_ids: Vec<String> = replay_rows
        .iter()
        .filter(|(_, reason)| reason.as_str() == "linked_return_original")
        .map(|(inv, _)| inv.clone())
        .collect();
    for chunk in orig_ids.chunks(1000) {
        let ph = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT `name` FROM `{}` \
             WHERE `company` = ? AND `docstatus` = 1 AND `is_return` = 1 \
               AND `posting_date` = ? AND `return_against` IN ({ph})",
            schema_catalog::TAB_SALES_INVOICE
        );
        let mut q = sqlx::query_scalar::<_, String>(&sql)
            .bind(&claim.company)
            .bind(claim.posting_date);
        for id in chunk {
            q = q.bind(id);
        }
        for ret_id in q.fetch_all(&mut *conn).await? {
            replay_rows
                .entry(ret_id)
                .or_insert_with(|| "linked_return".to_string());
        }
    }

    // Check additive magnitude safety & storage precision scale (`rebuilder.py:174-213`).
    let qty_cap = max_safe_abs_sum(flags.float_precision);
    let money_cap = max_safe_abs_sum(flags.currency_precision);
    let mut is_additive_safe = flags.currency_precision <= SUMMARY_STORAGE_SCALE
        && flags.float_precision <= SUMMARY_STORAGE_SCALE;
    for (normal, unlinked) in shop_rows.values() {
        for b in [normal, unlinked] {
            if b.abs_qty_sum > qty_cap || b.abs_base_sum.max(b.abs_buying_sum) > money_cap {
                is_additive_safe = false;
            }
        }
    }

    Ok(Some((
        target_gen,
        repost_sig,
        shop_rows,
        replay_rows,
        is_additive_safe,
    )))
}

async fn mark_claim_failed(
    pool: &Pool<MySql>,
    claim: &DayClaim,
    error_msg: &str,
) -> Result<(), EngineError> {
    let truncated: String = error_msg.chars().take(1000).collect();
    sqlx::query(&format!(
        "UPDATE `{}` \
         SET `status` = 'failed', `claim_token` = NULL, `claim_expires_at` = NULL, \
             `last_error` = ?, `modified` = NOW(6) \
         WHERE `company` = ? AND `posting_date` = ? AND `claim_token` = ?",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(&truncated)
    .bind(&claim.company)
    .bind(claim.posting_date)
    .bind(&claim.claim_token)
    .execute(pool)
    .await?;
    Ok(())
}

/// Lock and bump multiple `(company, posting_date)` day states in strict ascending order
/// matching `store.py::bump_dirty_days_ordered`.
pub async fn bump_dirty_days_ordered_on_conn(
    conn: &mut sqlx::MySqlConnection,
    keys: &[(String, NaiveDate)],
    flags: &SiteProfitFlags,
) -> Result<(), EngineError> {
    let ordered: BTreeSet<(String, NaiveDate)> = keys
        .iter()
        .filter(|(c, _)| !c.is_empty())
        .cloned()
        .collect();

    for (company, day) in &ordered {
        let _ = sqlx::query(&format!(
            "SELECT `name` FROM `{}` WHERE `company` = ? AND `posting_date` = ? FOR UPDATE",
            schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
        ))
        .bind(company)
        .bind(*day)
        .fetch_optional(&mut *conn)
        .await?;
    }

    let rounding_str = flags.rounding_method.as_erpnext_str();
    for (company, day) in &ordered {
        sqlx::query(&format!(
            "INSERT INTO `{}` ( \
                `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
                `company`, `posting_date`, `dirty_generation`, `built_generation`, `status`, \
                `claim_token`, `claim_expires_at`, `repost_watermark`, `repost_completed_count`, \
                `repost_set_digest`, `calc_version`, `currency_precision`, `float_precision`, \
                `rounding_method`, `is_additive_safe`, `last_error`, `rebuilt_at` \
             ) VALUES ( \
                ?, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, \
                ?, ?, 1, 0, 'dirty', NULL, NULL, NULL, 0, 0, ?, ?, ?, ?, 1, NULL, NULL \
             ) ON DUPLICATE KEY UPDATE \
                `dirty_generation` = `dirty_generation` + 1, \
                `status` = 'dirty', \
                `claim_token` = NULL, \
                `claim_expires_at` = NULL, \
                `modified` = NOW(6)",
            schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
        ))
        .bind(generate_uuid_v4())
        .bind(company)
        .bind(*day)
        .bind(flags.calc_version)
        .bind(flags.currency_precision)
        .bind(flags.float_precision)
        .bind(rounding_str)
        .execute(&mut *conn)
        .await?;
    }

    Ok(())
}

/// Exact Rust port of `export_service.py::cleanup_expired_exports`.
pub async fn cleanup_expired_exports(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    now_dt: NaiveDateTime,
) -> Result<u64, EngineError> {
    let rows = sqlx::query(&format!(
        "SELECT `name`, `export_uuid` \
         FROM `{}` \
         WHERE `expires_at` <= ?",
        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
    ))
    .bind(now_dt)
    .fetch_all(pool)
    .await?;

    let mut expired_count: u64 = 0;
    let mut paths_to_delete: Vec<std::path::PathBuf> = Vec::new();
    if !rows.is_empty() {
        let mut tx = pool.begin().await?;

        for row in rows {
            let name: String = row.try_get("name")?;
            let export_uuid: String = row
                .try_get::<Option<String>, _>("export_uuid")
                .ok()
                .flatten()
                .unwrap_or_default();

            let state = sqlx::query(&format!(
                "SELECT `status`, `expires_at`, `modified` \
                 FROM `{}` WHERE `name` = ? FOR UPDATE",
                schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
            ))
            .bind(&name)
            .fetch_optional(&mut *tx)
            .await?;

            let Some(state_row) = state else {
                continue;
            };
            let status: String = state_row
                .try_get::<Option<String>, _>("status")
                .ok()
                .flatten()
                .unwrap_or_default();
            let expires_at: Option<NaiveDateTime> = state_row
                .try_get::<Option<NaiveDateTime>, _>("expires_at")
                .ok()
                .flatten();
            let modified: Option<NaiveDateTime> = state_row
                .try_get::<Option<NaiveDateTime>, _>("modified")
                .ok()
                .flatten();

            if expires_at.is_none_or(|exp| exp > now_dt) {
                continue;
            }
            if status == "Running"
                && let Some(mod_dt) = modified
                && mod_dt + Duration::seconds(EXPORT_TIMEOUT_SECONDS) > now_dt
            {
                continue;
            }

            if !export_uuid.is_empty()
                && let Ok((tmp_path, final_path)) =
                    resolve_export_paths(config, &config.site_name, &export_uuid)
            {
                let sqlite_path =
                    tmp_path.with_file_name(format!("{export_uuid}.csv.tmp.ledger.sqlite"));
                let scope_tmp =
                    final_path.with_file_name(format!("{export_uuid}.csv.scope.json.tmp"));
                let scope_final =
                    final_path.with_file_name(format!("{export_uuid}.csv.scope.json"));
                paths_to_delete.extend([tmp_path, final_path, sqlite_path, scope_tmp, scope_final]);
            }

            if status != "Expired" {
                sqlx::query(&format!(
                    "UPDATE `{}` \
                     SET `status` = 'Expired', `active_dedupe_key` = NULL, `modified` = ? \
                     WHERE `name` = ?",
                    schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
                ))
                .bind(now_dt)
                .bind(&name)
                .execute(&mut *tx)
                .await?;
                expired_count += 1;
            }
        }

        tx.commit().await?;
    }

    for path in &paths_to_delete {
        remove_file_quietly(path);
    }

    match sqlx::query_scalar::<_, String>(&format!(
        "SELECT `export_uuid` FROM `{}` WHERE `status` != 'Expired' AND `export_uuid` IS NOT NULL",
        schema_catalog::TAB_KHITMEE_PROFIT_EXPORT_LOG
    ))
    .fetch_all(pool)
    .await
    {
        Ok(rows) => {
            let active_uuids: std::collections::HashSet<String> = rows.into_iter().collect();
            if let Some(export_dir) = resolve_export_paths(
                config,
                &config.site_name,
                "00000000-0000-0000-0000-000000000000",
            )
            .ok()
            .and_then(|(_, final_path)| final_path.parent().map(std::path::Path::to_path_buf))
            {
                sweep_orphan_export_files(
                    &export_dir,
                    &active_uuids,
                    std::time::Duration::from_secs(6 * 3600),
                );
            }
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "skipping orphan export file sweep because active export query failed"
            );
        }
    }

    let seg_dir = crate::segment_store::resolve_segment_dir(config, &config.site_name);
    let _ = crate::segment_store::sweep_segment_store(
        &seg_dir,
        800,
        std::time::Duration::from_secs(3600),
    );
    let snap_dir = crate::stock_snapshot::resolve_snapshot_dir(config, &config.site_name);
    let _ = crate::stock_snapshot::sweep_stock_snapshots(
        &snap_dir,
        512,
        std::time::Duration::from_secs(3600),
    );

    Ok(expired_count)
}

fn sweep_orphan_export_files(
    dir: &std::path::Path,
    active_uuids: &std::collections::HashSet<String>,
    orphan_age: std::time::Duration,
) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(uuid_prefix) = name.split('.').next() else {
            continue;
        };
        if active_uuids.contains(uuid_prefix) {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if now.duration_since(modified).unwrap_or_default() >= orphan_age
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

async fn ensure_day_state_on_conn(
    conn: &mut MySqlConnection,
    company: &str,
    posting_date: NaiveDate,
    flags: &SiteProfitFlags,
) -> Result<(), EngineError> {
    sqlx::query(&format!(
        "INSERT INTO `{}` ( \
            `name`, `creation`, `modified`, `modified_by`, `owner`, `docstatus`, `idx`, \
            `company`, `posting_date`, `dirty_generation`, `built_generation`, `status`, \
            `claim_token`, `claim_expires_at`, `repost_watermark`, `repost_completed_count`, \
            `repost_set_digest`, `calc_version`, `currency_precision`, `float_precision`, \
            `rounding_method`, `is_additive_safe`, `last_error`, `rebuilt_at` \
         ) VALUES ( \
            ?, NOW(6), NOW(6), 'Administrator', 'Administrator', 0, 0, \
            ?, ?, 1, 0, 'dirty', NULL, NULL, NULL, 0, 0, ?, ?, ?, ?, 1, NULL, NULL \
         ) ON DUPLICATE KEY UPDATE `name` = `name`",
        schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
    ))
    .bind(generate_uuid_v4())
    .bind(company)
    .bind(posting_date)
    .bind(flags.calc_version)
    .bind(flags.currency_precision)
    .bind(flags.float_precision)
    .bind(flags.rounding_method.as_erpnext_str())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Exact Rust port of `rebuilder.py::enqueue_yesterday_rollover` + `register_missing_history`
/// (`00:05` site time): registers yesterday, fills any missing history gaps from
/// `min(first_invoice, fiscal_year_start)` through `yesterday`, and re-dirties stale-flag days.
pub async fn enqueue_yesterday_rollover(
    pool: &Pool<MySql>,
    site_today: NaiveDate,
) -> Result<(u64, u64), EngineError> {
    let yesterday = site_today - Duration::days(1);
    let flags = load_site_profit_flags(pool).await?;
    let rounding_str = flags.rounding_method.as_erpnext_str();

    let companies: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT `name` FROM `{}` ORDER BY `name` ASC",
        schema_catalog::TAB_COMPANY
    ))
    .fetch_all(pool)
    .await?;

    let mut company_count: u64 = 0;
    let mut registered_gap_days: u64 = 0;
    let mut tx = pool.begin().await?;

    for company in &companies {
        // 1. Ensure yesterday's day state exists.
        ensure_day_state_on_conn(&mut tx, company, yesterday, &flags).await?;
        company_count += 1;

        // 2. Register missing history gap days from `min(first_invoice, fy_start)` to `yesterday`.
        let first_sale: Option<NaiveDate> = sqlx::query_scalar(&format!(
            "SELECT MIN(`posting_date`) FROM `{}` \
             WHERE `company` = ? AND `docstatus` = 1 AND `posting_date` <= ?",
            schema_catalog::TAB_SALES_INVOICE
        ))
        .bind(company)
        .bind(yesterday)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();

        if let Some(first_date) = first_sale {
            let fy_start: Option<NaiveDate> = sqlx::query_scalar(&format!(
                "SELECT MIN(`fy`.`year_start_date`) \
                 FROM `{}` AS `fy` \
                 LEFT JOIN `{}` AS `fyc` ON `fyc`.`parent` = `fy`.`name` \
                 WHERE `fy`.`disabled` = 0 \
                   AND `fy`.`year_start_date` <= ? AND `fy`.`year_end_date` >= ? \
                   AND (`fyc`.`company` IS NULL OR `fyc`.`company` = ?)",
                schema_catalog::TAB_FISCAL_YEAR,
                schema_catalog::TAB_FISCAL_YEAR_COMPANY
            ))
            .bind(first_date)
            .bind(first_date)
            .bind(company)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();

            let fallback_jan1 = NaiveDate::from_ymd_opt(first_date.year(), 1, 1).unwrap_or(first_date);
            let start = first_date.min(fy_start.unwrap_or(fallback_jan1));

            let existing: HashSet<NaiveDate> = sqlx::query_scalar(&format!(
                "SELECT `posting_date` FROM `{}` \
                 WHERE `company` = ? AND `posting_date` BETWEEN ? AND ?",
                schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
            ))
            .bind(company)
            .bind(start)
            .bind(yesterday)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();

            let mut cur = start;
            while cur <= yesterday {
                if !existing.contains(&cur) {
                    ensure_day_state_on_conn(&mut tx, company, cur, &flags).await?;
                    registered_gap_days += 1;
                }
                cur += Duration::days(1);
            }
        }

        // 3. Re-dirty any clean days built under stale flags.
        let stale_days: Vec<NaiveDate> = sqlx::query_scalar(&format!(
            "SELECT `posting_date` FROM `{}` \
             WHERE `company` = ? AND `status` = 'clean' \
               AND (`calc_version` <> ? OR `currency_precision` <> ? OR `float_precision` <> ? OR IFNULL(`rounding_method`, '') <> ?) \
             ORDER BY `posting_date` ASC",
            schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
        ))
        .bind(company)
        .bind(flags.calc_version)
        .bind(flags.currency_precision)
        .bind(flags.float_precision)
        .bind(rounding_str)
        .fetch_all(&mut *tx)
        .await?;

        if !stale_days.is_empty() {
            let keys: Vec<(String, NaiveDate)> =
                stale_days.into_iter().map(|d| (company.clone(), d)).collect();
            bump_dirty_days_ordered_on_conn(&mut tx, &keys, &flags).await?;
        }
    }

    tx.commit().await?;
    Ok((company_count, registered_gap_days))
}

/// Pure reconciliation comparison matching `reconcile.py::compare_rows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileDrift {
    pub posting_date: NaiveDate,
    pub warehouse: String,
    pub bucket: String,
    pub field: String,
    pub stored: Decimal,
    pub ledger: Decimal,
}

pub fn compare_reconcile_maps(
    stored: &BTreeMap<(NaiveDate, String, String), (Decimal, Decimal)>,
    ledger: &BTreeMap<(NaiveDate, String, String), (Decimal, Decimal)>,
    clean_days: &BTreeSet<NaiveDate>,
) -> Vec<ReconcileDrift> {
    let qty_tol = Decimal::new(1, 2); // 0.01
    let amount_tol = Decimal::new(1, 3); // 0.001
    let all_keys: BTreeSet<&(NaiveDate, String, String)> =
        stored.keys().chain(ledger.keys()).collect();

    let mut drifts = Vec::new();
    for key in all_keys {
        if !clean_days.contains(&key.0) {
            continue;
        }
        let (sq, sa) = stored
            .get(key)
            .copied()
            .unwrap_or((Decimal::ZERO, Decimal::ZERO));
        let (lq, la) = ledger
            .get(key)
            .copied()
            .unwrap_or((Decimal::ZERO, Decimal::ZERO));
        if (sq - lq).abs() > qty_tol {
            drifts.push(ReconcileDrift {
                posting_date: key.0,
                warehouse: key.1.clone(),
                bucket: key.2.clone(),
                field: "qty".to_string(),
                stored: sq,
                ledger: lq,
            });
        }
        if (sa - la).abs() > amount_tol {
            drifts.push(ReconcileDrift {
                posting_date: key.0,
                warehouse: key.1.clone(),
                bucket: key.2.clone(),
                field: "base_amount".to_string(),
                stored: sa,
                ledger: la,
            });
        }
    }
    drifts
}

/// Exact Rust port of `reconcile.py::nightly_reconcile` (02:40 site time).
pub async fn nightly_reconcile(
    pool: &Pool<MySql>,
    site_today: NaiveDate,
) -> Result<u64, EngineError> {
    let to_date = site_today - Duration::days(1);
    let from_date = to_date - Duration::days(RECONCILE_LOOKBACK_DAYS - 1);
    let flags = load_site_profit_flags(pool).await?;

    let companies: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT `name` FROM `{}` ORDER BY `name` ASC",
        schema_catalog::TAB_COMPANY
    ))
    .fetch_all(pool)
    .await?;

    let mut total_drifts: u64 = 0;

    for company in companies {
        // 1. Find clean days in `[from_date..=to_date]` not covered by an active dirty range.
        let mut clean_days: BTreeSet<NaiveDate> = sqlx::query_scalar(&format!(
            "SELECT `posting_date` FROM `{}` \
             WHERE `company` = ? AND `posting_date` BETWEEN ? AND ? AND `status` = 'clean'",
            schema_catalog::TAB_KHITMEE_PROFIT_DAY_STATE
        ))
        .bind(&company)
        .bind(from_date)
        .bind(to_date)
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

        if clean_days.is_empty() {
            continue;
        }

        let min_dirty: Option<NaiveDate> = sqlx::query_scalar(&format!(
            "SELECT MIN(COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`)) \
             FROM `{}` \
             WHERE `company` = ? AND `processed` = 0 \
               AND COALESCE(DATE_ADD(`cursor_date`, INTERVAL 1 DAY), `from_date`) <= ?",
            schema_catalog::TAB_KHITMEE_PROFIT_DIRTY_RANGE
        ))
        .bind(&company)
        .bind(to_date)
        .fetch_optional(pool)
        .await?
        .flatten();
        if let Some(first_dirty) = min_dirty {
            clean_days.retain(|d| *d < first_dirty);
        }
        if clean_days.is_empty() {
            continue;
        }

        // 2. Load stored summary sums.
        let stored_rows = sqlx::query(&format!(
            "SELECT `posting_date`, `warehouse`, `normal_qty`, `normal_base_amount`, \
                    `unlinked_return_qty`, `unlinked_return_base_amount` \
             FROM `{}` \
             WHERE `company` = ? AND `posting_date` BETWEEN ? AND ?",
            schema_catalog::TAB_DAILY_PROFIT_BY_SHOP
        ))
        .bind(&company)
        .bind(from_date)
        .bind(to_date)
        .fetch_all(pool)
        .await?;

        let mut stored_map = BTreeMap::new();
        for row in stored_rows {
            let d: NaiveDate = row.try_get("posting_date")?;
            let wh: String = row
                .try_get::<Option<String>, _>("warehouse")
                .ok()
                .flatten()
                .unwrap_or_default();
            let nq: Decimal = row.try_get("normal_qty").unwrap_or(Decimal::ZERO);
            let na: Decimal = row.try_get("normal_base_amount").unwrap_or(Decimal::ZERO);
            let uq: Decimal = row.try_get("unlinked_return_qty").unwrap_or(Decimal::ZERO);
            let ua: Decimal = row
                .try_get("unlinked_return_base_amount")
                .unwrap_or(Decimal::ZERO);
            stored_map.insert((d, wh.clone(), "normal".to_string()), (nq, na));
            stored_map.insert((d, wh, "unlinked_return".to_string()), (uq, ua));
        }

        // 3. Load submitted Set A ledger sums (excluding Set B replay candidates).
        let ledger_rows = sqlx::query(&format!(
            "SELECT \
                `si`.`posting_date`, \
                COALESCE(`sii`.`warehouse`, '') AS `warehouse`, \
                CASE WHEN `si`.`is_return` = 1 AND COALESCE(`si`.`return_against`, '') = '' \
                     THEN 'unlinked_return' ELSE 'normal' END AS `bucket`, \
                CAST(COALESCE(SUM(`sii`.`stock_qty`), 0) AS DECIMAL(24, 6)) AS `qty`, \
                CAST(COALESCE(SUM(`sii`.`base_net_amount`), 0) AS DECIMAL(24, 6)) AS `base_amount` \
             FROM `{}` AS `si` \
             INNER JOIN `{}` AS `sii` ON `sii`.`parent` = `si`.`name` \
             WHERE `si`.`company` = ? \
               AND `si`.`docstatus` = 1 \
               AND `si`.`is_opening` != 'Yes' \
               AND `si`.`posting_date` BETWEEN ? AND ? \
               AND (`si`.`is_return` = 0 OR (`si`.`is_return` = 1 AND COALESCE(`si`.`return_against`, '') = '')) \
               AND NOT EXISTS ( \
                   SELECT 1 FROM `{}` AS `rc` \
                   WHERE `rc`.`company` = `si`.`company` \
                     AND `rc`.`posting_date` = `si`.`posting_date` \
                     AND `rc`.`sales_invoice` = `si`.`name` \
               ) \
             GROUP BY `si`.`posting_date`, `warehouse`, `bucket`",
            schema_catalog::TAB_SALES_INVOICE,
            schema_catalog::TAB_SALES_INVOICE_ITEM,
            schema_catalog::TAB_KHITMEE_PROFIT_REPLAY_CANDIDATE
        ))
        .bind(&company)
        .bind(from_date)
        .bind(to_date)
        .fetch_all(pool)
        .await?;

        let mut ledger_map = BTreeMap::new();
        for row in ledger_rows {
            let d: NaiveDate = row.try_get("posting_date")?;
            let wh: String = row
                .try_get::<Option<String>, _>("warehouse")
                .ok()
                .flatten()
                .unwrap_or_default();
            let bucket: String = row.try_get("bucket")?;
            let qty: Decimal = row.try_get("qty").unwrap_or(Decimal::ZERO);
            let amt: Decimal = row.try_get("base_amount").unwrap_or(Decimal::ZERO);
            ledger_map.insert((d, wh, bucket), (qty, amt));
        }

        let drifts = compare_reconcile_maps(&stored_map, &ledger_map, &clean_days);
        if drifts.is_empty() {
            continue;
        }

        total_drifts += drifts.len() as u64;
        let drifted_days: BTreeSet<NaiveDate> = drifts.iter().map(|d| d.posting_date).collect();
        tracing::warn!(
            company = %company,
            drift_count = drifts.len(),
            drifted_days = drifted_days.len(),
            "nightly_reconcile detected profit summary drift; re-dirtying drifted days"
        );

        let keys: Vec<(String, NaiveDate)> = drifted_days
            .into_iter()
            .map(|d| (company.clone(), d))
            .collect();
        let mut tx = pool.begin().await?;
        bump_dirty_days_ordered_on_conn(&mut tx, &keys, &flags).await?;
        tx.commit().await?;
    }

    Ok(total_drifts)
}

/// True only for an exact Frappe Oracle hook receipt envelope
/// (`{"message": {"ok": true, "job": "<job>"}}`); type-strict, no truthy coercion.
fn valid_hook_receipt(body: &serde_json::Value, job: &str) -> bool {
    body["message"]["ok"].as_bool() == Some(true) && body["message"]["job"].as_str() == Some(job)
}

/// Invoke an explicitly configured authenticated Oracle scheduler hook and require the exact
/// receipt envelope; fails closed on missing auth, unreachable Oracle, non-2xx, or a missing
/// receipt. Never logs secrets or response bodies.
async fn post_authenticated_hook(
    http_client: &reqwest::Client,
    config: &ProfitConfig,
    hook_name: &str,
    url: &str,
) -> Result<(), EngineError> {
    let Some(ref auth) = config.oracle_auth_header else {
        return Err(EngineError::Internal(format!(
            "{hook_name}: Oracle auth header not configured"
        )));
    };
    let req = http_client
        .post(url)
        .header("Host", &config.site_name)
        .header("X-Frappe-Site-Name", &config.site_name)
        .header("Authorization", auth)
        .timeout(StdDuration::from_secs(15));

    let response = req
        .send()
        .await
        .map_err(|_| EngineError::Internal(format!("{hook_name}: Oracle hook unreachable")))?;
    if !response.status().is_success() {
        return Err(EngineError::Internal(format!(
            "{hook_name}: Oracle hook HTTP {}",
            response.status()
        )));
    }
    let reply: serde_json::Value = response
        .json()
        .await
        .map_err(|_| EngineError::Internal(format!("{hook_name}: invalid Oracle hook receipt")))?;
    if !valid_hook_receipt(&reply, hook_name) {
        return Err(EngineError::Internal(format!(
            "{hook_name}: missing Oracle hook receipt"
        )));
    }
    Ok(())
}

/// `#22` §6: Monitor `tabRepost Item Valuation` for `Queued` rows and invoke configured
/// authenticated hook (or emit actionable warning when no authenticated hook is configured).
async fn check_queued_reposts(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    http_client: &reqwest::Client,
) -> Result<u64, EngineError> {
    let queued: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM `{}` WHERE `docstatus` = 1 AND `status` = 'Queued'",
        schema_catalog::TAB_REPOST_ITEM_VALUATION
    ))
    .fetch_one(pool)
    .await?;

    if queued > 0 {
        let Some(ref hook_url) = config.repost_hook_url else {
            return Err(EngineError::Internal(
                "repost_entries: queued Repost Item Valuation rows present but KHITMEE_REPOST_HOOK_URL is not configured".into(),
            ));
        };
        post_authenticated_hook(http_client, config, "repost_entries", hook_url).await?;
    }

    Ok(queued.max(0) as u64)
}

/// Monitor `tabKhitmee Sale Posting Request` for pending background sales (`* * * * *`).
///
/// Returns a 0/1 signal (not a backlog size): the Python Oracle owns FIFO ordering and
/// lease-clock eligibility, so this read-only probe only reports whether ANY row in
/// `pending`/`posting` needs the Oracle dispatcher. NOTE: RQ consumer parity of the hook
/// invocation path is unproven; the Python dispatch path and profiles are unchanged.
async fn check_pending_sales(
    pool: &Pool<MySql>,
    config: &ProfitConfig,
    http_client: &reqwest::Client,
) -> Result<u64, EngineError> {
    let pending: i64 = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM `{}` WHERE `status` IN ('pending', 'posting'))",
        schema_catalog::TAB_KHITMEE_SALE_POSTING_REQUEST
    ))
    .fetch_one(pool)
    .await?;

    if pending > 0 {
        let Some(ref hook_url) = config.sale_posting_hook_url else {
            return Err(EngineError::Internal(
                "dispatch_pending_sales: pending Sale Posting Requests present but KHITMEE_SALE_POSTING_HOOK_URL is not configured".into(),
            ));
        };
        post_authenticated_hook(http_client, config, "dispatch_pending_sales", hook_url).await?;
    }

    Ok(pending.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hook_receipt_requires_exact_typed_envelope() {
        let job = "dispatch_pending_sales";
        // Actual Frappe Oracle receipt envelope is accepted.
        assert!(valid_hook_receipt(
            &json!({"message": {"ok": true, "job": job}}),
            job
        ));
        // Bare `ok: true` without the job marker is rejected.
        assert!(!valid_hook_receipt(&json!({"message": {"ok": true}}), job));
        // Stringly "true" is not the boolean receipt.
        assert!(!valid_hook_receipt(
            &json!({"message": {"ok": "true", "job": job}}),
            job
        ));
        // A receipt for a different job is rejected.
        assert!(!valid_hook_receipt(
            &json!({"message": {"ok": true, "job": "repost_entries"}}),
            job
        ));
        // Missing message marker entirely.
        assert!(!valid_hook_receipt(&json!({}), job));
        assert!(!valid_hook_receipt(&json!(null), job));
    }

    #[tokio::test]
    async fn due_lane_failure_preserves_later_success_and_first_error() {
        let mut first_error: Option<EngineError> = None;

        let failed = run_due_lane(
            "failing_lane",
            &mut first_error,
            async { Err::<u64, EngineError>(EngineError::Internal("boom".into())) },
        )
        .await;
        assert!(failed.is_none());

        // The first lane's failure neither blocks nor consumes the later lane's success.
        let succeeded = run_due_lane(
            "succeeding_lane",
            &mut first_error,
            async { Ok::<u64, EngineError>(42) },
        )
        .await;
        assert_eq!(succeeded, Some(42));

        // The FIRST failure is the one surfaced after all lanes ran.
        let err = first_error.expect("first error recorded");
        assert!(matches!(err, EngineError::Internal(ref msg) if msg == "boom"));
    }

    #[test]
    fn sweep_orphan_export_files_preserves_active_uuids_and_deletes_orphans() {
        let dir = std::env::temp_dir().join(format!(
            "khitmee_export_sweep_{}_{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let active_id = "11111111-1111-1111-1111-111111111111";
        let orphan_id = "22222222-2222-2222-2222-222222222222";
        std::fs::write(dir.join(format!("{active_id}.csv")), b"keep").unwrap();
        std::fs::write(dir.join(format!("{orphan_id}.csv.tmp")), b"drop").unwrap();
        std::fs::write(dir.join(format!("{orphan_id}.csv.scope.json")), b"drop").unwrap();

        let mut active = std::collections::HashSet::new();
        active.insert(active_id.to_owned());

        let removed = sweep_orphan_export_files(&dir, &active, std::time::Duration::ZERO);
        assert_eq!(removed, 2);
        assert!(dir.join(format!("{active_id}.csv")).exists());
        assert!(!dir.join(format!("{orphan_id}.csv.tmp")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
