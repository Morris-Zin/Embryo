//! `DirectLedgerEngine`: Atomic single-transaction MariaDB implementation of `LedgerEngine`
//! (Phase 4: Speed of Light — 4 pipelined `raw_sql` RTTs, clustered 8+2 PKs, zero `PREPARE`/`CLOSE`).
//!
//! Executes Set A `submit_sale` and `submit_transfer` in 4 multi-statement `raw_sql` roundtrips
//! (+ `BEGIN`/`COMMIT`) inside ONE `REPEATABLE READ` transaction (vs 5,024–6,147 SQL statements in
//! Python), with strict fail-closed rollback to the ERPNext Oracle on ANY non-Set-A edge case, plus
//! full rollback-isolated `ParityVoucherSnapshot` support for `tools/rust_oracle_diff.py`.

use crate::{
    fingerprint::{
        ReplayVerification, idempotency_key, legacy_sale_fingerprint, normalize_client_voucher_id,
        sale_fingerprint, transfer_fingerprint, verify_replay_fingerprint,
    },
    gate::{
        AccountSnapshot, BinAndSleSnapshot, CustomerSnapshot, GlobalAndCompanySnapshot,
        ItemPriceCandidate, ItemSnapshot, ModeOfPaymentSnapshot, PriceListSnapshot,
        SaleGateSnapshot, TransferGateSnapshot, WarehouseSnapshot, ordered_bin_pairs,
        ordered_item_codes, precheck_auth_and_items, resolve_warehouse_account,
        validate_sale_set_a, validate_transfer_set_a,
    },
    gl_ple::{
        SaleGlLine, SaleGlSpec, TransferGlRow, TransferGlSpec, build_sale_gl_and_ple,
        build_native_transfer_gl,
    },
    money_words::{CurrencyWordsSpec, money_in_words_en},
    rounding::{
        clean_zero, decimal_from_python_f64, decimal_to_clean_f64, flt, python_round_f64,
        round_based_on_smallest_currency_fraction,
    },
    sql_batch::{
        BinUpdate, LOCK_BATCH_SIZE, SLE_UNION_CHUNK, SalesInvoiceInsert, SalesInvoiceItemInsert,
        SalesInvoicePaymentInsert, SleInsert, StockEntryDetailInsert, StockEntryInsert,
        allocate_single_series_raw, append_bin_update_batch, append_bind_idempotency,
        append_bump_dirty_day_ordered, append_gl_batch, append_lock_and_load_bins,
        append_lock_and_load_items, append_ple_batch, append_record_dirty_range,
        append_reserve_idempotency, append_sales_invoice_insert, append_sales_invoice_items_batch,
        append_sales_invoice_payment, append_sle_batch, append_stock_entry_details_batch,
        append_stock_entry_insert, capture_site_now_pool, format_series_name,
        generate_clustered_hashes, generate_frappe_hash, generated_name_primary_duplicate_value,
        is_duplicate_entry, is_generated_name_primary_duplicate, is_retryable_lock_error,
        raw_execute_conn, raw_execute_tx, raw_fetch_all_pool,
        raw_fetch_all_tx, resolve_captured_posting_datetime,
    },
    sql_literal::{push_sql_date, push_sql_pair_list, push_sql_str, push_sql_str_list},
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
use std::fmt::Write as _;
use std::future::Future;
use std::time::Duration;

const MAX_DEADLOCK_RETRIES: u32 = 3;
const MAX_GENERATED_NAME_RETRIES: u32 = 2;
const SALE_GENERATED_ROW_TABLES: &[&str] = &[
    TAB_SALES_INVOICE_ITEM,
    TAB_SALES_INVOICE_PAYMENT,
    TAB_STOCK_LEDGER_ENTRY,
    TAB_GL_ENTRY,
    TAB_PAYMENT_LEDGER_ENTRY,
];
const TRANSFER_GENERATED_ROW_TABLES: &[&str] = &[
    TAB_STOCK_ENTRY_DETAIL,
    TAB_STOCK_LEDGER_ENTRY,
    TAB_GL_ENTRY,
];

#[derive(Clone)]
pub struct DirectLedgerEngine {
    pub pool: MySqlPool,
    pub lock_protocol: StockLockProtocol,
    pub fastpath_bin_first: bool,
}

impl DirectLedgerEngine {
    pub fn new(pool: MySqlPool, lock_protocol: StockLockProtocol) -> Self {
        Self {
            pool,
            lock_protocol,
            fastpath_bin_first: false,
        }
    }

    pub fn with_fastpath_bin_first(mut self, fastpath_bin_first: bool) -> Self {
        self.fastpath_bin_first = fastpath_bin_first;
        self
    }

    async fn confirm_generated_name_duplicate(
        &self,
        err: &sqlx::Error,
        tables: &[&str],
    ) -> Result<bool, EngineError> {
        let Some(name) = generated_name_primary_duplicate_value(err) else {
            return Ok(false);
        };
        let mut sql = String::with_capacity(tables.len() * 128);
        for (idx, table) in tables.iter().enumerate() {
            if idx > 0 {
                sql.push_str("\nUNION ALL ");
            }
            sql.push_str("SELECT 1 AS `found` FROM `");
            sql.push_str(table);
            sql.push_str("` WHERE `name` = ");
            push_sql_str(&mut sql, name);
        }
        sql.push_str("\nLIMIT 1");
        let rows = raw_fetch_all_pool(&self.pool, &sql).await?;
        Ok(!rows.is_empty())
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

        // Phase 4: Zero pre-tx roundtrips on normal new vouchers!
        // `tabKhitmee Sale Posting Request` existence is checked inside RTT #1 (0 extra RTTs),
        // and idempotency replay is triggered automatically on `1062 Duplicate entry` from RTT #1.
        execute_with_transaction_retries(
            || {
                self.execute_sale_once(
                    auth,
                    req,
                    &key,
                    &fingerprint,
                    &legacy_fp,
                    rollback_for_parity,
                )
            },
            |err| async move {
                let confirmed = self
                    .confirm_generated_name_duplicate(&err, SALE_GENERATED_ROW_TABLES)
                    .await
                    .unwrap_or(false);
                (confirmed, err)
            },
        )
        .await
    }

    async fn handle_sale_duplicate(
        &self,
        key: &str,
        fingerprint: &str,
        legacy_fp: &str,
        req: &SubmitSaleRequest,
    ) -> EngineResult<(SubmitSaleResponse, Option<Value>)> {
        if self.has_sale_posting_request(key).await? {
            return Ok(EngineOutcome::Fallback(
                FallbackReason::BackgroundQueueEnabled,
            ));
        }
        if let Some(replay) = self
            .wait_and_replay_sale(key, fingerprint, legacy_fp, req)
            .await?
        {
            return Ok(EngineOutcome::Handled((replay, None)));
        }
        Ok(EngineOutcome::Fallback(
            FallbackReason::IdempotencyConflictOrInFlight,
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
        let item_codes = ordered_item_codes(&req.items);
        let warehouse_name = req.warehouse.trim();
        let bin_pairs = ordered_bin_pairs(&item_codes, &[warehouse_name]);

        // RTT #1: Single pipelined `raw_sql` batch (0 COM_STMT_PREPARE/CLOSE):
        // 1. Atomic Idempotency Reservation FIRST (#22 §2)
        // 2. Canonical Item-before-Bin Locks (ASC order, zero Bin filesort!)
        // 3. Capture Posting DateTime + verify `REPEATABLE-READ` + check background request AFTER locks
        // 4. Load `tabSingles`, `tabDefaultValue`, and `tabWarehouse`
        let rtt1_sql = build_rtt1_sql(
            &auth.user,
            key,
            fingerprint,
            &item_codes,
            &bin_pairs,
            &[warehouse_name],
            self.lock_protocol,
            true,
            self.fastpath_bin_first,
        );

        let mut conn = self.pool.acquire().await?;
        let mut tx = conn.begin().await?;
        let rtt1 = match raw_fetch_all_tx(&mut tx, &rtt1_sql).await {
            Ok(rows) => {
                let parsed = parse_rtt1_rows(rows, true)?;
                if is_repeatable_read(&parsed.iso) {
                    parsed
                } else {
                    tx.rollback().await?;
                    raw_execute_conn(
                        &mut conn,
                        "SET SESSION transaction_isolation = 'REPEATABLE-READ'",
                    )
                    .await?;
                    tx = conn.begin().await?;
                    let rows2 = match raw_fetch_all_tx(&mut tx, &rtt1_sql).await {
                        Ok(r) => r,
                        Err(err) if is_duplicate_entry(&err) => {
                            tx.rollback().await?;
                            return self
                                .handle_sale_duplicate(key, fingerprint, legacy_fp, req)
                                .await;
                        }
                        Err(err) => return Err(EngineError::Db(err)),
                    };
                    let parsed2 = parse_rtt1_rows(rows2, true)?;
                    if !is_repeatable_read(&parsed2.iso) {
                        tx.rollback().await?;
                        return Err(EngineError::Internal(format!(
                            "Failed to enforce REPEATABLE-READ isolation (got {})",
                            parsed2.iso
                        )));
                    }
                    parsed2
                }
            }
            Err(err) if is_duplicate_entry(&err) => {
                tx.rollback().await?;
                return self
                    .handle_sale_duplicate(key, fingerprint, legacy_fp, req)
                    .await;
            }
            Err(err) => return Err(EngineError::Db(err)),
        };

        if rtt1.session_language != "en" {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                format!("unsupported_language:{}", rtt1.session_language),
            )));
        }
        let money_in_million = rtt1.money_in_million;
        if !rtt1.money_number_format_supported {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                "unsupported_number_format".to_string(),
            )));
        }

        if rtt1.has_bg_req {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::BackgroundQueueEnabled,
            ));
        }

        let Some(wh_snap) = rtt1.warehouses.get(warehouse_name).cloned() else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };

        let posting_dt = match resolve_captured_posting_datetime(
            &mut tx,
            rtt1.singles.time_zone.as_deref(),
            rtt1.utc_now,
        )
        .await?
        {
            Ok(dt) => dt,
            Err(reason) => {
                tx.rollback().await?;
                return Ok(EngineOutcome::Fallback(reason));
            }
        };
        let posting_date = posting_dt.date();
        let posting_time = posting_dt.time();

        let year = posting_date.year();
        let sinv_prefix = format!("ACC-SINV-{year}-");
        let sle_prefix = format!("MAT-SLE-{year}-");
        let gle_prefix = format!("ACC-GLE-{year}-");
        let ple_prefix = format!("ACC-PLE-{year}-");
        let parity_prefixes = [
            sinv_prefix.as_str(),
            sle_prefix.as_str(),
            gle_prefix.as_str(),
            ple_prefix.as_str(),
        ];

        // RTT #2: Single pipelined `raw_sql` batch for ALL remaining master data, guards,
        // `tabItem Price` (sorted in Rust -> zero filesort), `1x200` latest SLE `UNION ALL`,
        // and `0.09 ms` `tabSRE EXISTS LIMIT 1`!
        let (needs_uom_conv, needed_uoms) = collect_uom_needs(&rtt1.items_map, &req.items);
        let mop_trimmed = req
            .payment_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let rtt2_sql = build_sale_rtt2_sql(
            &wh_snap.company,
            posting_date,
            self.lock_protocol == StockLockProtocol::Adr0003,
            req.customer.trim(),
            req.price_list.trim(),
            mop_trimmed,
            &item_codes,
            &rtt1.loaded_item_codes,
            &rtt1.group_and_brand_parents,
            needs_uom_conv,
            &needed_uoms,
            &bin_pairs,
            if rollback_for_parity {
                Some(&parity_prefixes)
            } else {
                None
            },
        );
        let rtt2_rows = raw_fetch_all_tx(&mut tx, &rtt2_sql).await?;

        let warehouses_map = rtt1.warehouses;
        let mut items_map = rtt1.items_map;
        let mut bins_map = rtt1.bins_map;
        let rtt2 = parse_sale_rtt2_rows(
            rtt2_rows,
            &wh_snap.company,
            &rtt1.singles,
            posting_dt,
            &mut items_map,
            &mut bins_map,
            if rollback_for_parity {
                Some(&parity_prefixes)
            } else {
                None
            },
        )?;

        let Some(global_snap) = rtt2.global_snap else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };

        // Rare path: only scan per-(item, warehouse) SRE rows if ANY active SRE exists in DB!
        if rtt2.has_any_sre && !bin_pairs.is_empty() {
            apply_active_sre_flags(&mut tx, &bin_pairs, &mut bins_map).await?;
        }

        let parity_before = if rollback_for_parity {
            Some((rtt2.series_before, rtt2.day_gen_before))
        } else {
            None
        };

        let gate_snap = SaleGateSnapshot {
            posting_date,
            global: global_snap,
            warehouse: Some(wh_snap),
            customer: rtt2.customer,
            price_list: rtt2.price_list,
            payment_mode: rtt2.payment_mode,
            items: items_map,
            uom_conversions: rtt2.uom_conversions,
            uom_whole_number: rtt2.uom_whole_number,
            item_prices: rtt2.item_prices,
            bins: bins_map,
            warehouses: warehouses_map,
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

        if !g.disable_rounded_total && rounded_total <= Decimal::ZERO {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                "zero_rounded_total".to_string(),
            )));
        }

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
        let sii_names = generate_clustered_hashes(validated_lines.len());
        let sle_names = generate_clustered_hashes(validated_lines.len());

        for (idx, line) in validated_lines.iter().enumerate() {
            let key_pair = (line.item_code.clone(), wh.name.clone());
            let state = val_states
                .get_mut(&key_pair)
                .expect("validated bin state");
            let vctx = ValuationContext {
                valuation_method: line.valuation_method,
                currency_precision: g.currency_precision,
                float_precision: g.profit_day_float_precision,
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
        }

        // 7. Build Balanced GL & PLE before allocating `tabSeries`
        let fiscal_year = g.fiscal_year.clone().expect("validated fiscal year");
        let debit_to = g
            .default_receivable_account
            .clone()
            .expect("validated debit_to");
        let cost_center = g.cost_center.clone().expect("validated cost_center");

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

        // RTT #3: Allocate `tabSeries` ID for Sales Invoice ONLY in ONE `raw_sql` roundtrip!
        // (SLE & GL use 10-char clustered hashes with `to_rename = 1`, #78 finding #1D).
        let series_id = allocate_single_series_raw(&mut tx, &sinv_prefix).await?;
        let invoice_name = format_series_name(&sinv_prefix, series_id);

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

        if g.currency_fraction_units.is_some_and(|units| units < 0)
            || (g.currency_fraction_units.unwrap_or(0) > 0
                && g.currency_fraction.as_deref().is_none_or(str::is_empty))
        {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                "unsupported_currency_fraction".to_string(),
            )));
        }

        let amount_eligible_for_commission = validated_lines
            .iter()
            .zip(line_amounts.iter())
            .filter(|(line, _)| line.grant_commission)
            .map(|(_, amount)| *amount)
            .sum::<Decimal>();
        let words_amount = if g.disable_rounded_total {
            grand_total
        } else {
            rounded_total
        }
        .abs();
        let words_spec = CurrencyWordsSpec {
            main_currency: &g.company_currency,
            fraction_currency: g.currency_fraction.as_deref().filter(|v| !v.is_empty()),
            fraction_units: g.currency_fraction_units,
            in_million: money_in_million,
        };
        let in_words = money_in_words_en(words_amount, &words_spec);

        // 9. Build ALL Write Payloads in Rust, then fire RTT #4 as ONE multi-statement `raw_sql` batch!
        let si_insert = SalesInvoiceInsert {
            name: invoice_name.clone(),
            now: posting_dt,
            user: auth.user.clone(),
            company: g.company.clone(),
            naming_series: "ACC-SINV-.YYYY.-".to_string(),
            customer: cust.name.clone(),
            customer_name: cust.customer_name.clone(),
            title: None,
            customer_group: cust.customer_group.clone(),
            territory: cust.territory.clone(),
            posting_date,
            posting_time,
            due_date: posting_date,
            is_pos: i8::from(is_pos),
            set_warehouse: wh.name.clone(),
            cost_center: None,
            tax_category: String::new(),
            po_no: String::new(),
            language: cust
                .language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| rtt1.default_language.clone()),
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
            amount_eligible_for_commission,
            in_words: in_words.clone(),
            base_in_words: in_words,
            paid_amount,
            base_paid_amount: paid_amount,
            outstanding_amount,
            debit_to: debit_to.clone(),
            against_income_account: distinct_income_accounts.join(","),
            status: status.clone(),
            letter_head: rtt1.default_letter_head.clone().or_else(|| g.default_letter_head.clone()),
        };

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
            let item_snap = &gate_snap.items[&line.item_code];
            let pricing = sale_margin_pricing(
                line.price_list_rate,
                line.rate,
                g.currency_precision,
                g.float_precision,
                rm,
            );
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
                image: item_snap.image.clone().unwrap_or_default().trim().to_string(),
                qty: line.qty,
                stock_uom: line.stock_uom.clone(),
                uom: line.uom.clone(),
                conversion_factor: line.conversion_factor,
                stock_qty: line.stock_qty,
                price_list_rate: line.price_list_rate,
                margin_type: pricing.margin_type,
                margin_rate_or_amount: pricing.margin_rate_or_amount,
                rate_with_margin: pricing.rate_with_margin,
                discount_percentage: pricing.discount_percentage,
                discount_amount: pricing.discount_amount,
                rate: line.rate,
                amount: line_amounts[i],
                stock_uom_rate,
                income_account: line.income_account.clone(),
                expense_account: line.expense_account.clone(),
                warehouse: wh.name.clone(),
                incoming_rate: sle_out.consumed_unit_rate,
                actual_qty: bin_before.actual_qty,
                company_total_stock: item_snap.company_total_stock.unwrap_or_default(),
                cost_center: line.cost_center.clone(),
                grant_commission: i8::from(line.grant_commission),
            });
            sle_inserts.push(SleInsert {
                name: sle_names[i].clone(),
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

        let gl_names = generate_clustered_hashes(pending_gl.len());
        let named_gl: Vec<(String, _)> = gl_names.into_iter().zip(pending_gl).collect();
        let ple_names = generate_clustered_hashes(pending_ple.len());
        let named_ple: Vec<(String, _)> = ple_names.into_iter().zip(pending_ple).collect();

        // Assemble ONE pipelined multi-statement DML batch for RTT #4!
        let mut write_batch = String::with_capacity(4096 + validated_lines.len() * 640);
        append_sales_invoice_insert(&mut write_batch, &si_insert);
        append_sales_invoice_items_batch(&mut write_batch, posting_dt, &auth.user, &sii_inserts);
        if let Some(ref mop) = gate_snap.payment_mode {
            let sip_name = generate_clustered_hashes(1).pop().unwrap();
            let p = SalesInvoicePaymentInsert {
                name: sip_name,
                parent: invoice_name.clone(),
                mode_of_payment: mop.name.clone(),
                amount: paid_amount,
                account: mop.default_account.clone().expect("validated mop account"),
                payment_type: mop.payment_type.clone(),
            };
            append_sales_invoice_payment(&mut write_batch, posting_dt, &auth.user, &p);
        }
        append_sle_batch(&mut write_batch, posting_dt, &auth.user, &sle_inserts);
        append_bin_update_batch(&mut write_batch, posting_dt, &auth.user, &bin_updates);
        append_gl_batch(&mut write_batch, posting_dt, &auth.user, &named_gl);
        append_ple_batch(&mut write_batch, posting_dt, &auth.user, &named_ple);
        append_bump_dirty_day_ordered(
            &mut write_batch,
            &g.company,
            posting_date,
            g.profit_day_currency_precision,
            g.profit_day_float_precision,
            g.rounding_method,
        );
        append_bind_idempotency(&mut write_batch, key, "Sales Invoice", &invoice_name);

        // RTT #4: Execute ALL 9 writes in ONE single MariaDB roundtrip!
        if let Err(err) = raw_execute_tx(&mut tx, &write_batch).await {
            tx.rollback().await?;
            return Err(EngineError::Db(err));
        }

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
                &parity_prefixes,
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

        // Phase 4: Zero pre-tx roundtrips on normal new vouchers! Replay triggers on RTT #1 `1062`.
        execute_with_transaction_retries(
            || {
                self.execute_transfer_once(auth, req, &key, &fingerprint, rollback_for_parity)
            },
            |err| async move {
                let confirmed = self
                    .confirm_generated_name_duplicate(&err, TRANSFER_GENERATED_ROW_TABLES)
                    .await
                    .unwrap_or(false);
                (confirmed, err)
            },
        )
        .await
    }

    async fn handle_transfer_duplicate(
        &self,
        key: &str,
        fingerprint: &str,
        printer_type: PrinterType,
    ) -> EngineResult<(SubmitTransferResponse, Option<Value>)> {
        if let Some(replay) = self
            .wait_and_replay_transfer(key, fingerprint, printer_type)
            .await?
        {
            return Ok(EngineOutcome::Handled((replay, None)));
        }
        Ok(EngineOutcome::Fallback(
            FallbackReason::IdempotencyConflictOrInFlight,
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
        let item_codes = ordered_item_codes(&req.items);
        let src_wh_name = req.source_warehouse.trim();
        let dst_wh_name = req.target_warehouse.trim();
        let bin_pairs = ordered_bin_pairs(&item_codes, &[src_wh_name, dst_wh_name]);

        // RTT #1: Reserve idempotency + lock Items (`FOR UPDATE`) + lock Bins (`FOR UPDATE`) +
        // capture NOW/UTC/isolation + load `tabSingles`, `tabDefaultValue`, and both Warehouses!
        let rtt1_sql = build_rtt1_sql(
            &auth.user,
            key,
            fingerprint,
            &item_codes,
            &bin_pairs,
            &[src_wh_name, dst_wh_name],
            self.lock_protocol,
            false,
            self.fastpath_bin_first,
        );

        let mut conn = self.pool.acquire().await?;
        let mut tx = conn.begin().await?;
        let rtt1 = match raw_fetch_all_tx(&mut tx, &rtt1_sql).await {
            Ok(rows) => {
                let parsed = parse_rtt1_rows(rows, false)?;
                if is_repeatable_read(&parsed.iso) {
                    parsed
                } else {
                    tx.rollback().await?;
                    raw_execute_conn(
                        &mut conn,
                        "SET SESSION transaction_isolation = 'REPEATABLE-READ'",
                    )
                    .await?;
                    tx = conn.begin().await?;
                    let rows2 = match raw_fetch_all_tx(&mut tx, &rtt1_sql).await {
                        Ok(r) => r,
                        Err(err) if is_duplicate_entry(&err) => {
                            tx.rollback().await?;
                            return self
                                .handle_transfer_duplicate(key, fingerprint, req.printer_type)
                                .await;
                        }
                        Err(err) => return Err(EngineError::Db(err)),
                    };
                    let parsed2 = parse_rtt1_rows(rows2, false)?;
                    if !is_repeatable_read(&parsed2.iso) {
                        tx.rollback().await?;
                        return Err(EngineError::Internal(format!(
                            "Failed to enforce REPEATABLE-READ isolation (got {})",
                            parsed2.iso
                        )));
                    }
                    parsed2
                }
            }
            Err(err) if is_duplicate_entry(&err) => {
                tx.rollback().await?;
                return self
                    .handle_transfer_duplicate(key, fingerprint, req.printer_type)
                    .await;
            }
            Err(err) => return Err(EngineError::Db(err)),
        };

        let src_wh = rtt1.warehouses.get(src_wh_name).cloned();
        let dst_wh = rtt1.warehouses.get(dst_wh_name).cloned();
        let Some(ref src_ref) = src_wh else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };

        let posting_dt = match resolve_captured_posting_datetime(
            &mut tx,
            rtt1.singles.time_zone.as_deref(),
            rtt1.utc_now,
        )
        .await?
        {
            Ok(dt) => dt,
            Err(reason) => {
                tx.rollback().await?;
                return Ok(EngineOutcome::Fallback(reason));
            }
        };
        let posting_date = posting_dt.date();
        let posting_time = posting_dt.time();

        let year = posting_date.year();
        let ste_prefix = format!("MAT-STE-{year}-");
        let sle_prefix = format!("MAT-SLE-{year}-");
        let gle_prefix = format!("ACC-GLE-{year}-");
        let parity_prefixes = [ste_prefix.as_str(), sle_prefix.as_str(), gle_prefix.as_str()];

        // RTT #2: Single pipelined `raw_sql` batch for Company/Currency/Guards, Barcodes,
        // UOM metadata, `1x200` latest SLE `UNION ALL`, and `0.09 ms` `tabSRE EXISTS LIMIT 1`!
        let (needs_uom_conv, needed_uoms) = collect_uom_needs(&rtt1.items_map, &req.items);
        let rtt2_sql = build_transfer_rtt2_sql(
            &src_ref.company,
            posting_date,
            &item_codes,
            &rtt1.loaded_item_codes,
            &rtt1.group_and_brand_parents,
            needs_uom_conv,
            &needed_uoms,
            &bin_pairs,
            if rollback_for_parity {
                Some(&parity_prefixes)
            } else {
                None
            },
        );
        let rtt2_rows = raw_fetch_all_tx(&mut tx, &rtt2_sql).await?;

        let warehouses_map = rtt1.warehouses;
        let mut items_map = rtt1.items_map;
        let mut bins_map = rtt1.bins_map;
        let rtt2 = parse_transfer_rtt2_rows(
            rtt2_rows,
            &src_ref.company,
            &rtt1.singles,
            posting_dt,
            &mut items_map,
            &mut bins_map,
            if rollback_for_parity {
                Some(&parity_prefixes)
            } else {
                None
            },
        )?;

        let Some(global_snap) = rtt2.global_snap else {
            tx.rollback().await?;
            return Ok(EngineOutcome::Fallback(
                FallbackReason::MissingBinOrMasterData,
            ));
        };

        if rtt2.has_any_sre && !bin_pairs.is_empty() {
            apply_active_sre_flags(&mut tx, &bin_pairs, &mut bins_map).await?;
        }

        let parity_series_before = if rollback_for_parity {
            Some(rtt2.series_before)
        } else {
            None
        };

        let gate_snap = TransferGateSnapshot {
            posting_date,
            global: global_snap,
            source_warehouse: src_wh,
            target_warehouse: dst_wh,
            items: items_map,
            uom_conversions: rtt2.uom_conversions,
            uom_whole_number: rtt2.uom_whole_number,
            bins: bins_map,
            warehouses: warehouses_map,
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
        let src_account = resolve_warehouse_account(
            src,
            &gate_snap.warehouses,
            g.default_inventory_account.as_deref(),
        )
        .expect("validated src account");
        let dst_account = resolve_warehouse_account(
            dst,
            &gate_snap.warehouses,
            g.default_inventory_account.as_deref(),
        )
        .expect("validated dst account");

        let sed_names = generate_clustered_hashes(validated_lines.len());
        let sle_names = generate_clustered_hashes(validated_lines.len() * 2);
        let mut sed_data = Vec::with_capacity(validated_lines.len());
        let mut sle_pairs = Vec::with_capacity(validated_lines.len() * 2);
        let mut gl_rows = Vec::with_capacity(validated_lines.len());
        let mut total_outgoing_value = Decimal::ZERO;

        for (i, line) in validated_lines.iter().enumerate() {
            let vctx = ValuationContext {
                valuation_method: line.valuation_method,
                currency_precision: g.currency_precision,
                float_precision: g.profit_day_float_precision,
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

            let outward_value = (-out_sle.stock_value_difference).round_dp(9);
            let inward_rate = decimal_from_python_f64(
                decimal_to_clean_f64(outward_value) / decimal_to_clean_f64(line.transfer_qty),
            );
            if out_sle.consumed_unit_rate <= Decimal::ZERO || inward_rate <= Decimal::ZERO {
                tx.rollback().await?;
                return Ok(EngineOutcome::Fallback(FallbackReason::UnknownEdgeCase(
                    "zero_valuation_rate_transfer".to_string(),
                )));
            }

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

            let sed_name = sed_names[i].clone();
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
        let gl_spec_proto = TransferGlSpec {
            company: g.company.clone(),
            currency: g.company_currency.clone(),
            fiscal_year: fiscal_year.clone(),
            posting_date,
            stock_entry_name: String::new(),
            source_warehouse_account: src_account.clone(),
            target_warehouse_account: dst_account.clone(),
            stock_adjustment_account: stock_adj_account.clone(),
            cost_center: cost_center.clone(),
            enable_perpetual_inventory: g.enable_perpetual_inventory,
            currency_precision: g.currency_precision,
            rounding_method: rm,
            rows: gl_rows,
        };
        let mut pending_gl = match build_native_transfer_gl(&gl_spec_proto)? {
            EngineOutcome::Handled(entries) => entries,
            EngineOutcome::Fallback(reason) => {
                tx.rollback().await?;
                return Ok(EngineOutcome::Fallback(reason));
            }
        };

        // RTT #3: Allocate `tabSeries` ID for Stock Entry ONLY in ONE `raw_sql` roundtrip!
        let series_id = allocate_single_series_raw(&mut tx, &ste_prefix).await?;
        let stock_entry_name = format_series_name(&ste_prefix, series_id);

        for g_row in &mut pending_gl {
            g_row.voucher_no = stock_entry_name.clone();
        }

        // 9. Build ALL Write Payloads in Rust, then fire RTT #4 as ONE multi-statement `raw_sql` batch!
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

        let mut sle_inserts = Vec::with_capacity(sle_pairs.len());
        for (idx, (line, sed_name, wh_name, sle_out)) in sle_pairs.into_iter().enumerate() {
            sle_inserts.push(SleInsert {
                name: sle_names[idx].clone(),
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

        let gl_names = generate_clustered_hashes(pending_gl.len());
        let named_gl: Vec<(String, _)> = gl_names.into_iter().zip(pending_gl).collect();

        let mut write_batch = String::with_capacity(4096 + validated_lines.len() * 960);
        append_stock_entry_insert(&mut write_batch, &se_insert);
        append_stock_entry_details_batch(&mut write_batch, posting_dt, &auth.user, &sed_inserts);
        append_sle_batch(&mut write_batch, posting_dt, &auth.user, &sle_inserts);
        append_bin_update_batch(&mut write_batch, posting_dt, &auth.user, &bin_updates);
        append_gl_batch(&mut write_batch, posting_dt, &auth.user, &named_gl);
        append_record_dirty_range(
            &mut write_batch,
            &g.company,
            posting_date,
            "Stock Entry",
            &stock_entry_name,
        );
        append_bind_idempotency(&mut write_batch, key, "Stock Entry", &stock_entry_name);

        // RTT #4: Execute ALL 7 writes in ONE single MariaDB roundtrip!
        if let Err(err) = raw_execute_tx(&mut tx, &write_batch).await {
            tx.rollback().await?;
            return Err(EngineError::Db(err));
        }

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
            let transfer_context = json!({
                "source_warehouse": src.name.clone(),
                "target_warehouse": dst.name.clone(),
                "source_stock_account": src_account,
                "target_stock_account": dst_account,
                "stock_adjustment_account": stock_adj_account,
                "item_wise_inventory_account": g.enable_item_wise_inventory_account,
            });
            // Read back ACTUAL MariaDB rows & deltas inside the tx BEFORE rollback (#53 finding #6).
            let tables = read_back_transfer_parity_tables(
                &mut tx,
                &stock_entry_name,
                &g.company,
                &bin_pairs,
                &gate_snap.bins,
                &series_before,
                &parity_prefixes,
                key,
                transfer_context,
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
                if let Some((resp, docstatus, currency_precision)) = loaded {
                    if docstatus != 1 {
                        return Err(cancelled_voucher_error("Sales Invoice", &doc_name));
                    }
                    let rounding_method = resolve_rounding_method_pool(&self.pool).await?;
                    if !legacy_sale_response_matches(
                        &resp,
                        req,
                        currency_precision,
                        rounding_method,
                    ) {
                        return Err(replay_conflict_error(key));
                    }
                    return Ok(Some(resp));
                }
                return Ok(None);
            }
        }

        let Some((resp, docstatus, _)) = self
            .load_sale_response_from_db(&doc_name, req.printer_type)
            .await?
        else {
            return Ok(None);
        };
        if docstatus != 1 {
            return Err(cancelled_voucher_error("Sales Invoice", &doc_name));
        }
        Ok(Some(resp))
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
                    `currency`, `rounded_total`, `grand_total`, `disable_rounded_total`, `docstatus` \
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
        let disable_rounded_total: i8 = si_row.try_get("disable_rounded_total")?;
        let payable = if disable_rounded_total == 0 && !rounded_total.is_zero() {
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
            "SELECT `name`, `company`, `posting_date`, `from_warehouse`, `to_warehouse`, `docstatus` \
             FROM `{TAB_STOCK_ENTRY}` WHERE `name` = ? LIMIT 1"
        );
        let Some(se_row) = sqlx::query(&se_sql)
            .bind(ste_name)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(None);
        };
        let docstatus: i8 = se_row.try_get("docstatus")?;
        if docstatus != 1 {
            return Err(cancelled_voucher_error("Stock Entry", ste_name));
        }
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
            if auth.is_restricted || !auth.user_permissions.is_empty() {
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
                        resp.status = "needs_review".to_string();
                        resp.error =
                            Some(cancelled_voucher_status_json("Sales Invoice", &inv_name));
                    } else {
                        resp.voucher_no = Some(inv_name);
                        resp.receipt = Some(sale_resp);
                    }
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
            {
                if let Some((sale_resp, docstatus, _)) = self
                    .load_sale_response_from_db(&inv_name, PrinterType::Voucher)
                    .await?
                {
                    let mut response = SaleStatusResponse {
                        client_voucher_id: client_id.clone(),
                        request_id: None,
                        status: "posted".to_string(),
                        accepted_at: None,
                        pending_age_seconds: None,
                        attempts: 0,
                        status_url: format_status_url(&client_id),
                        voucher_no: None,
                        receipt: None,
                        error: None,
                    };
                    if docstatus == 1 {
                        response.voucher_no = Some(inv_name);
                        response.receipt = Some(sale_resp);
                    } else {
                        response.status = "needs_review".to_string();
                        response.error =
                            Some(cancelled_voucher_status_json("Sales Invoice", &inv_name));
                    }
                    return Ok(EngineOutcome::Handled(response));
                }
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
            ("Account", "read"),
            ("Cost Center", "read"),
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
// Phase 4 Pipelined Multi-Statement `raw_sql` Builders & Row Dispatchers
// ---------------------------------------------------------------------------

struct SinglesSnapshot {
    rounding_method: RoundingMethod,
    currency_precision_setting: Option<i32>,
    float_precision_setting: Option<i32>,
    profit_day_currency_precision: i32,
    profit_day_float_precision: i32,
    time_zone: Option<String>,
    system_language: Option<String>,
    disable_rounded_total: bool,
    allow_negative_stock: bool,
    auto_insert_price_list_rate_if_missing: bool,
    update_existing_price_list_rate: bool,
    stock_frozen_upto_days: i32,
    allow_multiple_items: bool,
    validate_selling_price: bool,
    so_required: bool,
    dn_required: bool,
    enable_discount_accounting: bool,
    sales_update_each_transaction: bool,
    stock_frozen_upto: Option<NaiveDate>,
    acc_frozen_upto: Option<NaiveDate>,
}

struct Rtt1Parsed {
    items_map: BTreeMap<String, ItemSnapshot>,
    loaded_item_codes: Vec<String>,
    group_and_brand_parents: Vec<String>,
    bins_map: BTreeMap<(String, String), BinAndSleSnapshot>,
    utc_now: NaiveDateTime,
    iso: String,
    has_bg_req: bool,
    singles: SinglesSnapshot,
    session_language: String,
    default_language: Option<String>,
    default_letter_head: Option<String>,
    money_in_million: bool,
    money_number_format_supported: bool,
    warehouses: BTreeMap<String, WarehouseSnapshot>,
}

struct SaleRtt2Parsed {
    global_snap: Option<GlobalAndCompanySnapshot>,
    has_any_sre: bool,
    customer: Option<CustomerSnapshot>,
    price_list: Option<PriceListSnapshot>,
    payment_mode: Option<ModeOfPaymentSnapshot>,
    uom_conversions: BTreeMap<(String, String), Decimal>,
    uom_whole_number: BTreeMap<String, bool>,
    item_prices: Vec<ItemPriceCandidate>,
    series_before: BTreeMap<String, i64>,
    day_gen_before: i64,
}

struct TransferRtt2Parsed {
    global_snap: Option<GlobalAndCompanySnapshot>,
    has_any_sre: bool,
    uom_conversions: BTreeMap<(String, String), Decimal>,
    uom_whole_number: BTreeMap<String, bool>,
    series_before: BTreeMap<String, i64>,
}

#[inline]
fn is_repeatable_read(iso: &str) -> bool {
    iso.trim()
        .to_ascii_uppercase()
        .replace('_', "-")
        == "REPEATABLE-READ"
}

fn collect_uom_needs(
    items_map: &BTreeMap<String, ItemSnapshot>,
    req_items: &[khitmee_proto::wire::VoucherItemInput],
) -> (bool, Vec<String>) {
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
    (needs_conversion_lookup, needed_uoms.into_iter().collect())
}

#[allow(clippy::too_many_arguments)]
fn build_rtt1_sql(
    user: &str,
    idem_key: &str,
    fingerprint: &str,
    item_codes: &[String],
    bin_pairs: &[(String, String)],
    warehouses: &[&str],
    protocol: StockLockProtocol,
    ordinary_sale: bool,
    fastpath_bin_first: bool,
) -> String {
    let mut sql = String::with_capacity(2048 + item_codes.len() * 64 + bin_pairs.len() * 64);

    // 1. Atomic Idempotency Reservation FIRST (#22 §2)
    append_reserve_idempotency(
        &mut sql,
        &generate_frappe_hash(),
        user,
        idem_key,
        fingerprint,
    );

    if fastpath_bin_first {
        append_lock_and_load_bins(&mut sql, bin_pairs);
        append_lock_and_load_items(&mut sql, item_codes, protocol, ordinary_sale, true);
    } else {
        append_lock_and_load_items(&mut sql, item_codes, protocol, ordinary_sale, false);
        append_lock_and_load_bins(&mut sql, bin_pairs);
    }

    // 3. Timestamp + Isolation + optional Background Request check STRICTLY AFTER stock locks!
    sql.push_str(
        "SELECT 3 AS `__rs`, UTC_TIMESTAMP(6) AS `utc_now`, @@transaction_isolation AS `iso`, ",
    );
    if ordinary_sale {
        let _ = write!(
            sql,
            "EXISTS(SELECT 1 FROM `{TAB_KHITMEE_SALE_POSTING_REQUEST}` WHERE `idempotency_key` = "
        );
        push_sql_str(&mut sql, idem_key);
        sql.push_str(" LIMIT 1) AS `has_bg_req`;\n");
    } else {
        sql.push_str("0 AS `has_bg_req`;\n");
    }

    // 4. `tabSingles` settings (`LOCK IN SHARE MODE` for Adr0003 sales)
    let lock_suffix = if protocol == StockLockProtocol::Adr0003 && ordinary_sale {
        " LOCK IN SHARE MODE"
    } else {
        ""
    };
    let _ = writeln!(
        sql,
        "SELECT 4 AS `__rs`, `doctype`, `field`, `value` FROM `{TAB_SINGLES}` \
         WHERE (`doctype` = 'System Settings' AND `field` IN ('rounding_method', 'currency_precision', 'float_precision', 'time_zone', 'language')) \
            OR (`doctype` = 'Global Defaults' AND `field` IN ('disable_rounded_total')) \
            OR (`doctype` = 'Stock Settings' AND `field` IN ('allow_negative_stock', 'stock_frozen_upto', 'stock_frozen_upto_days', 'auto_insert_price_list_rate_if_missing', 'update_existing_price_list_rate')) \
            OR (`doctype` = 'Selling Settings' AND `field` IN ('allow_multiple_items', 'validate_selling_price', 'so_required', 'dn_required', 'enable_discount_accounting', 'sales_update_frequency')) \
            OR (`doctype` = 'Accounts Settings' AND `field` IN ('acc_frozen_upto')){lock_suffix};"
    );

    // 5. `tabDefaultValue` defaults for Profit Day State flags
    sql.push_str(
        "SELECT 5 AS `__rs`, `defkey`, `defvalue` FROM `tabDefaultValue` \
         WHERE `parent` = '__default' AND `defkey` IN ('currency_precision', 'float_precision', 'rounding_method', 'disable_rounded_total', 'number_format', 'letter_head', 'language');\n",
    );

    // 6. `tabWarehouse` lookup (resolves `company` before RTT #2!)
    let mut uniq_wh: BTreeSet<&str> = BTreeSet::new();
    for &w in warehouses {
        uniq_wh.insert(w);
    }
    if !uniq_wh.is_empty() {
        let _ = write!(
            sql,
            "SELECT DISTINCT 6 AS `__rs`, w.`name`, w.`company`, w.`is_group`, w.`disabled`, \
                    w.`account`, w.`parent_warehouse`, w.`warehouse_type` \
             FROM `{TAB_WAREHOUSE}` AS w \
             WHERE EXISTS(SELECT 1 FROM `{TAB_WAREHOUSE}` AS sel \
                          WHERE sel.`name` IN ("
        );
        push_sql_str_list(&mut sql, uniq_wh.iter().copied());
        sql.push_str(
            ") AND sel.`company` = w.`company` \
               AND w.`lft` <= sel.`lft` AND w.`rgt` >= sel.`rgt`);\n",
        );
    }

    sql.push_str("SELECT 7 AS `__rs`, `language` FROM `tabUser` WHERE `name` = ");
    push_sql_str(&mut sql, user);
    sql.push_str(" LIMIT 1;\n");
    sql.push_str("SELECT 8 AS `__rs`, `number_format` FROM `tabLanguage` WHERE `name` = 'en' LIMIT 1;\n");

    sql
}

fn parse_rtt1_rows(
    rows: Vec<sqlx::mysql::MySqlRow>,
    _ordinary_sale: bool,
) -> Result<Rtt1Parsed, EngineError> {
    let mut items_map = BTreeMap::new();
    let mut loaded_item_codes = Vec::new();
    let mut group_and_brand_set: BTreeSet<String> = BTreeSet::new();
    let mut bins_map = BTreeMap::new();
    let mut utc_now: Option<NaiveDateTime> = None;
    let mut iso = String::new();
    let mut has_bg_req = false;
    let mut singles_map: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut def_map: BTreeMap<String, String> = BTreeMap::new();
    let mut warehouses = BTreeMap::new();
    let mut user_language: Option<String> = None;
    let mut en_number_format: Option<String> = None;

    for r in rows {
        let rs: i64 = r.try_get("__rs")?;
        match rs {
            1 => {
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
                    group_and_brand_set.insert(ig.clone());
                }
                if let Some(ref b) = brand
                    && !b.is_empty()
                {
                    group_and_brand_set.insert(b.clone());
                }
                loaded_item_codes.push(name.clone());
                items_map.insert(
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
                        end_of_life: r
                            .try_get::<Option<String>, _>("end_of_life")?
                            .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()),
                        has_variants: r.try_get::<i8, _>("has_variants")? != 0,
                        is_stock_item: r.try_get::<i8, _>("is_stock_item")? != 0,
                        is_sales_item: r.try_get::<i8, _>("is_sales_item")? != 0,
                        is_fixed_asset: r.try_get::<i8, _>("is_fixed_asset")? != 0,
                        has_serial_no: r.try_get::<i8, _>("has_serial_no")? != 0,
                        has_batch_no: r.try_get::<i8, _>("has_batch_no")? != 0,
                        allow_negative_stock: r.try_get::<i8, _>("allow_negative_stock")? != 0,
                        enable_deferred_revenue: r.try_get::<i8, _>("enable_deferred_revenue")?
                            != 0,
                        valuation_method: r.try_get("valuation_method")?,
                        grant_commission: r.try_get::<i8, _>("grant_commission")? != 0,
                        max_discount: r
                            .try_get::<Option<Decimal>, _>("max_discount")?
                            .unwrap_or(Decimal::ZERO),
                        delivered_by_supplier: r
                            .try_get::<Option<i8>, _>("delivered_by_supplier")?
                            .unwrap_or(0)
                            != 0,
                        inspection_required_before_delivery: r
                            .try_get::<Option<i8>, _>("inspection_required_before_delivery")?
                            .unwrap_or(0)
                            != 0,
                        is_customer_provided_item: r
                            .try_get::<Option<i8>, _>("is_customer_provided_item")?
                            .unwrap_or(0)
                            != 0,
                        image: r.try_get("image")?,
                        company_total_stock: None,
                        barcode: None,
                        income_account_override: None,
                        expense_account_override: None,
                        selling_cost_center_override: None,
                        buying_cost_center_override: None,
                        has_group_or_brand_default_override: false,
                        has_item_tax_template: false,
                        is_product_bundle: false,
                    },
                );
            }
            2 => {
                let item_code: String = r.try_get("item_code")?;
                let warehouse: String = r.try_get("warehouse")?;
                bins_map.insert(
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
                        reserved_qty_for_production_plan: r
                            .try_get("reserved_qty_for_production_plan")?,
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
            3 => {
                utc_now = Some(r.try_get("utc_now")?);
                iso = r.try_get::<Option<String>, _>("iso")?.unwrap_or_default();
                has_bg_req = r.try_get::<i64, _>("has_bg_req")? != 0;
            }
            4 => {
                let dt: String = r.try_get("doctype")?;
                let f: String = r.try_get("field")?;
                if let Some(val) = r.try_get::<Option<String>, _>("value")? {
                    singles_map.insert((dt, f), val);
                }
            }
            5 => {
                let k: String = r.try_get("defkey")?;
                if let Some(val) = r.try_get::<Option<String>, _>("defvalue")? {
                    def_map.insert(k, val);
                }
            }
            6 => {
                let wh = WarehouseSnapshot {
                    name: r.try_get("name")?,
                    company: r.try_get::<Option<String>, _>("company")?.unwrap_or_default(),
                    is_group: r.try_get::<i8, _>("is_group")? != 0,
                    disabled: r.try_get::<i8, _>("disabled")? != 0,
                    account: r.try_get("account")?,
                    parent_warehouse: r.try_get("parent_warehouse")?,
                    warehouse_type: r.try_get("warehouse_type")?,
                };
                warehouses.insert(wh.name.clone(), wh);
            }
            7 => {
                user_language = r.try_get("language")?;
            }
            8 => {
                en_number_format = r.try_get("number_format")?;
            }
            _ => {}
        }
    }

    let get_s = |dt: &str, f: &str| {
        singles_map
            .get(&(dt.to_string(), f.to_string()))
            .map(String::as_str)
    };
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
        .filter(|&v| v != 0)
        .unwrap_or(3);
    let profit_day_float_precision = def_map
        .get("float_precision")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&v| v != 0)
        .unwrap_or(2);
    let singles_disable_rounded_total = parse_bool(get_s("Global Defaults", "disable_rounded_total"));
    let default_disable_rounded_total = def_map
        .get("disable_rounded_total")
        .map(|s| parse_bool(Some(s.as_str())));
    let disable_rounded_total = default_disable_rounded_total.unwrap_or(singles_disable_rounded_total);

    let singles = SinglesSnapshot {
        rounding_method,
        currency_precision_setting: parse_opt_i32(get_s("System Settings", "currency_precision")),
        float_precision_setting: parse_opt_i32(get_s("System Settings", "float_precision")),
        profit_day_currency_precision,
        profit_day_float_precision,
        time_zone: get_s("System Settings", "time_zone")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        system_language: get_s("System Settings", "language")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        disable_rounded_total,
        allow_negative_stock: parse_bool(get_s("Stock Settings", "allow_negative_stock")),
        auto_insert_price_list_rate_if_missing: parse_bool(get_s(
            "Stock Settings",
            "auto_insert_price_list_rate_if_missing",
        )),
        update_existing_price_list_rate: parse_bool(get_s(
            "Stock Settings",
            "update_existing_price_list_rate",
        )),
        stock_frozen_upto_days: parse_opt_i32(get_s("Stock Settings", "stock_frozen_upto_days"))
            .unwrap_or(0),
        allow_multiple_items: parse_bool(get_s("Selling Settings", "allow_multiple_items")),
        validate_selling_price: parse_bool(get_s("Selling Settings", "validate_selling_price")),
        so_required: get_s("Selling Settings", "so_required")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")),
        dn_required: get_s("Selling Settings", "dn_required")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")),
        enable_discount_accounting: parse_bool(get_s(
            "Selling Settings",
            "enable_discount_accounting",
        )),
        sales_update_each_transaction: get_s("Selling Settings", "sales_update_frequency")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("each transaction")),
        stock_frozen_upto: parse_date(get_s("Stock Settings", "stock_frozen_upto")),
        acc_frozen_upto: parse_date(get_s("Accounts Settings", "acc_frozen_upto")),
    };

    let non_empty_owned = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
    let session_language = non_empty_owned(user_language)
        .or_else(|| singles.system_language.clone())
        .unwrap_or_else(|| "en".to_string());
    let number_format = if session_language == "en" {
        non_empty_owned(en_number_format)
    } else {
        None
    }
    .or_else(|| def_map.get("number_format").cloned())
    .unwrap_or_else(|| "#,###.##".to_string());
    let money_in_million = number_format != "#,##,###.##";
    let money_number_format_supported = matches!(
        number_format.as_str(),
        "#,###.##"
            | "#.###,##"
            | "# ###.##"
            | "# ###,##"
            | "#'###.##"
            | "#, ###.##"
            | "#,##,###.##"
            | "#,###.###"
            | "#.###"
            | "#,###"
            | "#.########"
    );

    Ok(Rtt1Parsed {
        items_map,
        loaded_item_codes,
        group_and_brand_parents: group_and_brand_set.into_iter().collect(),
        bins_map,
        utc_now: utc_now
            .ok_or_else(|| EngineError::Internal("RTT #1 missing utc_now row".to_string()))?,
        iso,
        has_bg_req,
        singles,
        session_language,
        default_language: def_map
            .get("language")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        default_letter_head: def_map.get("letter_head").cloned().filter(|v| !v.is_empty()),
        money_in_million,
        money_number_format_supported,
        warehouses,
    })
}

fn append_company_and_guards_rs10(
    sql: &mut String,
    company: &str,
    posting_date: NaiveDate,
    lock_share_company: bool,
    check_sale_guards: bool,
) {
    let target_doctype = if check_sale_guards {
        "Sales Invoice"
    } else {
        "Stock Entry"
    };
    let lock_suffix = if lock_share_company {
        " LOCK IN SHARE MODE"
    } else {
        ""
    };
    let _ = write!(
        sql,
        "SELECT 10 AS `__rs`, \
                c.`name`, c.`default_currency`, c.`default_receivable_account`, \
                c.`default_income_account`, c.`default_expense_account`, \
                c.`default_inventory_account`, c.`stock_adjustment_account`, \
                c.`round_off_account`, c.`round_off_cost_center`, c.`cost_center`, \
                c.`enable_perpetual_inventory`, c.`enable_item_wise_inventory_account`, \
                c.`valuation_method`, c.`default_letter_head`, \
                c.`sample_retention_warehouse`, c.`reporting_currency`, \
                c.`payment_terms` AS `company_payment_terms`, \
                (COALESCE(c.`credit_limit`, 0) > 0) AS `company_has_credit_limit`, \
                cur.`smallest_currency_fraction_value`, cur.`number_format`, cur.`fraction`, cur.`fraction_units`, \
                (SELECT fy.`name` FROM `{TAB_FISCAL_YEAR}` AS fy \
                 LEFT JOIN `{TAB_FISCAL_YEAR_COMPANY}` AS fyc ON fyc.`parent` = fy.`name` \
                 WHERE fy.`disabled` = 0 AND fy.`year_start_date` <= "
    );
    push_sql_date(sql, posting_date);
    sql.push_str(" AND fy.`year_end_date` >= ");
    push_sql_date(sql, posting_date);
    sql.push_str(" AND (fyc.`company` IS NULL OR fyc.`company` = ");
    push_sql_str(sql, company);
    sql.push_str(") ORDER BY (fyc.`company` = ");
    push_sql_str(sql, company);
    sql.push_str(
        ") DESC, fy.`name` ASC LIMIT 1) AS `fiscal_year`, \
         (EXISTS(SELECT 1 FROM `tabAccounting Dimension` WHERE `disabled` = 0 LIMIT 1) \
          OR EXISTS(SELECT 1 FROM `tabAccounting Dimension Filter` WHERE `disabled` = 0 LIMIT 1) \
          OR EXISTS(SELECT 1 FROM `tabInventory Dimension` LIMIT 1)) AS `has_dims`, ",
    );
    if check_sale_guards {
        let _ = write!(
            sql,
            "EXISTS(SELECT 1 FROM `{TAB_PRICING_RULE}` WHERE `disable` = 0 LIMIT 1) AS `has_pr`, \
             (EXISTS(SELECT 1 FROM `tabSales Taxes and Charges Template` \
                     WHERE `company` = "
        );
        push_sql_str(sql, company);
        sql.push_str(
            " AND `is_default` = 1 AND `disabled` = 0 LIMIT 1) \
              OR EXISTS(SELECT 1 FROM `tabTax Rule` WHERE `tax_type` = 'Sales' LIMIT 1)) AS `has_tax_tpl`, \
             EXISTS(SELECT 1 FROM `tabItem Tax` WHERE `parenttype` = 'Item Group' LIMIT 1) AS `has_item_group_tax`, \
             (EXISTS(SELECT 1 FROM `tabAuthorization Rule` WHERE `docstatus` != 2 AND `transaction` = 'Sales Invoice' LIMIT 1) \
              OR EXISTS(SELECT 1 FROM `tabCost Center Allocation` WHERE `company` = ",
        );
        push_sql_str(sql, company);
        sql.push_str(" AND `docstatus` = 1 AND `valid_from` <= ");
        push_sql_date(sql, posting_date);
        sql.push_str(" LIMIT 1) OR EXISTS(SELECT 1 FROM `tabBudget` WHERE `company` = ");
        push_sql_str(sql, company);
        sql.push_str(" AND `docstatus` = 1 LIMIT 1)) AS `has_governance_rule`, ");
    } else {
        sql.push_str(
            "0 AS `has_pr`, 0 AS `has_tax_tpl`, 0 AS `has_item_group_tax`, \
             (EXISTS(SELECT 1 FROM `tabCost Center Allocation` WHERE `company` = ",
        );
        push_sql_str(sql, company);
        sql.push_str(" AND `docstatus` = 1 AND `valid_from` <= ");
        push_sql_date(sql, posting_date);
        sql.push_str(" LIMIT 1) OR EXISTS(SELECT 1 FROM `tabBudget` WHERE `company` = ");
        push_sql_str(sql, company);
        sql.push_str(" AND `docstatus` = 1 LIMIT 1) OR EXISTS(SELECT 1 FROM `tabPutaway Rule` WHERE `company` = ");
        push_sql_str(sql, company);
        sql.push_str(" AND `disable` = 0 LIMIT 1)) AS `has_governance_rule`, ");
    }
    sql.push_str("(EXISTS(SELECT 1 FROM `tabProperty Setter` WHERE `doc_type` = ");
    push_sql_str(sql, target_doctype);
    sql.push_str(
        " AND ((`field_name` = 'naming_series' AND `property` IN ('default', 'options')) OR `property` = 'autoname') LIMIT 1) \
         OR EXISTS(SELECT 1 FROM `tabDocument Naming Rule` WHERE `document_type` = ",
    );
    push_sql_str(sql, target_doctype);
    sql.push_str(
        " AND `disabled` = 0 LIMIT 1)) AS `has_custom_naming`, \
         (EXISTS(SELECT 1 FROM `tabServer Script` WHERE `disabled` = 0 AND `script_type` = 'DocType Event' AND `reference_doctype` IN (",
    );
    let script_doctypes: &[&str] = if target_doctype == "Sales Invoice" {
        &[
            "Sales Invoice",
            "Sales Invoice Item",
            "Sales Invoice Payment",
            "Stock Ledger Entry",
            "GL Entry",
            "Payment Ledger Entry",
            "Bin",
        ]
    } else {
        &[
            "Stock Entry",
            "Stock Entry Detail",
            "Stock Ledger Entry",
            "GL Entry",
            "Bin",
        ]
    };
    push_sql_str_list(sql, script_doctypes.iter().copied());
    sql.push_str(") LIMIT 1) OR EXISTS(SELECT 1 FROM `tabWorkflow` WHERE `is_active` = 1 AND `document_type` = ");
    push_sql_str(sql, target_doctype);
    sql.push_str(" LIMIT 1)) AS `has_active_hooks_or_workflow`, \
         EXISTS(SELECT 1 FROM `tabAccounting Period` ap \
                INNER JOIN `tabClosed Document` cd ON cd.`parent` = ap.`name` \
                WHERE ap.`company` = ");
    push_sql_str(sql, company);
    sql.push_str(" AND ap.`start_date` <= ");
    push_sql_date(sql, posting_date);
    sql.push_str(" AND ap.`end_date` >= ");
    push_sql_date(sql, posting_date);
    sql.push_str(" AND cd.`document_type` = ");
    push_sql_str(sql, target_doctype);
    sql.push_str(
        " AND cd.`closed` = 1 LIMIT 1) AS `accounting_period_closed`, \
         (EXISTS(SELECT 1 FROM `tabPeriod Closing Voucher` WHERE `company` = ",
    );
    push_sql_str(sql, company);
    sql.push_str(" AND `docstatus` = 1 AND `period_end_date` >= ");
    push_sql_date(sql, posting_date);
    sql.push_str(" LIMIT 1) OR EXISTS(SELECT 1 FROM `tabStock Closing Entry` WHERE `company` = ");
    push_sql_str(sql, company);
    sql.push_str(" AND `docstatus` = 1 AND `to_date` >= ");
    push_sql_date(sql, posting_date);
    let _ = write!(
        sql,
        " LIMIT 1)) AS `period_or_stock_closing_exists`, \
         EXISTS(SELECT 1 FROM `{TAB_STOCK_RESERVATION_ENTRY}` \
                WHERE `docstatus` = 1 AND `status` NOT IN ('Delivered', 'Cancelled') LIMIT 1) AS `has_any_sre` \
         FROM `{TAB_COMPANY}` AS c \
         LEFT JOIN `tabCurrency` AS cur ON cur.`name` = c.`default_currency` \
         WHERE c.`name` = "
    );
    push_sql_str(sql, company);
    let _ = writeln!(sql, " LIMIT 1{lock_suffix};");
    let _ = write!(
        sql,
        "SELECT 26 AS `__rs`, `name`, `disabled`, `freeze_account`, `is_group`, \
                `account_currency`, `balance_must_be`, `account_type`, `report_type` \
         FROM `{TAB_ACCOUNT}` WHERE `company` = "
    );
    push_sql_str(sql, company);
    sql.push_str(";\n");
    sql.push_str("SELECT 27 AS `__rs`, `name` FROM `tabCost Center` WHERE `company` = ");
    push_sql_str(sql, company);
    sql.push_str(" AND `disabled` = 0 AND `is_group` = 0;\n");
}

fn append_common_item_uom_sle_rtt2(
    sql: &mut String,
    item_codes: &[String],
    loaded_item_codes: &[String],
    needs_uom_conv: bool,
    needed_uoms: &[String],
    bin_pairs: &[(String, String)],
) {
    // __rs = 14: Item Barcodes
    if !loaded_item_codes.is_empty() {
        for chunk in loaded_item_codes.chunks(LOCK_BATCH_SIZE) {
            let _ = write!(
                sql,
                "SELECT 14 AS `__rs`, `parent`, MIN(`barcode`) AS `barcode` \
                 FROM `{TAB_ITEM_BARCODE}` WHERE `parentfield` = 'barcodes' AND `parent` IN ("
            );
            push_sql_str_list(sql, chunk.iter().map(String::as_str));
            sql.push_str(") GROUP BY `parent`;\n");
        }
    }

    // __rs = 19: UOM Conversion Detail (only if any row uses UOM != stock_uom)
    if needs_uom_conv && !item_codes.is_empty() {
        for chunk in item_codes.chunks(LOCK_BATCH_SIZE) {
            let _ = write!(
                sql,
                "SELECT 19 AS `__rs`, `parent`, `uom`, `conversion_factor` \
                 FROM `{TAB_UOM_CONVERSION_DETAIL}` WHERE `parent` IN ("
            );
            push_sql_str_list(sql, chunk.iter().map(String::as_str));
            sql.push_str(");\n");
        }
    }

    // __rs = 20: UOM whole number flags
    if !needed_uoms.is_empty() {
        let _ = write!(
            sql,
            "SELECT 20 AS `__rs`, `name`, `must_be_whole_number` FROM `{TAB_UOM}` WHERE `name` IN ("
        );
        push_sql_str_list(sql, needed_uoms.iter().map(String::as_str));
        sql.push_str(");\n");
    }

    // __rs = 22: Latest non-cancelled SLE per (item_code, warehouse) in 1x200 UNION ALL!
    for chunk in bin_pairs.chunks(SLE_UNION_CHUNK) {
        for (i, (item_code, warehouse)) in chunk.iter().enumerate() {
            if i > 0 {
                sql.push_str("\nUNION ALL\n");
            }
            let _ = write!(
                sql,
                "(SELECT 22 AS `__rs`, `item_code`, `warehouse`, `qty_after_transaction`, \
                         `valuation_rate`, `stock_value`, `stock_queue`, `posting_datetime`, \
                         `is_adjustment_entry` \
                  FROM `{TAB_STOCK_LEDGER_ENTRY}` FORCE INDEX (`{IDX_SLE_ITEM_WH_DT_CREATION}`) \
                  WHERE `item_code` = "
            );
            push_sql_str(sql, item_code);
            sql.push_str(" AND `warehouse` = ");
            push_sql_str(sql, warehouse);
            sql.push_str(" AND `is_cancelled` = 0 ORDER BY `posting_datetime` DESC, `creation` DESC, `name` DESC LIMIT 1)");
        }
        sql.push_str(";\n");
    }
}

#[allow(clippy::too_many_arguments)]
fn build_sale_rtt2_sql(
    company: &str,
    posting_date: NaiveDate,
    lock_share_company: bool,
    customer: &str,
    price_list: &str,
    mop: Option<&str>,
    item_codes: &[String],
    loaded_item_codes: &[String],
    group_and_brand_parents: &[String],
    needs_uom_conv: bool,
    needed_uoms: &[String],
    bin_pairs: &[(String, String)],
    parity_prefixes: Option<&[&str]>,
) -> String {
    let mut sql = String::with_capacity(4096 + bin_pairs.len() * 240);

    // __rs = 10: Company + Currency + Fiscal Year + Guards + fast SRE EXISTS
    append_company_and_guards_rs10(&mut sql, company, posting_date, lock_share_company, true);

    // __rs = 11: Customer + Credit Limit + Party Account override
    let _ = write!(
        sql,
        "SELECT 11 AS `__rs`, c.`name`, c.`customer_name`, c.`customer_group`, c.`territory`, \
                c.`default_currency`, c.`disabled`, c.`is_frozen`, c.`on_hold`, \
                NULLIF(CAST(c.`release_date` AS CHAR), '0000-00-00') AS `release_date`, \
                c.`is_internal_customer`, \
                c.`represents_company`, c.`loyalty_program`, \
                COALESCE(NULLIF(c.`payment_terms`, ''), NULLIF(cg.`payment_terms`, '')) AS `payment_terms`, \
                c.`default_sales_partner`, c.`tax_category`, \
                c.`tax_withholding_category`, c.`tax_withholding_group`, c.`language`, \
                EXISTS(SELECT 1 FROM `tabCustomer Credit Limit` cl \
                       WHERE ((cl.`parent` = c.`name` AND cl.`parenttype` = 'Customer') \
                           OR (cl.`parent` = c.`customer_group` AND cl.`parenttype` = 'Customer Group')) \
                         AND cl.`company` = "
    );
    push_sql_str(&mut sql, company);
    sql.push_str(
        " AND cl.`credit_limit` > 0 LIMIT 1) AS `has_credit_limit`, \
          EXISTS(SELECT 1 FROM `tabParty Account` pa \
                 WHERE ((pa.`parent` = c.`name` AND pa.`parenttype` = 'Customer') \
                     OR (pa.`parent` = c.`customer_group` AND pa.`parenttype` = 'Customer Group')) \
                   AND pa.`company` = ",
    );
    push_sql_str(&mut sql, company);
    let _ = write!(
        sql,
        " LIMIT 1) AS `has_party_acct`, \
          EXISTS(SELECT 1 FROM `tabParty Specific Item` psi \
                 WHERE psi.`party_type` = 'Customer' AND psi.`party` = c.`name` LIMIT 1) AS `has_party_specific_item`, \
          EXISTS(SELECT 1 FROM `tabAllowed To Transact With` att \
                 WHERE att.`parent` = c.`name` AND att.`parenttype` = 'Customer' LIMIT 1) AS `has_allowed_company`, \
          EXISTS(SELECT 1 FROM `tabSales Team` st \
                 WHERE st.`parent` = c.`name` AND st.`parenttype` = 'Customer' LIMIT 1) AS `has_sales_team` \
          FROM `{TAB_CUSTOMER}` AS c \
          LEFT JOIN `tabCustomer Group` AS cg ON cg.`name` = c.`customer_group` \
          WHERE c.`name` = "
    );
    push_sql_str(&mut sql, customer);
    sql.push_str(" LIMIT 1;\n");

    // __rs = 12: Price List
    let _ = write!(
        sql,
        "SELECT 12 AS `__rs`, `name`, `selling`, `enabled`, `currency`, `price_not_uom_dependent` \
         FROM `{TAB_PRICE_LIST}` WHERE `name` = "
    );
    push_sql_str(&mut sql, price_list);
    sql.push_str(" LIMIT 1;\n");

    // __rs = 13: Mode of Payment (POS only)
    if let Some(mop_name) = mop {
        let _ = write!(
            sql,
            "SELECT 13 AS `__rs`, m.`name`, m.`enabled`, m.`type`, ma.`default_account`, a.`account_currency` \
             FROM `{TAB_MODE_OF_PAYMENT}` AS m \
             LEFT JOIN `{TAB_MODE_OF_PAYMENT_ACCOUNT}` AS ma \
               ON ma.`parent` = m.`name` AND ma.`company` = "
        );
        push_sql_str(&mut sql, company);
        let _ = write!(
            sql,
            " LEFT JOIN `{TAB_ACCOUNT}` AS a ON a.`name` = ma.`default_account` \
              WHERE m.`name` = "
        );
        push_sql_str(&mut sql, mop_name);
        sql.push_str(" LIMIT 1;\n");
    }

    // __rs = 15..18: Sale item guards (Item Default, Product Bundle, Item Tax, Group/Brand Default)
    if !loaded_item_codes.is_empty() {
        for chunk in loaded_item_codes.chunks(LOCK_BATCH_SIZE) {
            let _ = write!(
                sql,
                "SELECT 15 AS `__rs`, `parent`, `income_account`, `expense_account`, `selling_cost_center`, `buying_cost_center` \
                 FROM `{TAB_ITEM_DEFAULT}` WHERE `company` = "
            );
            push_sql_str(&mut sql, company);
            sql.push_str(" AND `parenttype` = 'Item' AND `parent` IN (");
            push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
            sql.push_str(");\n");

            let _ = write!(
                sql,
                "SELECT 16 AS `__rs`, `new_item_code` FROM `{TAB_PRODUCT_BUNDLE}` \
                 WHERE `disabled` = 0 AND `new_item_code` IN ("
            );
            push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
            sql.push_str(");\n");

            sql.push_str("SELECT DISTINCT 17 AS `__rs`, `parent` FROM `tabItem Tax` WHERE `parent` IN (");
            push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
            sql.push_str(");\n");
        }
    }

    if !group_and_brand_parents.is_empty() {
        for chunk in group_and_brand_parents.chunks(LOCK_BATCH_SIZE) {
            let _ = write!(
                sql,
                "SELECT DISTINCT 18 AS `__rs`, `parent` FROM `{TAB_ITEM_DEFAULT}` WHERE `company` = "
            );
            push_sql_str(&mut sql, company);
            sql.push_str(
                " AND `parenttype` IN ('Item Group', 'Brand') \
                  AND (`income_account` IS NOT NULL AND `income_account` <> '' \
                    OR `expense_account` IS NOT NULL AND `expense_account` <> '' \
                    OR `selling_cost_center` IS NOT NULL AND `selling_cost_center` <> '') \
                  AND `parent` IN (",
            );
            push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
            sql.push_str(");\n");
        }
    }

    // __rs = 21: Item Prices (NO SQL `ORDER BY modified DESC` -> zero filesort; sorted in Rust!)
    if !item_codes.is_empty() {
        for chunk in item_codes.chunks(LOCK_BATCH_SIZE) {
            let _ = write!(
                sql,
                "SELECT 21 AS `__rs`, `item_code`, `uom`, `customer`, `currency`, `packing_unit`, \
                        `price_list_rate`, NULLIF(CAST(`valid_from` AS CHAR), '0000-00-00') AS `valid_from`, `modified` \
                 FROM `{TAB_ITEM_PRICE}` WHERE `price_list` = "
            );
            push_sql_str(&mut sql, price_list);
            sql.push_str(" AND `selling` = 1 AND `item_code` IN (");
            push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
            sql.push_str(") AND (`valid_from` IS NULL OR `valid_from` <= ");
            push_sql_date(&mut sql, posting_date);
            sql.push_str(") AND (`valid_upto` IS NULL OR `valid_upto` >= ");
            push_sql_date(&mut sql, posting_date);
            sql.push_str(
                ") AND (`batch_no` IS NULL OR `batch_no` = '') \
                  AND (`supplier` IS NULL OR `supplier` = '') \
                  AND (`customer` IS NULL OR `customer` = '' OR `customer` = ",
            );
            push_sql_str(&mut sql, customer);
            sql.push_str(");\n");
        }
    }

    // __rs = 14, 19, 20, 22: Barcodes + UOMs + 1x200 latest SLE UNION ALL
    append_common_item_uom_sle_rtt2(
        &mut sql,
        item_codes,
        loaded_item_codes,
        needs_uom_conv,
        needed_uoms,
        bin_pairs,
    );

    for chunk in loaded_item_codes.chunks(LOCK_BATCH_SIZE) {
        sql.push_str("SELECT 25 AS `__rs`, b.`item_code`, CAST(SUM(b.`actual_qty`) AS DECIMAL(65,30)) AS `company_total_stock`");
        sql.push_str(" FROM `tabBin` AS b INNER JOIN `tabWarehouse` AS w ON w.`name` = b.`warehouse`");
        sql.push_str(" WHERE w.`company` = ");
        push_sql_str(&mut sql, company);
        sql.push_str(" AND b.`item_code` IN (");
        push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
        sql.push_str(") GROUP BY b.`item_code`;\n");
    }

    // __rs = 23 & 24: Rollback parity baselines (0 extra RTTs!)
    if let Some(prefixes) = parity_prefixes {
        let _ = write!(
            sql,
            "SELECT 23 AS `__rs`, `name`, `current` FROM `{TAB_SERIES}` WHERE `name` IN ("
        );
        push_sql_str_list(&mut sql, prefixes.iter().copied());
        sql.push_str(");\n");

        let _ = write!(
            sql,
            "SELECT 24 AS `__rs`, `dirty_generation` FROM `{TAB_KHITMEE_PROFIT_DAY_STATE}` \
             WHERE `company` = "
        );
        push_sql_str(&mut sql, company);
        sql.push_str(" AND `posting_date` = ");
        push_sql_date(&mut sql, posting_date);
        sql.push_str(" LIMIT 1;\n");
    }

    sql
}

#[allow(clippy::too_many_arguments)]
fn build_transfer_rtt2_sql(
    company: &str,
    posting_date: NaiveDate,
    item_codes: &[String],
    loaded_item_codes: &[String],
    group_and_brand_parents: &[String],
    needs_uom_conv: bool,
    needed_uoms: &[String],
    bin_pairs: &[(String, String)],
    parity_prefixes: Option<&[&str]>,
) -> String {
    let mut sql = String::with_capacity(2048 + bin_pairs.len() * 240);
    append_company_and_guards_rs10(&mut sql, company, posting_date, false, false);
    if !loaded_item_codes.is_empty() {
        for chunk in loaded_item_codes.chunks(LOCK_BATCH_SIZE) {
            let _ = write!(
                sql,
                "SELECT 15 AS `__rs`, `parent`, `income_account`, `expense_account`, `selling_cost_center`, `buying_cost_center` \
                 FROM `{TAB_ITEM_DEFAULT}` WHERE `company` = "
            );
            push_sql_str(&mut sql, company);
            sql.push_str(" AND `parenttype` = 'Item' AND `parent` IN (");
            push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
            sql.push_str(");\n");
        }
    }
    if !group_and_brand_parents.is_empty() {
        for chunk in group_and_brand_parents.chunks(LOCK_BATCH_SIZE) {
            let _ = write!(
                sql,
                "SELECT DISTINCT 18 AS `__rs`, `parent` FROM `{TAB_ITEM_DEFAULT}` WHERE `company` = "
            );
            push_sql_str(&mut sql, company);
            sql.push_str(
                " AND `parenttype` IN ('Item Group', 'Brand') \
                  AND (`expense_account` IS NOT NULL AND `expense_account` <> '' \
                    OR `selling_cost_center` IS NOT NULL AND `selling_cost_center` <> '' \
                    OR `buying_cost_center` IS NOT NULL AND `buying_cost_center` <> '') \
                  AND `parent` IN (",
            );
            push_sql_str_list(&mut sql, chunk.iter().map(String::as_str));
            sql.push_str(");\n");
        }
    }
    append_common_item_uom_sle_rtt2(
        &mut sql,
        item_codes,
        loaded_item_codes,
        needs_uom_conv,
        needed_uoms,
        bin_pairs,
    );
    if let Some(prefixes) = parity_prefixes {
        let _ = write!(
            sql,
            "SELECT 23 AS `__rs`, `name`, `current` FROM `{TAB_SERIES}` WHERE `name` IN ("
        );
        push_sql_str_list(&mut sql, prefixes.iter().copied());
        sql.push_str(");\n");
    }
    sql
}

fn parse_company_rs10_row(
    r: &sqlx::mysql::MySqlRow,
    company: &str,
    singles: &SinglesSnapshot,
    check_sale_guards: bool,
) -> Result<(GlobalAndCompanySnapshot, bool), EngineError> {
    let company_currency: String = r
        .try_get::<Option<String>, _>("default_currency")?
        .unwrap_or_else(|| "USD".to_string());
    let smallest_fraction = r
        .try_get::<Option<Decimal>, _>("smallest_currency_fraction_value")?
        .unwrap_or_else(|| Decimal::new(1, 2));
    let currency_fmt: Option<String> = r.try_get("number_format")?;
    let currency_fmt_prec = precision_from_number_format(currency_fmt.as_deref());
    let currency_fraction: Option<String> = r.try_get("fraction")?;
    let currency_fraction_units: Option<i32> = r.try_get("fraction_units")?;
    let currency_precision = singles
        .currency_precision_setting
        .unwrap_or(currency_fmt_prec);
    let float_precision = singles.float_precision_setting.unwrap_or(3);

    let fiscal_year: Option<String> = r.try_get("fiscal_year")?;
    let has_dims: i64 = r.try_get("has_dims")?;
    let has_pr: i64 = r.try_get("has_pr")?;
    let has_tax_tpl: i64 = r.try_get("has_tax_tpl")?;
    let has_item_group_tax: i64 = r.try_get("has_item_group_tax")?;
    let company_has_credit_limit: i64 = r.try_get("company_has_credit_limit")?;
    let company_payment_terms: Option<String> = r.try_get("company_payment_terms")?;
    let has_custom_naming: i64 = r.try_get("has_custom_naming")?;
    let has_active_hooks_or_workflow: i64 = r.try_get("has_active_hooks_or_workflow")?;
    let has_governance_rule: i64 = r.try_get("has_governance_rule")?;
    let accounting_period_closed: i64 = r.try_get("accounting_period_closed")?;
    let period_or_stock_closing_exists: i64 = r.try_get("period_or_stock_closing_exists")?;
    let has_any_sre: i64 = r.try_get("has_any_sre")?;

    Ok((
        GlobalAndCompanySnapshot {
            company: company.to_string(),
            company_currency,
            company_valuation_method: r.try_get("valuation_method")?,
            enable_perpetual_inventory: r.try_get::<i8, _>("enable_perpetual_inventory")? != 0,
            enable_item_wise_inventory_account: r
                .try_get::<i8, _>("enable_item_wise_inventory_account")?
                != 0,
            default_receivable_account: r.try_get("default_receivable_account")?,
            default_income_account: r.try_get("default_income_account")?,
            default_expense_account: r.try_get("default_expense_account")?,
            default_inventory_account: r.try_get("default_inventory_account")?,
            stock_adjustment_account: r.try_get("stock_adjustment_account")?,
            round_off_account: r.try_get("round_off_account")?,
            round_off_cost_center: r.try_get("round_off_cost_center")?,
            cost_center: r.try_get("cost_center")?,
            default_letter_head: r.try_get("default_letter_head")?,
            sample_retention_warehouse: r.try_get("sample_retention_warehouse")?,
            reporting_currency: r.try_get("reporting_currency")?,
            currency_fraction,
            currency_fraction_units,
            allow_negative_stock: singles.allow_negative_stock,
            auto_insert_price_list_rate_if_missing: singles.auto_insert_price_list_rate_if_missing,
            update_existing_price_list_rate: singles.update_existing_price_list_rate,
            stock_frozen_upto_days: singles.stock_frozen_upto_days,
            allow_multiple_items: singles.allow_multiple_items,
            validate_selling_price: singles.validate_selling_price,
            so_required: singles.so_required,
            dn_required: singles.dn_required,
            enable_discount_accounting: singles.enable_discount_accounting,
            sales_update_each_transaction: singles.sales_update_each_transaction,
            disable_rounded_total: singles.disable_rounded_total,
            smallest_currency_fraction_value: smallest_fraction,
            currency_precision,
            float_precision,
            profit_day_currency_precision: singles.profit_day_currency_precision,
            profit_day_float_precision: singles.profit_day_float_precision,
            rounding_method: singles.rounding_method,
            acc_frozen_upto: singles.acc_frozen_upto,
            stock_frozen_upto: singles.stock_frozen_upto,
            accounting_period_closed: accounting_period_closed != 0,
            period_or_stock_closing_exists: period_or_stock_closing_exists != 0,
            disabled_or_frozen_accounts: BTreeSet::new(),
            company_accounts: None,
            valid_cost_centers: None,
            fiscal_year,
            active_pricing_rules_exist: check_sale_guards && has_pr != 0,
            active_accounting_dimensions_exist: has_dims != 0,
            default_sales_tax_template_exists: check_sale_guards && has_tax_tpl != 0,
            item_group_tax_templates_exist: check_sale_guards && has_item_group_tax != 0,
            company_has_credit_limit: check_sale_guards && company_has_credit_limit != 0,
            company_payment_terms: if check_sale_guards {
                company_payment_terms
            } else {
                None
            },
            naming_series_customized: has_custom_naming != 0,
            active_server_script_or_workflow_exists: has_active_hooks_or_workflow != 0,
            governance_or_allocation_rule_exists: has_governance_rule != 0,
        },
        has_any_sre != 0,
    ))
}

fn apply_sle_rs22_row(
    r: &sqlx::mysql::MySqlRow,
    posting_dt: NaiveDateTime,
    bins_map: &mut BTreeMap<(String, String), BinAndSleSnapshot>,
) -> Result<(), EngineError> {
    let item_code: String = r.try_get("item_code")?;
    let warehouse: String = r.try_get("warehouse")?;
    let sle_dt: Option<NaiveDateTime> = r.try_get("posting_datetime")?;
    let is_adj: i8 = r.try_get("is_adjustment_entry")?;
    if let Some(entry) = bins_map.get_mut(&(item_code, warehouse)) {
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
    Ok(())
}

fn parse_sale_rtt2_rows(
    rows: Vec<sqlx::mysql::MySqlRow>,
    company: &str,
    singles: &SinglesSnapshot,
    posting_dt: NaiveDateTime,
    items_map: &mut BTreeMap<String, ItemSnapshot>,
    bins_map: &mut BTreeMap<(String, String), BinAndSleSnapshot>,
    parity_prefixes: Option<&[&str]>,
) -> Result<SaleRtt2Parsed, EngineError> {
    let mut global_snap = None;
    let mut has_any_sre = false;
    let mut customer = None;
    let mut price_list = None;
    let mut payment_mode = None;
    let mut overridden_groups_or_brands: BTreeSet<String> = BTreeSet::new();
    let mut disabled_or_frozen_accounts: BTreeSet<String> = BTreeSet::new();
    let mut company_accounts: BTreeMap<String, AccountSnapshot> = BTreeMap::new();
    let mut valid_cost_centers: BTreeSet<String> = BTreeSet::new();
    let mut uom_conversions = BTreeMap::new();
    let mut uom_whole_number = BTreeMap::new();
    let mut raw_prices: Vec<(Option<NaiveDate>, Option<NaiveDateTime>, ItemPriceCandidate)> =
        Vec::new();
    let mut series_before: BTreeMap<String, i64> = parity_prefixes
        .map(|ps| ps.iter().map(|p| ((*p).to_string(), 0)).collect())
        .unwrap_or_default();
    let mut day_gen_before: i64 = 0;

    for r in rows {
        let rs: i64 = r.try_get("__rs")?;
        match rs {
            10 => {
                let (gs, sre) = parse_company_rs10_row(&r, company, singles, true)?;
                global_snap = Some(gs);
                has_any_sre = sre;
            }
            11 => {
                let name: String = r.try_get("name")?;
                let customer_name: String = r
                    .try_get::<Option<String>, _>("customer_name")?
                    .unwrap_or_else(|| name.clone());
                customer = Some(CustomerSnapshot {
                    name,
                    customer_name,
                    customer_group: r.try_get("customer_group")?,
                    territory: r.try_get("territory")?,
                    default_currency: r.try_get("default_currency")?,
                    disabled: r.try_get::<i8, _>("disabled")? != 0,
                    is_frozen: r.try_get::<i8, _>("is_frozen")? != 0,
                    on_hold: r.try_get::<Option<i8>, _>("on_hold")?.unwrap_or(0) != 0,
                    release_date: r
                        .try_get::<Option<String>, _>("release_date")?
                        .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()),
                    is_internal_customer: r.try_get::<i8, _>("is_internal_customer")? != 0,
                    represents_company: r.try_get("represents_company")?,
                    loyalty_program: r.try_get("loyalty_program")?,
                    payment_terms: r.try_get("payment_terms")?,
                    default_sales_partner: r.try_get("default_sales_partner")?,
                    tax_category: r.try_get("tax_category")?,
                    tax_withholding_category: r.try_get("tax_withholding_category")?,
                    tax_withholding_group: r.try_get("tax_withholding_group")?,
                    language: r.try_get("language")?,
                    has_credit_limit: r.try_get::<i64, _>("has_credit_limit")? != 0,
                    has_party_account_override: r.try_get::<i64, _>("has_party_acct")? != 0,
                    has_party_specific_item: r.try_get::<i64, _>("has_party_specific_item")? != 0,
                    has_allowed_company_restriction: r.try_get::<i64, _>("has_allowed_company")?
                        != 0,
                    has_sales_team: r.try_get::<i64, _>("has_sales_team")? != 0,
                });
            }
            12 => {
                price_list = Some(PriceListSnapshot {
                    name: r.try_get("name")?,
                    selling: r.try_get::<i8, _>("selling")? != 0,
                    enabled: r.try_get::<i8, _>("enabled")? != 0,
                    currency: r.try_get("currency")?,
                    price_not_uom_dependent: r.try_get::<i8, _>("price_not_uom_dependent")? != 0,
                });
            }
            13 => {
                payment_mode = Some(ModeOfPaymentSnapshot {
                    name: r.try_get("name")?,
                    enabled: r.try_get::<i8, _>("enabled")? != 0,
                    payment_type: r.try_get("type")?,
                    default_account: r.try_get("default_account")?,
                    account_currency: r.try_get("account_currency")?,
                });
            }
            14 => {
                let parent: String = r.try_get("parent")?;
                let bc: Option<String> = r.try_get("barcode")?;
                if let Some(item) = items_map.get_mut(&parent) {
                    item.barcode = bc;
                }
            }
            15 => {
                let parent: String = r.try_get("parent")?;
                if let Some(item) = items_map.get_mut(&parent) {
                    item.income_account_override = r.try_get("income_account")?;
                    item.expense_account_override = r.try_get("expense_account")?;
                    item.selling_cost_center_override = r.try_get("selling_cost_center")?;
                    item.buying_cost_center_override = r.try_get("buying_cost_center")?;
                }
            }
            16 => {
                let code: String = r.try_get("new_item_code")?;
                if let Some(item) = items_map.get_mut(&code) {
                    item.is_product_bundle = true;
                }
            }
            17 => {
                let parent: String = r.try_get("parent")?;
                if let Some(item) = items_map.get_mut(&parent) {
                    item.has_item_tax_template = true;
                }
            }
            18 => {
                let p: String = r.try_get("parent")?;
                overridden_groups_or_brands.insert(p);
            }
            19 => {
                let parent: String = r.try_get("parent")?;
                let uom: String = r.try_get("uom")?;
                let cf: Decimal = r.try_get("conversion_factor")?;
                uom_conversions.insert((parent, uom), cf);
            }
            20 => {
                let name: String = r.try_get("name")?;
                let whole: i8 = r.try_get("must_be_whole_number")?;
                uom_whole_number.insert(name, whole != 0);
            }
            21 => {
                let valid_from = r
                    .try_get::<Option<String>, _>("valid_from")?
                    .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok());
                let modified: Option<NaiveDateTime> = r.try_get("modified")?;
                raw_prices.push((
                    valid_from,
                    modified,
                    ItemPriceCandidate {
                        item_code: r.try_get("item_code")?,
                        uom: r.try_get("uom")?,
                        customer: r.try_get("customer")?,
                        currency: r.try_get("currency")?,
                        packing_unit: r.try_get("packing_unit")?,
                        price_list_rate: r.try_get("price_list_rate")?,
                        valid_from,
                        modified,
                    },
                ));
            }
            22 => apply_sle_rs22_row(&r, posting_dt, bins_map)?,
            23 => {
                let name: String = r.try_get("name")?;
                let current: i32 = r.try_get("current")?;
                series_before.insert(name, i64::from(current));
            }
            24 => {
                day_gen_before = r.try_get::<Option<i64>, _>("dirty_generation")?.unwrap_or(0);
            }
            25 => {
                let parent: String = r.try_get("item_code")?;
                if let Some(item) = items_map.get_mut(&parent) {
                    item.company_total_stock = r.try_get("company_total_stock")?;
                }
            }
            26 => {
                let acct: String = r.try_get("name")?;
                let disabled = r.try_get::<Option<i8>, _>("disabled")?.unwrap_or(0) != 0;
                let freeze_account: String = r
                    .try_get::<Option<String>, _>("freeze_account")?
                    .unwrap_or_default();
                let is_frozen = freeze_account.eq_ignore_ascii_case("yes");
                if disabled || is_frozen {
                    disabled_or_frozen_accounts.insert(acct.clone());
                }
                company_accounts.insert(
                    acct,
                    AccountSnapshot {
                        account_type: r
                            .try_get::<Option<String>, _>("account_type")?
                            .unwrap_or_default(),
                        report_type: r
                            .try_get::<Option<String>, _>("report_type")?
                            .unwrap_or_default(),
                        is_group: r.try_get::<Option<i8>, _>("is_group")?.unwrap_or(0) != 0,
                        disabled,
                        is_frozen,
                        account_currency: r
                            .try_get::<Option<String>, _>("account_currency")?
                            .unwrap_or_default(),
                        balance_must_be: r
                            .try_get::<Option<String>, _>("balance_must_be")?
                            .unwrap_or_default(),
                    },
                );
            }
            27 => {
                let cc: String = r.try_get("name")?;
                valid_cost_centers.insert(cc);
            }
            _ => {}
        }
    }

    if let Some(ref mut gs) = global_snap {
        gs.disabled_or_frozen_accounts = disabled_or_frozen_accounts;
        gs.company_accounts = Some(company_accounts);
        gs.valid_cost_centers = Some(valid_cost_centers);
    }

    if !overridden_groups_or_brands.is_empty() {
        for item in items_map.values_mut() {
            if item
                .item_group
                .as_deref()
                .is_some_and(|ig| overridden_groups_or_brands.contains(ig))
                || item
                    .brand
                    .as_deref()
                    .is_some_and(|b| overridden_groups_or_brands.contains(b))
            {
                item.has_group_or_brand_default_override = true;
            }
        }
    }

    raw_prices.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let item_prices = raw_prices.into_iter().map(|(_, _, p)| p).collect();

    Ok(SaleRtt2Parsed {
        global_snap,
        has_any_sre,
        customer,
        price_list,
        payment_mode,
        uom_conversions,
        uom_whole_number,
        item_prices,
        series_before,
        day_gen_before,
    })
}

fn parse_transfer_rtt2_rows(
    rows: Vec<sqlx::mysql::MySqlRow>,
    company: &str,
    singles: &SinglesSnapshot,
    posting_dt: NaiveDateTime,
    items_map: &mut BTreeMap<String, ItemSnapshot>,
    bins_map: &mut BTreeMap<(String, String), BinAndSleSnapshot>,
    parity_prefixes: Option<&[&str]>,
) -> Result<TransferRtt2Parsed, EngineError> {
    let mut global_snap = None;
    let mut has_any_sre = false;
    let mut overridden_groups_or_brands: BTreeSet<String> = BTreeSet::new();
    let mut disabled_or_frozen_accounts: BTreeSet<String> = BTreeSet::new();
    let mut company_accounts: BTreeMap<String, AccountSnapshot> = BTreeMap::new();
    let mut valid_cost_centers: BTreeSet<String> = BTreeSet::new();
    let mut uom_conversions = BTreeMap::new();
    let mut uom_whole_number = BTreeMap::new();
    let mut series_before: BTreeMap<String, i64> = parity_prefixes
        .map(|ps| ps.iter().map(|p| ((*p).to_string(), 0)).collect())
        .unwrap_or_default();

    for r in rows {
        let rs: i64 = r.try_get("__rs")?;
        match rs {
            10 => {
                let (gs, sre) = parse_company_rs10_row(&r, company, singles, false)?;
                global_snap = Some(gs);
                has_any_sre = sre;
            }
            14 => {
                let parent: String = r.try_get("parent")?;
                let bc: Option<String> = r.try_get("barcode")?;
                if let Some(item) = items_map.get_mut(&parent) {
                    item.barcode = bc;
                }
            }
            15 => {
                let parent: String = r.try_get("parent")?;
                if let Some(item) = items_map.get_mut(&parent) {
                    item.income_account_override = r.try_get("income_account")?;
                    item.expense_account_override = r.try_get("expense_account")?;
                    item.selling_cost_center_override = r.try_get("selling_cost_center")?;
                    item.buying_cost_center_override = r.try_get("buying_cost_center")?;
                }
            }
            18 => {
                let p: String = r.try_get("parent")?;
                overridden_groups_or_brands.insert(p);
            }
            19 => {
                let parent: String = r.try_get("parent")?;
                let uom: String = r.try_get("uom")?;
                let cf: Decimal = r.try_get("conversion_factor")?;
                uom_conversions.insert((parent, uom), cf);
            }
            20 => {
                let name: String = r.try_get("name")?;
                let whole: i8 = r.try_get("must_be_whole_number")?;
                uom_whole_number.insert(name, whole != 0);
            }
            22 => apply_sle_rs22_row(&r, posting_dt, bins_map)?,
            23 => {
                let name: String = r.try_get("name")?;
                let current: i32 = r.try_get("current")?;
                series_before.insert(name, i64::from(current));
            }
            26 => {
                let acct: String = r.try_get("name")?;
                let disabled = r.try_get::<Option<i8>, _>("disabled")?.unwrap_or(0) != 0;
                let freeze_account: String = r
                    .try_get::<Option<String>, _>("freeze_account")?
                    .unwrap_or_default();
                let is_frozen = freeze_account.eq_ignore_ascii_case("yes");
                if disabled || is_frozen {
                    disabled_or_frozen_accounts.insert(acct.clone());
                }
                company_accounts.insert(
                    acct,
                    AccountSnapshot {
                        account_type: r
                            .try_get::<Option<String>, _>("account_type")?
                            .unwrap_or_default(),
                        report_type: r
                            .try_get::<Option<String>, _>("report_type")?
                            .unwrap_or_default(),
                        is_group: r.try_get::<Option<i8>, _>("is_group")?.unwrap_or(0) != 0,
                        disabled,
                        is_frozen,
                        account_currency: r
                            .try_get::<Option<String>, _>("account_currency")?
                            .unwrap_or_default(),
                        balance_must_be: r
                            .try_get::<Option<String>, _>("balance_must_be")?
                            .unwrap_or_default(),
                    },
                );
            }
            27 => {
                let cc: String = r.try_get("name")?;
                valid_cost_centers.insert(cc);
            }
            _ => {}
        }
    }

    if let Some(ref mut gs) = global_snap {
        gs.disabled_or_frozen_accounts = disabled_or_frozen_accounts;
        gs.company_accounts = Some(company_accounts);
        gs.valid_cost_centers = Some(valid_cost_centers);
    }

    if !overridden_groups_or_brands.is_empty() {
        for item in items_map.values_mut() {
            if item
                .item_group
                .as_deref()
                .is_some_and(|ig| overridden_groups_or_brands.contains(ig))
                || item
                    .brand
                    .as_deref()
                    .is_some_and(|b| overridden_groups_or_brands.contains(b))
            {
                item.has_group_or_brand_default_override = true;
            }
        }
    }

    Ok(TransferRtt2Parsed {
        global_snap,
        has_any_sre,
        uom_conversions,
        uom_whole_number,
        series_before,
    })
}

/// Rare-path per-(item_code, warehouse) SRE check — only invoked if `has_any_sre == 1`!
async fn apply_active_sre_flags(
    tx: &mut Transaction<'_, MySql>,
    ordered_pairs: &[(String, String)],
    bins_map: &mut BTreeMap<(String, String), BinAndSleSnapshot>,
) -> Result<(), EngineError> {
    let mut sql = String::with_capacity(256 + ordered_pairs.len() * 48);
    for chunk in ordered_pairs.chunks(LOCK_BATCH_SIZE) {
        let _ = write!(
            sql,
            "SELECT DISTINCT `item_code`, `warehouse` FROM `{TAB_STOCK_RESERVATION_ENTRY}` \
             WHERE `docstatus` = 1 AND `status` NOT IN ('Delivered', 'Cancelled') \
               AND (`item_code`, `warehouse`) IN ("
        );
        push_sql_pair_list(&mut sql, chunk);
        sql.push_str(");\n");
    }
    for r in raw_fetch_all_tx(tx, &sql).await? {
        let item_code: String = r.try_get("item_code")?;
        let warehouse: String = r.try_get("warehouse")?;
        if let Some(entry) = bins_map.get_mut(&(item_code, warehouse)) {
            entry.has_active_stock_reservation = true;
        }
    }
    Ok(())
}

/// Single-RTT `raw_sql` role permission check (zero `COM_STMT_PREPARE`/`CLOSE`).
async fn check_roles_have_docperms(
    pool: &MySqlPool,
    roles: &BTreeSet<String>,
    required: &[(&str, &str)],
) -> Result<bool, EngineError> {
    if roles.is_empty() {
        return Ok(false);
    }
    let doctypes: BTreeSet<&str> = required.iter().map(|(dt, _)| *dt).collect();
    if doctypes.is_empty() {
        return Ok(true);
    }

    let mut sql = String::with_capacity(1024);
    let _ = write!(
        sql,
        "SELECT DISTINCT 1 AS `__rs`, `parent` FROM `{TAB_CUSTOM_DOCPERM}` \
         WHERE `permlevel` = 0 AND `parent` IN ("
    );
    push_sql_str_list(&mut sql, doctypes.iter().copied());
    sql.push_str(");\n");

    for (rs_tag, table) in [(2i64, TAB_CUSTOM_DOCPERM), (3i64, TAB_DOCPERM)] {
        let _ = write!(
            sql,
            "SELECT {rs_tag} AS `__rs`, `parent`, MAX(`read`) AS `r`, MAX(`write`) AS `w`, \
                    MAX(`create`) AS `c`, MAX(`submit`) AS `s`, MAX(`if_owner`) AS `io` \
             FROM `{table}` WHERE `permlevel` = 0 AND `parent` IN ("
        );
        push_sql_str_list(&mut sql, doctypes.iter().copied());
        sql.push_str(") AND `role` IN (");
        push_sql_str_list(&mut sql, roles.iter().map(String::as_str));
        sql.push_str(") GROUP BY `parent`;\n");
    }

    let mut custom_dts: BTreeSet<String> = BTreeSet::new();
    let mut custom_grants: BTreeMap<String, (bool, bool, bool, bool, bool)> = BTreeMap::new();
    let mut std_grants: BTreeMap<String, (bool, bool, bool, bool, bool)> = BTreeMap::new();

    for row in raw_fetch_all_pool(pool, &sql).await? {
        let rs: i64 = row.try_get("__rs")?;
        match rs {
            1 => {
                custom_dts.insert(row.try_get("parent")?);
            }
            2 | 3 => {
                let dt: String = row.try_get("parent")?;
                let r: i64 = row.try_get::<Option<i64>, _>("r")?.unwrap_or(0);
                let w: i64 = row.try_get::<Option<i64>, _>("w")?.unwrap_or(0);
                let c: i64 = row.try_get::<Option<i64>, _>("c")?.unwrap_or(0);
                let s: i64 = row.try_get::<Option<i64>, _>("s")?.unwrap_or(0);
                let io: i64 = row.try_get::<Option<i64>, _>("io")?.unwrap_or(0);
                let val = (r != 0, w != 0, c != 0, s != 0, io != 0);
                if rs == 2 {
                    custom_grants.insert(dt, val);
                } else {
                    std_grants.insert(dt, val);
                }
            }
            _ => {}
        }
    }

    for &(dt, ptype) in required {
        let active_map = if custom_dts.contains(dt) {
            &custom_grants
        } else {
            &std_grants
        };
        let Some(&(r, w, c, s, io)) = active_map.get(dt) else {
            return Ok(false);
        };
        if io {
            // Fail closed if `if_owner = 1` applies!
            return Ok(false);
        }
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
    match f {
        "#,###" | "#.###" | "# ###" => 0,
        "#,###.##" | "#.###,##" | "# ###.##" | "# ###,##" | "#'###.##" | "#, ###.##"
        | "#,##,###.##" | "#,##,###" => {
            if f == "#,##,###" { 0 } else { 2 }
        }
        "#,###.###" | "#.###,###" | "# ###.###" | "# ###,###" => 3,
        "#.########" => 8,
        _ => {
            if let Some((_, frac)) = f.rsplit_once('.') {
                let hashes = frac.chars().filter(|&c| c == '#').count();
                if hashes > 0 {
                    return hashes as i32;
                }
            }
            2
        }
    }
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

struct SaleMarginPricing {
    margin_type: Option<String>,
    margin_rate_or_amount: Decimal,
    rate_with_margin: Decimal,
    discount_percentage: Decimal,
    discount_amount: Decimal,
}

fn sale_margin_pricing(
    price_list_rate: Decimal,
    rate: Decimal,
    currency_precision: i32,
    float_precision: i32,
    rounding_method: RoundingMethod,
) -> SaleMarginPricing {
    if price_list_rate.is_zero() {
        return SaleMarginPricing {
            margin_type: None,
            margin_rate_or_amount: Decimal::ZERO,
            rate_with_margin: Decimal::ZERO,
            discount_percentage: Decimal::ZERO,
            discount_amount: Decimal::ZERO,
        };
    }

    let calculated_rate = flt(price_list_rate, Some(currency_precision), rounding_method);
    if rate == calculated_rate {
        return SaleMarginPricing {
            margin_type: Some(String::new()),
            margin_rate_or_amount: Decimal::ZERO,
            rate_with_margin: price_list_rate,
            discount_percentage: Decimal::ZERO,
            discount_amount: Decimal::ZERO,
        };
    }
    if rate > price_list_rate {
        return SaleMarginPricing {
            margin_type: Some("Amount".to_string()),
            margin_rate_or_amount: flt(
                rate - price_list_rate,
                Some(float_precision),
                rounding_method,
            ),
            rate_with_margin: rate,
            discount_percentage: Decimal::ZERO,
            discount_amount: Decimal::ZERO,
        };
    }

    SaleMarginPricing {
        margin_type: None,
        margin_rate_or_amount: Decimal::ZERO,
        rate_with_margin: price_list_rate,
        discount_percentage: Decimal::ZERO,
        discount_amount: flt(price_list_rate - rate, Some(currency_precision), rounding_method),
    }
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
    let mut total_qty_f64 = 0.0_f64;
    let mut uoms = BTreeSet::new();
    for item in items {
        total_qty_f64 += decimal_to_clean_f64(item.qty);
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
                `is_pos`, `update_stock`, `set_warehouse`, `cost_center`, `tax_category`, `po_no`, `language`, `title`, `letter_head`, `total_qty`, `base_total`, `total`, \
                `base_net_total`, `net_total`, `base_grand_total`, `grand_total`, \
                `rounding_adjustment`, `base_rounding_adjustment`, `rounded_total`, \
                `base_rounded_total`, `amount_eligible_for_commission`, `in_words`, `base_in_words`, `disable_rounded_total`, `paid_amount`, `base_paid_amount`, \
                `outstanding_amount`, `change_amount`, `base_change_amount`, `discount_amount`, \
                `total_taxes_and_charges`, `status`, `debit_to`, `is_return`, `docstatus` \
         FROM `{TAB_SALES_INVOICE}` WHERE `name` = ? LIMIT 1"
    );
    let si_json = match sqlx::query(&si_sql)
        .bind(invoice_name)
        .fetch_optional(&mut **tx)
        .await?
    {
        Some(r) => {
            let mut obj = serde_json::Map::new();
            obj.insert("company".to_string(), json!(r.try_get::<Option<String>, _>("company")?));
            obj.insert("customer".to_string(), json!(r.try_get::<Option<String>, _>("customer")?));
            obj.insert("posting_date".to_string(), json!(r.try_get::<Option<NaiveDate>, _>("posting_date")?.map(|d| d.to_string())));
            obj.insert("currency".to_string(), json!(r.try_get::<Option<String>, _>("currency")?));
            obj.insert("conversion_rate".to_string(), json!(r.try_get::<Decimal, _>("conversion_rate")?.to_string()));
            obj.insert("selling_price_list".to_string(), json!(r.try_get::<Option<String>, _>("selling_price_list")?));
            obj.insert("price_list_currency".to_string(), json!(r.try_get::<Option<String>, _>("price_list_currency")?));
            obj.insert("plc_conversion_rate".to_string(), json!(r.try_get::<Decimal, _>("plc_conversion_rate")?.to_string()));
            obj.insert("is_pos".to_string(), json!(r.try_get::<i8, _>("is_pos")?));
            obj.insert("update_stock".to_string(), json!(r.try_get::<i8, _>("update_stock")?));
            obj.insert("set_warehouse".to_string(), json!(r.try_get::<Option<String>, _>("set_warehouse")?));
            obj.insert("cost_center".to_string(), json!(r.try_get::<Option<String>, _>("cost_center")?));
            obj.insert("tax_category".to_string(), json!(r.try_get::<Option<String>, _>("tax_category")?));
            obj.insert("po_no".to_string(), json!(r.try_get::<Option<String>, _>("po_no")?));
            obj.insert("language".to_string(), json!(r.try_get::<Option<String>, _>("language")?));
            obj.insert("title".to_string(), json!(r.try_get::<Option<String>, _>("title")?));
            obj.insert("letter_head".to_string(), json!(r.try_get::<Option<String>, _>("letter_head")?));
            obj.insert("total_qty".to_string(), json!(r.try_get::<Decimal, _>("total_qty")?.to_string()));
            obj.insert("base_total".to_string(), json!(r.try_get::<Decimal, _>("base_total")?.to_string()));
            obj.insert("total".to_string(), json!(r.try_get::<Decimal, _>("total")?.to_string()));
            obj.insert("base_net_total".to_string(), json!(r.try_get::<Decimal, _>("base_net_total")?.to_string()));
            obj.insert("net_total".to_string(), json!(r.try_get::<Decimal, _>("net_total")?.to_string()));
            obj.insert("base_grand_total".to_string(), json!(r.try_get::<Decimal, _>("base_grand_total")?.to_string()));
            obj.insert("grand_total".to_string(), json!(r.try_get::<Decimal, _>("grand_total")?.to_string()));
            obj.insert("rounding_adjustment".to_string(), json!(r.try_get::<Decimal, _>("rounding_adjustment")?.to_string()));
            obj.insert("base_rounding_adjustment".to_string(), json!(r.try_get::<Decimal, _>("base_rounding_adjustment")?.to_string()));
            obj.insert("rounded_total".to_string(), json!(r.try_get::<Decimal, _>("rounded_total")?.to_string()));
            obj.insert("base_rounded_total".to_string(), json!(r.try_get::<Decimal, _>("base_rounded_total")?.to_string()));
            obj.insert("amount_eligible_for_commission".to_string(), json!(r.try_get::<Decimal, _>("amount_eligible_for_commission")?.to_string()));
            obj.insert("in_words".to_string(), json!(r.try_get::<Option<String>, _>("in_words")?));
            obj.insert("base_in_words".to_string(), json!(r.try_get::<Option<String>, _>("base_in_words")?));
            obj.insert("disable_rounded_total".to_string(), json!(r.try_get::<i8, _>("disable_rounded_total")?));
            obj.insert("paid_amount".to_string(), json!(r.try_get::<Decimal, _>("paid_amount")?.to_string()));
            obj.insert("base_paid_amount".to_string(), json!(r.try_get::<Decimal, _>("base_paid_amount")?.to_string()));
            obj.insert("outstanding_amount".to_string(), json!(r.try_get::<Decimal, _>("outstanding_amount")?.to_string()));
            obj.insert("change_amount".to_string(), json!(r.try_get::<Decimal, _>("change_amount")?.to_string()));
            obj.insert("base_change_amount".to_string(), json!(r.try_get::<Decimal, _>("base_change_amount")?.to_string()));
            obj.insert("discount_amount".to_string(), json!(r.try_get::<Decimal, _>("discount_amount")?.to_string()));
            obj.insert("total_taxes_and_charges".to_string(), json!(r.try_get::<Decimal, _>("total_taxes_and_charges")?.to_string()));
            obj.insert("status".to_string(), json!(r.try_get::<Option<String>, _>("status")?));
            obj.insert("debit_to".to_string(), json!(r.try_get::<Option<String>, _>("debit_to")?));
            obj.insert("is_return".to_string(), json!(r.try_get::<i8, _>("is_return")?));
            obj.insert("docstatus".to_string(), json!(r.try_get::<i8, _>("docstatus")?));
            Value::Object(obj)
        },
        None => json!({}),
    };

    let sii_sql = format!(
        "SELECT `idx`, `item_code`, `item_name`, `qty`, `stock_qty`, `uom`, `stock_uom`, \
                `conversion_factor`, `price_list_rate`, `base_price_list_rate`, `margin_type`, `margin_rate_or_amount`, `rate_with_margin`, `discount_percentage`, `discount_amount`, `base_rate_with_margin`, `rate`, `amount`, `net_rate`, `net_amount`, \
                `base_rate`, `base_amount`, `base_net_rate`, `base_net_amount`, `incoming_rate`, `company_total_stock`, `image`, \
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
            "base_price_list_rate": r.try_get::<Decimal, _>("base_price_list_rate")?.to_string(),
            "margin_type": r.try_get::<Option<String>, _>("margin_type")?,
            "margin_rate_or_amount": r.try_get::<Decimal, _>("margin_rate_or_amount")?.to_string(),
            "rate_with_margin": r.try_get::<Decimal, _>("rate_with_margin")?.to_string(),
            "discount_percentage": r.try_get::<Decimal, _>("discount_percentage")?.to_string(),
            "discount_amount": r.try_get::<Decimal, _>("discount_amount")?.to_string(),
            "base_rate_with_margin": r.try_get::<Decimal, _>("base_rate_with_margin")?.to_string(),
            "rate": r.try_get::<Decimal, _>("rate")?.to_string(),
            "amount": r.try_get::<Decimal, _>("amount")?.to_string(),
            "net_rate": r.try_get::<Decimal, _>("net_rate")?.to_string(),
            "net_amount": r.try_get::<Decimal, _>("net_amount")?.to_string(),
            "base_rate": r.try_get::<Decimal, _>("base_rate")?.to_string(),
            "base_amount": r.try_get::<Decimal, _>("base_amount")?.to_string(),
            "base_net_rate": r.try_get::<Decimal, _>("base_net_rate")?.to_string(),
            "base_net_amount": r.try_get::<Decimal, _>("base_net_amount")?.to_string(),
            "incoming_rate": r.try_get::<Decimal, _>("incoming_rate")?.to_string(),
            "company_total_stock": r.try_get::<Decimal, _>("company_total_stock")?.to_string(),
            "image": r.try_get::<Option<String>, _>("image")?,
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
    transfer_context: Value,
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
        "transfer_context": transfer_context,
        "stock_ledger_entries": read_back_sle_json(tx, "Stock Entry", ste_name).await?,
        "bin_deltas": Value::Object(read_back_bin_deltas(tx, bin_pairs, bins_before).await?),
        "gl_entries": read_back_gl_json(tx, "Stock Entry", ste_name).await?,
        "payment_ledger_entries": read_back_ple_json(tx, "Stock Entry", ste_name).await?,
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

async fn resolve_rounding_method_pool(pool: &MySqlPool) -> Result<RoundingMethod, EngineError> {
    let raw: Option<Option<String>> = sqlx::query_scalar(
        "SELECT `value` FROM `tabSingles` \
         WHERE `doctype` = 'System Settings' AND `field` = 'rounding_method' LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    Ok(RoundingMethod::from_erpnext_str(raw.flatten().as_deref()))
}

fn legacy_sale_response_matches(
    resp: &SubmitSaleResponse,
    req: &SubmitSaleRequest,
    currency_precision: i32,
    rounding_method: RoundingMethod,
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
            && (existing.rate
                - decimal_to_clean_f64(flt(rate, Some(currency_precision), rounding_method)))
            .abs()
                > 1e-9
        {
            return false;
        }
    }
    true
}

fn cancelled_voucher_message(doctype: &str, name: &str) -> String {
    format!(
        "The {doctype} {name} was cancelled. Ask a supervisor to reconcile it before accepting payment or releasing goods."
    )
}

fn cancelled_voucher_error(doctype: &str, name: &str) -> EngineError {
    EngineError::Validation(cancelled_voucher_message(doctype, name))
}

fn cancelled_voucher_status_json(doctype: &str, name: &str) -> Value {
    json!({
        "code": "cancelled",
        "message": cancelled_voucher_message(doctype, name),
    })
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

async fn execute_with_transaction_retries<T, F, Fut, C, CFut>(
    mut operation: F,
    mut confirm_generated_duplicate: C,
) -> Result<T, EngineError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, EngineError>>,
    C: FnMut(sqlx::Error) -> CFut,
    CFut: Future<Output = (bool, sqlx::Error)>,
{
    let mut deadlock_retries = 0;
    let mut generated_name_retries = 0;
    loop {
        match operation().await {
            Ok(outcome) => return Ok(outcome),
            Err(EngineError::Db(err))
                if deadlock_retries < MAX_DEADLOCK_RETRIES && is_retryable_lock_error(&err) =>
            {
                let backoff_attempt = deadlock_retries;
                deadlock_retries += 1;
                sleep_deadlock_backoff(backoff_attempt).await;
            }
            Err(EngineError::Db(err))
                if generated_name_retries < MAX_GENERATED_NAME_RETRIES
                    && is_generated_name_primary_duplicate(&err) =>
            {
                let (confirmed, err) = confirm_generated_duplicate(err).await;
                if !confirmed {
                    return Err(EngineError::Db(err));
                }
                generated_name_retries += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

async fn sleep_deadlock_backoff(attempt: u32) {
    let base_ms: u64 = (20_u64 << attempt).min(160);
    let max_ms: u64 = (base_ms * 2).min(250);
    let delay_ms = rand::thread_rng().gen_range(base_ms..=max_ms);
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql_batch::generate_clustered_hashes_with_source;
    use sqlx::error::{DatabaseError, ErrorKind};
    use std::borrow::Cow;
    use std::collections::BTreeSet;
    use std::error::Error as StdError;
    use std::fmt::{Display, Formatter};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    struct FakeDatabaseError {
        message: String,
    }

    impl Display for FakeDatabaseError {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.message)
        }
    }

    impl StdError for FakeDatabaseError {}

    impl DatabaseError for FakeDatabaseError {
        fn message(&self) -> &str {
            &self.message
        }

        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed("23000"))
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::UniqueViolation
        }
    }

    fn fake_duplicate(message: String) -> sqlx::Error {
        sqlx::Error::Database(Box::new(FakeDatabaseError { message }))
    }

    fn transfer_line(idx: i32, qty: &str, uom: &str) -> StockEntryDetailInsert {
        let qty = Decimal::from_str_exact(qty).unwrap();
        StockEntryDetailInsert {
            name: format!("row-{idx}"),
            parent: "MAT-STE-1".to_owned(),
            idx,
            barcode: None,
            s_warehouse: "Stores - K".to_owned(),
            t_warehouse: "Shop 1 - K".to_owned(),
            item_code: format!("ITEM-{idx}"),
            item_name: format!("Item {idx}"),
            description: String::new(),
            item_group: None,
            qty,
            transfer_qty: qty,
            uom: uom.to_owned(),
            stock_uom: uom.to_owned(),
            conversion_factor: Decimal::ONE,
            basic_rate: Decimal::ZERO,
            valuation_rate: Decimal::ZERO,
            basic_amount: Decimal::ZERO,
            amount: Decimal::ZERO,
            expense_account: String::new(),
            cost_center: String::new(),
        }
    }

    #[test]
    fn transfer_total_qty_matches_python_float_summation() {
        let items = [transfer_line(1, "0.1", "Kg"), transfer_line(2, "0.2", "Kg")];
        let response = build_transfer_response(
            "MAT-STE-1",
            "K",
            NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(),
            "Stores - K",
            "Shop 1 - K",
            PrinterType::Voucher,
            &items,
        );
        assert_eq!(response.total_qty, 0.1_f64 + 0.2_f64);
        assert_eq!(response.total_qty.to_string(), "0.30000000000000004");
        assert_eq!(response.receipt_payload["total"], serde_json::json!(0.1_f64 + 0.2_f64));
    }

    #[tokio::test]
    async fn generated_name_collision_retry_injects_new_prefix_and_commits_once() {
        let existing_prefixes = Arc::new(BTreeSet::from(["zabcdefg"]));
        let attempts = Arc::new(AtomicUsize::new(0));
        let rollbacks = Arc::new(AtomicUsize::new(0));
        let commits = Arc::new(AtomicUsize::new(0));
        let invoices = Arc::new(AtomicUsize::new(0));
        let idempotency_rows = Arc::new(AtomicUsize::new(0));
        let confirmations = Arc::new(AtomicUsize::new(0));

        let operation_existing = Arc::clone(&existing_prefixes);
        let operation_attempts = Arc::clone(&attempts);
        let operation_rollbacks = Arc::clone(&rollbacks);
        let operation_commits = Arc::clone(&commits);
        let operation_invoices = Arc::clone(&invoices);
        let operation_idempotency_rows = Arc::clone(&idempotency_rows);
        let confirm_attempts = Arc::clone(&confirmations);
        let result = execute_with_transaction_retries(
            move || {
                let attempt = operation_attempts.fetch_add(1, Ordering::SeqCst);
                let start_digit = if attempt == 0 { 10usize } else { 17usize };
                let mut digit = start_digit;
                let names = generate_clustered_hashes_with_source(2, || {
                    let out = digit;
                    digit += 1;
                    out
                });
                let existing = Arc::clone(&operation_existing);
                let rollbacks = Arc::clone(&operation_rollbacks);
                let commits = Arc::clone(&operation_commits);
                let invoices = Arc::clone(&operation_invoices);
                let idempotency_rows = Arc::clone(&operation_idempotency_rows);
                async move {
                    let first = names[0].clone();
                    if existing.contains(&first[..8]) {
                        rollbacks.fetch_add(1, Ordering::SeqCst);
                        Err(EngineError::Db(fake_duplicate(format!(
                            "Duplicate entry '{first}' for key 'PRIMARY'"
                        ))))
                    } else {
                        commits.fetch_add(1, Ordering::SeqCst);
                        invoices.fetch_add(1, Ordering::SeqCst);
                        idempotency_rows.fetch_add(1, Ordering::SeqCst);
                        Ok(names)
                    }
                }
            },
            move |err| {
                let confirmations = Arc::clone(&confirm_attempts);
                async move {
                    confirmations.fetch_add(1, Ordering::SeqCst);
                    (true, err)
                }
            },
        )
        .await
        .expect("second generated prefix should commit");

        assert_eq!(&result[0][..8], "zhijklmn");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(rollbacks.load(Ordering::SeqCst), 1);
        assert_eq!(commits.load(Ordering::SeqCst), 1);
        assert_eq!(invoices.load(Ordering::SeqCst), 1);
        assert_eq!(idempotency_rows.load(Ordering::SeqCst), 1);
        assert_eq!(confirmations.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn generated_name_collision_retry_is_bounded() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let rollbacks = Arc::new(AtomicUsize::new(0));
        let confirmations = Arc::new(AtomicUsize::new(0));
        let operation_attempts = Arc::clone(&attempts);
        let operation_rollbacks = Arc::clone(&rollbacks);
        let confirm_attempts = Arc::clone(&confirmations);
        let result: Result<Vec<String>, EngineError> = execute_with_transaction_retries(
            move || {
                operation_attempts.fetch_add(1, Ordering::SeqCst);
                let rollbacks = Arc::clone(&operation_rollbacks);
                async move {
                    rollbacks.fetch_add(1, Ordering::SeqCst);
                    Err(EngineError::Db(fake_duplicate(
                        "Duplicate entry 'zabcdefg00' for key 'PRIMARY'".to_string(),
                    )))
                }
            },
            move |err| {
                let confirmations = Arc::clone(&confirm_attempts);
                async move {
                    confirmations.fetch_add(1, Ordering::SeqCst);
                    (true, err)
                }
            },
        )
        .await;

        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1 + MAX_GENERATED_NAME_RETRIES as usize);
        assert_eq!(rollbacks.load(Ordering::SeqCst), 3);
        assert_eq!(confirmations.load(Ordering::SeqCst), MAX_GENERATED_NAME_RETRIES as usize);
    }

    #[tokio::test]
    async fn series_and_unconfirmed_duplicates_are_not_retried() {
        for message in [
            "Duplicate entry 'ACC-SINV-2026-00001' for key 'PRIMARY'".to_string(),
            "Duplicate entry 'sale:abc:cashier@example.com' for key 'idempotency_key'".to_string(),
        ] {
            let attempts = Arc::new(AtomicUsize::new(0));
            let operation_attempts = Arc::clone(&attempts);
            let result: Result<(), EngineError> = execute_with_transaction_retries(
                move || {
                    let attempts = Arc::clone(&operation_attempts);
                    let message = message.clone();
                    async move {
                        attempts.fetch_add(1, Ordering::SeqCst);
                        Err(EngineError::Db(fake_duplicate(message)))
                    }
                },
                |err| async move { (true, err) },
            )
            .await;
            assert!(result.is_err());
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
        }

        let attempts = Arc::new(AtomicUsize::new(0));
        let operation_attempts = Arc::clone(&attempts);
        let result: Result<(), EngineError> = execute_with_transaction_retries(
            move || {
                let attempts = Arc::clone(&operation_attempts);
                async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Err(EngineError::Db(fake_duplicate(
                        "Duplicate entry 'zabcdefg00' for key 'PRIMARY'".to_string(),
                    )))
                }
            },
            |err| async move { (false, err) },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn repeatable_read_normalizer_accepts_mariadb_variants() {
        assert!(is_repeatable_read("REPEATABLE-READ"));
        assert!(is_repeatable_read("repeatable_read"));
        assert!(is_repeatable_read("  REPEATABLE-READ \n"));
        assert!(!is_repeatable_read("READ-COMMITTED"));
        assert!(!is_repeatable_read(""));
    }

    #[test]
    fn rtt1_sql_enforces_idempotency_then_item_then_bin_then_clock_order() {
        let items = vec!["ITEM-A".to_string(), "ITEM-B".to_string()];
        let bins = vec![
            ("ITEM-A".to_string(), "Shop '1' - KMD".to_string()),
            ("ITEM-B".to_string(), "Shop '1' - KMD".to_string()),
        ];
        let sql = build_rtt1_sql(
            "cashier@example.com",
            "sale:abc:cashier@example.com",
            "deadbeef",
            &items,
            &bins,
            &["Shop '1' - KMD"],
            StockLockProtocol::Adr0003,
            true,
            false,
        );

        let pos_idem = sql.find("INSERT INTO `tabKhitmee Idempotency Log`").unwrap();
        let pos_item = sql.find("SELECT 1 AS `__rs`").unwrap();
        let pos_bin = sql.find("SELECT 2 AS `__rs`").unwrap();
        let pos_clock = sql.find("SELECT 3 AS `__rs`").unwrap();
        let pos_singles = sql.find("SELECT 4 AS `__rs`").unwrap();
        let pos_def = sql.find("SELECT 5 AS `__rs`").unwrap();
        let pos_wh = sql.find("SELECT DISTINCT 6 AS `__rs`").unwrap();

        assert!(pos_idem < pos_item);
        assert!(pos_item < pos_bin);
        assert!(pos_bin < pos_clock);
        assert!(pos_clock < pos_singles);
        assert!(pos_singles < pos_def);
        assert!(pos_def < pos_wh);

        assert!(!sql.contains("`printer_type`"));
        assert!(sql.contains("ORDER BY `name` LOCK IN SHARE MODE;"));
        assert!(sql.contains("ORDER BY `item_code`, `warehouse` FOR UPDATE;"));
        assert!(sql.contains("UTC_TIMESTAMP(6)"));
        assert!(sql.contains("@@transaction_isolation"));
        assert!(sql.contains(r"'Shop \'1\' - KMD'"));
        assert!(sql.contains("w.`parent_warehouse`"));
        assert!(sql.contains("w.`lft` <= sel.`lft` AND w.`rgt` >= sel.`rgt`"));
        assert!(sql.contains("AS `end_of_life`"));
    }

    #[test]
    fn rtt1_fastpath_bin_first_locks_bins_before_nonlocking_item_read() {
        let items = vec!["ITEM-A".to_string(), "ITEM-B".to_string()];
        let bins = vec![
            ("ITEM-A".to_string(), "Shop 1 - KMD".to_string()),
            ("ITEM-B".to_string(), "Shop 1 - KMD".to_string()),
        ];
        let sql = build_rtt1_sql(
            "cashier@example.com",
            "sale:abc:cashier@example.com",
            "deadbeef",
            &items,
            &bins,
            &["Shop 1 - KMD"],
            StockLockProtocol::Adr0003,
            true,
            true,
        );

        let pos_idem = sql.find("INSERT INTO `tabKhitmee Idempotency Log`").unwrap();
        let pos_bin = sql.find("SELECT 2 AS `__rs`").unwrap();
        let pos_item = sql.find("SELECT 1 AS `__rs`").unwrap();
        let pos_clock = sql.find("SELECT 3 AS `__rs`").unwrap();
        assert!(pos_idem < pos_bin);
        assert!(pos_bin < pos_item);
        assert!(pos_item < pos_clock);

        let item_start = sql.find("SELECT 1 AS `__rs`").unwrap();
        let item_end = item_start + sql[item_start..].find(';').unwrap();
        let item_statement = &sql[item_start..=item_end];
        assert!(item_statement.contains("ORDER BY `name`;"));
        assert!(!item_statement.contains("FOR UPDATE"));
        assert!(!item_statement.contains("LOCK IN SHARE MODE"));
        assert!(sql.contains("ORDER BY `item_code`, `warehouse` FOR UPDATE;"));
    }

    #[test]
    fn cancelled_voucher_status_is_explicit_and_contains_no_receipt() {
        let error = cancelled_voucher_status_json("Sales Invoice", "SI-CANCELLED");

        assert_eq!(error["code"], "cancelled");
        assert!(error["message"].as_str().unwrap().contains("was cancelled"));
        assert!(error["message"].as_str().unwrap().contains("supervisor"));
    }

    #[test]
    fn sale_rtt2_sql_uses_valid_distinct_and_avoids_item_price_filesort() {
        let items = vec!["ITEM-1".to_string()];
        let groups = vec!["Electronics".to_string()];
        let uoms = vec!["Nos".to_string()];
        let bins = vec![("ITEM-1".to_string(), "Shop 1 - KMD".to_string())];
        let date = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();

        let sql = build_sale_rtt2_sql(
            "KMD",
            date,
            true,
            "Walk-In",
            "Standard Selling",
            Some("Cash"),
            &items,
            &items,
            &groups,
            false,
            &uoms,
            &bins,
            Some(&["ACC-SINV-2026-"]),
        );

        assert!(sql.contains("SELECT 10 AS `__rs`"));
        assert!(sql.contains("AS `has_any_sre`"));
        assert!(sql.contains("SELECT 11 AS `__rs`"));
        assert!(sql.contains("SELECT 12 AS `__rs`"));
        assert!(sql.contains("SELECT 13 AS `__rs`"));
        assert!(sql.contains("SELECT 14 AS `__rs`"));
        assert!(sql.contains("SELECT 15 AS `__rs`"));
        assert!(sql.contains("SELECT 16 AS `__rs`"));
        assert!(sql.contains("SELECT DISTINCT 17 AS `__rs`"));
        assert!(sql.contains("SELECT DISTINCT 18 AS `__rs`"));
        assert!(!sql.contains("SELECT 19 AS `__rs`"), "no UOM conv when all rows use stock_uom");
        assert!(sql.contains("SELECT 20 AS `__rs`"));
        assert!(sql.contains("SELECT 21 AS `__rs`"));
        assert!(!sql.contains("ORDER BY `modified` DESC"), "Item Price sorted in Rust to avoid filesort");
        assert!(sql.contains("SELECT 22 AS `__rs`"));
        assert!(sql.contains("SELECT 23 AS `__rs`"));
        assert!(sql.contains("SELECT 24 AS `__rs`"));
        assert!(sql.contains("SELECT 25 AS `__rs`"));
        assert!(sql.contains("AS `accounting_period_closed`"));
        assert!(sql.contains("AS `period_or_stock_closing_exists`"));
        assert!(sql.contains("SELECT 26 AS `__rs`, `name`, `disabled`, `freeze_account`"));
        assert!(sql.contains("SELECT 27 AS `__rs`, `name` FROM `tabCost Center`"));
        assert!(sql.contains("AND (`supplier` IS NULL OR `supplier` = '')"));
        assert!(sql.contains("INNER JOIN `tabWarehouse` AS w ON w.`name` = b.`warehouse`"));
        assert!(sql.contains("GROUP BY b.`item_code`"));
    }

    #[test]
    fn transfer_rtt2_sql_includes_accounting_period_disabled_accounts_and_item_defaults() {
        let items = vec!["ITEM-1".to_string()];
        let groups = vec!["Electronics".to_string()];
        let uoms = vec!["Nos".to_string()];
        let bins = vec![
            ("ITEM-1".to_string(), "Dist Hub 1 - KMD".to_string()),
            ("ITEM-1".to_string(), "Shop 1 - KMD".to_string()),
        ];
        let date = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();

        let sql = build_transfer_rtt2_sql(
            "KMD",
            date,
            &items,
            &items,
            &groups,
            false,
            &uoms,
            &bins,
            Some(&["MAT-STE-2026-"]),
        );

        assert!(sql.contains("AS `accounting_period_closed`"));
        assert!(sql.contains("AS `period_or_stock_closing_exists`"));
        assert!(sql.contains("cd.`document_type` = 'Stock Entry'"));
        assert!(sql.contains("SELECT 26 AS `__rs`, `name`, `disabled`, `freeze_account`"));
        assert!(sql.contains("SELECT 27 AS `__rs`, `name` FROM `tabCost Center`"));
        assert!(sql.contains("SELECT 15 AS `__rs`, `parent`, `income_account`, `expense_account`, `selling_cost_center`, `buying_cost_center`"));
        assert!(sql.contains("SELECT DISTINCT 18 AS `__rs`, `parent` FROM `tabItem Default`"));
    }

    #[test]
    fn sale_margin_pricing_matches_stock_empty_amount_and_null_cases() {
        let rm = RoundingMethod::BankersLegacy;
        let standard = sale_margin_pricing(
            Decimal::new(3809, 2),
            Decimal::new(3809, 2),
            2,
            3,
            rm,
        );
        assert_eq!(standard.margin_type.as_deref(), Some(""));
        assert_eq!(standard.margin_rate_or_amount, Decimal::ZERO);
        assert_eq!(standard.rate_with_margin, Decimal::new(3809, 2));
        assert_eq!(standard.discount_amount, Decimal::ZERO);

        let higher = sale_margin_pricing(
            Decimal::new(3809, 2),
            Decimal::new(4000, 2),
            2,
            3,
            rm,
        );
        assert_eq!(higher.margin_type.as_deref(), Some("Amount"));
        assert_eq!(higher.margin_rate_or_amount, Decimal::new(191, 2));
        assert_eq!(higher.rate_with_margin, Decimal::new(4000, 2));
        assert_eq!(higher.discount_amount, Decimal::ZERO);

        let lower = sale_margin_pricing(
            Decimal::new(3809, 2),
            Decimal::new(3500, 2),
            2,
            3,
            rm,
        );
        assert_eq!(lower.margin_type, None);
        assert_eq!(lower.rate_with_margin, Decimal::new(3809, 2));
        assert_eq!(lower.discount_percentage, Decimal::ZERO);
        assert_eq!(lower.discount_amount, Decimal::new(309, 2));

        let rounded_equal = sale_margin_pricing(
            Decimal::new(10004, 3),
            Decimal::new(1000, 2),
            2,
            3,
            rm,
        );
        assert_eq!(rounded_equal.margin_type.as_deref(), Some(""));
        assert_eq!(rounded_equal.rate_with_margin, Decimal::new(10004, 3));
    }

    #[test]
    fn precision_from_number_format_matches_frappe_formats() {
        assert_eq!(precision_from_number_format(Some("#,###")), 0);
        assert_eq!(precision_from_number_format(Some("#.###")), 0);
        assert_eq!(precision_from_number_format(Some("#,##,###")), 0);
        assert_eq!(precision_from_number_format(Some("#,###.##")), 2);
        assert_eq!(precision_from_number_format(Some("#.###,##")), 2);
        assert_eq!(precision_from_number_format(Some("#,##,###.##")), 2);
        assert_eq!(precision_from_number_format(Some("#,###.###")), 3);
        assert_eq!(precision_from_number_format(Some("#.###,###")), 3);
        assert_eq!(precision_from_number_format(Some("#.########")), 8);
        assert_eq!(precision_from_number_format(None), 2);
    }
}
