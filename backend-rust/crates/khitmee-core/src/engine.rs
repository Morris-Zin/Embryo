//! `DirectLedgerEngine`: Atomic single-transaction MariaDB implementation of `LedgerEngine`.
//!
//! Executes Set A `submit_sale` and `submit_transfer` in ~12–16 batched SQL statements inside
//! ONE `REPEATABLE READ` transaction (vs 5,024–6,147 SQL statements in Python), with strict
//! fail-closed rollback to the ERPNext Oracle on ANY non-Set-A edge case, plus full
//! rollback-isolated `ParityVoucherSnapshot` support for `tools/rust_oracle_diff.py`.

use crate::{
    fingerprint::{
        ReplayVerification, idempotency_key, legacy_sale_fingerprint, normalize_client_voucher_id,
        sale_fingerprint, transfer_fingerprint, verify_replay_fingerprint,
    },
    gate::{
        BinAndSleSnapshot, CustomerSnapshot, GlobalAndCompanySnapshot, ItemPriceCandidate,
        ItemSnapshot, ModeOfPaymentSnapshot, PriceListSnapshot, SaleGateSnapshot,
        TransferGateSnapshot, WarehouseSnapshot, ordered_bin_pairs, ordered_item_codes,
        precheck_auth_and_items, validate_sale_set_a, validate_transfer_set_a,
    },
    gl_ple::{
        SaleGlLine, SaleGlSpec, TransferGlRow, TransferGlSpec, build_sale_gl_and_ple,
        build_transfer_gl,
    },
    rounding::{
        clean_zero, decimal_to_clean_f64, flt, python_round_f64,
        round_based_on_smallest_currency_fraction,
    },
    sql_batch::{
        BinUpdate, FUTURE_SLE_UNION_CHUNK, LOCK_BATCH_SIZE, SalesInvoiceInsert,
        SalesInvoiceItemInsert, SalesInvoicePaymentInsert, SleInsert, StockEntryDetailInsert,
        StockEntryInsert, acquire_repeatable_read_conn, allocate_series_batch,
        bind_idempotency_reservation, bump_dirty_day_ordered, capture_site_now_pool,
        capture_site_posting_datetime, format_series_name, generate_frappe_hash, insert_gl_batch,
        insert_ple_batch, insert_sales_invoice, insert_sales_invoice_items_batch,
        insert_sales_invoice_payment, insert_sle_batch, insert_stock_entry,
        insert_stock_entry_details_batch, is_retryable_lock_error, lock_and_load_bins,
        lock_and_load_items, record_dirty_range, reserve_idempotency_key, update_bins_batch,
    },
    valuation::{ValuationContext, WarehouseValuationState, process_incoming, process_outgoing},
};
use async_trait::async_trait;
use chrono::{Datelike, NaiveDate, NaiveDateTime};
use khitmee_proto::{
    AuthContext, EngineError, EngineOutcome, EngineResult, FallbackReason, LedgerEngine,
    PrinterType, RoundingMethod, StockLockProtocol, TransferMode,
    schema_catalog::{
        IDX_SLE_ITEM_WH_DT_CREATION, TAB_ACCOUNT, TAB_BIN, TAB_COMPANY, TAB_CUSTOM_DOCPERM,
        TAB_CUSTOMER, TAB_DOCPERM, TAB_FISCAL_YEAR, TAB_FISCAL_YEAR_COMPANY, TAB_GL_ENTRY,
        TAB_ITEM_BARCODE, TAB_ITEM_DEFAULT, TAB_ITEM_PRICE, TAB_KHITMEE_IDEMPOTENCY_LOG,
        TAB_KHITMEE_PROFIT_DAY_STATE, TAB_KHITMEE_PROFIT_DIRTY_RANGE,
        TAB_KHITMEE_SALE_POSTING_REQUEST, TAB_MODE_OF_PAYMENT, TAB_MODE_OF_PAYMENT_ACCOUNT,
        TAB_PAYMENT_LEDGER_ENTRY, TAB_PRICE_LIST, TAB_PRICING_RULE, TAB_PRODUCT_BUNDLE,
        TAB_SALES_INVOICE, TAB_SALES_INVOICE_ITEM, TAB_SALES_INVOICE_PAYMENT, TAB_SERIES,
        TAB_SINGLES, TAB_STOCK_ENTRY, TAB_STOCK_ENTRY_DETAIL, TAB_STOCK_LEDGER_ENTRY,
        TAB_STOCK_RESERVATION_ENTRY, TAB_UOM, TAB_UOM_CONVERSION_DETAIL, TAB_WAREHOUSE,
    },
    wire::{
        ParityVoucherSnapshot, SaleResponseItem, SaleStatusResponse, SubmitSaleRequest,
        SubmitSaleResponse, SubmitTransferRequest, SubmitTransferResponse, TransferResponseItem,
    },
};
use rand::Rng;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sqlx::{Connection, MySql, MySqlPool, QueryBuilder, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const MAX_DEADLOCK_RETRIES: u32 = 3;

#[derive(Clone)]
pub struct DirectLedgerEngine {
    pub pool: MySqlPool,
    pub lock_protocol: StockLockProtocol,
}

impl DirectLedgerEngine {
    pub fn new(pool: MySqlPool, lock_protocol: StockLockProtocol) -> Self {
        Self {
            pool,
            lock_protocol,
        }
    }
}

#[async_trait]
impl LedgerEngine for DirectLedgerEngine {
    async fn submit_sale(
        &self,
        auth: &AuthContext,
        req: &SubmitSaleRequest,
    ) -> EngineResult<SubmitSaleResponse> {
        match self.execute_sale_with_retry(auth, req, false).await? {
            EngineOutcome::Handled((resp, _)) => Ok(EngineOutcome::Handled(resp)),
            EngineOutcome::Fallback(reason) => Ok(EngineOutcome::Fallback(reason)),
        }
    }

    async fn submit_transfer(
        &self,
        auth: &AuthContext,
        req: &SubmitTransferRequest,
    ) -> EngineResult<SubmitTransferResponse> {
        match self.execute_transfer_with_retry(auth, req, false).await? {
            EngineOutcome::Handled((resp, _)) => Ok(EngineOutcome::Handled(resp)),
            EngineOutcome::Fallback(reason) => Ok(EngineOutcome::Fallback(reason)),
        }
    }

    async fn get_sale_status(
        &self,
        auth: &AuthContext,
        client_voucher_id: &str,
    ) -> EngineResult<SaleStatusResponse> {
        self.fetch_sale_status(auth, client_voucher_id).await
    }

    async fn list_open_sales(
        &self,
        auth: &AuthContext,
    ) -> EngineResult<Vec<SaleStatusResponse>> {
        self.fetch_open_sales(auth).await
    }

    async fn submit_sale_parity_rollback(
        &self,
        auth: &AuthContext,
        req: &SubmitSaleRequest,
    ) -> EngineResult<ParityVoucherSnapshot> {
        match self.execute_sale_with_retry(auth, req, true).await? {
            EngineOutcome::Handled((resp, tables)) => Ok(EngineOutcome::Handled(
                ParityVoucherSnapshot {
                    response: serde_json::to_value(&resp)
                        .map_err(|e| EngineError::Internal(e.to_string()))?,
                    status_code: 200,
                    handled_by: "rust".to_string(),
                    fallback_reason: None,
                    tables: tables.unwrap_or_else(|| json!({})),
                },
            )),
            EngineOutcome::Fallback(reason) => Ok(EngineOutcome::Fallback(reason)),
        }
    }

    async fn submit_transfer_parity_rollback(
        &self,
        auth: &AuthContext,
        req: &SubmitTransferRequest,
    ) -> EngineResult<ParityVoucherSnapshot> {
        match self.execute_transfer_with_retry(auth, req, true).await? {
            EngineOutcome::Handled((resp, tables)) => Ok(EngineOutcome::Handled(
                ParityVoucherSnapshot {
                    response: serde_json::to_value(&resp)
                        .map_err(|e| EngineError::Internal(e.to_string()))?,
                    status_code: 200,
                    handled_by: "rust".to_string(),
                    fallback_reason: None,
                    tables: tables.unwrap_or_else(|| json!({})),
                },
            )),
            EngineOutcome::Fallback(reason) => Ok(EngineOutcome::Fallback(reason)),
        }
    }
}

// ---------------------------------------------------------------------------
// Core Sale Execution (with deadlock retry & rollback parity capture)
// ---------------------------------------------------------------------------

impl DirectLedgerEngine {
    async fn execute_sale_with_retry(
        &self,
        auth: &AuthContext,
        req: &SubmitSaleRequest,
        rollback_for_parity: bool,
    ) -> EngineResult<(SubmitSaleResponse, Option<Value>)> {
        if let Some(reason) = precheck_auth_and_items(
            auth,
            &req.items,
            &[
                "Sales Invoice",
                "Warehouse",
                "Customer",
                "Price List",
                "Mode of Payment",
                "Company",
            ],
        )? {
            return Ok(EngineOutcome::Fallback(reason));
        }
        let client_id = normalize_client_voucher_id(&req.client_voucher_id)?;
        if let Some(ref corr) = req.corrects_client_voucher_id
            && !corr.trim().is_empty()
        {
            let _ = normalize_client_voucher_id(corr)?;
            // Corrections target background `Khitmee Sale Posting Request` rows -> fail closed.
            return Ok(EngineOutcome::Fallback(
                FallbackReason::BackgroundQueueEnabled,
            ));
        }

        // Fail closed when background posting / displayed_terms / independent invoice series
        // is active (#53 finding #3a).
        if req.displayed_terms.is_some()
            || env_flag_truthy("KHITMEE_INDEPENDENT_INVOICE_SERIES")
            || (env_flag_truthy("KHITMEE_BACKGROUND_SALES") && req.items.len() >= 100)
        {
            return Ok(EngineOutcome::Fallback(
                FallbackReason::BackgroundQueueEnabled,
            ));
        }

        // Check role permissions BEFORE idempotency replay so unauthorized users can never
        // read another request's replayed voucher (#53 finding #2a).
        if !auth.is_administrator()
            && !self
                .check_sale_role_permissions(auth, req.override_rate, req.payment_mode.is_some())
                .await?
        {
            return Ok(EngineOutcome::Fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }

        let key = idempotency_key("sale", &client_id, Some(&auth.user))?;
        let fingerprint = sale_fingerprint(
            &req.customer,
            &req.warehouse,
            &req.price_list,
            req.payment_mode.as_deref(),
            req.override_rate,
            &req.items,
        );
        let legacy_fp = legacy_sale_fingerprint(
            &req.customer,
            &req.warehouse,
            &req.price_list,
            req.payment_mode.as_deref(),
            &req.items,
        );

        // If a background posting request exists for this key, delegate to Oracle (`sale_posting.replay`).
        if self.has_sale_posting_request(&key).await? {
            return Ok(EngineOutcome::Fallback(
                FallbackReason::BackgroundQueueEnabled,
            ));
        }

        // Fast-path idempotency replay check (outside write tx, matching `vouchers.py::_run_idempotent`).
        if !rollback_for_parity
            && let Some(replay) = self
                .try_replay_existing_sale(&key, &fingerprint, &legacy_fp, req)
                .await?
        {
            return Ok(EngineOutcome::Handled((replay, None)));
        }

        for attempt in 0..=MAX_DEADLOCK_RETRIES {
            match self
                .execute_sale_once(auth, req, &key, &fingerprint, &legacy_fp, rollback_for_parity)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(EngineError::Db(err))
                    if attempt < MAX_DEADLOCK_RETRIES && is_retryable_lock_error(&err) =>
                {
                    sleep_deadlock_backoff(attempt).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(EngineError::Deadlock(
            "Exceeded deadlock retries on submit_sale".to_string(),
        ))
    }

    async fn execute_sale_once(
        &self,
        auth: &AuthContext,
        req: &SubmitSaleRequest,
        key: &str,
        fingerprint: &str,
        legacy_fp: &str,
        rollback_for_parity: bool,
    ) -> EngineResult<(SubmitSaleResponse, Option<Value>)> {
        // Explicitly set REPEATABLE READ isolation before starting the write tx (#53 finding #3b).
        let mut conn = acquire_repeatable_read_conn(&self.pool).await?;
        let mut tx = conn.begin().await?;

        // 1. Atomic Idempotency Reservation FIRST (matches exact lock order #22 §2)
        let reserved = reserve_idempotency_key(&mut tx, &auth.user, key, fingerprint).await?;
        if !reserved {
            tx.rollback().await?;
            if let Some(replay) = self
                .wait_and_replay_sale(key, fingerprint, legacy_fp, req)
                .await?
            {
                return Ok(EngineOutcome::Handled((replay, None)));
            }
            return Ok(EngineOutcome::Fallback(
                FallbackReason::IdempotencyConflictOrInFlight,
            ));
        }

        // 2. Canonical Item-before-Bin Locks (ASC order, deadlock-free with Desk hooks!)
        let item_codes = ordered_item_codes(&req.items);
        let warehouse_name = req.warehouse.trim();
        let bin_pairs = ordered_bin_pairs(&item_codes, &[warehouse_name]);

        let locked_item_rows =
            lock_and_load_items(&mut tx, &item_codes, self.lock_protocol, true).await?;
        let locked_bin_rows = lock_and_load_bins(&mut tx, &bin_pairs).await?;

        // 3. Load Settings & Capture Posting DateTime AFTER stock locks (ADR-0003 §4, #22 §2)
        let singles = load_global_singles(&mut tx, self.lock_protocol == StockLockProtocol::Adr0003).await?;
        let posting_dt = match capture_site_posting_datetime(&mut tx, singles.time_zone.as_deref()).await? {
            Ok(dt) => dt,
            Err(reason) => {
                tx.rollback().await?;
                return Ok(EngineOutcome::Fallback(reason));
            }
        };
        let posting_date = posting_dt.date();
        let posting_time = posting_dt.time();

        // 4. Load Batched Master Data & Guard Flags inside the same locked tx
        let Some(wh_snap) = load_warehouse(&mut tx, warehouse_name).await? else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };
        let Some(global_snap) = load_company_and_env_snapshot(
            &mut tx,
            &wh_snap.company,
            posting_date,
            &singles,
            self.lock_protocol == StockLockProtocol::Adr0003,
            true,
        )
        .await?
        else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };

        let customer_snap = load_customer(&mut tx, req.customer.trim(), &wh_snap.company).await?;
        let price_list_snap = load_price_list(&mut tx, req.price_list.trim()).await?;
        let mop_snap = match req.payment_mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(mop) => load_mode_of_payment(&mut tx, mop, &wh_snap.company).await?,
            None => None,
        };

        let items_map = build_item_snapshots(&mut tx, &locked_item_rows, &wh_snap.company, true).await?;
        let (uom_conversions, uom_whole_number) =
            load_uom_metadata(&mut tx, &item_codes, &items_map, &req.items).await?;
        let item_prices = load_item_prices(
            &mut tx,
            &item_codes,
            req.price_list.trim(),
            req.customer.trim(),
            posting_date,
        )
        .await?;
        let bins_map = build_bin_and_sle_snapshots(&mut tx, &locked_bin_rows, &bin_pairs, posting_dt).await?;

        let gate_snap = SaleGateSnapshot {
            posting_date,
            global: global_snap,
            warehouse: Some(wh_snap),
            customer: customer_snap,
            price_list: price_list_snap,
            payment_mode: mop_snap,
            items: items_map,
            uom_conversions,
            uom_whole_number,
            item_prices,
            bins: bins_map,
        };

        // 5. Strict Fail-Closed Set A Gate
        let validated_lines = match validate_sale_set_a(req, &gate_snap) {
            Ok(lines) => lines,
            Err(reason) => {
                tx.rollback().await?;
                return Ok(EngineOutcome::Fallback(reason));
            }
        };

        // 6. Compute Invoice Totals, Valuation (FIFO/MA), and Balanced GL/PLE in Rust
        let g = &gate_snap.global;
        let cust = gate_snap.customer.as_ref().expect("validated customer");
        let wh = gate_snap.warehouse.as_ref().expect("validated warehouse");
        let prec = Some(g.currency_precision);
        let rm = g.rounding_method;

        let mut total_qty = Decimal::ZERO;
        let mut net_total = Decimal::ZERO;
        let mut line_amounts = Vec::with_capacity(validated_lines.len());
        let mut distinct_income_accounts: Vec<String> = Vec::new();

        for line in &validated_lines {
            let amt = flt(line.rate * line.qty, prec, rm);
            total_qty += line.qty;
            net_total += amt;
            line_amounts.push(amt);
            if !distinct_income_accounts.contains(&line.income_account) {
                distinct_income_accounts.push(line.income_account.clone());
            }
        }
        total_qty = clean_zero(flt(total_qty, Some(g.float_precision), rm));
        net_total = clean_zero(flt(net_total, prec, rm));
        let grand_total = net_total;

        // Fail closed if grand_total <= 0 (#22 §1)
        if grand_total <= Decimal::ZERO {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                "non_positive_grand_total".to_string(),
            )));
        }

        let (rounded_total, rounding_adjustment) = if g.disable_rounded_total {
            (Decimal::ZERO, Decimal::ZERO)
        } else {
            let rt = round_based_on_smallest_currency_fraction(
                grand_total,
                g.smallest_currency_fraction_value,
                g.currency_precision,
                rm,
            );
            let adj = clean_zero(flt(rt - grand_total, prec, rm));
            (rt, adj)
        };

        let payable_total = if !rounding_adjustment.is_zero() && !rounded_total.is_zero() {
            rounded_total
        } else {
            grand_total
        };
        let is_pos = gate_snap.payment_mode.is_some();
        let paid_amount = if is_pos { payable_total } else { Decimal::ZERO };
        let outstanding_amount = if is_pos { Decimal::ZERO } else { payable_total };
        let status = if is_pos { "Paid" } else { "Unpaid" }.to_string();

        // Initialize per-(item_code, warehouse) running valuation state from prev SLE (or Bin).
        let mut val_states: BTreeMap<(String, String), WarehouseValuationState> = BTreeMap::new();
        for (pair, bin) in &gate_snap.bins {
            let state = match (
                bin.prev_sle_qty,
                bin.prev_sle_valuation_rate,
                bin.prev_sle_stock_value,
            ) {
                (Some(q), Some(vr), Some(sv)) => WarehouseValuationState::from_prev_sle(
                    q,
                    vr,
                    sv,
                    bin.prev_sle_stock_queue.as_deref(),
                ),
                _ => Ok(WarehouseValuationState {
                    qty_after_transaction: bin.actual_qty,
                    valuation_rate: bin.valuation_rate,
                    stock_value: bin.stock_value,
                    prev_stock_value: bin.stock_value,
                    stock_queue: Vec::new(),
                }),
            };
            match state {
                Ok(s) => {
                    val_states.insert(pair.clone(), s);
                }
                Err(reason) => {
                    tx.rollback().await?;
                    return Ok(EngineOutcome::Fallback(reason));
                }
            }
        }

        // Compute SLE valuation sequentially per line in `idx` order
        let mut sle_outputs = Vec::with_capacity(validated_lines.len());
        let mut gl_lines = Vec::with_capacity(validated_lines.len());
        let mut sii_names = Vec::with_capacity(validated_lines.len());

        for (idx, line) in validated_lines.iter().enumerate() {
            let key_pair = (line.item_code.clone(), wh.name.clone());
            let state = val_states
                .get_mut(&key_pair)
                .expect("validated bin state");
            let vctx = ValuationContext {
                valuation_method: line.valuation_method,
                currency_precision: g.currency_precision,
                float_precision: g.float_precision,
                rounding_method: rm,
            };
            let sle_out = match process_outgoing(state, line.stock_qty, vctx) {
                Ok(out) => out,
                Err(reason) => {
                    tx.rollback().await?;
                    return Ok(EngineOutcome::Fallback(reason));
                }
            };
            gl_lines.push(SaleGlLine {
                income_account: line.income_account.clone(),
                expense_account: line.expense_account.clone(),
                warehouse_account: line.warehouse_account.clone(),
                cost_center: line.cost_center.clone(),
                base_net_amount: line_amounts[idx],
                stock_value_difference: sle_out.stock_value_difference,
            });
            sle_outputs.push(sle_out);
            sii_names.push(generate_frappe_hash());
        }

        // 7. Build GL & PLE (preliminary voucher_no filled once series allocated)
        let year = posting_date.year();
        let sinv_prefix = format!("ACC-SINV-{year}-");
        let sle_prefix = format!("MAT-SLE-{year}-");
        let gle_prefix = format!("ACC-GLE-{year}-");
        let ple_prefix = format!("ACC-PLE-{year}-");

        // Capture real pre-write tabSeries + Profit Day State baselines when running rollback parity (#53 finding #6).
        let parity_before = if rollback_for_parity {
            let s_before = read_series_map(
                &mut tx,
                &[&sinv_prefix, &sle_prefix, &gle_prefix, &ple_prefix],
            )
            .await?;
            let gen_before = read_profit_day_generation(&mut tx, &g.company, posting_date).await?;
            Some((s_before, gen_before))
        } else {
            None
        };

        let fiscal_year = g.fiscal_year.clone().expect("validated fiscal year");
        let debit_to = g
            .default_receivable_account
            .clone()
            .expect("validated debit_to");
        let cost_center = g.cost_center.clone().expect("validated cost_center");

        // Build GL/PLE with a placeholder invoice name first so we know exact GL count `K`
        // BEFORE locking/incrementing `tabSeries`!
        let gl_spec_proto = SaleGlSpec {
            company: g.company.clone(),
            currency: g.company_currency.clone(),
            fiscal_year: fiscal_year.clone(),
            posting_date,
            due_date: posting_date,
            invoice_name: String::new(),
            customer: cust.name.clone(),
            debit_to: debit_to.clone(),
            cost_center: cost_center.clone(),
            round_off_account: g.round_off_account.clone(),
            round_off_cost_center: g.round_off_cost_center.clone(),
            payable_total,
            base_rounding_adjustment: rounding_adjustment,
            is_pos,
            mop_account: gate_snap
                .payment_mode
                .as_ref()
                .and_then(|m| m.default_account.clone()),
            paid_amount,
            enable_perpetual_inventory: g.enable_perpetual_inventory,
            currency_precision: g.currency_precision,
            rounding_method: rm,
            lines: gl_lines,
        };
        let (mut pending_gl, mut pending_ple) = build_sale_gl_and_ple(&gl_spec_proto)?;

        // 8. Allocate `tabSeries` ID for Sales Invoice ONLY (ERPNext v15/v16 overrides `autoname()`
        // on `Stock Ledger Entry` & `GL Entry` to use 10-char random hashes with `to_rename = 1`,
        // touching neither `MAT-SLE-YYYY-` nor `ACC-GLE-YYYY-` at submit time! #78 finding #1D).
        let series_first = allocate_series_batch(&mut tx, &[(&sinv_prefix, 1)]).await?;

        let invoice_name = format_series_name(&sinv_prefix, series_first[&sinv_prefix]);

        // Stamp allocated `invoice_name` onto GL & PLE entries
        for g_row in &mut pending_gl {
            g_row.voucher_no = invoice_name.clone();
            if g_row.against_voucher.is_some() {
                g_row.against_voucher = Some(invoice_name.clone());
            }
        }
        for p_row in &mut pending_ple {
            p_row.voucher_no = invoice_name.clone();
            p_row.against_voucher_no = invoice_name.clone();
        }

        // 9. Execute Batched Multi-Row INSERTs & Single Batched Bin UPDATE
        let si_insert = SalesInvoiceInsert {
            name: invoice_name.clone(),
            now: posting_dt,
            user: auth.user.clone(),
            company: g.company.clone(),
            naming_series: "ACC-SINV-.YYYY.-".to_string(),
            customer: cust.name.clone(),
            customer_name: cust.customer_name.clone(),
            title: cust.customer_name.clone(),
            customer_group: cust.customer_group.clone(),
            territory: cust.territory.clone(),
            posting_date,
            posting_time,
            due_date: posting_date,
            is_pos: i8::from(is_pos),
            set_warehouse: wh.name.clone(),
            cost_center: cost_center.clone(),
            currency: g.company_currency.clone(),
            selling_price_list: req.price_list.trim().to_string(),
            ignore_pricing_rule: i8::from(req.override_rate),
            disable_rounded_total: i8::from(g.disable_rounded_total),
            total_qty,
            base_total: net_total,
            base_net_total: net_total,
            total: net_total,
            net_total,
            grand_total,
            rounded_total,
            rounding_adjustment,
            base_grand_total: grand_total,
            base_rounded_total: rounded_total,
            base_rounding_adjustment: rounding_adjustment,
            paid_amount,
            base_paid_amount: paid_amount,
            outstanding_amount,
            debit_to: debit_to.clone(),
            against_income_account: distinct_income_accounts.join(", "),
            status: status.clone(),
            letter_head: g.default_letter_head.clone(),
        };
        insert_sales_invoice(&mut tx, &si_insert).await?;

        let mut sii_inserts = Vec::with_capacity(validated_lines.len());
        let mut sle_inserts = Vec::with_capacity(validated_lines.len());
        for (i, line) in validated_lines.iter().enumerate() {
            let sle_out = &sle_outputs[i];
            let bin_before = &gate_snap.bins[&(line.item_code.clone(), wh.name.clone())];
            let stock_uom_rate = if !line.conversion_factor.is_zero() {
                flt(line.rate / line.conversion_factor, prec, rm)
            } else {
                line.rate
            };
            sii_inserts.push(SalesInvoiceItemInsert {
                name: sii_names[i].clone(),
                parent: invoice_name.clone(),
                idx: line.idx,
                barcode: line.barcode.clone(),
                item_code: line.item_code.clone(),
                item_name: line.item_name.clone(),
                description: line.description.clone(),
                item_group: line.item_group.clone(),
                brand: line.brand.clone(),
                qty: line.qty,
                stock_uom: line.stock_uom.clone(),
                uom: line.uom.clone(),
                conversion_factor: line.conversion_factor,
                stock_qty: line.stock_qty,
                price_list_rate: line.price_list_rate,
                rate: line.rate,
                amount: line_amounts[i],
                stock_uom_rate,
                income_account: line.income_account.clone(),
                expense_account: line.expense_account.clone(),
                warehouse: wh.name.clone(),
                incoming_rate: sle_out.consumed_unit_rate,
                actual_qty: bin_before.actual_qty,
                cost_center: line.cost_center.clone(),
                grant_commission: i8::from(line.grant_commission),
            });
            sle_inserts.push(SleInsert {
                name: generate_frappe_hash(),
                item_code: line.item_code.clone(),
                warehouse: wh.name.clone(),
                posting_date,
                posting_time,
                posting_datetime: posting_dt,
                voucher_type: "Sales Invoice".to_string(),
                voucher_no: invoice_name.clone(),
                voucher_detail_no: sii_names[i].clone(),
                actual_qty: sle_out.actual_qty,
                qty_after_transaction: sle_out.qty_after_transaction,
                incoming_rate: sle_out.incoming_rate,
                outgoing_rate: sle_out.outgoing_rate,
                valuation_rate: sle_out.valuation_rate,
                stock_value: sle_out.stock_value,
                stock_value_difference: sle_out.stock_value_difference,
                stock_queue: sle_out.stock_queue_json.clone(),
                company: g.company.clone(),
                stock_uom: line.stock_uom.clone(),
                fiscal_year: fiscal_year.clone(),
            });
        }
        insert_sales_invoice_items_batch(&mut tx, posting_dt, &auth.user, &sii_inserts).await?;

        if let Some(ref mop) = gate_snap.payment_mode {
            let p = SalesInvoicePaymentInsert {
                name: generate_frappe_hash(),
                parent: invoice_name.clone(),
                mode_of_payment: mop.name.clone(),
                amount: paid_amount,
                account: mop.default_account.clone().expect("validated mop account"),
                payment_type: mop.payment_type.clone(),
            };
            insert_sales_invoice_payment(&mut tx, posting_dt, &auth.user, &p).await?;
        }

        insert_sle_batch(&mut tx, posting_dt, &auth.user, &sle_inserts).await?;

        // Build final Bin updates from mutated `val_states` (1 batched UPDATE statement!)
        let mut bin_updates = Vec::with_capacity(gate_snap.bins.len());
        for ((item_code, warehouse), bin_before) in &gate_snap.bins {
            let final_state = &val_states[&(item_code.clone(), warehouse.clone())];
            let projected_after = compute_projected_qty(final_state.qty_after_transaction, bin_before);
            let stock_uom = gate_snap.items[item_code].stock_uom.clone();
            bin_updates.push(BinUpdate {
                bin_name: bin_before.bin_name.clone(),
                actual_qty: final_state.qty_after_transaction,
                stock_value: final_state.stock_value,
                valuation_rate: final_state.valuation_rate,
                projected_qty: projected_after,
                stock_uom,
            });
        }
        update_bins_batch(&mut tx, posting_dt, &auth.user, &bin_updates).await?;

        let named_gl: Vec<(String, _)> = pending_gl
            .into_iter()
            .map(|e| (generate_frappe_hash(), e))
            .collect();
        insert_gl_batch(&mut tx, posting_dt, &auth.user, &named_gl).await?;

        let named_ple: Vec<(String, _)> = pending_ple
            .into_iter()
            .map(|e| (generate_frappe_hash(), e))
            .collect();
        insert_ple_batch(&mut tx, posting_dt, &auth.user, &named_ple).await?;

        // Mandatory Profit Summary invalidation inside the same atomic tx (§3.8)
        bump_dirty_day_ordered(
            &mut tx,
            &g.company,
            posting_date,
            g.profit_day_currency_precision,
            g.profit_day_float_precision,
            g.rounding_method,
        )
        .await?;

        // Bind idempotency log reservation
        bind_idempotency_reservation(&mut tx, key, "Sales Invoice", &invoice_name).await?;

        // Build exact HTTP response envelope
        let response = build_sale_response(
            &invoice_name,
            &g.company,
            posting_date,
            &wh.name,
            &cust.name,
            payable_total,
            g.currency_precision,
            req.printer_type,
            &sii_inserts,
        );

        if let Some((series_before, day_gen_before)) = parity_before {
            // Read back ACTUAL MariaDB rows & deltas inside the tx BEFORE rollback (#53 finding #6).
            let tables = read_back_sale_parity_tables(
                &mut tx,
                &invoice_name,
                &g.company,
                posting_date,
                &bin_pairs,
                &gate_snap.bins,
                &series_before,
                day_gen_before,
                &[&sinv_prefix, &sle_prefix, &gle_prefix, &ple_prefix],
                key,
            )
            .await?;
            tx.rollback().await?;
            return Ok(EngineOutcome::Handled((response, Some(tables))));
        }

        tx.commit().await?;
        Ok(EngineOutcome::Handled((response, None)))
    }
}

// ---------------------------------------------------------------------------
// Core Transfer Execution (with deadlock retry & rollback parity capture)
// ---------------------------------------------------------------------------

impl DirectLedgerEngine {
    async fn execute_transfer_with_retry(
        &self,
        auth: &AuthContext,
        req: &SubmitTransferRequest,
        rollback_for_parity: bool,
    ) -> EngineResult<(SubmitTransferResponse, Option<Value>)> {
        // Only `direct` transfers run on Set A fast path (`dispatch` & `receive` -> Oracle, #22 §1).
        if req.transfer_mode != TransferMode::Direct {
            return Ok(EngineOutcome::Fallback(
                FallbackReason::UnsupportedTransferMode,
            ));
        }

        if let Some(reason) = precheck_auth_and_items(
            auth,
            &req.items,
            &["Stock Entry", "Warehouse", "Company"],
        )? {
            return Ok(EngineOutcome::Fallback(reason));
        }

        let client_id = normalize_client_voucher_id(&req.client_voucher_id)?;

        // Check role permissions BEFORE idempotency replay (#53 finding #2a).
        if !auth.is_administrator() && !self.check_transfer_role_permissions(auth).await? {
            return Ok(EngineOutcome::Fallback(
                FallbackReason::RestrictedUserPermissions,
            ));
        }

        let key = idempotency_key("transfer", &client_id, Some(&auth.user))?;
        let fingerprint = transfer_fingerprint(
            &req.source_warehouse,
            &req.target_warehouse,
            req.transfer_mode.as_str(),
            req.outgoing_stock_entry.as_deref(),
            &req.items,
        );

        if !rollback_for_parity
            && let Some(replay) = self
                .try_replay_existing_transfer(&key, &fingerprint, req.printer_type)
                .await?
        {
            return Ok(EngineOutcome::Handled((replay, None)));
        }

        for attempt in 0..=MAX_DEADLOCK_RETRIES {
            match self
                .execute_transfer_once(auth, req, &key, &fingerprint, rollback_for_parity)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(EngineError::Db(err))
                    if attempt < MAX_DEADLOCK_RETRIES && is_retryable_lock_error(&err) =>
                {
                    sleep_deadlock_backoff(attempt).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(EngineError::Deadlock(
            "Exceeded deadlock retries on submit_transfer".to_string(),
        ))
    }

    async fn execute_transfer_once(
        &self,
        auth: &AuthContext,
        req: &SubmitTransferRequest,
        key: &str,
        fingerprint: &str,
        rollback_for_parity: bool,
    ) -> EngineResult<(SubmitTransferResponse, Option<Value>)> {
        // Explicitly set REPEATABLE READ isolation before starting the write tx (#53 finding #3b).
        let mut conn = acquire_repeatable_read_conn(&self.pool).await?;
        let mut tx = conn.begin().await?;

        // 1. Atomic Idempotency Reservation FIRST
        let reserved = reserve_idempotency_key(&mut tx, &auth.user, key, fingerprint).await?;
        if !reserved {
            tx.rollback().await?;
            if let Some(replay) = self
                .wait_and_replay_transfer(key, fingerprint, req.printer_type)
                .await?
            {
                return Ok(EngineOutcome::Handled((replay, None)));
            }
            return Ok(EngineOutcome::Fallback(
                FallbackReason::IdempotencyConflictOrInFlight,
            ));
        }

        // 2. Canonical Item-before-Bin Locks (ASC order; transfers take exclusive FOR UPDATE on items)
        let item_codes = ordered_item_codes(&req.items);
        let src_wh_name = req.source_warehouse.trim();
        let dst_wh_name = req.target_warehouse.trim();
        let bin_pairs = ordered_bin_pairs(&item_codes, &[src_wh_name, dst_wh_name]);

        let locked_item_rows =
            lock_and_load_items(&mut tx, &item_codes, self.lock_protocol, false).await?;
        let locked_bin_rows = lock_and_load_bins(&mut tx, &bin_pairs).await?;

        // 3. Capture Posting DateTime AFTER stock locks
        let singles = load_global_singles(&mut tx, false).await?;
        let posting_dt =
            match capture_site_posting_datetime(&mut tx, singles.time_zone.as_deref()).await? {
                Ok(dt) => dt,
                Err(reason) => {
                    tx.rollback().await?;
                    return Ok(EngineOutcome::Fallback(reason));
                }
            };
        let posting_date = posting_dt.date();
        let posting_time = posting_dt.time();

        // 4. Load Master Data & Guards
        let src_wh = load_warehouse(&mut tx, src_wh_name).await?;
        let dst_wh = load_warehouse(&mut tx, dst_wh_name).await?;
        let Some(ref src_ref) = src_wh else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };
        let Some(global_snap) = load_company_and_env_snapshot(
            &mut tx,
            &src_ref.company,
            posting_date,
            &singles,
            false,
            false,
        )
        .await?
        else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };

        let items_map =
            build_item_snapshots(&mut tx, &locked_item_rows, &src_ref.company, false).await?;
        let (uom_conversions, uom_whole_number) =
            load_uom_metadata(&mut tx, &item_codes, &items_map, &req.items).await?;
        let bins_map =
            build_bin_and_sle_snapshots(&mut tx, &locked_bin_rows, &bin_pairs, posting_dt).await?;

        let gate_snap = TransferGateSnapshot {
            posting_date,
            global: global_snap,
            source_warehouse: src_wh,
            target_warehouse: dst_wh,
            items: items_map,
            uom_conversions,
            uom_whole_number,
            bins: bins_map,
        };

        // 5. Strict Fail-Closed Set A Gate
        let validated_lines = match validate_transfer_set_a(req, &gate_snap) {
            Ok(lines) => lines,
            Err(reason) => {
                tx.rollback().await?;
                return Ok(EngineOutcome::Fallback(reason));
            }
        };

        // 6. Sequential Outgoing -> Incoming Valuation per Row
        let g = &gate_snap.global;
        let src = gate_snap.source_warehouse.as_ref().expect("validated src");
        let dst = gate_snap.target_warehouse.as_ref().expect("validated dst");
        let prec = Some(g.currency_precision);
        let rm = g.rounding_method;

        let mut val_states: BTreeMap<(String, String), WarehouseValuationState> = BTreeMap::new();
        for (pair, bin) in &gate_snap.bins {
            let state = match (
                bin.prev_sle_qty,
                bin.prev_sle_valuation_rate,
                bin.prev_sle_stock_value,
            ) {
                (Some(q), Some(vr), Some(sv)) => WarehouseValuationState::from_prev_sle(
                    q,
                    vr,
                    sv,
                    bin.prev_sle_stock_queue.as_deref(),
                ),
                _ => Ok(WarehouseValuationState {
                    qty_after_transaction: bin.actual_qty,
                    valuation_rate: bin.valuation_rate,
                    stock_value: bin.stock_value,
                    prev_stock_value: bin.stock_value,
                    stock_queue: Vec::new(),
                }),
            };
            match state {
                Ok(s) => {
                    val_states.insert(pair.clone(), s);
                }
                Err(reason) => {
                    tx.rollback().await?;
                    return Ok(EngineOutcome::Fallback(reason));
                }
            }
        }

        let stock_adj_account = g
            .stock_adjustment_account
            .clone()
            .expect("validated stock_adjustment_account");
        let cost_center = g.cost_center.clone().expect("validated cost_center");
        let fiscal_year = g.fiscal_year.clone().expect("validated fiscal_year");
        let src_account = src
            .account
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| g.default_inventory_account.clone())
            .expect("validated src account");
        let dst_account = dst
            .account
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| g.default_inventory_account.clone())
            .expect("validated dst account");

        let mut sed_names = Vec::with_capacity(validated_lines.len());
        let mut sed_data = Vec::with_capacity(validated_lines.len());
        let mut sle_pairs = Vec::with_capacity(validated_lines.len() * 2);
        let mut gl_rows = Vec::with_capacity(validated_lines.len());
        let mut total_outgoing_value = Decimal::ZERO;

        for line in &validated_lines {
            let vctx = ValuationContext {
                valuation_method: line.valuation_method,
                currency_precision: g.currency_precision,
                float_precision: g.float_precision,
                rounding_method: rm,
            };

            // Outgoing leg from source warehouse
            let src_state = val_states
                .get_mut(&(line.item_code.clone(), src.name.clone()))
                .expect("validated src bin");
            let out_sle = match process_outgoing(src_state, line.transfer_qty, vctx) {
                Ok(out) => out,
                Err(reason) => {
                    tx.rollback().await?;
                    return Ok(EngineOutcome::Fallback(reason));
                }
            };

            // ERPNext `get_incoming_rate_from_outward_leg`: exact inward unit rate is
            // `abs(out_sle.stock_value_difference) / transfer_qty`!
            let inward_rate = clean_zero((-out_sle.stock_value_difference) / line.transfer_qty);

            // Incoming leg into target warehouse
            let dst_state = val_states
                .get_mut(&(line.item_code.clone(), dst.name.clone()))
                .expect("validated dst bin");
            let in_sle = match process_incoming(dst_state, line.transfer_qty, inward_rate, vctx) {
                Ok(out) => out,
                Err(reason) => {
                    tx.rollback().await?;
                    return Ok(EngineOutcome::Fallback(reason));
                }
            };

            let basic_rate = out_sle.consumed_unit_rate;
            let basic_amount = clean_zero(flt(line.transfer_qty * basic_rate, prec, rm));
            total_outgoing_value += basic_amount;

            let sed_name = generate_frappe_hash();
            sed_names.push(sed_name.clone());
            sed_data.push((basic_rate, basic_amount));
            sle_pairs.push((line, sed_name.clone(), src.name.clone(), out_sle.clone()));
            sle_pairs.push((line, sed_name, dst.name.clone(), in_sle.clone()));
            gl_rows.push(TransferGlRow {
                out_stock_value_difference: out_sle.stock_value_difference,
                in_stock_value_difference: in_sle.stock_value_difference,
            });
        }

        total_outgoing_value = clean_zero(flt(total_outgoing_value, prec, rm));

        // 7. Build Balanced GL Entries (including any 1-cent Stock Adjustment residual!)
        let year = posting_date.year();
        let ste_prefix = format!("MAT-STE-{year}-");
        let sle_prefix = format!("MAT-SLE-{year}-");
        let gle_prefix = format!("ACC-GLE-{year}-");

        let parity_series_before = if rollback_for_parity {
            Some(read_series_map(&mut tx, &[&ste_prefix, &sle_prefix, &gle_prefix]).await?)
        } else {
            None
        };

        let gl_spec_proto = TransferGlSpec {
            company: g.company.clone(),
            currency: g.company_currency.clone(),
            fiscal_year: fiscal_year.clone(),
            posting_date,
            stock_entry_name: String::new(),
            source_warehouse_account: src_account,
            target_warehouse_account: dst_account,
            stock_adjustment_account: stock_adj_account.clone(),
            cost_center: cost_center.clone(),
            enable_perpetual_inventory: g.enable_perpetual_inventory,
            currency_precision: g.currency_precision,
            rounding_method: rm,
            rows: gl_rows,
        };
        let mut pending_gl = build_transfer_gl(&gl_spec_proto)?;

        // 8. Allocate `tabSeries` ID for Stock Entry ONLY (SLE & GL use 10-char hash + `to_rename = 1`, #78 finding #1D).
        let series_first = allocate_series_batch(&mut tx, &[(&ste_prefix, 1)]).await?;

        let stock_entry_name = format_series_name(&ste_prefix, series_first[&ste_prefix]);

        for g_row in &mut pending_gl {
            g_row.voucher_no = stock_entry_name.clone();
        }

        // 9. Execute Batched Writes
        let se_insert = StockEntryInsert {
            name: stock_entry_name.clone(),
            now: posting_dt,
            user: auth.user.clone(),
            company: g.company.clone(),
            naming_series: "MAT-STE-.YYYY.-".to_string(),
            posting_date,
            posting_time,
            from_warehouse: src.name.clone(),
            to_warehouse: dst.name.clone(),
            total_outgoing_value,
            total_incoming_value: total_outgoing_value,
            value_difference: Decimal::ZERO,
            total_amount: total_outgoing_value,
            letter_head: g.default_letter_head.clone(),
        };
        insert_stock_entry(&mut tx, &se_insert).await?;

        let mut sed_inserts = Vec::with_capacity(validated_lines.len());
        for (i, line) in validated_lines.iter().enumerate() {
            let (basic_rate, basic_amount) = sed_data[i];
            sed_inserts.push(StockEntryDetailInsert {
                name: sed_names[i].clone(),
                parent: stock_entry_name.clone(),
                idx: line.idx,
                barcode: line.barcode.clone(),
                s_warehouse: src.name.clone(),
                t_warehouse: dst.name.clone(),
                item_code: line.item_code.clone(),
                item_name: line.item_name.clone(),
                description: line.description.clone(),
                item_group: line.item_group.clone(),
                qty: line.qty,
                transfer_qty: line.transfer_qty,
                uom: line.uom.clone(),
                stock_uom: line.stock_uom.clone(),
                conversion_factor: line.conversion_factor,
                basic_rate,
                valuation_rate: basic_rate,
                basic_amount,
                amount: basic_amount,
                expense_account: stock_adj_account.clone(),
                cost_center: cost_center.clone(),
            });
        }
        insert_stock_entry_details_batch(&mut tx, posting_dt, &auth.user, &sed_inserts).await?;

        let mut sle_inserts = Vec::with_capacity(sle_pairs.len());
        for (line, sed_name, wh_name, sle_out) in sle_pairs {
            sle_inserts.push(SleInsert {
                name: generate_frappe_hash(),
                item_code: line.item_code.clone(),
                warehouse: wh_name,
                posting_date,
                posting_time,
                posting_datetime: posting_dt,
                voucher_type: "Stock Entry".to_string(),
                voucher_no: stock_entry_name.clone(),
                voucher_detail_no: sed_name,
                actual_qty: sle_out.actual_qty,
                qty_after_transaction: sle_out.qty_after_transaction,
                incoming_rate: sle_out.incoming_rate,
                outgoing_rate: sle_out.outgoing_rate,
                valuation_rate: sle_out.valuation_rate,
                stock_value: sle_out.stock_value,
                stock_value_difference: sle_out.stock_value_difference,
                stock_queue: sle_out.stock_queue_json,
                company: g.company.clone(),
                stock_uom: line.stock_uom.clone(),
                fiscal_year: fiscal_year.clone(),
            });
        }
        insert_sle_batch(&mut tx, posting_dt, &auth.user, &sle_inserts).await?;

        let mut bin_updates = Vec::with_capacity(gate_snap.bins.len());
        for ((item_code, warehouse), bin_before) in &gate_snap.bins {
            let final_state = &val_states[&(item_code.clone(), warehouse.clone())];
            let projected_after =
                compute_projected_qty(final_state.qty_after_transaction, bin_before);
            let stock_uom = gate_snap.items[item_code].stock_uom.clone();
            bin_updates.push(BinUpdate {
                bin_name: bin_before.bin_name.clone(),
                actual_qty: final_state.qty_after_transaction,
                stock_value: final_state.stock_value,
                valuation_rate: final_state.valuation_rate,
                projected_qty: projected_after,
                stock_uom,
            });
        }
        update_bins_batch(&mut tx, posting_dt, &auth.user, &bin_updates).await?;

        let named_gl: Vec<(String, _)> = pending_gl
            .into_iter()
            .map(|e| (generate_frappe_hash(), e))
            .collect();
        insert_gl_batch(&mut tx, posting_dt, &auth.user, &named_gl).await?;

        // Mandatory Profit Summary invalidation (`tabKhitmee Profit Dirty Range`, §3.8)
        record_dirty_range(&mut tx, &g.company, posting_date, "Stock Entry", &stock_entry_name)
            .await?;

        bind_idempotency_reservation(&mut tx, key, "Stock Entry", &stock_entry_name).await?;

        let response = build_transfer_response(
            &stock_entry_name,
            &g.company,
            posting_date,
            &src.name,
            &dst.name,
            req.printer_type,
            &sed_inserts,
        );

        if let Some(series_before) = parity_series_before {
            // Read back ACTUAL MariaDB rows & deltas inside the tx BEFORE rollback (#53 finding #6).
            let tables = read_back_transfer_parity_tables(
                &mut tx,
                &stock_entry_name,
                &g.company,
                &bin_pairs,
                &gate_snap.bins,
                &series_before,
                &[&ste_prefix, &sle_prefix, &gle_prefix],
                key,
            )
            .await?;
            tx.rollback().await?;
            return Ok(EngineOutcome::Handled((response, Some(tables))));
        }

        tx.commit().await?;
        Ok(EngineOutcome::Handled((response, None)))
    }
}

// ---------------------------------------------------------------------------
// Idempotency Replay & Status Endpoints (`get_sale_status`, `list_open_sales`)
// ---------------------------------------------------------------------------

impl DirectLedgerEngine {
    async fn has_sale_posting_request(&self, key: &str) -> Result<bool, EngineError> {
        let sql = format!(
            "SELECT 1 FROM `{TAB_KHITMEE_SALE_POSTING_REQUEST}` WHERE `idempotency_key` = ? LIMIT 1"
        );
        let row = sqlx::query(&sql)
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }

    async fn try_replay_existing_sale(
        &self,
        key: &str,
        fingerprint: &str,
        legacy_fp: &str,
        req: &SubmitSaleRequest,
    ) -> Result<Option<SubmitSaleResponse>, EngineError> {
        let sql = format!(
            "SELECT `reference_doctype`, `reference_name`, `request_fingerprint` \
             FROM `{TAB_KHITMEE_IDEMPOTENCY_LOG}` WHERE `idempotency_key` = ? LIMIT 1"
        );
        let Some(row) = sqlx::query(&sql).bind(key).fetch_optional(&self.pool).await? else {
            return Ok(None);
        };
        let ref_doctype: Option<String> = row.try_get("reference_doctype")?;
        let ref_name: Option<String> = row.try_get("reference_name")?;
        let stored_fp: Option<String> = row.try_get("request_fingerprint")?;
        let Some(doc_name) = ref_name.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if ref_doctype.as_deref() != Some("Sales Invoice") {
            return Err(EngineError::Validation(format!(
                "Unexpected idempotent document type {}",
                ref_doctype.unwrap_or_default()
            )));
        }

        match verify_replay_fingerprint(stored_fp.as_deref(), fingerprint, Some(legacy_fp)) {
            ReplayVerification::Conflict => return Err(replay_conflict_error(key)),
            ReplayVerification::ExactMatch => {}
            ReplayVerification::LegacyMatch => {
                // Verify ordered items/rates match legacy invoice using resolved currency precision (#53 finding #2c).
                let loaded = self.load_sale_response_from_db(&doc_name, req.printer_type).await?;
                if let Some((resp, _docstatus, currency_precision)) = loaded {
                    if !legacy_sale_response_matches(&resp, req, currency_precision) {
                        return Err(replay_conflict_error(key));
                    }
                    return Ok(Some(resp));
                }
                return Ok(None);
            }
        }

        Ok(self
            .load_sale_response_from_db(&doc_name, req.printer_type)
            .await?
            .map(|(resp, _, _)| resp))
    }

    async fn wait_and_replay_sale(
        &self,
        key: &str,
        fingerprint: &str,
        legacy_fp: &str,
        req: &SubmitSaleRequest,
    ) -> Result<Option<SubmitSaleResponse>, EngineError> {
        for _ in 0..10 {
            if let Some(resp) = self
                .try_replay_existing_sale(key, fingerprint, legacy_fp, req)
                .await?
            {
                return Ok(Some(resp));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(None)
    }

    async fn try_replay_existing_transfer(
        &self,
        key: &str,
        fingerprint: &str,
        printer_type: PrinterType,
    ) -> Result<Option<SubmitTransferResponse>, EngineError> {
        let sql = format!(
            "SELECT `reference_doctype`, `reference_name`, `request_fingerprint` \
             FROM `{TAB_KHITMEE_IDEMPOTENCY_LOG}` WHERE `idempotency_key` = ? LIMIT 1"
        );
        let Some(row) = sqlx::query(&sql).bind(key).fetch_optional(&self.pool).await? else {
            return Ok(None);
        };
        let ref_doctype: Option<String> = row.try_get("reference_doctype")?;
        let ref_name: Option<String> = row.try_get("reference_name")?;
        let stored_fp: Option<String> = row.try_get("request_fingerprint")?;
        let Some(doc_name) = ref_name.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if ref_doctype.as_deref() != Some("Stock Entry") {
            return Err(EngineError::Validation(format!(
                "Unexpected idempotent document type {}",
                ref_doctype.unwrap_or_default()
            )));
        }
        if verify_replay_fingerprint(stored_fp.as_deref(), fingerprint, None)
            == ReplayVerification::Conflict
        {
            return Err(replay_conflict_error(key));
        }

        self.load_transfer_response_from_db(&doc_name, printer_type)
            .await
    }

    async fn wait_and_replay_transfer(
        &self,
        key: &str,
        fingerprint: &str,
        printer_type: PrinterType,
    ) -> Result<Option<SubmitTransferResponse>, EngineError> {
        for _ in 0..10 {
            if let Some(resp) = self
                .try_replay_existing_transfer(key, fingerprint, printer_type)
                .await?
            {
                return Ok(Some(resp));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(None)
    }

    /// Load a `Sales Invoice` response along with its `docstatus` and resolved currency precision (#53 findings #2b, #2c).
    async fn load_sale_response_from_db(
        &self,
        invoice_name: &str,
        printer_type: PrinterType,
    ) -> Result<Option<(SubmitSaleResponse, i8, i32)>, EngineError> {
        let si_sql = format!(
            "SELECT `name`, `company`, `posting_date`, `set_warehouse`, `customer`, \
                    `currency`, `rounded_total`, `grand_total`, `docstatus` \
             FROM `{TAB_SALES_INVOICE}` WHERE `name` = ? LIMIT 1"
        );
        let Some(si_row) = sqlx::query(&si_sql)
            .bind(invoice_name)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(None);
        };
        let docstatus: i8 = si_row.try_get("docstatus")?;
        let company: String = si_row.try_get("company")?;
        let posting_date: NaiveDate = si_row.try_get("posting_date")?;
        let warehouse: String = si_row
            .try_get::<Option<String>, _>("set_warehouse")?
            .unwrap_or_default();
        let customer: String = si_row.try_get("customer")?;
        let currency: String = si_row
            .try_get::<Option<String>, _>("currency")?
            .unwrap_or_else(|| "USD".to_string());
        let rounded_total: Decimal = si_row.try_get("rounded_total")?;
        let grand_total: Decimal = si_row.try_get("grand_total")?;
        let payable = if !rounded_total.is_zero() {
            rounded_total
        } else {
            grand_total
        };
        let currency_precision = resolve_currency_precision_pool(&self.pool, &currency).await?;

        let items_sql = format!(
            "SELECT `item_code`, `item_name`, `qty`, `uom`, `rate`, `amount` \
             FROM `{TAB_SALES_INVOICE_ITEM}` WHERE `parent` = ? ORDER BY `idx` ASC"
        );
        let item_rows = sqlx::query(&items_sql)
            .bind(invoice_name)
            .fetch_all(&self.pool)
            .await?;

        let mut resp_items = Vec::with_capacity(item_rows.len());
        let mut receipt_lines = Vec::with_capacity(item_rows.len());
        for r in item_rows {
            let item_code: String = r.try_get("item_code")?;
            let item_name: String = r
                .try_get::<Option<String>, _>("item_name")?
                .unwrap_or_else(|| item_code.clone());
            let qty: Decimal = r.try_get("qty")?;
            let uom: String = r.try_get::<Option<String>, _>("uom")?.unwrap_or_default();
            let rate: Decimal = r.try_get("rate")?;
            let amount: Decimal = r.try_get("amount")?;
            let line_name = if item_name.is_empty() {
                item_code.clone()
            } else {
                item_name.clone()
            };
            receipt_lines.push(json!({
                "name": line_name,
                "qty": decimal_to_clean_f64(qty),
                "rate": python_round_f64(rate, Some(currency_precision)),
                "amount": python_round_f64(amount, Some(currency_precision)),
            }));
            resp_items.push(SaleResponseItem {
                item_code,
                item_name,
                qty: decimal_to_clean_f64(qty),
                uom,
                rate: decimal_to_clean_f64(rate),
                amount: decimal_to_clean_f64(amount),
            });
        }

        let total_f64 = python_round_f64(payable, Some(currency_precision));
        let receipt_payload = json!({
            "printer_type": printer_type.as_str(),
            "voucher_no": invoice_name,
            "title": "Sales Invoice",
            "shop_name": company,
            "date": posting_date.to_string(),
            "party": customer,
            "lines": receipt_lines,
            "total": total_f64,
            "footer": "Thank you",
        });

        Ok(Some((
            SubmitSaleResponse {
                voucher_no: invoice_name.to_string(),
                doctype: "Sales Invoice".to_string(),
                posting_date: posting_date.to_string(),
                warehouse,
                party: customer,
                items: resp_items,
                grand_total: decimal_to_clean_f64(payable),
                receipt_payload,
            },
            docstatus,
            currency_precision,
        )))
    }

    async fn load_transfer_response_from_db(
        &self,
        ste_name: &str,
        printer_type: PrinterType,
    ) -> Result<Option<SubmitTransferResponse>, EngineError> {
        let se_sql = format!(
            "SELECT `name`, `company`, `posting_date`, `from_warehouse`, `to_warehouse` \
             FROM `{TAB_STOCK_ENTRY}` WHERE `name` = ? LIMIT 1"
        );
        let Some(se_row) = sqlx::query(&se_sql)
            .bind(ste_name)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(None);
        };
        let company: String = se_row.try_get("company")?;
        let posting_date: NaiveDate = se_row.try_get("posting_date")?;
        let from_wh: String = se_row.try_get::<Option<String>, _>("from_warehouse")?.unwrap_or_default();
        let to_wh: String = se_row.try_get::<Option<String>, _>("to_warehouse")?.unwrap_or_default();

        let sed_sql = format!(
            "SELECT `item_code`, `item_name`, `qty`, `uom` \
             FROM `{TAB_STOCK_ENTRY_DETAIL}` WHERE `parent` = ? ORDER BY `idx` ASC"
        );
        let sed_rows = sqlx::query(&sed_sql)
            .bind(ste_name)
            .fetch_all(&self.pool)
            .await?;

        let mut items = Vec::with_capacity(sed_rows.len());
        let mut receipt_lines = Vec::with_capacity(sed_rows.len());
        let mut total_qty = Decimal::ZERO;
        let mut uoms = BTreeSet::new();
        for r in sed_rows {
            let item_code: String = r.try_get("item_code")?;
            let item_name: String = r.try_get::<Option<String>, _>("item_name")?.unwrap_or_else(|| item_code.clone());
            let qty: Decimal = r.try_get("qty")?;
            let uom: String = r.try_get::<Option<String>, _>("uom")?.unwrap_or_default();
            total_qty += qty;
            uoms.insert(uom.clone());
            receipt_lines.push(json!({
                "name": if item_name.is_empty() { item_code.clone() } else { item_name.clone() },
                "qty": decimal_to_clean_f64(qty),
                "rate": 0.0,
                "amount": 0.0,
            }));
            items.push(TransferResponseItem {
                item_code,
                item_name,
                qty: decimal_to_clean_f64(qty),
                uom,
            });
        }

        let total_qty_f64 = decimal_to_clean_f64(total_qty);
        let receipt_total = if uoms.len() == 1 && !uoms.iter().next().unwrap().is_empty() {
            Value::from(total_qty_f64)
        } else {
            Value::Null
        };

        let receipt_payload = json!({
            "printer_type": printer_type.as_str(),
            "voucher_no": ste_name,
            "title": "Stock Transfer",
            "shop_name": company,
            "date": posting_date.to_string(),
            "party": to_wh,
            "lines": receipt_lines,
            "total": receipt_total,
            "footer": "",
        });

        Ok(Some(SubmitTransferResponse {
            voucher_no: ste_name.to_string(),
            doctype: "Stock Entry".to_string(),
            posting_date: posting_date.to_string(),
            source_warehouse: from_wh,
            target_warehouse: to_wh,
            items,
            total_qty: total_qty_f64,
            receipt_payload,
        }))
    }

    async fn fetch_sale_status(
        &self,
        auth: &AuthContext,
        client_voucher_id: &str,
    ) -> EngineResult<SaleStatusResponse> {
        if auth.is_guest() || !auth.enabled {
            return Err(EngineError::Permission(
                "An active cashier account is required.".to_string(),
            ));
        }
        if !auth.is_administrator() {
            if auth.is_restricted || auth.has_user_permissions_for("Sales Invoice") {
                return Ok(EngineOutcome::Fallback(
                    FallbackReason::RestrictedUserPermissions,
                ));
            }
            if !check_roles_have_docperms(&self.pool, &auth.roles, &[("Sales Invoice", "read")])
                .await?
            {
                return Ok(EngineOutcome::Fallback(
                    FallbackReason::RestrictedUserPermissions,
                ));
            }
        }
        let client_id = normalize_client_voucher_id(client_voucher_id)?;
        let key = idempotency_key("sale", &client_id, Some(&auth.user))?;

        let req_sql = format!(
            "SELECT `name`, `cashier`, `site`, `client_voucher_id`, `status`, \
                    `accepted_at`, `attempts`, `invoice`, `error_code`, `payload` \
             FROM `{TAB_KHITMEE_SALE_POSTING_REQUEST}` WHERE `idempotency_key` = ? LIMIT 1"
        );
        if let Some(row) = sqlx::query(&req_sql)
            .bind(&key)
            .fetch_optional(&self.pool)
            .await?
        {
            let cashier: String = row.try_get::<Option<String>, _>("cashier")?.unwrap_or_default();
            let site: String = row.try_get::<Option<String>, _>("site")?.unwrap_or_default();
            if cashier != auth.user || site != auth.site {
                return Err(EngineError::NotFound(
                    "No sale was found for this request.".to_string(),
                ));
            }
            let status: String = row.try_get::<Option<String>, _>("status")?.unwrap_or_default();
            let name: String = row.try_get("name")?;
            let cid: String = row
                .try_get::<Option<String>, _>("client_voucher_id")?
                .unwrap_or_else(|| client_id.clone());
            let accepted_at: Option<NaiveDateTime> = row.try_get("accepted_at")?;
            let attempts: i32 = row.try_get("attempts")?;
            let invoice: Option<String> = row.try_get("invoice")?;
            let error_code: Option<String> = row.try_get("error_code")?;
            let payload_str: Option<String> = row.try_get("payload")?;
            let tz = load_site_timezone_pool(&self.pool).await?;
            let now = match capture_site_now_pool(&self.pool, tz.as_deref()).await? {
                Ok(dt) => dt,
                Err(reason) => return Ok(EngineOutcome::Fallback(reason)),
            };

            let pending_age = accepted_at.map(|at| (now - at).num_seconds().max(0));
            let mut resp = SaleStatusResponse {
                client_voucher_id: cid.clone(),
                request_id: Some(name),
                status: status.clone(),
                accepted_at: accepted_at.map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()),
                pending_age_seconds: pending_age,
                attempts,
                status_url: format_status_url(&cid),
                voucher_no: None,
                receipt: None,
                error: None,
            };

            if status == "posted"
                && let Some(inv_name) = invoice.filter(|s| !s.is_empty())
            {
                let printer = payload_str
                    .as_deref()
                    .and_then(|p| serde_json::from_str::<Value>(p).ok())
                    .and_then(|v| {
                        v.get("printer_type")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .and_then(|s| PrinterType::from_wire_str(&s).ok())
                    .unwrap_or(PrinterType::Voucher);
                if let Some((sale_resp, docstatus, _)) =
                    self.load_sale_response_from_db(&inv_name, printer).await?
                {
                    if docstatus != 1 {
                        return Err(EngineError::Validation(
                            "The posted invoice is no longer submitted. Ask a supervisor to review the sale."
                                .to_string(),
                        ));
                    }
                    resp.voucher_no = Some(inv_name);
                    resp.receipt = Some(sale_resp);
                } else {
                    return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                        "posted_invoice_missing".to_string(),
                    )));
                }
            } else if status == "failed" || status == "needs_review" {
                resp.error = Some(sale_posting_failure_json(error_code.as_deref()));
            }
            return Ok(EngineOutcome::Handled(resp));
        }

        // Fall back to synchronous `tabKhitmee Idempotency Log` lookup (only when docstatus == 1!)
        let idem_sql = format!(
            "SELECT `reference_doctype`, `reference_name` \
             FROM `{TAB_KHITMEE_IDEMPOTENCY_LOG}` WHERE `idempotency_key` = ? LIMIT 1"
        );
        if let Some(row) = sqlx::query(&idem_sql)
            .bind(&key)
            .fetch_optional(&self.pool)
            .await?
        {
            let dt: Option<String> = row.try_get("reference_doctype")?;
            let name: Option<String> = row.try_get("reference_name")?;
            if dt.as_deref() == Some("Sales Invoice")
                && let Some(inv_name) = name.filter(|s| !s.is_empty())
                && let Some((sale_resp, docstatus, _)) = self
                    .load_sale_response_from_db(&inv_name, PrinterType::Voucher)
                    .await?
                && docstatus == 1
            {
                return Ok(EngineOutcome::Handled(SaleStatusResponse {
                    client_voucher_id: client_id.clone(),
                    request_id: None,
                    status: "posted".to_string(),
                    accepted_at: None,
                    pending_age_seconds: None,
                    attempts: 0,
                    status_url: format_status_url(&client_id),
                    voucher_no: Some(inv_name),
                    receipt: Some(sale_resp),
                    error: None,
                }));
            }
        }

        Err(EngineError::NotFound(
            "No sale was found for this request.".to_string(),
        ))
    }

    async fn fetch_open_sales(
        &self,
        auth: &AuthContext,
    ) -> EngineResult<Vec<SaleStatusResponse>> {
        if auth.is_guest() || !auth.enabled {
            return Err(EngineError::Permission(
                "An active cashier account is required.".to_string(),
            ));
        }
        let sql = format!(
            "SELECT `name`, `client_voucher_id`, `status`, `accepted_at`, `attempts`, `error_code` \
             FROM `{TAB_KHITMEE_SALE_POSTING_REQUEST}` \
             WHERE `cashier` = ? AND `site` = ? \
               AND `status` IN ('pending', 'posting', 'failed', 'needs_review') \
             ORDER BY `acceptance_sequence` DESC LIMIT 20"
        );
        let rows = sqlx::query(&sql)
            .bind(&auth.user)
            .bind(&auth.site)
            .fetch_all(&self.pool)
            .await?;
        let tz = load_site_timezone_pool(&self.pool).await?;
        let now = match capture_site_now_pool(&self.pool, tz.as_deref()).await? {
            Ok(dt) => dt,
            Err(reason) => return Ok(EngineOutcome::Fallback(reason)),
        };

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let name: String = row.try_get("name")?;
            let cid: String = row.try_get::<Option<String>, _>("client_voucher_id")?.unwrap_or_default();
            let status: String = row.try_get::<Option<String>, _>("status")?.unwrap_or_default();
            let accepted_at: Option<NaiveDateTime> = row.try_get("accepted_at")?;
            let attempts: i32 = row.try_get("attempts")?;
            let error_code: Option<String> = row.try_get("error_code")?;
            let err_val = if status == "failed" || status == "needs_review" {
                Some(sale_posting_failure_json(error_code.as_deref()))
            } else {
                None
            };
            out.push(SaleStatusResponse {
                client_voucher_id: cid.clone(),
                request_id: Some(name),
                status,
                accepted_at: accepted_at.map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()),
                pending_age_seconds: accepted_at.map(|at| (now - at).num_seconds().max(0)),
                attempts,
                status_url: format_status_url(&cid),
                voucher_no: None,
                receipt: None,
                error: err_val,
            });
        }
        Ok(EngineOutcome::Handled(out))
    }

    async fn check_sale_role_permissions(
        &self,
        auth: &AuthContext,
        override_rate: bool,
        has_payment_mode: bool,
    ) -> Result<bool, EngineError> {
        let mut required: Vec<(&str, &str)> = vec![
            ("Sales Invoice", "create"),
            ("Sales Invoice", "submit"),
            ("Sales Invoice", "read"),
            ("Item", "read"),
            ("Warehouse", "read"),
            ("Customer", "read"),
            ("Price List", "read"),
        ];
        if override_rate {
            required.push(("Sales Invoice", "write"));
        }
        if has_payment_mode {
            required.push(("Mode of Payment", "read"));
        }
        check_roles_have_docperms(&self.pool, &auth.roles, &required).await
    }

    async fn check_transfer_role_permissions(&self, auth: &AuthContext) -> Result<bool, EngineError> {
        let required = [
            ("Stock Entry", "create"),
            ("Stock Entry", "submit"),
            ("Stock Entry", "read"),
            ("Item", "read"),
            ("Warehouse", "read"),
        ];
        check_roles_have_docperms(&self.pool, &auth.roles, &required).await
    }
}

// ---------------------------------------------------------------------------
// Batched Snapshot Loaders (inside active REPEATABLE READ tx)
// ---------------------------------------------------------------------------

struct SinglesSnapshot {
    rounding_method: RoundingMethod,
    currency_precision_setting: Option<i32>,
    float_precision_setting: Option<i32>,
    profit_day_currency_precision: i32,
    profit_day_float_precision: i32,
    time_zone: Option<String>,
    disable_rounded_total: bool,
    allow_negative_stock: bool,
    auto_insert_price_list_rate_if_missing: bool,
    stock_frozen_upto: Option<NaiveDate>,
    acc_frozen_upto: Option<NaiveDate>,
}

async fn load_global_singles(
    tx: &mut Transaction<'_, MySql>,
    lock_share_negative_stock: bool,
) -> Result<SinglesSnapshot, EngineError> {
    let lock_suffix = if lock_share_negative_stock {
        " LOCK IN SHARE MODE"
    } else {
        ""
    };
    let sql = format!(
        "SELECT `doctype`, `field`, `value` FROM `{TAB_SINGLES}` \
         WHERE (`doctype` = 'System Settings' AND `field` IN ('rounding_method', 'currency_precision', 'float_precision', 'time_zone')) \
            OR (`doctype` = 'Global Defaults' AND `field` IN ('disable_rounded_total')) \
            OR (`doctype` = 'Stock Settings' AND `field` IN ('allow_negative_stock', 'stock_frozen_upto', 'auto_insert_price_list_rate_if_missing')) \
            OR (`doctype` = 'Accounts Settings' AND `field` IN ('acc_frozen_upto')){lock_suffix}"
    );
    let rows = sqlx::query(&sql).fetch_all(&mut **tx).await?;
    let mut map: BTreeMap<(String, String), String> = BTreeMap::new();
    for r in rows {
        let dt: String = r.try_get("doctype")?;
        let f: String = r.try_get("field")?;
        let v: Option<String> = r.try_get("value")?;
        if let Some(val) = v {
            map.insert((dt, f), val);
        }
    }

    // Also read `tabDefaultValue` defaults for `tabKhitmee Profit Day State` flags (matching `store.py::current_day_flags`).
    let def_rows = sqlx::query(
        "SELECT `defkey`, `defvalue` FROM `tabDefaultValue` \
         WHERE `parent` = '__default' AND `defkey` IN ('currency_precision', 'float_precision', 'rounding_method')",
    )
    .fetch_all(&mut **tx)
    .await?;
    let mut def_map: BTreeMap<String, String> = BTreeMap::new();
    for r in def_rows {
        let k: String = r.try_get("defkey")?;
        let v: Option<String> = r.try_get("defvalue")?;
        if let Some(val) = v {
            def_map.insert(k, val);
        }
    }

    let get_s = |dt: &str, f: &str| map.get(&(dt.to_string(), f.to_string())).map(String::as_str);
    let parse_opt_i32 = |opt: Option<&str>| opt.and_then(|s| s.trim().parse::<i32>().ok());
    let parse_bool = |opt: Option<&str>| opt.is_some_and(|s| matches!(s.trim(), "1" | "true" | "True"));
    let parse_date = |opt: Option<&str>| {
        opt.map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| NaiveDate::parse_from_str(&s[..s.len().min(10)], "%Y-%m-%d").ok())
    };

    let rounding_method = RoundingMethod::from_erpnext_str(
        get_s("System Settings", "rounding_method")
            .or_else(|| def_map.get("rounding_method").map(String::as_str)),
    );
    let profit_day_currency_precision = def_map
        .get("currency_precision")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(3);
    let profit_day_float_precision = def_map
        .get("float_precision")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(2);

    Ok(SinglesSnapshot {
        rounding_method,
        currency_precision_setting: parse_opt_i32(get_s("System Settings", "currency_precision")),
        float_precision_setting: parse_opt_i32(get_s("System Settings", "float_precision")),
        profit_day_currency_precision,
        profit_day_float_precision,
        time_zone: get_s("System Settings", "time_zone")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        disable_rounded_total: parse_bool(get_s("Global Defaults", "disable_rounded_total")),
        allow_negative_stock: parse_bool(get_s("Stock Settings", "allow_negative_stock")),
        auto_insert_price_list_rate_if_missing: parse_bool(get_s(
            "Stock Settings",
            "auto_insert_price_list_rate_if_missing",
        )),
        stock_frozen_upto: parse_date(get_s("Stock Settings", "stock_frozen_upto")),
        acc_frozen_upto: parse_date(get_s("Accounts Settings", "acc_frozen_upto")),
    })
}

async fn load_warehouse(
    tx: &mut Transaction<'_, MySql>,
    warehouse: &str,
) -> Result<Option<WarehouseSnapshot>, EngineError> {
    let sql = format!(
        "SELECT `name`, `company`, `is_group`, `disabled`, `account`, `warehouse_type` \
         FROM `{TAB_WAREHOUSE}` WHERE `name` = ? LIMIT 1"
    );
    let Some(r) = sqlx::query(&sql)
        .bind(warehouse)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(WarehouseSnapshot {
        name: r.try_get("name")?,
        company: r.try_get::<Option<String>, _>("company")?.unwrap_or_default(),
        is_group: r.try_get::<i8, _>("is_group")? != 0,
        disabled: r.try_get::<i8, _>("disabled")? != 0,
        account: r.try_get("account")?,
        warehouse_type: r.try_get("warehouse_type")?,
    }))
}

async fn load_company_and_env_snapshot(
    tx: &mut Transaction<'_, MySql>,
    company: &str,
    posting_date: NaiveDate,
    singles: &SinglesSnapshot,
    lock_share_company: bool,
    check_sale_guards: bool,
) -> Result<Option<GlobalAndCompanySnapshot>, EngineError> {
    let lock_suffix = if lock_share_company {
        " LOCK IN SHARE MODE"
    } else {
        ""
    };
    let co_sql = format!(
        "SELECT `name`, `default_currency`, `default_receivable_account`, `default_income_account`, \
                `default_expense_account`, `default_inventory_account`, `stock_adjustment_account`, \
                `round_off_account`, `round_off_cost_center`, `cost_center`, \
                `enable_perpetual_inventory`, `valuation_method`, `default_letter_head` \
         FROM `{TAB_COMPANY}` WHERE `name` = ? LIMIT 1{lock_suffix}"
    );
    let Some(co) = sqlx::query(&co_sql)
        .bind(company)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };

    let company_currency: String = co
        .try_get::<Option<String>, _>("default_currency")?
        .unwrap_or_else(|| "USD".to_string());

    // Currency fraction & default currency precision (from `tabCurrency.number_format` when System Settings is blank).
    let cur_row = sqlx::query(
        "SELECT `smallest_currency_fraction_value`, `number_format` FROM `tabCurrency` WHERE `name` = ? LIMIT 1",
    )
    .bind(&company_currency)
    .fetch_optional(&mut **tx)
    .await?;
    let (smallest_fraction, currency_fmt_prec) = match cur_row {
        Some(r) => {
            let frac: Decimal = r.try_get("smallest_currency_fraction_value")?;
            let fmt: Option<String> = r.try_get("number_format")?;
            (frac, precision_from_number_format(fmt.as_deref()))
        }
        None => (Decimal::new(1, 2), 2),
    };
    let currency_precision = singles.currency_precision_setting.unwrap_or(currency_fmt_prec);
    let float_precision = singles.float_precision_setting.unwrap_or(3);

    // Fiscal year + accounting dimensions + naming series customization + optional sale guards in ONE query!
    let target_doctype = if check_sale_guards {
        "Sales Invoice"
    } else {
        "Stock Entry"
    };
    let guard_sql = format!(
        "SELECT \
            (SELECT fy.`name` FROM `{TAB_FISCAL_YEAR}` AS fy \
             LEFT JOIN `{TAB_FISCAL_YEAR_COMPANY}` AS fyc ON fyc.`parent` = fy.`name` \
             WHERE fy.`disabled` = 0 AND fy.`year_start_date` <= ? AND fy.`year_end_date` >= ? \
               AND (fyc.`company` IS NULL OR fyc.`company` = ?) \
             ORDER BY (fyc.`company` = ?) DESC, fy.`name` ASC LIMIT 1) AS fiscal_year, \
            EXISTS(SELECT 1 FROM `tabAccounting Dimension` WHERE `disabled` = 0 LIMIT 1) AS has_dims, \
            EXISTS(SELECT 1 FROM `{TAB_PRICING_RULE}` WHERE `disable` = 0 LIMIT 1) AS has_pr, \
            EXISTS(SELECT 1 FROM `tabSales Taxes and Charges Template` \
                   WHERE `company` = ? AND `is_default` = 1 AND `disabled` = 0 LIMIT 1) AS has_tax_tpl, \
            (EXISTS(SELECT 1 FROM `tabProperty Setter` \
                    WHERE `doc_type` = ? AND `field_name` = 'naming_series' AND `property` = 'default' LIMIT 1) \
             OR EXISTS(SELECT 1 FROM `tabDocument Naming Rule` \
                       WHERE `document_type` = ? AND `disabled` = 0 LIMIT 1)) AS has_custom_naming"
    );
    let g_row = sqlx::query(&guard_sql)
        .bind(posting_date)
        .bind(posting_date)
        .bind(company)
        .bind(company)
        .bind(company)
        .bind(target_doctype)
        .bind(target_doctype)
        .fetch_one(&mut **tx)
        .await?;

    let fiscal_year: Option<String> = g_row.try_get("fiscal_year")?;
    let has_dims: i64 = g_row.try_get("has_dims")?;
    let has_pr: i64 = g_row.try_get("has_pr")?;
    let has_tax_tpl: i64 = g_row.try_get("has_tax_tpl")?;
    let has_custom_naming: i64 = g_row.try_get("has_custom_naming")?;

    Ok(Some(GlobalAndCompanySnapshot {
        company: company.to_string(),
        company_currency,
        company_valuation_method: co.try_get("valuation_method")?,
        enable_perpetual_inventory: co.try_get::<i8, _>("enable_perpetual_inventory")? != 0,
        default_receivable_account: co.try_get("default_receivable_account")?,
        default_income_account: co.try_get("default_income_account")?,
        default_expense_account: co.try_get("default_expense_account")?,
        default_inventory_account: co.try_get("default_inventory_account")?,
        stock_adjustment_account: co.try_get("stock_adjustment_account")?,
        round_off_account: co.try_get("round_off_account")?,
        round_off_cost_center: co.try_get("round_off_cost_center")?,
        cost_center: co.try_get("cost_center")?,
        default_letter_head: co.try_get("default_letter_head")?,
        allow_negative_stock: singles.allow_negative_stock,
        auto_insert_price_list_rate_if_missing: singles.auto_insert_price_list_rate_if_missing,
        disable_rounded_total: singles.disable_rounded_total,
        smallest_currency_fraction_value: smallest_fraction,
        currency_precision,
        float_precision,
        profit_day_currency_precision: singles.profit_day_currency_precision,
        profit_day_float_precision: singles.profit_day_float_precision,
        rounding_method: singles.rounding_method,
        acc_frozen_upto: singles.acc_frozen_upto,
        stock_frozen_upto: singles.stock_frozen_upto,
        fiscal_year,
        active_pricing_rules_exist: check_sale_guards && has_pr != 0,
        active_accounting_dimensions_exist: has_dims != 0,
        default_sales_tax_template_exists: check_sale_guards && has_tax_tpl != 0,
        naming_series_customized: has_custom_naming != 0,
    }))
}

async fn load_customer(
    tx: &mut Transaction<'_, MySql>,
    customer: &str,
    company: &str,
) -> Result<Option<CustomerSnapshot>, EngineError> {
    let sql = format!(
        "SELECT c.`name`, c.`customer_name`, c.`customer_group`, c.`territory`, \
                c.`default_currency`, c.`disabled`, c.`is_frozen`, c.`is_internal_customer`, \
                c.`represents_company`, c.`loyalty_program`, c.`payment_terms`, \
                c.`default_sales_partner`, c.`tax_category`, \
                EXISTS(SELECT 1 FROM `tabCustomer Credit Limit` cl \
                       WHERE cl.`parent` = c.`name` AND cl.`company` = ? AND cl.`credit_limit` > 0 LIMIT 1) AS has_credit_limit, \
                EXISTS(SELECT 1 FROM `tabParty Account` pa \
                       WHERE pa.`parent` = c.`name` AND pa.`parenttype` = 'Customer' AND pa.`company` = ? LIMIT 1) AS has_party_acct \
         FROM `{TAB_CUSTOMER}` AS c WHERE c.`name` = ? LIMIT 1"
    );
    let Some(r) = sqlx::query(&sql)
        .bind(company)
        .bind(company)
        .bind(customer)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    let name: String = r.try_get("name")?;
    let customer_name: String = r
        .try_get::<Option<String>, _>("customer_name")?
        .unwrap_or_else(|| name.clone());
    Ok(Some(CustomerSnapshot {
        name,
        customer_name,
        customer_group: r.try_get("customer_group")?,
        territory: r.try_get("territory")?,
        default_currency: r.try_get("default_currency")?,
        disabled: r.try_get::<i8, _>("disabled")? != 0,
        is_frozen: r.try_get::<i8, _>("is_frozen")? != 0,
        is_internal_customer: r.try_get::<i8, _>("is_internal_customer")? != 0,
        represents_company: r.try_get("represents_company")?,
        loyalty_program: r.try_get("loyalty_program")?,
        payment_terms: r.try_get("payment_terms")?,
        default_sales_partner: r.try_get("default_sales_partner")?,
        tax_category: r.try_get("tax_category")?,
        has_credit_limit: r.try_get::<i64, _>("has_credit_limit")? != 0,
        has_party_account_override: r.try_get::<i64, _>("has_party_acct")? != 0,
    }))
}

async fn load_price_list(
    tx: &mut Transaction<'_, MySql>,
    price_list: &str,
) -> Result<Option<PriceListSnapshot>, EngineError> {
    let sql = format!(
        "SELECT `name`, `selling`, `enabled`, `currency` FROM `{TAB_PRICE_LIST}` WHERE `name` = ? LIMIT 1"
    );
    let Some(r) = sqlx::query(&sql)
        .bind(price_list)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(PriceListSnapshot {
        name: r.try_get("name")?,
        selling: r.try_get::<i8, _>("selling")? != 0,
        enabled: r.try_get::<i8, _>("enabled")? != 0,
        currency: r.try_get("currency")?,
    }))
}

async fn load_mode_of_payment(
    tx: &mut Transaction<'_, MySql>,
    mop: &str,
    company: &str,
) -> Result<Option<ModeOfPaymentSnapshot>, EngineError> {
    let sql = format!(
        "SELECT m.`name`, m.`enabled`, m.`type`, ma.`default_account`, a.`account_currency` \
         FROM `{TAB_MODE_OF_PAYMENT}` AS m \
         LEFT JOIN `{TAB_MODE_OF_PAYMENT_ACCOUNT}` AS ma \
           ON ma.`parent` = m.`name` AND ma.`company` = ? \
         LEFT JOIN `{TAB_ACCOUNT}` AS a ON a.`name` = ma.`default_account` \
         WHERE m.`name` = ? LIMIT 1"
    );
    let Some(r) = sqlx::query(&sql)
        .bind(company)
        .bind(mop)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(ModeOfPaymentSnapshot {
        name: r.try_get("name")?,
        enabled: r.try_get::<i8, _>("enabled")? != 0,
        payment_type: r.try_get("type")?,
        default_account: r.try_get("default_account")?,
        account_currency: r.try_get("account_currency")?,
    }))
}

async fn build_item_snapshots(
    tx: &mut Transaction<'_, MySql>,
    locked_rows: &[sqlx::mysql::MySqlRow],
    company: &str,
    load_sale_guards: bool,
) -> Result<BTreeMap<String, ItemSnapshot>, EngineError> {
    let mut map = BTreeMap::new();
    let mut item_codes = Vec::with_capacity(locked_rows.len());
    let mut group_and_brand_parents: BTreeSet<String> = BTreeSet::new();

    for r in locked_rows {
        let name: String = r.try_get("name")?;
        let item_code: String = r
            .try_get::<Option<String>, _>("item_code")?
            .unwrap_or_else(|| name.clone());
        let item_name: String = r
            .try_get::<Option<String>, _>("item_name")?
            .unwrap_or_else(|| item_code.clone());
        let item_group: Option<String> = r.try_get("item_group")?;
        let brand: Option<String> = r.try_get("brand")?;
        if let Some(ref ig) = item_group
            && !ig.is_empty()
        {
            group_and_brand_parents.insert(ig.clone());
        }
        if let Some(ref b) = brand
            && !b.is_empty()
        {
            group_and_brand_parents.insert(b.clone());
        }
        item_codes.push(name.clone());
        map.insert(
            name.clone(),
            ItemSnapshot {
                name,
                item_code,
                item_name,
                description: r.try_get("description")?,
                item_group,
                brand,
                stock_uom: r
                    .try_get::<Option<String>, _>("stock_uom")?
                    .unwrap_or_else(|| "Nos".to_string()),
                disabled: r.try_get::<i8, _>("disabled")? != 0,
                has_variants: r.try_get::<i8, _>("has_variants")? != 0,
                is_stock_item: r.try_get::<i8, _>("is_stock_item")? != 0,
                is_sales_item: r.try_get::<i8, _>("is_sales_item")? != 0,
                is_fixed_asset: r.try_get::<i8, _>("is_fixed_asset")? != 0,
                has_serial_no: r.try_get::<i8, _>("has_serial_no")? != 0,
                has_batch_no: r.try_get::<i8, _>("has_batch_no")? != 0,
                allow_negative_stock: r.try_get::<i8, _>("allow_negative_stock")? != 0,
                enable_deferred_revenue: r.try_get::<i8, _>("enable_deferred_revenue")? != 0,
                valuation_method: r.try_get("valuation_method")?,
                grant_commission: r.try_get::<i8, _>("grant_commission")? != 0,
                barcode: None,
                income_account_override: None,
                expense_account_override: None,
                selling_cost_center_override: None,
                has_group_or_brand_default_override: false,
                has_item_tax_template: false,
                is_product_bundle: false,
            },
        );
    }

    if item_codes.is_empty() {
        return Ok(map);
    }

    // Batched first barcode lookup
    for chunk in item_codes.chunks(LOCK_BATCH_SIZE) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `parent`, MIN(`barcode`) AS barcode FROM `{TAB_ITEM_BARCODE}` \
             WHERE `parentfield` = 'barcodes' AND `parent` IN ("
        ));
        let mut sep = qb.separated(", ");
        for code in chunk {
            sep.push_bind(code);
        }
        qb.push(") GROUP BY `parent`");
        for r in qb.build().fetch_all(&mut **tx).await? {
            let parent: String = r.try_get("parent")?;
            let bc: Option<String> = r.try_get("barcode")?;
            if let Some(item) = map.get_mut(&parent) {
                item.barcode = bc;
            }
        }
    }

    if !load_sale_guards {
        return Ok(map);
    }

    // Batched Item Defaults + Product Bundles + Item Taxes
    for chunk in item_codes.chunks(LOCK_BATCH_SIZE) {
        // Item Defaults (for Item)
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `parent`, `income_account`, `expense_account`, `selling_cost_center` \
             FROM `{TAB_ITEM_DEFAULT}` WHERE `company` = "
        ));
        qb.push_bind(company);
        qb.push(" AND `parenttype` = 'Item' AND `parent` IN (");
        let mut sep = qb.separated(", ");
        for code in chunk {
            sep.push_bind(code);
        }
        qb.push(")");
        for r in qb.build().fetch_all(&mut **tx).await? {
            let parent: String = r.try_get("parent")?;
            if let Some(item) = map.get_mut(&parent) {
                item.income_account_override = r.try_get("income_account")?;
                item.expense_account_override = r.try_get("expense_account")?;
                item.selling_cost_center_override = r.try_get("selling_cost_center")?;
            }
        }

        // Product Bundles
        let mut pb_qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `new_item_code` FROM `{TAB_PRODUCT_BUNDLE}` \
             WHERE `disabled` = 0 AND `new_item_code` IN ("
        ));
        let mut sep = pb_qb.separated(", ");
        for code in chunk {
            sep.push_bind(code);
        }
        pb_qb.push(")");
        for r in pb_qb.build().fetch_all(&mut **tx).await? {
            let code: String = r.try_get("new_item_code")?;
            if let Some(item) = map.get_mut(&code) {
                item.is_product_bundle = true;
            }
        }

        // Item Tax templates
        let mut tx_qb = QueryBuilder::<MySql>::new(
            "SELECT DISTINCT `parent` FROM `tabItem Tax` WHERE `parent` IN (",
        );
        let mut sep = tx_qb.separated(", ");
        for code in chunk {
            sep.push_bind(code);
        }
        tx_qb.push(")");
        for r in tx_qb.build().fetch_all(&mut **tx).await? {
            let parent: String = r.try_get("parent")?;
            if let Some(item) = map.get_mut(&parent) {
                item.has_item_tax_template = true;
            }
        }
    }

    // Check if any Item Group or Brand has `tabItem Default` overrides for this company (#22 §1)
    if !group_and_brand_parents.is_empty() {
        let parents: Vec<String> = group_and_brand_parents.into_iter().collect();
        let mut overridden: BTreeSet<String> = BTreeSet::new();
        for chunk in parents.chunks(LOCK_BATCH_SIZE) {
            let mut qb = QueryBuilder::<MySql>::new(format!(
                "SELECT DISTINCT `parent` FROM `{TAB_ITEM_DEFAULT}` \
                 WHERE `company` = "
            ));
            qb.push_bind(company);
            qb.push(
                " AND `parenttype` IN ('Item Group', 'Brand') \
                  AND (`income_account` IS NOT NULL AND `income_account` <> '' \
                    OR `expense_account` IS NOT NULL AND `expense_account` <> '' \
                    OR `selling_cost_center` IS NOT NULL AND `selling_cost_center` <> '') \
                  AND `parent` IN (",
            );
            let mut sep = qb.separated(", ");
            for p in chunk {
                sep.push_bind(p);
            }
            qb.push(")");
            for r in qb.build().fetch_all(&mut **tx).await? {
                let p: String = r.try_get("parent")?;
                overridden.insert(p);
            }
        }
        if !overridden.is_empty() {
            for item in map.values_mut() {
                if item
                    .item_group
                    .as_deref()
                    .is_some_and(|ig| overridden.contains(ig))
                    || item
                        .brand
                        .as_deref()
                        .is_some_and(|b| overridden.contains(b))
                {
                    item.has_group_or_brand_default_override = true;
                }
            }
        }
    }

    Ok(map)
}

async fn load_uom_metadata(
    tx: &mut Transaction<'_, MySql>,
    item_codes: &[String],
    items_map: &BTreeMap<String, ItemSnapshot>,
    req_items: &[khitmee_proto::wire::VoucherItemInput],
) -> Result<(BTreeMap<(String, String), Decimal>, BTreeMap<String, bool>), EngineError> {
    let mut conversions = BTreeMap::new();
    let mut whole_flags = BTreeMap::new();

    let mut needed_uoms: BTreeSet<String> = BTreeSet::new();
    let mut needs_conversion_lookup = false;
    for row in req_items {
        let code = row.item_code.trim();
        if let Some(item) = items_map.get(code) {
            needed_uoms.insert(item.stock_uom.clone());
            if let Some(req_uom) = row.uom.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                needed_uoms.insert(req_uom.to_string());
                if req_uom != item.stock_uom {
                    needs_conversion_lookup = true;
                }
            }
        }
    }

    if needs_conversion_lookup && !item_codes.is_empty() {
        for chunk in item_codes.chunks(LOCK_BATCH_SIZE) {
            let mut qb = QueryBuilder::<MySql>::new(format!(
                "SELECT `parent`, `uom`, `conversion_factor` FROM `{TAB_UOM_CONVERSION_DETAIL}` \
                 WHERE `parent` IN ("
            ));
            let mut sep = qb.separated(", ");
            for code in chunk {
                sep.push_bind(code);
            }
            qb.push(")");
            for r in qb.build().fetch_all(&mut **tx).await? {
                let parent: String = r.try_get("parent")?;
                let uom: String = r.try_get("uom")?;
                let cf: Decimal = r.try_get("conversion_factor")?;
                conversions.insert((parent, uom), cf);
            }
        }
    }

    if !needed_uoms.is_empty() {
        let uom_list: Vec<String> = needed_uoms.into_iter().collect();
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `name`, `must_be_whole_number` FROM `{TAB_UOM}` WHERE `name` IN ("
        ));
        let mut sep = qb.separated(", ");
        for u in &uom_list {
            sep.push_bind(u);
        }
        qb.push(")");
        for r in qb.build().fetch_all(&mut **tx).await? {
            let name: String = r.try_get("name")?;
            let whole: i8 = r.try_get("must_be_whole_number")?;
            whole_flags.insert(name, whole != 0);
        }
    }

    Ok((conversions, whole_flags))
}

async fn load_item_prices(
    tx: &mut Transaction<'_, MySql>,
    item_codes: &[String],
    price_list: &str,
    customer: &str,
    posting_date: NaiveDate,
) -> Result<Vec<ItemPriceCandidate>, EngineError> {
    if item_codes.is_empty() {
        return Ok(Vec::new());
    }
    let mut prices = Vec::new();
    for chunk in item_codes.chunks(LOCK_BATCH_SIZE) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `item_code`, `uom`, `customer`, `packing_unit`, `price_list_rate` \
             FROM `{TAB_ITEM_PRICE}` WHERE `price_list` = "
        ));
        qb.push_bind(price_list);
        qb.push(" AND `selling` = 1 AND `item_code` IN (");
        let mut sep = qb.separated(", ");
        for code in chunk {
            sep.push_bind(code);
        }
        qb.push(") AND (`valid_from` IS NULL OR `valid_from` <= ");
        qb.push_bind(posting_date);
        qb.push(") AND (`valid_upto` IS NULL OR `valid_upto` >= ");
        qb.push_bind(posting_date);
        qb.push(") AND (`batch_no` IS NULL OR `batch_no` = '') AND (`customer` IS NULL OR `customer` = '' OR `customer` = ");
        qb.push_bind(customer);
        qb.push(") ORDER BY `modified` DESC");

        for r in qb.build().fetch_all(&mut **tx).await? {
            prices.push(ItemPriceCandidate {
                item_code: r.try_get("item_code")?,
                uom: r.try_get("uom")?,
                customer: r.try_get("customer")?,
                packing_unit: r.try_get("packing_unit")?,
                price_list_rate: r.try_get("price_list_rate")?,
            });
        }
    }
    Ok(prices)
}

async fn build_bin_and_sle_snapshots(
    tx: &mut Transaction<'_, MySql>,
    locked_bins: &[sqlx::mysql::MySqlRow],
    ordered_pairs: &[(String, String)],
    posting_dt: NaiveDateTime,
) -> Result<BTreeMap<(String, String), BinAndSleSnapshot>, EngineError> {
    let mut map = BTreeMap::new();
    for r in locked_bins {
        let item_code: String = r.try_get("item_code")?;
        let warehouse: String = r.try_get("warehouse")?;
        map.insert(
            (item_code, warehouse),
            BinAndSleSnapshot {
                bin_name: r.try_get("name")?,
                actual_qty: r.try_get("actual_qty")?,
                ordered_qty: r.try_get("ordered_qty")?,
                indented_qty: r.try_get("indented_qty")?,
                planned_qty: r.try_get("planned_qty")?,
                reserved_qty: r.try_get("reserved_qty")?,
                reserved_qty_for_production: r.try_get("reserved_qty_for_production")?,
                reserved_qty_for_sub_contract: r.try_get("reserved_qty_for_sub_contract")?,
                reserved_qty_for_production_plan: r.try_get("reserved_qty_for_production_plan")?,
                valuation_rate: r.try_get("valuation_rate")?,
                stock_value: r.try_get("stock_value")?,
                prev_sle_qty: None,
                prev_sle_valuation_rate: None,
                prev_sle_stock_value: None,
                prev_sle_stock_queue: None,
                has_future_sle: false,
                has_active_stock_reservation: false,
                has_adjustment_sle: false,
            },
        );
    }

    if ordered_pairs.is_empty() {
        return Ok(map);
    }

    // 1. Single indexed `UNION ALL` latest-SLE probe simultaneously fetches `prev_sle` AND
    //    proves zero future SLEs exist at or after `posting_datetime`!
    for chunk in ordered_pairs.chunks(FUTURE_SLE_UNION_CHUNK) {
        let mut qb = QueryBuilder::<MySql>::new("");
        for (i, (item_code, warehouse)) in chunk.iter().enumerate() {
            if i > 0 {
                qb.push("\nUNION ALL\n");
            }
            qb.push(format!(
                "(SELECT `item_code`, `warehouse`, `qty_after_transaction`, `valuation_rate`, \
                         `stock_value`, `stock_queue`, `posting_datetime`, `is_adjustment_entry` \
                  FROM `{TAB_STOCK_LEDGER_ENTRY}` FORCE INDEX (`{IDX_SLE_ITEM_WH_DT_CREATION}`) \
                  WHERE `item_code` = "
            ));
            qb.push_bind(item_code);
            qb.push(" AND `warehouse` = ");
            qb.push_bind(warehouse);
            qb.push(" AND `is_cancelled` = 0 ORDER BY `posting_datetime` DESC, `creation` DESC LIMIT 1)");
        }
        for r in qb.build().fetch_all(&mut **tx).await? {
            let item_code: String = r.try_get("item_code")?;
            let warehouse: String = r.try_get("warehouse")?;
            let sle_dt: Option<NaiveDateTime> = r.try_get("posting_datetime")?;
            let is_adj: i8 = r.try_get("is_adjustment_entry")?;
            if let Some(entry) = map.get_mut(&(item_code, warehouse)) {
                if sle_dt.is_some_and(|dt| dt >= posting_dt) {
                    entry.has_future_sle = true;
                }
                if is_adj != 0 {
                    entry.has_adjustment_sle = true;
                }
                entry.prev_sle_qty = Some(r.try_get("qty_after_transaction")?);
                entry.prev_sle_valuation_rate = Some(r.try_get("valuation_rate")?);
                entry.prev_sle_stock_value = Some(r.try_get("stock_value")?);
                entry.prev_sle_stock_queue = r.try_get("stock_queue")?;
            }
        }
    }

    // 2. Active Stock Reservation Entries check (batched tuple IN)
    for chunk in ordered_pairs.chunks(LOCK_BATCH_SIZE) {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT DISTINCT `item_code`, `warehouse` FROM `{TAB_STOCK_RESERVATION_ENTRY}` \
             WHERE `docstatus` = 1 AND `status` NOT IN ('Delivered', 'Cancelled') \
               AND (`item_code`, `warehouse`) IN ("
        ));
        let mut sep = qb.separated(", ");
        for (item_code, warehouse) in chunk {
            sep.push("(");
            sep.push_bind_unseparated(item_code);
            sep.push_unseparated(", ");
            sep.push_bind_unseparated(warehouse);
            sep.push_unseparated(")");
        }
        qb.push(")");
        for r in qb.build().fetch_all(&mut **tx).await? {
            let item_code: String = r.try_get("item_code")?;
            let warehouse: String = r.try_get("warehouse")?;
            if let Some(entry) = map.get_mut(&(item_code, warehouse)) {
                entry.has_active_stock_reservation = true;
            }
        }
    }

    Ok(map)
}

async fn check_roles_have_docperms(
    pool: &MySqlPool,
    roles: &BTreeSet<String>,
    required: &[(&str, &str)],
) -> Result<bool, EngineError> {
    if roles.is_empty() {
        return Ok(false);
    }
    let doctypes: BTreeSet<&str> = required.iter().map(|(dt, _)| *dt).collect();

    // Check if any Custom DocPerm exists for a target DocType (if so, Frappe ignores standard tabDocPerm for it).
    let mut custom_dts: BTreeSet<String> = BTreeSet::new();
    {
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT DISTINCT `parent` FROM `{TAB_CUSTOM_DOCPERM}` WHERE `permlevel` = 0 AND `parent` IN ("
        ));
        let mut sep = qb.separated(", ");
        for dt in &doctypes {
            sep.push_bind(*dt);
        }
        qb.push(")");
        for r in qb.build().fetch_all(pool).await? {
            custom_dts.insert(r.try_get("parent")?);
        }
    }

    let mut grants: BTreeMap<String, (bool, bool, bool, bool)> = BTreeMap::new(); // (read, write, create, submit)
    for (table, filter_custom) in [(TAB_CUSTOM_DOCPERM, true), (TAB_DOCPERM, false)] {
        let target_dts: Vec<&str> = doctypes
            .iter()
            .copied()
            .filter(|dt| custom_dts.contains(*dt) == filter_custom)
            .collect();
        if target_dts.is_empty() {
            continue;
        }
        let mut qb = QueryBuilder::<MySql>::new(format!(
            "SELECT `parent`, MAX(`read`) AS r, MAX(`write`) AS w, MAX(`create`) AS c, \
                    MAX(`submit`) AS s, MAX(`if_owner`) AS io \
             FROM `{table}` WHERE `permlevel` = 0 AND `parent` IN ("
        ));
        let mut sep = qb.separated(", ");
        for dt in &target_dts {
            sep.push_bind(*dt);
        }
        qb.push(") AND `role` IN (");
        let mut rsep = qb.separated(", ");
        for role in roles {
            rsep.push_bind(role);
        }
        qb.push(") GROUP BY `parent`");

        for row in qb.build().fetch_all(pool).await? {
            let dt: String = row.try_get("parent")?;
            let io: i64 = row.try_get::<Option<i64>, _>("io")?.unwrap_or(0);
            if io != 0 {
                // Fail closed if `if_owner = 1` applies!
                return Ok(false);
            }
            let r: i64 = row.try_get::<Option<i64>, _>("r")?.unwrap_or(0);
            let w: i64 = row.try_get::<Option<i64>, _>("w")?.unwrap_or(0);
            let c: i64 = row.try_get::<Option<i64>, _>("c")?.unwrap_or(0);
            let s: i64 = row.try_get::<Option<i64>, _>("s")?.unwrap_or(0);
            grants.insert(dt, (r != 0, w != 0, c != 0, s != 0));
        }
    }

    for &(dt, ptype) in required {
        let Some(&(r, w, c, s)) = grants.get(dt) else {
            return Ok(false);
        };
        let ok = match ptype {
            "read" => r,
            "write" => w,
            "create" => c,
            "submit" => s,
            _ => false,
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Helpers: Response Builders, Parity Tables, Math & Errors
// ---------------------------------------------------------------------------

fn precision_from_number_format(fmt: Option<&str>) -> i32 {
    let Some(f) = fmt.map(str::trim).filter(|s| !s.is_empty()) else {
        return 2;
    };
    if let Some((_, frac)) = f.rsplit_once('.') {
        let hashes = frac.chars().filter(|&c| c == '#').count();
        if hashes > 0 {
            return hashes as i32;
        }
    } else if let Some((_, frac)) = f.rsplit_once(',')
        && frac.len() <= 3
        && frac.chars().all(|c| c == '#')
    {
        return frac.len() as i32;
    }
    2
}

fn compute_projected_qty(actual_qty: Decimal, bin: &BinAndSleSnapshot) -> Decimal {
    clean_zero(
        actual_qty
            + bin.ordered_qty
            + bin.indented_qty
            + bin.planned_qty
            - bin.reserved_qty
            - bin.reserved_qty_for_production
            - bin.reserved_qty_for_sub_contract
            - bin.reserved_qty_for_production_plan,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_sale_response(
    invoice_name: &str,
    company: &str,
    posting_date: NaiveDate,
    warehouse: &str,
    customer: &str,
    payable_total: Decimal,
    currency_precision: i32,
    printer_type: PrinterType,
    items: &[SalesInvoiceItemInsert],
) -> SubmitSaleResponse {
    let mut resp_items = Vec::with_capacity(items.len());
    let mut receipt_lines = Vec::with_capacity(items.len());
    for item in items {
        let line_name = if item.item_name.is_empty() {
            item.item_code.clone()
        } else {
            item.item_name.clone()
        };
        receipt_lines.push(json!({
            "name": line_name,
            "qty": decimal_to_clean_f64(item.qty),
            "rate": python_round_f64(item.rate, Some(currency_precision)),
            "amount": python_round_f64(item.amount, Some(currency_precision)),
        }));
        resp_items.push(SaleResponseItem {
            item_code: item.item_code.clone(),
            item_name: item.item_name.clone(),
            qty: decimal_to_clean_f64(item.qty),
            uom: item.uom.clone(),
            rate: decimal_to_clean_f64(item.rate),
            amount: decimal_to_clean_f64(item.amount),
        });
    }

    let receipt_payload = json!({
        "printer_type": printer_type.as_str(),
        "voucher_no": invoice_name,
        "title": "Sales Invoice",
        "shop_name": company,
        "date": posting_date.to_string(),
        "party": customer,
        "lines": receipt_lines,
        "total": python_round_f64(payable_total, Some(currency_precision)),
        "footer": "Thank you",
    });

    SubmitSaleResponse {
        voucher_no: invoice_name.to_string(),
        doctype: "Sales Invoice".to_string(),
        posting_date: posting_date.to_string(),
        warehouse: warehouse.to_string(),
        party: customer.to_string(),
        items: resp_items,
        grand_total: decimal_to_clean_f64(payable_total),
        receipt_payload,
    }
}

fn build_transfer_response(
    ste_name: &str,
    company: &str,
    posting_date: NaiveDate,
    source_warehouse: &str,
    target_warehouse: &str,
    printer_type: PrinterType,
    items: &[StockEntryDetailInsert],
) -> SubmitTransferResponse {
    let mut resp_items = Vec::with_capacity(items.len());
    let mut receipt_lines = Vec::with_capacity(items.len());
    let mut total_qty = Decimal::ZERO;
    let mut uoms = BTreeSet::new();
    for item in items {
        total_qty += item.qty;
        uoms.insert(item.uom.clone());
        receipt_lines.push(json!({
            "name": if item.item_name.is_empty() { item.item_code.clone() } else { item.item_name.clone() },
            "qty": decimal_to_clean_f64(item.qty),
            "rate": 0.0,
            "amount": 0.0,
        }));
        resp_items.push(TransferResponseItem {
            item_code: item.item_code.clone(),
            item_name: item.item_name.clone(),
            qty: decimal_to_clean_f64(item.qty),
            uom: item.uom.clone(),
        });
    }

    let total_qty_f64 = decimal_to_clean_f64(total_qty);
    let receipt_total = if uoms.len() == 1 && !uoms.iter().next().unwrap().is_empty() {
        Value::from(total_qty_f64)
    } else {
        Value::Null
    };

    let receipt_payload = json!({
        "printer_type": printer_type.as_str(),
        "voucher_no": ste_name,
        "title": "Stock Transfer",
        "shop_name": company,
        "date": posting_date.to_string(),
        "party": target_warehouse,
        "lines": receipt_lines,
        "total": receipt_total,
        "footer": "",
    });

    SubmitTransferResponse {
        voucher_no: ste_name.to_string(),
        doctype: "Stock Entry".to_string(),
        posting_date: posting_date.to_string(),
        source_warehouse: source_warehouse.to_string(),
        target_warehouse: target_warehouse.to_string(),
        items: resp_items,
        total_qty: total_qty_f64,
        receipt_payload,
    }
}

// ---------------------------------------------------------------------------
// Real MariaDB Read-Back Helpers for Rollback Parity Verification (#53 finding #6)
// ---------------------------------------------------------------------------

async fn read_series_map(
    tx: &mut Transaction<'_, MySql>,
    prefixes: &[&str],
) -> Result<BTreeMap<String, i64>, EngineError> {
    let mut out: BTreeMap<String, i64> = prefixes.iter().map(|p| (p.to_string(), 0)).collect();
    if prefixes.is_empty() {
        return Ok(out);
    }
    let mut qb = QueryBuilder::<MySql>::new(format!(
        "SELECT `name`, `current` FROM `{TAB_SERIES}` WHERE `name` IN ("
    ));
    let mut sep = qb.separated(", ");
    for p in prefixes {
        sep.push_bind(*p);
    }
    qb.push(")");
    for row in qb.build().fetch_all(&mut **tx).await? {
        let name: String = row.try_get("name")?;
        let current: i32 = row.try_get("current")?;
        out.insert(name, i64::from(current));
    }
    Ok(out)
}

async fn read_profit_day_generation(
    tx: &mut Transaction<'_, MySql>,
    company: &str,
    posting_date: NaiveDate,
) -> Result<i64, EngineError> {
    let sql = format!(
        "SELECT `dirty_generation` FROM `{TAB_KHITMEE_PROFIT_DAY_STATE}` \
         WHERE `company` = ? AND `posting_date` = ? LIMIT 1"
    );
    let row = sqlx::query(&sql)
        .bind(company)
        .bind(posting_date)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(match row {
        Some(r) => r.try_get::<Option<i64>, _>("dirty_generation")?.unwrap_or(0),
        None => 0,
    })
}

async fn read_back_bin_deltas(
    tx: &mut Transaction<'_, MySql>,
    ordered_pairs: &[(String, String)],
    bins_before: &BTreeMap<(String, String), BinAndSleSnapshot>,
) -> Result<serde_json::Map<String, Value>, EngineError> {
    let mut deltas = serde_json::Map::new();
    if ordered_pairs.is_empty() {
        return Ok(deltas);
    }
    let mut qb = QueryBuilder::<MySql>::new(format!(
        "SELECT `item_code`, `warehouse`, `actual_qty`, `projected_qty`, `reserved_qty`, \
                `valuation_rate`, `stock_value` \
         FROM `{TAB_BIN}` WHERE (`item_code`, `warehouse`) IN ("
    ));
    let mut sep = qb.separated(", ");
    for (item_code, warehouse) in ordered_pairs {
        sep.push("(");
        sep.push_bind_unseparated(item_code);
        sep.push_unseparated(", ");
        sep.push_bind_unseparated(warehouse);
        sep.push_unseparated(")");
    }
    qb.push(")");

    for r in qb.build().fetch_all(&mut **tx).await? {
        let item_code: String = r.try_get("item_code")?;
        let warehouse: String = r.try_get("warehouse")?;
        let after_actual: Decimal = r.try_get("actual_qty")?;
        let after_proj: Decimal = r.try_get("projected_qty")?;
        let after_res: Decimal = r.try_get("reserved_qty")?;
        let after_vr: Decimal = r.try_get("valuation_rate")?;
        let after_sv: Decimal = r.try_get("stock_value")?;

        let (b_actual, b_proj, b_res, b_vr, b_sv) =
            if let Some(b) = bins_before.get(&(item_code.clone(), warehouse.clone())) {
                (
                    b.actual_qty,
                    compute_projected_qty(b.actual_qty, b),
                    b.reserved_qty,
                    b.valuation_rate,
                    b.stock_value,
                )
            } else {
                (
                    Decimal::ZERO,
                    Decimal::ZERO,
                    Decimal::ZERO,
                    Decimal::ZERO,
                    Decimal::ZERO,
                )
            };

        deltas.insert(
            format!("{item_code}|{warehouse}"),
            json!({
                "actual_qty": (after_actual - b_actual).to_string(),
                "projected_qty": (after_proj - b_proj).to_string(),
                "reserved_qty": (after_res - b_res).to_string(),
                "valuation_rate": (after_vr - b_vr).to_string(),
                "stock_value": (after_sv - b_sv).to_string(),
            }),
        );
    }
    Ok(deltas)
}

async fn read_back_sle_json(
    tx: &mut Transaction<'_, MySql>,
    voucher_type: &str,
    voucher_no: &str,
) -> Result<Vec<Value>, EngineError> {
    let sql = format!(
        "SELECT `item_code`, `warehouse`, `posting_date`, `voucher_type`, `actual_qty`, \
                `qty_after_transaction`, `incoming_rate`, `outgoing_rate`, `valuation_rate`, \
                `stock_value`, `stock_value_difference`, `stock_queue`, `is_cancelled`, \
                `fiscal_year`, `company` \
         FROM `{TAB_STOCK_LEDGER_ENTRY}` \
         WHERE `voucher_type` = ? AND `voucher_no` = ?"
    );
    let rows = sqlx::query(&sql)
        .bind(voucher_type)
        .bind(voucher_no)
        .fetch_all(&mut **tx)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(json!({
            "item_code": r.try_get::<Option<String>, _>("item_code")?,
            "warehouse": r.try_get::<Option<String>, _>("warehouse")?,
            "posting_date": r.try_get::<Option<NaiveDate>, _>("posting_date")?.map(|d| d.to_string()),
            "voucher_type": r.try_get::<Option<String>, _>("voucher_type")?,
            "actual_qty": r.try_get::<Decimal, _>("actual_qty")?.to_string(),
            "qty_after_transaction": r.try_get::<Decimal, _>("qty_after_transaction")?.to_string(),
            "incoming_rate": r.try_get::<Decimal, _>("incoming_rate")?.to_string(),
            "outgoing_rate": r.try_get::<Decimal, _>("outgoing_rate")?.to_string(),
            "valuation_rate": r.try_get::<Decimal, _>("valuation_rate")?.to_string(),
            "stock_value": r.try_get::<Decimal, _>("stock_value")?.to_string(),
            "stock_value_difference": r.try_get::<Decimal, _>("stock_value_difference")?.to_string(),
            "stock_queue": r.try_get::<Option<String>, _>("stock_queue")?,
            "is_cancelled": r.try_get::<i8, _>("is_cancelled")?,
            "fiscal_year": r.try_get::<Option<String>, _>("fiscal_year")?,
            "company": r.try_get::<Option<String>, _>("company")?,
        }));
    }
    Ok(out)
}

async fn read_back_gl_json(
    tx: &mut Transaction<'_, MySql>,
    voucher_type: &str,
    voucher_no: &str,
) -> Result<Vec<Value>, EngineError> {
    let sql = format!(
        "SELECT `account`, `party_type`, `party`, `debit`, `credit`, \
                `debit_in_account_currency`, `credit_in_account_currency`, `account_currency`, \
                `against`, `against_voucher_type`, `cost_center`, `fiscal_year`, \
                `is_opening`, `is_advance`, `is_cancelled` \
         FROM `{TAB_GL_ENTRY}` WHERE `voucher_type` = ? AND `voucher_no` = ?"
    );
    let rows = sqlx::query(&sql)
        .bind(voucher_type)
        .bind(voucher_no)
        .fetch_all(&mut **tx)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(json!({
            "account": r.try_get::<Option<String>, _>("account")?,
            "party_type": r.try_get::<Option<String>, _>("party_type")?,
            "party": r.try_get::<Option<String>, _>("party")?,
            "debit": r.try_get::<Decimal, _>("debit")?.to_string(),
            "credit": r.try_get::<Decimal, _>("credit")?.to_string(),
            "debit_in_account_currency": r.try_get::<Decimal, _>("debit_in_account_currency")?.to_string(),
            "credit_in_account_currency": r.try_get::<Decimal, _>("credit_in_account_currency")?.to_string(),
            "account_currency": r.try_get::<Option<String>, _>("account_currency")?,
            "against": r.try_get::<Option<String>, _>("against")?,
            "against_voucher_type": r.try_get::<Option<String>, _>("against_voucher_type")?,
            "cost_center": r.try_get::<Option<String>, _>("cost_center")?,
            "fiscal_year": r.try_get::<Option<String>, _>("fiscal_year")?,
            "is_opening": r.try_get::<Option<String>, _>("is_opening")?,
            "is_advance": r.try_get::<Option<String>, _>("is_advance")?,
            "is_cancelled": r.try_get::<i8, _>("is_cancelled")?,
        }));
    }
    Ok(out)
}

async fn read_back_ple_json(
    tx: &mut Transaction<'_, MySql>,
    voucher_type: &str,
    voucher_no: &str,
) -> Result<Vec<Value>, EngineError> {
    let sql = format!(
        "SELECT `posting_date`, `account_type`, `account`, `party_type`, `party`, \
                `voucher_type`, `against_voucher_type`, `amount`, `account_currency`, \
                `amount_in_account_currency`, `delinked`, `company`, `cost_center`, `due_date` \
         FROM `{TAB_PAYMENT_LEDGER_ENTRY}` WHERE `voucher_type` = ? AND `voucher_no` = ?"
    );
    let rows = sqlx::query(&sql)
        .bind(voucher_type)
        .bind(voucher_no)
        .fetch_all(&mut **tx)
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(json!({
            "posting_date": r.try_get::<Option<NaiveDate>, _>("posting_date")?.map(|d| d.to_string()),
            "account_type": r.try_get::<Option<String>, _>("account_type")?,
            "account": r.try_get::<Option<String>, _>("account")?,
            "party_type": r.try_get::<Option<String>, _>("party_type")?,
            "party": r.try_get::<Option<String>, _>("party")?,
            "voucher_type": r.try_get::<Option<String>, _>("voucher_type")?,
            "against_voucher_type": r.try_get::<Option<String>, _>("against_voucher_type")?,
            "amount": r.try_get::<Decimal, _>("amount")?.to_string(),
            "account_currency": r.try_get::<Option<String>, _>("account_currency")?,
            "amount_in_account_currency": r.try_get::<Decimal, _>("amount_in_account_currency")?.to_string(),
            "delinked": r.try_get::<i8, _>("delinked")?,
            "company": r.try_get::<Option<String>, _>("company")?,
            "cost_center": r.try_get::<Option<String>, _>("cost_center")?,
            "due_date": r.try_get::<Option<NaiveDate>, _>("due_date")?.map(|d| d.to_string()),
        }));
    }
    Ok(out)
}

async fn read_back_idempotency_json(
    tx: &mut Transaction<'_, MySql>,
    key: &str,
) -> Result<Value, EngineError> {
    let sql = format!(
        "SELECT `idempotency_key`, `reference_doctype`, `reference_name`, `request_fingerprint` \
         FROM `{TAB_KHITMEE_IDEMPOTENCY_LOG}` WHERE `idempotency_key` = ? LIMIT 1"
    );
    let Some(r) = sqlx::query(&sql)
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(Value::Null);
    };
    Ok(json!({
        "idempotency_key": r.try_get::<Option<String>, _>("idempotency_key")?,
        "reference_doctype": r.try_get::<Option<String>, _>("reference_doctype")?,
        "reference_name": r.try_get::<Option<String>, _>("reference_name")?,
        "request_fingerprint": r.try_get::<Option<String>, _>("request_fingerprint")?,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn read_back_sale_parity_tables(
    tx: &mut Transaction<'_, MySql>,
    invoice_name: &str,
    company: &str,
    posting_date: NaiveDate,
    bin_pairs: &[(String, String)],
    bins_before: &BTreeMap<(String, String), BinAndSleSnapshot>,
    series_before: &BTreeMap<String, i64>,
    day_gen_before: i64,
    series_prefixes: &[&str],
    idem_key: &str,
) -> Result<Value, EngineError> {
    let si_sql = format!(
        "SELECT `company`, `customer`, `posting_date`, `currency`, `conversion_rate`, \
                `selling_price_list`, `price_list_currency`, `plc_conversion_rate`, \
                `is_pos`, `update_stock`, `set_warehouse`, `total_qty`, `base_total`, `total`, \
                `base_net_total`, `net_total`, `base_grand_total`, `grand_total`, \
                `rounding_adjustment`, `base_rounding_adjustment`, `rounded_total`, \
                `base_rounded_total`, `disable_rounded_total`, `paid_amount`, `base_paid_amount`, \
                `outstanding_amount`, `change_amount`, `base_change_amount`, `discount_amount`, \
                `total_taxes_and_charges`, `status`, `debit_to`, `is_return`, `docstatus` \
         FROM `{TAB_SALES_INVOICE}` WHERE `name` = ? LIMIT 1"
    );
    let si_json = match sqlx::query(&si_sql)
        .bind(invoice_name)
        .fetch_optional(&mut **tx)
        .await?
    {
        Some(r) => json!({
            "company": r.try_get::<Option<String>, _>("company")?,
            "customer": r.try_get::<Option<String>, _>("customer")?,
            "posting_date": r.try_get::<Option<NaiveDate>, _>("posting_date")?.map(|d| d.to_string()),
            "currency": r.try_get::<Option<String>, _>("currency")?,
            "conversion_rate": r.try_get::<Decimal, _>("conversion_rate")?.to_string(),
            "selling_price_list": r.try_get::<Option<String>, _>("selling_price_list")?,
            "price_list_currency": r.try_get::<Option<String>, _>("price_list_currency")?,
            "plc_conversion_rate": r.try_get::<Decimal, _>("plc_conversion_rate")?.to_string(),
            "is_pos": r.try_get::<i8, _>("is_pos")?,
            "update_stock": r.try_get::<i8, _>("update_stock")?,
            "set_warehouse": r.try_get::<Option<String>, _>("set_warehouse")?,
            "total_qty": r.try_get::<Decimal, _>("total_qty")?.to_string(),
            "base_total": r.try_get::<Decimal, _>("base_total")?.to_string(),
            "total": r.try_get::<Decimal, _>("total")?.to_string(),
            "base_net_total": r.try_get::<Decimal, _>("base_net_total")?.to_string(),
            "net_total": r.try_get::<Decimal, _>("net_total")?.to_string(),
            "base_grand_total": r.try_get::<Decimal, _>("base_grand_total")?.to_string(),
            "grand_total": r.try_get::<Decimal, _>("grand_total")?.to_string(),
            "rounding_adjustment": r.try_get::<Decimal, _>("rounding_adjustment")?.to_string(),
            "base_rounding_adjustment": r.try_get::<Decimal, _>("base_rounding_adjustment")?.to_string(),
            "rounded_total": r.try_get::<Decimal, _>("rounded_total")?.to_string(),
            "base_rounded_total": r.try_get::<Decimal, _>("base_rounded_total")?.to_string(),
            "disable_rounded_total": r.try_get::<i8, _>("disable_rounded_total")?,
            "paid_amount": r.try_get::<Decimal, _>("paid_amount")?.to_string(),
            "base_paid_amount": r.try_get::<Decimal, _>("base_paid_amount")?.to_string(),
            "outstanding_amount": r.try_get::<Decimal, _>("outstanding_amount")?.to_string(),
            "change_amount": r.try_get::<Decimal, _>("change_amount")?.to_string(),
            "base_change_amount": r.try_get::<Decimal, _>("base_change_amount")?.to_string(),
            "discount_amount": r.try_get::<Decimal, _>("discount_amount")?.to_string(),
            "total_taxes_and_charges": r.try_get::<Decimal, _>("total_taxes_and_charges")?.to_string(),
            "status": r.try_get::<Option<String>, _>("status")?,
            "debit_to": r.try_get::<Option<String>, _>("debit_to")?,
            "is_return": r.try_get::<i8, _>("is_return")?,
            "docstatus": r.try_get::<i8, _>("docstatus")?,
        }),
        None => json!({}),
    };

    let sii_sql = format!(
        "SELECT `idx`, `item_code`, `item_name`, `qty`, `stock_qty`, `uom`, `stock_uom`, \
                `conversion_factor`, `price_list_rate`, `rate`, `amount`, `net_rate`, `net_amount`, \
                `base_rate`, `base_amount`, `base_net_rate`, `base_net_amount`, `incoming_rate`, \
                `warehouse`, `income_account`, `expense_account`, `cost_center` \
         FROM `{TAB_SALES_INVOICE_ITEM}` WHERE `parent` = ? ORDER BY `idx` ASC"
    );
    let mut sii_json = Vec::new();
    for r in sqlx::query(&sii_sql).bind(invoice_name).fetch_all(&mut **tx).await? {
        sii_json.push(json!({
            "idx": r.try_get::<i32, _>("idx")?,
            "item_code": r.try_get::<Option<String>, _>("item_code")?,
            "item_name": r.try_get::<Option<String>, _>("item_name")?,
            "qty": r.try_get::<Decimal, _>("qty")?.to_string(),
            "stock_qty": r.try_get::<Decimal, _>("stock_qty")?.to_string(),
            "uom": r.try_get::<Option<String>, _>("uom")?,
            "stock_uom": r.try_get::<Option<String>, _>("stock_uom")?,
            "conversion_factor": r.try_get::<Decimal, _>("conversion_factor")?.to_string(),
            "price_list_rate": r.try_get::<Decimal, _>("price_list_rate")?.to_string(),
            "rate": r.try_get::<Decimal, _>("rate")?.to_string(),
            "amount": r.try_get::<Decimal, _>("amount")?.to_string(),
            "net_rate": r.try_get::<Decimal, _>("net_rate")?.to_string(),
            "net_amount": r.try_get::<Decimal, _>("net_amount")?.to_string(),
            "base_rate": r.try_get::<Decimal, _>("base_rate")?.to_string(),
            "base_amount": r.try_get::<Decimal, _>("base_amount")?.to_string(),
            "base_net_rate": r.try_get::<Decimal, _>("base_net_rate")?.to_string(),
            "base_net_amount": r.try_get::<Decimal, _>("base_net_amount")?.to_string(),
            "incoming_rate": r.try_get::<Decimal, _>("incoming_rate")?.to_string(),
            "warehouse": r.try_get::<Option<String>, _>("warehouse")?,
            "income_account": r.try_get::<Option<String>, _>("income_account")?,
            "expense_account": r.try_get::<Option<String>, _>("expense_account")?,
            "cost_center": r.try_get::<Option<String>, _>("cost_center")?,
        }));
    }

    let sip_sql = format!(
        "SELECT `mode_of_payment`, `type`, `account`, `amount`, `base_amount` \
         FROM `{TAB_SALES_INVOICE_PAYMENT}` WHERE `parent` = ? ORDER BY `idx` ASC"
    );
    let mut sip_json = Vec::new();
    for r in sqlx::query(&sip_sql).bind(invoice_name).fetch_all(&mut **tx).await? {
        sip_json.push(json!({
            "mode_of_payment": r.try_get::<Option<String>, _>("mode_of_payment")?,
            "type": r.try_get::<Option<String>, _>("type")?,
            "account": r.try_get::<Option<String>, _>("account")?,
            "amount": r.try_get::<Decimal, _>("amount")?.to_string(),
            "base_amount": r.try_get::<Decimal, _>("base_amount")?.to_string(),
        }));
    }

    let series_after = read_series_map(tx, series_prefixes).await?;
    let mut series_deltas = serde_json::Map::new();
    for p in series_prefixes {
        let before = series_before.get(*p).copied().unwrap_or(0);
        let after = series_after.get(*p).copied().unwrap_or(0);
        series_deltas.insert((*p).to_string(), Value::from(after - before));
    }

    let pds_sql = format!(
        "SELECT `company`, `posting_date`, `status`, `dirty_generation` \
         FROM `{TAB_KHITMEE_PROFIT_DAY_STATE}` WHERE `company` = ? AND `posting_date` = ? LIMIT 1"
    );
    let pds_json = match sqlx::query(&pds_sql)
        .bind(company)
        .bind(posting_date)
        .fetch_optional(&mut **tx)
        .await?
    {
        Some(r) => {
            let gen_after = r.try_get::<Option<i64>, _>("dirty_generation")?.unwrap_or(0);
            json!({
                "company": r.try_get::<Option<String>, _>("company")?,
                "posting_date": r.try_get::<Option<NaiveDate>, _>("posting_date")?.map(|d| d.to_string()),
                "status": r.try_get::<Option<String>, _>("status")?,
                "dirty_generation_delta": gen_after - day_gen_before,
            })
        }
        None => json!({}),
    };

    Ok(json!({
        "sales_invoice": si_json,
        "sales_invoice_items": sii_json,
        "sales_invoice_payments": sip_json,
        "stock_ledger_entries": read_back_sle_json(tx, "Sales Invoice", invoice_name).await?,
        "bin_deltas": Value::Object(read_back_bin_deltas(tx, bin_pairs, bins_before).await?),
        "gl_entries": read_back_gl_json(tx, "Sales Invoice", invoice_name).await?,
        "payment_ledger_entries": read_back_ple_json(tx, "Sales Invoice", invoice_name).await?,
        "series_deltas": Value::Object(series_deltas),
        "idempotency_log": read_back_idempotency_json(tx, idem_key).await?,
        "profit_day_state": pds_json,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn read_back_transfer_parity_tables(
    tx: &mut Transaction<'_, MySql>,
    ste_name: &str,
    company: &str,
    bin_pairs: &[(String, String)],
    bins_before: &BTreeMap<(String, String), BinAndSleSnapshot>,
    series_before: &BTreeMap<String, i64>,
    series_prefixes: &[&str],
    idem_key: &str,
) -> Result<Value, EngineError> {
    let se_sql = format!(
        "SELECT `stock_entry_type`, `purpose`, `company`, `posting_date`, `from_warehouse`, \
                `to_warehouse`, `add_to_transit`, `total_outgoing_value`, `total_incoming_value`, \
                `value_difference`, `total_amount`, `docstatus` \
         FROM `{TAB_STOCK_ENTRY}` WHERE `name` = ? LIMIT 1"
    );
    let se_json = match sqlx::query(&se_sql)
        .bind(ste_name)
        .fetch_optional(&mut **tx)
        .await?
    {
        Some(r) => json!({
            "stock_entry_type": r.try_get::<Option<String>, _>("stock_entry_type")?,
            "purpose": r.try_get::<Option<String>, _>("purpose")?,
            "company": r.try_get::<Option<String>, _>("company")?,
            "posting_date": r.try_get::<Option<NaiveDate>, _>("posting_date")?.map(|d| d.to_string()),
            "from_warehouse": r.try_get::<Option<String>, _>("from_warehouse")?,
            "to_warehouse": r.try_get::<Option<String>, _>("to_warehouse")?,
            "add_to_transit": r.try_get::<i8, _>("add_to_transit")?,
            "total_outgoing_value": r.try_get::<Decimal, _>("total_outgoing_value")?.to_string(),
            "total_incoming_value": r.try_get::<Decimal, _>("total_incoming_value")?.to_string(),
            "value_difference": r.try_get::<Decimal, _>("value_difference")?.to_string(),
            "total_amount": r.try_get::<Decimal, _>("total_amount")?.to_string(),
            "docstatus": r.try_get::<i8, _>("docstatus")?,
        }),
        None => json!({}),
    };

    let sed_sql = format!(
        "SELECT `idx`, `item_code`, `s_warehouse`, `t_warehouse`, `qty`, `transfer_qty`, \
                `uom`, `stock_uom`, `conversion_factor`, `basic_rate`, `valuation_rate`, \
                `basic_amount`, `amount`, `expense_account`, `cost_center` \
         FROM `{TAB_STOCK_ENTRY_DETAIL}` WHERE `parent` = ? ORDER BY `idx` ASC"
    );
    let mut sed_json = Vec::new();
    for r in sqlx::query(&sed_sql).bind(ste_name).fetch_all(&mut **tx).await? {
        sed_json.push(json!({
            "idx": r.try_get::<i32, _>("idx")?,
            "item_code": r.try_get::<Option<String>, _>("item_code")?,
            "s_warehouse": r.try_get::<Option<String>, _>("s_warehouse")?,
            "t_warehouse": r.try_get::<Option<String>, _>("t_warehouse")?,
            "qty": r.try_get::<Decimal, _>("qty")?.to_string(),
            "transfer_qty": r.try_get::<Decimal, _>("transfer_qty")?.to_string(),
            "uom": r.try_get::<Option<String>, _>("uom")?,
            "stock_uom": r.try_get::<Option<String>, _>("stock_uom")?,
            "conversion_factor": r.try_get::<Decimal, _>("conversion_factor")?.to_string(),
            "basic_rate": r.try_get::<Decimal, _>("basic_rate")?.to_string(),
            "valuation_rate": r.try_get::<Decimal, _>("valuation_rate")?.to_string(),
            "basic_amount": r.try_get::<Decimal, _>("basic_amount")?.to_string(),
            "amount": r.try_get::<Decimal, _>("amount")?.to_string(),
            "expense_account": r.try_get::<Option<String>, _>("expense_account")?,
            "cost_center": r.try_get::<Option<String>, _>("cost_center")?,
        }));
    }

    let series_after = read_series_map(tx, series_prefixes).await?;
    let mut series_deltas = serde_json::Map::new();
    for p in series_prefixes {
        let before = series_before.get(*p).copied().unwrap_or(0);
        let after = series_after.get(*p).copied().unwrap_or(0);
        series_deltas.insert((*p).to_string(), Value::from(after - before));
    }

    let dr_sql = format!(
        "SELECT COUNT(*) FROM `{TAB_KHITMEE_PROFIT_DIRTY_RANGE}` \
         WHERE `company` = ? AND `source_doctype` = 'Stock Entry' AND `source_docname` = ?"
    );
    let dr_count: i64 = sqlx::query_scalar(&dr_sql)
        .bind(company)
        .bind(ste_name)
        .fetch_one(&mut **tx)
        .await?;

    Ok(json!({
        "stock_entry": se_json,
        "stock_entry_details": sed_json,
        "stock_ledger_entries": read_back_sle_json(tx, "Stock Entry", ste_name).await?,
        "bin_deltas": Value::Object(read_back_bin_deltas(tx, bin_pairs, bins_before).await?),
        "gl_entries": read_back_gl_json(tx, "Stock Entry", ste_name).await?,
        "payment_ledger_entries": [],
        "series_deltas": Value::Object(series_deltas),
        "idempotency_log": read_back_idempotency_json(tx, idem_key).await?,
        "profit_dirty_range_added": dr_count > 0,
    }))
}

async fn load_site_timezone_pool(pool: &MySqlPool) -> Result<Option<String>, EngineError> {
    let sql = format!(
        "SELECT `value` FROM `{TAB_SINGLES}` \
         WHERE `doctype` = 'System Settings' AND `field` = 'time_zone' LIMIT 1"
    );
    let val: Option<Option<String>> = sqlx::query_scalar(&sql).fetch_optional(pool).await?;
    Ok(val
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

async fn resolve_currency_precision_pool(
    pool: &MySqlPool,
    currency: &str,
) -> Result<i32, EngineError> {
    let ss_sql = format!(
        "SELECT `value` FROM `{TAB_SINGLES}` \
         WHERE `doctype` = 'System Settings' AND `field` = 'currency_precision' LIMIT 1"
    );
    if let Some(Some(raw)) = sqlx::query_scalar::<_, Option<String>>(&ss_sql)
        .fetch_optional(pool)
        .await?
        && let Ok(p) = raw.trim().parse::<i32>()
    {
        return Ok(p);
    }
    let fmt: Option<Option<String>> =
        sqlx::query_scalar("SELECT `number_format` FROM `tabCurrency` WHERE `name` = ? LIMIT 1")
            .bind(currency)
            .fetch_optional(pool)
            .await?;
    Ok(precision_from_number_format(fmt.flatten().as_deref()))
}

fn env_flag_truthy(var: &str) -> bool {
    std::env::var(var)
        .map(|v| matches!(v.trim(), "1" | "true" | "True" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

fn legacy_sale_response_matches(
    resp: &SubmitSaleResponse,
    req: &SubmitSaleRequest,
    currency_precision: i32,
) -> bool {
    if resp.items.len() != req.items.len() {
        return false;
    }
    for (existing, row) in resp.items.iter().zip(req.items.iter()) {
        if existing.item_code != row.item_code.trim() {
            return false;
        }
        if let Some(ref uom) = row.uom
            && !uom.trim().is_empty()
            && existing.uom != uom.trim()
        {
            return false;
        }
        if (existing.qty - decimal_to_clean_f64(row.qty)).abs() > 1e-9 {
            return false;
        }
        if req.override_rate
            && let Some(rate) = row.rate
            && (existing.rate - python_round_f64(rate, Some(currency_precision))).abs() > 1e-9
        {
            return false;
        }
    }
    true
}

fn replay_conflict_error(key: &str) -> EngineError {
    EngineError::Validation(format!(
        "Idempotency key {key} was already used with a different request payload. \
         Use a new client_voucher_id for a different voucher."
    ))
}

fn format_status_url(client_id: &str) -> String {
    let encoded: String = client_id
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    format!("/api/method/khitmee_ops.api.vouchers.get_sale_status?client_voucher_id={encoded}")
}

fn sale_posting_failure_json(code: Option<&str>) -> Value {
    let (resolved, message) = match code {
        Some("stock_unavailable") => (
            "stock_unavailable",
            "Stock is no longer available. Check stock and submit a new sale.",
        ),
        Some("terms_changed") => (
            "terms_changed",
            "Prices or totals changed. Review the new terms with the customer before submitting again.",
        ),
        Some("access_denied") => (
            "access_denied",
            "The cashier no longer has access to post this sale. Ask a supervisor to review access.",
        ),
        Some("period_closed") => (
            "period_closed",
            "The sale's posting date is unavailable. Ask a supervisor to review the accounting period.",
        ),
        Some("validation_failed") => (
            "validation_failed",
            "ERPNext could not post this sale. Ask a supervisor to check the voucher before retrying.",
        ),
        _ => (
            "needs_review",
            "Ask a supervisor to reconcile this request before accepting payment or releasing goods.",
        ),
    };
    json!({ "code": resolved, "message": message })
}

async fn sleep_deadlock_backoff(attempt: u32) {
    let base_ms: u64 = (20_u64 << attempt).min(160);
    let max_ms: u64 = (base_ms * 2).min(250);
    let delay_ms = rand::thread_rng().gen_range(base_ms..=max_ms);
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
}
