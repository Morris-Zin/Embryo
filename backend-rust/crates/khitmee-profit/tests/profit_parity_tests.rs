//! Comprehensive unit & golden ERPNext Oracle vector tests for `khitmee-profit`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::BufWriter;
use std::path::PathBuf;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use khitmee_profit::{
    ProfitConfig, desk_gross_profit_filter_map, desk_gross_profit_shape_supported,
    is_native_profit_report,
};
use khitmee_profit::authz::{
    collect_link_filters, compute_unrestricted_permission_fingerprint_from_roles,
    is_strictly_single_company_permission,
};
use khitmee_profit::export::{
    EXPORT_INVOICE_BATCH_SIZE, canonical_filters_json, compute_filters_hash,
    generate_frappe_hash_name, generate_uuid_v4, invoice_csv_headers, invoice_row_to_csv_cells,
    needs_oracle_export_recovery, neutralize_formula, safe_filename_part, sanitize_export_uuid,
    write_csv_record, write_invoice_row_csv_direct,
};
use khitmee_profit::invoice_detail::{
    InvoiceRenderedRow, build_invoice_total_row, invoice_columns, parse_invoice_filters,
    parse_invoice_page,
};
use khitmee_profit::rounding::{
    CALC_VERSION, SiteProfitFlags, flt, format_python_float, is_rounding_ambiguous,
    max_safe_abs_sum, parse_site_profit_flags_from_pairs, resolve_site_now_fast,
};
use khitmee_profit::scheduler::{canonical_stored_first_seen_key, compare_reconcile_maps};
use khitmee_profit::segment_store::{
    SEGMENT_SCHEMA_VERSION, SegmentStamp, SegmentTotals, invalidate_day_segments, segment_path,
    try_read_verified_segment, write_segment_atomic,
};
use khitmee_profit::sql_batch::{
    parse_mariadb_time_str, sql_in_list, sql_quote, sql_quote_date, sql_quote_datetime,
    sql_quote_time,
};
use khitmee_profit::summary::{
    DayStateRecord, LinkedReturnEntry, ReplayContribution, RepostSignature, StoredShopGroupRow,
    SummaryGroup, SummaryGroupBy, aggregate_stored_and_replay_rows, aggregate_stored_rows,
    apply_linked_return_fold, format_summary_groups, make_phase_first_seen_key,
    non_english_language_fallback, normalize_filter_map, parse_summary_filters, summary_columns,
    verify_all_days_clean,
};
use khitmee_proto::{AuthContext, FallbackReason, RoundingMethod, UserPermissionRule};
use rust_decimal::Decimal;
use rust_decimal_macros_helper::dec;
use serde_json::{Value, json};

mod rust_decimal_macros_helper {
    use rust_decimal::Decimal;
    use std::str::FromStr;

    pub fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).expect("valid decimal literal")
    }
}

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn dt(s: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
}

fn clean_day_state(posting_date: NaiveDate, flags: &SiteProfitFlags) -> DayStateRecord {
    DayStateRecord {
        posting_date,
        status: "clean".to_string(),
        dirty_generation: 3,
        built_generation: 3,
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

fn sample_auth(user: &str) -> AuthContext {
    AuthContext {
        user: user.to_string(),
        site: "bench-loadtest.localhost".to_string(),
        sid: "test-sid".to_string(),
        csrf_token: Some("csrf".to_string()),
        enabled: true,
        roles: BTreeSet::from(["Accounts Manager".to_string()]),
        user_permissions: BTreeMap::new(),
        docshares: Vec::new(),
        is_restricted: false,
        item_permission_version: "plain:0:".to_string(),
    }
}

// ---------------------------------------------------------------------------
// 1. Exact Frappe Rounding & Envelope Tests
// ---------------------------------------------------------------------------

#[test]
fn frappe_bankers_rounding_legacy_matches_python_edges() {
    let m = RoundingMethod::BankersLegacy;
    // precision > 0: .5 rounds toward +inf (`floor_num + 1`)
    assert_eq!(flt(1.215, Some(2), m), 1.22);
    assert_eq!(flt(1.225, Some(2), m), 1.23);
    assert_eq!(flt(-1.215, Some(2), m), -1.21);
    // precision == 0: .5 uses banker's round-half-to-even
    assert_eq!(flt(2.5, Some(0), m), 2.0);
    assert_eq!(flt(3.5, Some(0), m), 4.0);
    assert_eq!(flt(-2.5, Some(0), m), -2.0);
    // Normal values
    assert_eq!(flt(23.0214, Some(3), m), 23.021);
    assert_eq!(flt(23.0216, Some(3), m), 23.022);
    assert_eq!(flt(-0.0, Some(2), m), 0.0);
    assert!(!flt(-0.0, Some(2), m).is_sign_negative());
}

#[test]
fn frappe_commercial_and_bankers_rounding_modes() {
    assert_eq!(flt(2.5, Some(0), RoundingMethod::Commercial), 3.0);
    assert_eq!(flt(-2.5, Some(0), RoundingMethod::Commercial), -3.0);
    assert_eq!(flt(1.225, Some(2), RoundingMethod::Bankers), 1.22);
    assert_eq!(flt(1.235, Some(2), RoundingMethod::Bankers), 1.24);
}

#[test]
fn max_safe_abs_sum_and_rounding_ambiguity_match_python() {
    assert_eq!(max_safe_abs_sum(3), dec("100000000000")); // min(10^11, 10^11)
    assert_eq!(max_safe_abs_sum(2), dec("100000000000")); // min(10^11, 10^12)
    assert_eq!(max_safe_abs_sum(4), dec("10000000000")); // 10^10
    assert_eq!(max_safe_abs_sum(6), dec("100000000")); // 10^8

    assert!(is_rounding_ambiguous(1.2125, Some(3)));
    assert!(is_rounding_ambiguous(1.212499, Some(3)));
    assert!(!is_rounding_ambiguous(1.212, Some(3)));
    assert!(!is_rounding_ambiguous(1.2125, None));

    assert_eq!(format_python_float(40.0), "40.0");
    assert_eq!(format_python_float(-0.0), "0.0");
    assert_eq!(format_python_float(76.18), "76.18");
    assert_eq!(format_python_float(1e15), "1000000000000000.0");
    assert_eq!(format_python_float(1e16), "1e+16");
    assert_eq!(format_python_float(-1e20), "-1e+20");
    assert_eq!(format_python_float(1e-4), "0.0001");
    assert_eq!(format_python_float(1e-5), "1e-05");
    assert_eq!(format_python_float(-1e-7), "-1e-07");
}

// ---------------------------------------------------------------------------
// 2. Clean-vs-Dirty Day Gate Tests (ADR-0001)
// ---------------------------------------------------------------------------

#[test]
fn clean_day_gate_passes_only_when_all_adr0001_invariants_hold() {
    let flags = SiteProfitFlags::default();
    let d1 = d(2026, 11, 25);
    let d2 = d(2026, 11, 26);
    let today = d(2026, 11, 27);

    let mut states = HashMap::new();
    states.insert(d1, clean_day_state(d1, &flags));
    states.insert(d2, clean_day_state(d2, &flags));

    let sigs = HashMap::new();

    // All clean -> Ok
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &states, &sigs, None, None),
        Ok(())
    );

    // 1. Today or future included -> MissingOrDirtyProfitDays
    assert_eq!(
        verify_all_days_clean(d1, today, today, &flags, &states, &sigs, None, None),
        Err(FallbackReason::MissingOrDirtyProfitDays)
    );

    // 3. Blocking Repost Item Valuation <= to_date -> BlockingRepostActive
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &states, &sigs, Some(d1), None),
        Err(FallbackReason::BlockingRepostActive)
    );
    // Blocking repost strictly after to_date does NOT block [d1..=d2]
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &states, &sigs, Some(today), None),
        Ok(())
    );

    // 4. Active dirty range covering d2 -> MissingOrDirtyProfitDays
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &states, &sigs, None, Some(d2)),
        Err(FallbackReason::MissingOrDirtyProfitDays)
    );
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &states, &sigs, None, Some(today)),
        Ok(())
    );

    // 5. Missing day in range -> MissingOrDirtyProfitDays
    let mut missing = states.clone();
    missing.remove(&d2);
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &missing, &sigs, None, None),
        Err(FallbackReason::MissingOrDirtyProfitDays)
    );

    // 6. Dirty generation mismatch -> MissingOrDirtyProfitDays
    let mut stale_gen = states.clone();
    stale_gen.get_mut(&d2).unwrap().dirty_generation += 1;
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &stale_gen, &sigs, None, None),
        Err(FallbackReason::MissingOrDirtyProfitDays)
    );

    // 7. Repost signature mismatch -> MissingOrDirtyProfitDays
    let mut changed_sigs = HashMap::new();
    changed_sigs.insert(
        d2,
        RepostSignature {
            completed_count: 1,
            watermark: Some(dt("2026-11-26 12:00:00")),
            set_digest: 0xdead_beef,
        },
    );
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &states, &changed_sigs, None, None),
        Err(FallbackReason::MissingOrDirtyProfitDays)
    );

    // 8. Non-additive-safe day -> MissingOrDirtyProfitDays
    let mut unsafe_day = states.clone();
    unsafe_day.get_mut(&d1).unwrap().is_additive_safe = false;
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &flags, &unsafe_day, &sigs, None, None),
        Err(FallbackReason::MissingOrDirtyProfitDays)
    );

    // 9. Precision > SUMMARY_STORAGE_SCALE (6) -> PrecisionEnvelopeExceeded
    let high_prec = SiteProfitFlags {
        calc_version: CALC_VERSION,
        currency_precision: 7,
        float_precision: 2,
        rounding_method: RoundingMethod::BankersLegacy,
    };
    assert_eq!(
        verify_all_days_clean(d1, d2, today, &high_prec, &states, &sigs, None, None),
        Err(FallbackReason::PrecisionEnvelopeExceeded)
    );
}

#[test]
fn summary_non_english_locale_falls_back_instead_of_emitting_english_month_keys() {
    assert_eq!(
        non_english_language_fallback(false),
        Some(FallbackReason::UnknownEdgeCase(
            "non_english_language".to_string()
        ))
    );
    assert_eq!(non_english_language_fallback(true), None);
}

#[test]
fn summary_filter_guard_rejects_extra_filter_keys_and_ignores_invoice_page() {
    let valid = normalize_filter_map(&json!({
        "company": "Khit Me Distribution",
        "from_date": "2026-10-27",
        "to_date": "2026-11-26",
        "group_by": "Warehouse",
        "invoice_page": 1,
        "customer": ""
    }))
    .unwrap();
    let parsed = parse_summary_filters(&valid).unwrap();
    assert!(parsed.is_ok());

    // Extra non-empty filter key -> fail-closed Fallback
    let extra = normalize_filter_map(&json!({
        "company": "Khit Me Distribution",
        "from_date": "2026-10-27",
        "to_date": "2026-11-26",
        "group_by": "Warehouse",
        "customer": "KM-CUST-0001"
    }))
    .unwrap();
    assert_eq!(
        parse_summary_filters(&extra).unwrap().unwrap_err(),
        FallbackReason::UnsupportedEndpoint
    );

    // Invalid date range -> Validation error
    let inverted = normalize_filter_map(&json!({
        "company": "Khit Me Distribution",
        "from_date": "2026-11-27",
        "to_date": "2026-11-26",
        "group_by": "Monthly"
    }))
    .unwrap();
    assert!(parse_summary_filters(&inverted).is_err());
}

// ---------------------------------------------------------------------------
// 3. Warehouse & Monthly Decimal Aggregation + Blank Warehouse + Negative Buying
// ---------------------------------------------------------------------------

#[test]
fn warehouse_excludes_blank_but_monthly_includes_blank_and_unlinked_returns() {
    let rows = vec![
        StoredShopGroupRow {
            posting_date: d(2026, 11, 20),
            warehouse: "Shop 1 - KMD".to_string(),
            normal_has_rows: 1,
            normal_qty: dec("10"),
            normal_base_amount: dec("100.000"),
            normal_buying_amount: dec("60.000"),
            normal_abs_qty_sum: dec("10"),
            normal_abs_base_sum: dec("100.000"),
            normal_abs_buying_sum: dec("60.000"),
            normal_first_seen_key: Some("1|2026-11-20|090000000000".to_string()),
            unlinked_return_has_rows: 1,
            unlinked_return_qty: dec("-2"),
            unlinked_return_base_amount: dec("-20.000"),
            unlinked_return_buying_amount: dec("-12.000"),
            unlinked_return_abs_qty_sum: dec("2"),
            unlinked_return_abs_base_sum: dec("20.000"),
            unlinked_return_abs_buying_sum: dec("12.000"),
            unlinked_return_first_seen_key: Some("1|2026-11-20|100000000000".to_string()),
        },
        StoredShopGroupRow {
            posting_date: d(2026, 11, 20),
            warehouse: "".to_string(), // blank sentinel!
            normal_has_rows: 1,
            normal_qty: dec("5"),
            normal_base_amount: dec("50.000"),
            normal_buying_amount: dec("30.000"),
            normal_abs_qty_sum: dec("5"),
            normal_abs_base_sum: dec("50.000"),
            normal_abs_buying_sum: dec("30.000"),
            normal_first_seen_key: Some("1|2026-11-20|080000000000".to_string()),
            unlinked_return_has_rows: 0,
            unlinked_return_qty: Decimal::ZERO,
            unlinked_return_base_amount: Decimal::ZERO,
            unlinked_return_buying_amount: Decimal::ZERO,
            unlinked_return_abs_qty_sum: Decimal::ZERO,
            unlinked_return_abs_base_sum: Decimal::ZERO,
            unlinked_return_abs_buying_sum: Decimal::ZERO,
            unlinked_return_first_seen_key: None,
        },
    ];

    // Warehouse without returns: blank warehouse excluded, unlinked_return excluded
    let wh_agg = aggregate_stored_rows(&rows, SummaryGroupBy::Warehouse, false, None, 3, 2, false);
    assert!(!wh_agg.cap_exceeded);
    assert_eq!(wh_agg.groups.len(), 1);
    assert_eq!(wh_agg.groups["Shop 1 - KMD"].base_amount, dec("100.000"));

    // Warehouse WITH returns: unlinked_return folded into Shop 1
    let wh_ret = aggregate_stored_rows(&rows, SummaryGroupBy::Warehouse, true, None, 3, 2, false);
    assert_eq!(wh_ret.groups["Shop 1 - KMD"].qty, dec("8"));
    assert_eq!(wh_ret.groups["Shop 1 - KMD"].base_amount, dec("80.000"));
    assert_eq!(wh_ret.groups["Shop 1 - KMD"].buying_amount, dec("48.000"));

    // Monthly without returns: blank warehouse INCLUDED -> 100 + 50 = 150!
    let mo_agg = aggregate_stored_rows(&rows, SummaryGroupBy::Monthly, false, None, 3, 2, false);
    assert_eq!(mo_agg.groups.len(), 1);
    assert_eq!(mo_agg.groups["Nov 2026"].qty, dec("15"));
    assert_eq!(mo_agg.groups["Nov 2026"].base_amount, dec("150.000"));
    assert_eq!(mo_agg.groups["Nov 2026"].buying_amount, dec("90.000"));
}

#[test]
fn magnitude_cap_breach_triggers_cap_exceeded() {
    let rows = vec![StoredShopGroupRow {
        posting_date: d(2026, 11, 20),
        warehouse: "Shop 1 - KMD".to_string(),
        normal_has_rows: 1,
        normal_qty: dec("1"),
        normal_base_amount: dec("100000000001"), // > 10^11 cap
        normal_buying_amount: dec("10"),
        normal_abs_qty_sum: dec("1"),
        normal_abs_base_sum: dec("100000000001"),
        normal_abs_buying_sum: dec("10"),
        normal_first_seen_key: Some("1|2026-11-20|090000000000".to_string()),
        unlinked_return_has_rows: 0,
        unlinked_return_qty: Decimal::ZERO,
        unlinked_return_base_amount: Decimal::ZERO,
        unlinked_return_buying_amount: Decimal::ZERO,
        unlinked_return_abs_qty_sum: Decimal::ZERO,
        unlinked_return_abs_base_sum: Decimal::ZERO,
        unlinked_return_abs_buying_sum: Decimal::ZERO,
        unlinked_return_first_seen_key: None,
    }];

    let agg = aggregate_stored_rows(&rows, SummaryGroupBy::Warehouse, false, None, 3, 2, false);
    assert!(agg.cap_exceeded);
}

#[test]
fn negative_buying_amount_uses_erpnext_add_abs_formula() {
    let mut groups = BTreeMap::new();
    groups.insert(
        "Shop 1 - KMD".to_string(),
        SummaryGroup {
            group_id: "Shop 1 - KMD".to_string(),
            qty: dec("-2"),
            base_amount: dec("-100.000"),
            buying_amount: dec("-60.000"),
            abs_qty_sum: dec("2"),
            abs_base_sum: dec("100.000"),
            abs_buying_sum: dec("60.000"),
            first_seen_key: Some("1|2026-11-20|090000000000".to_string()),
        },
    );
    let rows = format_summary_groups(
        &groups,
        SummaryGroupBy::Warehouse,
        Some("USD"),
        3,
        2,
        RoundingMethod::BankersLegacy,
    );
    // -100 + abs(-60) = -40; (-40 / abs(-100)) * 100 = -40.0
    assert_eq!(rows[0]["gross_profit"], json!(-40.0));
    assert_eq!(rows[0]["gross_profit_%"], json!(-40.0));
    assert_eq!(rows[1]["warehouse"], json!("Total"));
    assert_eq!(rows[1]["gross_profit"], json!(-40.0));
    assert_eq!(rows[1]["gross_profit_%"], json!(-40.0));
}

#[test]
fn desk_gross_profit_routing_shape_is_fail_closed() {
    assert!(is_native_profit_report("Gross Profit"));
    assert!(is_native_profit_report("Fast Gross Profit"));
    assert!(!is_native_profit_report("Stock Balance"));

    let mut filters = serde_json::Map::new();
    filters.insert("company".into(), json!("Khit Me Distribution"));
    filters.insert("group_by".into(), json!("Warehouse"));
    assert!(desk_gross_profit_shape_supported(&filters, "Warehouse"));
    assert!(desk_gross_profit_shape_supported(&filters, "Invoice"));
    assert!(!desk_gross_profit_shape_supported(&filters, "Monthly"));
    assert!(!desk_gross_profit_shape_supported(&filters, "Item Code"));

    for (key, value) in [
        ("invoice_page", json!(1)),
        ("customer", json!("KM-CUST-0001")),
        ("brand", json!("Angkor Best")),
    ] {
        let mut scoped = filters.clone();
        scoped.insert(key.into(), value);
        let normalized = desk_gross_profit_filter_map(&scoped);
        assert!(!normalized.contains_key(key));
        assert!(desk_gross_profit_shape_supported(&normalized, "Invoice"));
        assert!(desk_gross_profit_shape_supported(&normalized, "Warehouse"));
    }
}

// ---------------------------------------------------------------------------
// 4. Golden ERPNext Oracle Vector Parity Tests (`oracle_vectors.json`, #30)
// ---------------------------------------------------------------------------

fn load_oracle_vectors() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("oracle_vectors.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("valid oracle_vectors.json")
}

fn frappe_normalize_result_rows(rows: &[Value], columns: &[Value]) -> Vec<Value> {
    let fieldnames: Vec<&str> = columns
        .iter()
        .filter_map(|column| column.get("fieldname").and_then(Value::as_str))
        .collect();
    if rows.first().is_none_or(|row| !row.is_array()) {
        return rows.to_vec();
    }
    rows.iter()
        .map(|row| {
            let mut object = serde_json::Map::new();
            for (index, fieldname) in fieldnames.iter().enumerate() {
                object.insert(
                    (*fieldname).to_string(),
                    row.get(index).cloned().unwrap_or(Value::Null),
                );
            }
            Value::Object(object)
        })
        .collect()
}

#[test]
fn oracle_vectors_gp_1d_and_30d_warehouse_and_monthly_exact_parity() {
    let bundle = load_oracle_vectors();
    let env = &bundle["environment"];
    let currency_prec = env["currency_precision"].as_i64().unwrap() as i32;
    let float_prec = env["float_precision"].as_i64().unwrap() as i32;
    let rounding = RoundingMethod::from_erpnext_str(env["rounding_method"].as_str());
    let currency = env["default_currency"].as_str();

    let gp_vectors = bundle["gross_profit_vectors"].as_array().unwrap();
    let mut verified_cases = 0usize;

    for vector in gp_vectors {
        let case = vector["case"].as_str().unwrap();
        let group_by_str = vector["filters"]["group_by"].as_str().unwrap();
        let Some(group_by) = SummaryGroupBy::from_str(group_by_str) else {
            continue;
        };

        // 1. Verify exact columns schema parity against live ERPNext Oracle!
        let expected_cols = vector["fast_columns"].as_array().unwrap();
        let actual_cols = summary_columns(group_by);
        assert_eq!(
            &actual_cols, expected_cols,
            "columns mismatch for oracle case {case}"
        );

        // 2. Reconstruct stored clean-day inputs from each non-Total group and verify
        //    `format_summary_groups` reproduces EVERY field + Total row identically!
        let expected_rows = vector["fast_rows"].as_array().unwrap();
        let group_field = group_by.fieldname();
        let mut groups = BTreeMap::new();

        for (idx, row) in expected_rows.iter().enumerate() {
            let group_id = row[group_field].as_str().unwrap();
            if group_id == "Total" {
                continue;
            }
            let qty = dec(&row["qty"].to_string());
            let base = dec(&row["selling_amount"].to_string());
            let buying = dec(&row["buying_amount"].to_string());
            groups.insert(
                group_id.to_string(),
                SummaryGroup {
                    group_id: group_id.to_string(),
                    qty,
                    base_amount: base,
                    buying_amount: buying,
                    abs_qty_sum: qty.abs(),
                    abs_base_sum: base.abs(),
                    abs_buying_sum: buying.abs(),
                    first_seen_key: Some(format!("1|2026-11-01|{:012}", idx)),
                },
            );
        }

        let actual_rows = format_summary_groups(
            &groups,
            group_by,
            currency,
            currency_prec,
            float_prec,
            rounding,
        );

        assert_eq!(
            actual_rows.len(),
            expected_rows.len(),
            "row count mismatch for {case}"
        );

        for (idx, (actual, expected)) in actual_rows.iter().zip(expected_rows.iter()).enumerate() {
            assert_eq!(
                actual[group_field], expected[group_field],
                "{case}[{idx}] group key mismatch"
            );
            assert_eq!(actual["currency"], expected["currency"]);
            for key in [
                "qty",
                "avg._selling_rate",
                "valuation_rate",
                "selling_amount",
                "buying_amount",
                "gross_profit",
                "gross_profit_%",
            ] {
                match (actual[key].as_f64(), expected[key].as_f64()) {
                    (None, None) => {}
                    (Some(a), Some(e)) => {
                        assert!(
                            (a - e).abs() <= 1e-9,
                            "{case}[{idx}].{key}: rust={a} != oracle={e}"
                        );
                    }
                    _ => panic!(
                        "{case}[{idx}].{key}: type mismatch rust={} vs oracle={}",
                        actual[key], expected[key]
                    ),
                }
            }
        }
        if case == "gp_1d_warehouse" {
            let stock_rows = vector["stock_rows"].as_array().unwrap();
            let stock_columns = vector["stock_columns"].as_array().unwrap();
            assert_eq!(
                actual_cols.as_slice(),
                stock_columns.as_slice(),
                "Desk Gross Profit HTTP columns mismatch for {case}"
            );
            let normalized_stock_rows = frappe_normalize_result_rows(stock_rows, stock_columns);
            assert_eq!(
                actual_rows, normalized_stock_rows,
                "Desk Gross Profit HTTP-normalized rows mismatch for {case}"
            );
        }
        verified_cases += 1;
    }

    assert_eq!(
        verified_cases, 3,
        "expected gp_1d_warehouse, gp_30d_warehouse, gp_30d_monthly"
    );
}

#[test]
fn oracle_vector_gp_1d_invoice_detail_50_exact_columns_and_row_shape() {
    let bundle = load_oracle_vectors();
    let gp_vectors = bundle["gross_profit_vectors"].as_array().unwrap();
    let invoice_vec = gp_vectors
        .iter()
        .find(|v| v["case"] == "gp_1d_invoice_detail_50")
        .expect("gp_1d_invoice_detail_50 vector present");

    // 1. Exact 18-column HTTP wire schema: `oracle_vectors.json` captured raw `execute()` output
    //    where `Brand` omits `fieldname`, while `frappe.desk.query_report.run` auto-populates
    //    `"fieldname": "brand"` via `frappe.scrub(label)` on the HTTP wire.
    assert_eq!(
        invoice_vec["stock_columns"], invoice_vec["fast_columns"],
        "captured stock and Fast Gross Profit invoice columns diverge"
    );
    let mut expected_cols = invoice_vec["fast_columns"].as_array().unwrap().clone();
    for col in &mut expected_cols {
        if col.get("label").and_then(Value::as_str) == Some("Brand") {
            col.as_object_mut()
                .expect("Brand column is object")
                .insert("fieldname".to_string(), json!("brand"));
        }
    }
    let actual_cols = invoice_columns(true);
    assert_eq!(actual_cols[6]["label"], json!("Brand"));
    assert_eq!(actual_cols[6]["fieldname"], json!("brand"));
    assert_eq!(actual_cols, expected_cols);

    // 2. Verify header + child row JSON shape matches the first invoice in oracle_vectors.json!
    let expected_rows = invoice_vec["fast_rows"].as_array().unwrap();
    let stock_rows = invoice_vec["stock_rows"].as_array().unwrap();
    assert_eq!(
        &stock_rows[..expected_rows.len()],
        expected_rows.as_slice(),
        "captured Fast Gross Profit first page diverges from stock Gross Profit"
    );
    let exp_header = &expected_rows[0];
    let exp_child = &expected_rows[1];

    let child = InvoiceRenderedRow {
        is_total: false,
        indent: Some(1.0),
        parent_invoice: Some("ACC-SINV-2026-317829".into()),
        sales_invoice: "KM-00001".into(),
        customer: Some("KM-CUST-0030".into()),
        customer_group: Some("Khit Me Retail".into()),
        customer_name: Some("Khit Customer 0030".into()),
        posting_date: Some("2026-11-26".into()),
        item_code: Some("KM-00001".into()),
        item_name: Some("Angkor Best Beverage 00001".into()),
        item_group: Some("Beverages".into()),
        brand: Some("Angkor Best".into()),
        description: Some("Angkor Best Beverage 00001".into()),
        warehouse: Some("Shop 1 - KMD".into()),
        qty: Some(2.0),
        avg_selling_rate: Some(flt(76.18 / 2.0, Some(2), RoundingMethod::BankersLegacy)),
        valuation_rate: Some(flt(58.21 / 2.0, Some(2), RoundingMethod::BankersLegacy)),
        selling_amount: 76.18,
        buying_amount: 58.21,
        gross_profit: flt(76.18 - 58.21, Some(3), RoundingMethod::BankersLegacy),
        gross_profit_percent: flt(
            (17.97 / 76.18) * 100.0,
            Some(3),
            RoundingMethod::BankersLegacy,
        ),
        project: None,
        currency: Some("USD".into()),
        empty_total: false,
    };

    let header = InvoiceRenderedRow {
        is_total: false,
        indent: Some(0.0),
        parent_invoice: Some(String::new()),
        sales_invoice: "ACC-SINV-2026-317829".into(),
        customer: Some("KM-CUST-0030".into()),
        customer_group: Some("Khit Me Retail".into()),
        customer_name: Some("Khit Customer 0030".into()),
        posting_date: Some("2026-11-26".into()),
        item_code: None,
        item_name: None,
        item_group: None,
        brand: None,
        description: None,
        warehouse: None,
        qty: None,
        avg_selling_rate: None,
        valuation_rate: None,
        selling_amount: child.selling_amount,
        buying_amount: child.buying_amount,
        gross_profit: child.gross_profit,
        gross_profit_percent: child.gross_profit_percent,
        project: None,
        currency: Some("USD".into()),
        empty_total: false,
    };

    assert_eq!(&header.to_json_value(), exp_header);
    assert_eq!(&child.to_json_value(), exp_child);
}

// ---------------------------------------------------------------------------
// 5. CSV Formatting, OWASP Formula Neutralization & Streaming Export Tests
// ---------------------------------------------------------------------------

#[test]
fn csv_formula_neutralization_and_rfc4180_escaping_byte_parity() {
    // OWASP injection neutralization
    assert_eq!(neutralize_formula("=CMD|' /C calc'!A0"), "'=CMD|' /C calc'!A0");
    assert_eq!(neutralize_formula("+1+1"), "'+1+1");
    assert_eq!(neutralize_formula("@SUM(A1:A2)"), "'@SUM(A1:A2)");
    assert_eq!(neutralize_formula("-foo"), "'-foo");
    assert_eq!(neutralize_formula("\tabc"), "'\tabc");
    // Plain negative/positive numbers are left untouched!
    assert_eq!(neutralize_formula("-12.5"), "-12.5");
    assert_eq!(neutralize_formula("+42.0"), "+42.0");
    assert_eq!(neutralize_formula("Normal Customer"), "Normal Customer");

    // RFC 4180 quoting + CRLF line endings
    let mut buf = Vec::new();
    write_csv_record(
        &mut buf,
        &[
            "ACC-SINV-1".to_string(),
            "Item, \"Deluxe\"".to_string(),
            "Line1\nLine2".to_string(),
            "40.0".to_string(),
        ],
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(buf).unwrap(),
        "ACC-SINV-1,\"Item, \"\"Deluxe\"\"\",\"Line1\nLine2\",40.0\r\n"
    );
}

#[test]
fn streaming_csv_writer_bounded_memory_and_exact_total_row() {
    let headers = invoice_csv_headers(true);
    assert_eq!(headers.len(), 18);
    assert_eq!(headers[0], "Sales Invoice");
    assert_eq!(headers[1], "Item Name");
    assert_eq!(headers[17], "Currency");

    let mut sink = BufWriter::with_capacity(65_536, Vec::<u8>::new());
    write_csv_record(&mut sink, &headers).unwrap();

    let row = InvoiceRenderedRow {
        is_total: false,
        indent: Some(1.0),
        parent_invoice: Some("SI-1".into()),
        sales_invoice: "KM-00001".into(),
        customer: Some("=EVIL()".into()),
        customer_group: Some("Retail".into()),
        customer_name: Some("Customer, Inc.".into()),
        posting_date: Some("2026-11-26".into()),
        item_code: Some("KM-00001".into()),
        item_name: Some("Beverage".into()),
        item_group: Some("Drinks".into()),
        brand: Some("Angkor Best".into()),
        description: Some("Desc".into()),
        warehouse: Some("Shop 1 - KMD".into()),
        qty: Some(2.0),
        avg_selling_rate: Some(38.09),
        valuation_rate: Some(29.11),
        selling_amount: 76.18,
        buying_amount: 58.21,
        gross_profit: 17.97,
        gross_profit_percent: 23.589,
        project: None,
        currency: Some("USD".into()),
        empty_total: false,
    };

    for _ in 0..1000 {
        let cells = invoice_row_to_csv_cells(&row, true);
        write_csv_record(&mut sink, &cells).unwrap();
    }

    let total = build_invoice_total_row(
        76180.0,
        58210.0,
        true,
        Some("USD"),
        3,
        RoundingMethod::BankersLegacy,
    );
    write_csv_record(&mut sink, &invoice_row_to_csv_cells(&total, true)).unwrap();

    let bytes = sink.into_inner().unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let lines: Vec<&str> = text.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len(), 1002); // 1 header + 1000 rows + 1 total
    assert!(lines[1].contains("'=EVIL()"));
    assert!(lines[1].contains(",2.0,38.09,29.11,76.18,58.21,17.97,23.589,,USD"));
    assert!(lines[1001].starts_with("Total,,,,,,,,,,,,"));
    assert!(lines[1001].ends_with(",76180.0,58210.0,17970.0,23.589,,USD"));
}

#[test]
fn canonical_export_filters_hash_filenames_and_ids() {
    let f1 = normalize_filter_map(&json!({
        "to_date": "2026-11-26",
        "company": "Khit Me Distribution",
        "from_date": "2026-10-27",
        "invoice_page": 3,
        "warehouse": "",
        "empty_list": [],
        "keep_zero": 0
    }))
    .unwrap();
    let f2 = normalize_filter_map(&json!({
        "company": "Khit Me Distribution",
        "from_date": "2026-10-27",
        "to_date": "2026-11-26",
        "keep_zero": 0
    }))
    .unwrap();

    let j1 = canonical_filters_json(&f1);
    let j2 = canonical_filters_json(&f2);
    assert_eq!(j1, j2);
    assert_eq!(
        j1,
        r#"{"company":"Khit Me Distribution","from_date":"2026-10-27","keep_zero":0,"to_date":"2026-11-26"}"#
    );
    assert_eq!(compute_filters_hash(&j1), compute_filters_hash(&j2));

    assert_eq!(safe_filename_part(Some("2026-11-26")), "2026-11-26");
    assert_eq!(safe_filename_part(Some("../evil/path")), ".._evil_path");
    assert_eq!(safe_filename_part(None), "all");
    assert!(sanitize_export_uuid("../etc/passwd").is_err());
    assert!(sanitize_export_uuid("550e8400-e29b-41d4-a716-446655440000").is_ok());

    let hash_name = generate_frappe_hash_name();
    assert_eq!(hash_name.len(), 10);
    assert!(hash_name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));

    let uuid = generate_uuid_v4();
    assert_eq!(uuid.len(), 36);
    assert_eq!(&uuid[14..15], "4");
}

// ---------------------------------------------------------------------------
// 6. Auth / Permission Scope, Invoice Page Parser & Reconcile Drift Tests
// ---------------------------------------------------------------------------

#[test]
fn company_only_user_permission_and_fingerprint_determinism() {
    let mut auth = sample_auth("manager@example.com");
    assert!(!is_strictly_single_company_permission(&auth, "Khit Me Distribution"));

    auth.user_permissions.insert(
        "Company".to_string(),
        vec![UserPermissionRule {
            allow: "Company".to_string(),
            for_value: "Khit Me Distribution".to_string(),
            is_default: true,
            apply_to_all_doctypes: true,
            applicable_for: None,
            hide_descendants: false,
        }],
    );
    assert!(is_strictly_single_company_permission(&auth, "Khit Me Distribution"));
    assert!(!is_strictly_single_company_permission(&auth, "Other Co"));

    // Adding a Warehouse restriction immediately breaks company-only safety!
    auth.user_permissions.insert(
        "Warehouse".to_string(),
        vec![UserPermissionRule {
            allow: "Warehouse".to_string(),
            for_value: "Shop 1 - KMD".to_string(),
            is_default: false,
            apply_to_all_doctypes: true,
            applicable_for: None,
            hide_descendants: false,
        }],
    );
    assert!(!is_strictly_single_company_permission(&auth, "Khit Me Distribution"));

    let roles = BTreeSet::from([
        "Accounts Manager".to_string(),
        "All".to_string(),
        "Guest".to_string(),
    ]);
    let fp1 = compute_unrestricted_permission_fingerprint_from_roles(&roles, true);
    let fp2 = compute_unrestricted_permission_fingerprint_from_roles(&roles, true);
    let fp_no_export = compute_unrestricted_permission_fingerprint_from_roles(&roles, false);
    assert_eq!(fp1.len(), 64);
    assert_eq!(fp1, fp2);
    assert_ne!(fp1, fp_no_export);
}

#[test]
fn invoice_page_validation_and_filter_fallback() {
    assert_eq!(parse_invoice_page(Some(&json!(1))).unwrap(), Some(1));
    assert_eq!(parse_invoice_page(Some(&json!("5"))).unwrap(), Some(5));
    assert_eq!(parse_invoice_page(Some(&json!(""))).unwrap(), None);
    assert!(parse_invoice_page(Some(&json!(0))).is_err());
    assert!(parse_invoice_page(Some(&json!(-1))).is_err());
    assert!(parse_invoice_page(Some(&json!("abc"))).is_err());

    let unsupported = normalize_filter_map(&json!({
        "company": "Khit Me Distribution",
        "from_date": "2026-11-01",
        "to_date": "2026-11-26",
        "group_by": "Invoice",
        "invoice_page": 1,
        "sales_person": "SP-1"
    }))
    .unwrap();
    assert_eq!(
        parse_invoice_filters(&unsupported, true).unwrap().unwrap_err(),
        FallbackReason::UnsupportedEndpoint
    );
}

#[test]
fn nightly_reconcile_comparison_detects_qty_and_amount_drift() {
    let day = d(2026, 11, 20);
    let clean = BTreeSet::from([day]);
    let mut stored = BTreeMap::new();
    let mut ledger = BTreeMap::new();

    stored.insert(
        (day, "Shop 1 - KMD".to_string(), "normal".to_string()),
        (dec("10.00"), dec("100.000")),
    );
    ledger.insert(
        (day, "Shop 1 - KMD".to_string(), "normal".to_string()),
        (dec("10.005"), dec("100.0005")), // within tolerance
    );
    assert!(compare_reconcile_maps(&stored, &ledger, &clean).is_empty());

    // Push base_amount drift over 0.001 tolerance -> caught!
    ledger.insert(
        (day, "Shop 1 - KMD".to_string(), "normal".to_string()),
        (dec("10.00"), dec("100.050")),
    );
    let drifts = compare_reconcile_maps(&stored, &ledger, &clean);
    assert_eq!(drifts.len(), 1);
    assert_eq!(drifts[0].field, "base_amount");
    assert_eq!(drifts[0].posting_date, day);
}

// ---------------------------------------------------------------------------
// 7. Regression Tests for #49 Audit Fixes
// ---------------------------------------------------------------------------

#[test]
fn large_mmk_totals_rounding_never_overflows_f64_mantissa() {
    let m = RoundingMethod::BankersLegacy;
    // Verified against Python Frappe `_bankers_rounding_legacy`:
    // 100_000_000.5 * 1000 = 100_000_000_500.0 (exact, not 100_000_000_499.99998!)
    assert_eq!(flt(100_000_000.5, Some(3), m), 100_000_000.5);
    // Midpoint at 3 decimals: 100_000_000.0005 -> rounds toward +inf -> 100_000_000.001
    assert_eq!(flt(100_000_000.0005, Some(3), m), 100_000_000.001);
    // Negative midpoint at 3 decimals: floor(-100_000_000_000.5) + 1 = -100_000_000_000.0
    assert_eq!(flt(-100_000_000.0005, Some(3), m), -100_000_000.0);
    // Large MMK total near 1 billion
    assert_eq!(flt(999_999_999.9995, Some(3), m), 1_000_000_000.0);
}

#[test]
fn collect_link_filters_extracts_all_active_link_doctypes() {
    let fm = normalize_filter_map(&json!({
        "company": "Khit Me Distribution",
        "warehouse": "Shop 1 - KMD",
        "customer": "Acme, Inc.",
        "cost_center": "Main - KMD, Retail - KMD",
        "item_code": "",
        "brand": "Angkor Best",
        "sales_invoice": null
    }))
    .unwrap();
    let links = collect_link_filters(&fm);
    assert!(links.contains(&("Company", "Khit Me Distribution".to_string())));
    assert!(links.contains(&("Warehouse", "Shop 1 - KMD".to_string())));
    assert!(links.contains(&("Customer", "Acme, Inc.".to_string())));
    assert!(links.contains(&("Cost Center", "Main - KMD".to_string())));
    assert!(links.contains(&("Cost Center", "Retail - KMD".to_string())));
    assert!(links.contains(&("Brand", "Angkor Best".to_string())));
    assert!(!links.iter().any(|(dt, _)| *dt == "Item" || *dt == "Sales Invoice"));
}

#[test]
fn needs_oracle_export_recovery_zero_write_boundaries() {
    let now = dt("2026-11-26 12:00:00");
    assert!(!needs_oracle_export_recovery("Queued", Some(dt("2026-11-26 11:59:30")), now, false));
    assert!(!needs_oracle_export_recovery("Queued", Some(dt("2026-11-26 11:59:01")), now, false));
    assert!(needs_oracle_export_recovery("Queued", Some(dt("2026-11-26 11:59:00")), now, false));
    assert!(needs_oracle_export_recovery("Queued", Some(dt("2026-11-26 11:55:00")), now, false));
    assert!(!needs_oracle_export_recovery("Queued", Some(dt("2026-11-26 11:55:00")), now, true));
    assert!(!needs_oracle_export_recovery("Queued", Some(dt("2026-11-26 11:59:00")), now, true));
    assert!(!needs_oracle_export_recovery("Running", Some(dt("2026-11-26 11:50:00")), now, false));
    assert!(!needs_oracle_export_recovery("Running", Some(dt("2026-11-26 10:59:00")), now, false));
    assert!(needs_oracle_export_recovery("Running", Some(dt("2026-11-26 10:58:59")), now, false));
    assert!(!needs_oracle_export_recovery("Queued", None, now, false));
    assert!(!needs_oracle_export_recovery("Running", None, now, false));
    assert!(!needs_oracle_export_recovery("Completed", Some(dt("2026-11-26 10:00:00")), now, false));
    assert!(!needs_oracle_export_recovery("Failed", Some(dt("2026-11-26 10:00:00")), now, false));
}

#[test]
fn unrestricted_permission_fingerprint_matches_cpython_ascii_json_vector() {
    let roles = BTreeSet::from(
        ["All", "Desk User", "R\u{f4}le\u{1f680}", "\u{7ba1}\u{7406}\u{7f}"].map(str::to_string),
    );
    assert_eq!(
        compute_unrestricted_permission_fingerprint_from_roles(&roles, true),
        "984dfb3f1ab10ee915afe0ba0a7c5495c8893fd600da9263afdb16700c37b987"
    );
}

#[test]
fn canonical_filters_hash_matches_cpython_ascii_json_vector() {
    let map = json!({"company": "R\u{f4}le\u{1f680}\u{7f}", "warehouse": "A\\B\"C\n"})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(
        compute_filters_hash(&canonical_filters_json(&map)),
        "44c874d87e760d7498d6282509d6c3f36748373680a67ac6658dcc919d7f1b1a"
    );
}

#[test]
fn canonical_stored_first_seen_key_matches_rebuilder_format() {
    let key = canonical_stored_first_seen_key(
        d(2026, 11, 26),
        NaiveTime::from_hms_micro_opt(9, 5, 3, 420).unwrap(),
    );
    assert_eq!(key, "1|2026-11-26|090503000420");
}

// ---------------------------------------------------------------------------
// 8. Regression Tests for #69 Set B Replay & Product Bundle Parity
// ---------------------------------------------------------------------------

#[test]
fn linked_return_fold_matches_erpnext_partial_and_full_returns() {
    let m = RoundingMethod::BankersLegacy;

    // Partial return: sold 5 @ $20 (buying_rate $12), returned -2 @ -$40 -> net qty 3, base $60, buying $36
    let mut qty = 5.0;
    let mut base = 100.0;
    let mut buying = 60.0;
    let mut rets = vec![LinkedReturnEntry {
        qty: -2.0,
        base_amount: -40.0,
    }];
    apply_linked_return_fold(&mut qty, &mut base, &mut buying, 12.0, &mut rets, 3, m);
    assert_eq!(qty, 3.0);
    assert_eq!(base, 60.0);
    assert_eq!(buying, 36.0);
    assert_eq!(rets[0].qty, 0.0);

    // Full return: sold 2 @ $38.09 (buying_rate $29.11), returned -2 -> net 0, 0, 0
    let mut qty2 = 2.0;
    let mut base2 = 76.18;
    let mut buying2 = 58.22;
    let mut rets2 = vec![LinkedReturnEntry {
        qty: -2.0,
        base_amount: -76.18,
    }];
    apply_linked_return_fold(&mut qty2, &mut base2, &mut buying2, 29.11, &mut rets2, 3, m);
    assert_eq!(qty2, 0.0);
    assert_eq!(base2, 0.0);
    assert_eq!(buying2, 0.0);
}

#[test]
fn aggregate_stored_and_replay_rows_merges_clean_days_with_replayed_set_b() {
    let stored = vec![StoredShopGroupRow {
        posting_date: d(2026, 11, 25),
        warehouse: "Shop 1 - KMD".to_string(),
        normal_has_rows: 1,
        normal_qty: dec("10"),
        normal_base_amount: dec("200.000"),
        normal_buying_amount: dec("120.000"),
        normal_abs_qty_sum: dec("10"),
        normal_abs_base_sum: dec("200.000"),
        normal_abs_buying_sum: dec("120.000"),
        normal_first_seen_key: Some("1|2026-11-25|090000000000".to_string()),
        unlinked_return_has_rows: 0,
        unlinked_return_qty: Decimal::ZERO,
        unlinked_return_base_amount: Decimal::ZERO,
        unlinked_return_buying_amount: Decimal::ZERO,
        unlinked_return_abs_qty_sum: Decimal::ZERO,
        unlinked_return_abs_base_sum: Decimal::ZERO,
        unlinked_return_abs_buying_sum: Decimal::ZERO,
        unlinked_return_first_seen_key: None,
    }];

    let replay = vec![ReplayContribution {
        sales_invoice: "ACC-SINV-2026-317801".to_string(),
        posting_date: d(2026, 11, 26),
        warehouse: "Shop 1 - KMD".to_string(),
        qty: dec("3"),
        base_amount: dec("60.000"),
        buying_amount: dec("36.000"),
        first_seen_key: make_phase_first_seen_key(
            1,
            d(2026, 11, 26),
            NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
        ),
    }];

    let agg = aggregate_stored_and_replay_rows(
        &stored,
        &replay,
        SummaryGroupBy::Warehouse,
        false,
        None,
        3,
        2,
        true,
    );
    assert!(!agg.cap_exceeded);
    assert_eq!(agg.groups["Shop 1 - KMD"].qty, dec("13"));
    assert_eq!(agg.groups["Shop 1 - KMD"].base_amount, dec("260.000"));
    assert_eq!(agg.groups["Shop 1 - KMD"].buying_amount, dec("156.000"));
    assert_eq!(
        agg.groups["Shop 1 - KMD"].first_seen_key.as_deref(),
        Some("1|2026-11-25|090000000000")
    );
}

#[test]
fn oracle_vector_gp_1d_invoice_detail_product_bundle_indent2_exact_parity() {
    let bundle = load_oracle_vectors();
    let gp_vectors = bundle["gross_profit_vectors"].as_array().unwrap();
    let invoice_vec = gp_vectors
        .iter()
        .find(|v| v["case"] == "gp_1d_invoice_detail_50")
        .unwrap();
    let rows = invoice_vec["fast_rows"].as_array().unwrap();

    // Find the Product Bundle invoice (`ACC-SINV-2026-317824` / `KM-BUNDLE-0001` + 2 indent=2.0 rows).
    let pos = rows
        .iter()
        .position(|r| r["sales_invoice"] == "ACC-SINV-2026-317824")
        .expect("bundle invoice present in oracle_vectors.json");
    let exp_comp1 = &rows[pos + 2];
    let exp_comp2 = &rows[pos + 3];

    let comp1 = InvoiceRenderedRow {
        is_total: false,
        indent: Some(2.0),
        parent_invoice: Some("KM-BUNDLE-0001".into()),
        sales_invoice: "KM-00093".into(),
        customer: Some("KM-CUST-0025".into()),
        customer_group: Some("Khit Me Retail".into()),
        customer_name: Some("Khit Customer 0025".into()),
        posting_date: Some("2026-11-26".into()),
        item_code: Some("KM-00093".into()),
        item_name: None,
        item_group: Some(String::new()),
        brand: Some(String::new()),
        description: None,
        warehouse: Some("Shop 1 - KMD".into()),
        qty: Some(1.0),
        avg_selling_rate: Some(0.0),
        valuation_rate: Some(35.65),
        selling_amount: 0.0,
        buying_amount: 35.65,
        gross_profit: -35.65,
        gross_profit_percent: 0.0,
        project: None,
        currency: Some("USD".into()),
        empty_total: false,
    };
    let comp2 = InvoiceRenderedRow {
        is_total: false,
        indent: Some(2.0),
        parent_invoice: Some("KM-BUNDLE-0001".into()),
        sales_invoice: "KM-00113".into(),
        customer: Some("KM-CUST-0025".into()),
        customer_group: Some("Khit Me Retail".into()),
        customer_name: Some("Khit Customer 0025".into()),
        posting_date: Some("2026-11-26".into()),
        item_code: Some("KM-00113".into()),
        item_name: None,
        item_group: Some(String::new()),
        brand: Some(String::new()),
        description: None,
        warehouse: Some("Shop 1 - KMD".into()),
        qty: Some(2.0),
        avg_selling_rate: Some(0.0),
        valuation_rate: Some(flt(9.61 / 2.0, Some(2), RoundingMethod::BankersLegacy)),
        selling_amount: 0.0,
        buying_amount: 9.61,
        gross_profit: -9.61,
        gross_profit_percent: 0.0,
        project: None,
        currency: Some("USD".into()),
        empty_total: false,
    };

    assert_eq!(&comp1.to_json_value(), exp_comp1);
    assert_eq!(&comp2.to_json_value(), exp_comp2);
}

// ---------------------------------------------------------------------------
// 5. Phase 4 Speed-of-Light Tests (`sql_batch`, direct CSV, `lz4_flex` Segment Store)
// ---------------------------------------------------------------------------

#[test]
fn sql_batch_escaping_neutralizes_injection_and_preserves_myanmar_unicode() {
    assert_eq!(sql_quote("Shop 1 - KMD"), "'Shop 1 - KMD'");
    assert_eq!(
        sql_quote("'; DROP TABLE `tabSales Invoice`; --"),
        "'\\'; DROP TABLE `tabSales Invoice`; --'"
    );
    assert_eq!(sql_quote("a\\b\n\r\0\x1ac"), "'a\\\\b\\n\\r\\0\\Zc'");
    assert_eq!(sql_quote("မင်္ဂလာပါ 'က'"), "'မင်္ဂလာပါ \\'က\\''");
    assert_eq!(
        sql_in_list(&["ACC-1".into(), "ACC'2".into()]),
        "'ACC-1', 'ACC\\'2'"
    );
    assert_eq!(
        sql_quote_date(NaiveDate::from_ymd_opt(2026, 11, 26).unwrap()),
        "'2026-11-26'"
    );
    assert_eq!(
        sql_quote_time(NaiveTime::from_hms_opt(9, 5, 3).unwrap()),
        "'09:05:03'"
    );
    assert_eq!(
        sql_quote_time(NaiveTime::from_hms_micro_opt(9, 5, 3, 420000).unwrap()),
        "'09:05:03.420000'"
    );
    assert_eq!(
        sql_quote_datetime(
            NaiveDateTime::parse_from_str("2026-11-26 14:22:01.123456", "%Y-%m-%d %H:%M:%S%.f")
                .unwrap()
        ),
        "'2026-11-26 14:22:01.123456'"
    );
}

#[test]
fn direct_zero_alloc_csv_writer_matches_cells_writer_byte_for_byte() {
    let rows = vec![
        InvoiceRenderedRow {
            is_total: false,
            indent: Some(0.0),
            parent_invoice: Some(String::new()),
            sales_invoice: "ACC-SINV-2026-0001".into(),
            customer: Some("=CMD|'/C calc'!A0".into()),
            customer_group: Some("Retail, \"VIP\"".into()),
            customer_name: Some("+Supplier Name\nLine2".into()),
            posting_date: Some("2026-11-26".into()),
            item_code: None,
            item_name: None,
            item_group: None,
            brand: None,
            description: None,
            warehouse: None,
            qty: None,
            avg_selling_rate: None,
            valuation_rate: None,
            selling_amount: 12500.0,
            buying_amount: 8000.5,
            gross_profit: 4499.5,
            gross_profit_percent: 35.996,
            project: None,
            currency: Some("MMK".into()),
            empty_total: false,
        },
        InvoiceRenderedRow {
            is_total: false,
            indent: Some(1.0),
            parent_invoice: Some("ACC-SINV-2026-0001".into()),
            sales_invoice: "KM-00001".into(),
            customer: Some("CUST-1".into()),
            customer_group: Some("Retail".into()),
            customer_name: Some("-12.5".into()), // numeric -> MUST NOT get formula prefix!
            posting_date: Some("2026-11-26".into()),
            item_code: Some("KM-00001".into()),
            item_name: Some("Myanmar Tea, \"Special\" =1".into()),
            item_group: Some("Beverages".into()),
            brand: Some("@Brand".into()),
            description: Some("-formula-text".into()),
            warehouse: Some("Shop 1 - KMD".into()),
            qty: Some(2.0),
            avg_selling_rate: Some(6250.0),
            valuation_rate: Some(4000.25),
            selling_amount: 12500.0,
            buying_amount: 8000.5,
            gross_profit: 4499.5,
            gross_profit_percent: 35.996,
            project: Some("PRJ-1".into()),
            currency: Some("MMK".into()),
            empty_total: false,
        },
        build_invoice_total_row(0.0, 0.0, false, Some("MMK"), 3, RoundingMethod::BankersLegacy),
        build_invoice_total_row(
            12500.0,
            8000.5,
            true,
            Some("MMK"),
            3,
            RoundingMethod::BankersLegacy,
        ),
    ];

    for hide_customer_name in [true, false] {
        let mut expected = Vec::new();
        let mut actual = Vec::new();
        let mut scratch = String::with_capacity(32);

        for row in &rows {
            let cells = invoice_row_to_csv_cells(row, hide_customer_name);
            write_csv_record(&mut expected, &cells).unwrap();
            write_invoice_row_csv_direct(&mut actual, row, hide_customer_name, &mut scratch)
                .unwrap();
        }
        assert_eq!(
            actual, expected,
            "direct CSV bytes diverged (hide_customer_name={hide_customer_name})"
        );
    }
}

#[test]
fn segment_store_hit_instant_invalidation_and_corruption_safety() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "khitmee_seg_test_{}",
        generate_uuid_v4()
    ));
    let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let flags = SiteProfitFlags::default();
    let wm = NaiveDateTime::parse_from_str("2026-11-25 18:00:00.000000", "%Y-%m-%d %H:%M:%S%.f")
        .unwrap();
    let repost_sig = RepostSignature {
        completed_count: 2,
        watermark: Some(wm),
        set_digest: 0xDEAD_BEEF,
    };

    let stamp = SegmentStamp::build(
        "Khit Me Distribution",
        day,
        false,
        7,
        &repost_sig,
        &flags,
        true,
        Some("MMK"),
        14_538,
        Some("2026-11-25 12:30:00.000000"),
    );

    let payload = b"ACC-SINV-1,,CUST-1,Retail,2026-11-25,,,,,,100.0,60.0,40.0,40.0,,MMK\r\n";
    let totals = SegmentTotals::from_accumulators(
        1,
        true,
        100.0,
        60.0,
        dec("2"),
        dec("100"),
        dec("60"),
        payload.len() as u64,
        vec![[100.0, 60.0]],
    );

    let path = write_segment_atomic(&tmp_dir, &stamp, &totals, day, payload).unwrap();
    assert!(path.exists());

    // 1. Exact stamp -> HIT with byte-for-byte payload & totals parity!
    let mut out_buf = Vec::new();
    let read_totals = try_read_verified_segment(&tmp_dir, &stamp, day, &mut out_buf)
        .expect("segment should HIT on exact stamp");
    assert_eq!(out_buf.as_slice(), payload);
    assert_eq!(read_totals.row_count, 1);
    assert_eq!(read_totals.total_base_amount, 100.0);
    assert_eq!(read_totals.total_buying_amount, 60.0);
    assert_eq!(read_totals.total_gp_decimal, "40");
    // Ordered per-child amount pairs round-trip bit-for-bit through the LZ4 payload!
    assert_eq!(read_totals.child_amounts, vec![[100.0, 60.0]]);

    // 2. Instant invalidation (MISS) on ANY stamp field mutation!
    let mut bumped_gen = stamp.clone();
    bumped_gen.dirty_generation = 8;
    assert!(try_read_verified_segment(&tmp_dir, &bumped_gen, day, &mut out_buf).is_none());

    let mut changed_repost = stamp.clone();
    changed_repost.completed_repost_digest ^= 1;
    assert!(try_read_verified_segment(&tmp_dir, &changed_repost, day, &mut out_buf).is_none());

    let mut changed_repost_cnt = stamp.clone();
    changed_repost_cnt.completed_repost_count += 1;
    assert!(try_read_verified_segment(&tmp_dir, &changed_repost_cnt, day, &mut out_buf).is_none());

    let mut changed_precision = stamp.clone();
    changed_precision.currency_precision = 2;
    assert!(try_read_verified_segment(&tmp_dir, &changed_precision, day, &mut out_buf).is_none());

    let mut changed_master_name = stamp.clone();
    changed_master_name.hide_customer_name = false;
    assert!(
        try_read_verified_segment(&tmp_dir, &changed_master_name, day, &mut out_buf).is_none()
    );

    let mut changed_item_catalog = stamp.clone();
    changed_item_catalog.item_catalog_max_modified = Some("2026-11-26 09:00:00.000000".into());
    assert!(
        try_read_verified_segment(&tmp_dir, &changed_item_catalog, day, &mut out_buf).is_none()
    );

    // 3. `ret0` vs `ret1` live in distinct segment files (zero cross-contamination!).
    let mut ret1_stamp = stamp.clone();
    ret1_stamp.include_returned_invoices = true;
    assert!(try_read_verified_segment(&tmp_dir, &ret1_stamp, day, &mut out_buf).is_none());
    assert_ne!(
        segment_path(&tmp_dir, &stamp.company, day, false),
        segment_path(&tmp_dir, &stamp.company, day, true)
    );

    // 4. Truncated/corrupted segment file fails safe with `None` and empty `out_buf`!
    let raw_bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &raw_bytes[..raw_bytes.len().saturating_sub(5)]).unwrap();
    assert!(try_read_verified_segment(&tmp_dir, &stamp, day, &mut out_buf).is_none());
    assert!(out_buf.is_empty());

    // 4b. Amount-stream structural violations are rejected on write AND on read:
    //     count > row_count, has_any_child inconsistent, non-finite pairs.
    let mut bad_count = totals.clone();
    bad_count.child_amounts = vec![[1.0, 2.0], [3.0, 4.0]];
    assert!(write_segment_atomic(&tmp_dir, &stamp, &bad_count, day, payload).is_err());
    let mut inconsistent = totals.clone();
    inconsistent.has_any_child = false;
    assert!(write_segment_atomic(&tmp_dir, &stamp, &inconsistent, day, payload).is_err());
    let mut nan_amounts = totals.clone();
    nan_amounts.child_amounts = vec![[f64::NAN, 60.0]];
    assert!(write_segment_atomic(&tmp_dir, &stamp, &nan_amounts, day, payload).is_err());

    // 5. Proactive `invalidate_day_segments` removes both `ret0` and `ret1` files cleanly.
    write_segment_atomic(&tmp_dir, &stamp, &totals, day, payload).unwrap();
    write_segment_atomic(&tmp_dir, &ret1_stamp, &totals, day, payload).unwrap();
    let mut cfg = ProfitConfig::default();
    cfg.segment_dir_override = Some(tmp_dir.clone());
    invalidate_day_segments(&cfg, "bench-loadtest.localhost", &stamp.company, day);
    assert!(!segment_path(&tmp_dir, &stamp.company, day, false).exists());
    assert!(!segment_path(&tmp_dir, &stamp.company, day, true).exists());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn cold_db_csv_stream_and_warm_lz4_segment_stream_are_byte_for_byte_identical() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "khitmee_seg_eq_{}",
        generate_uuid_v4()
    ));
    let flags = SiteProfitFlags::default();
    let day1 = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let day2 = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();
    let sig = RepostSignature::default();

    let mk_day_rows = |inv: &str, d: &str, sell: f64, buy: f64| -> Vec<InvoiceRenderedRow> {
        let gp = flt(sell - buy, Some(3), RoundingMethod::BankersLegacy);
        let pct = flt((gp / sell) * 100.0, Some(3), RoundingMethod::BankersLegacy);
        vec![
            InvoiceRenderedRow {
                is_total: false,
                indent: Some(0.0),
                parent_invoice: Some(String::new()),
                sales_invoice: inv.into(),
                customer: Some("CUST-1".into()),
                customer_group: Some("Retail".into()),
                customer_name: Some("Customer 1".into()),
                posting_date: Some(d.into()),
                item_code: None,
                item_name: None,
                item_group: None,
                brand: None,
                description: None,
                warehouse: None,
                qty: None,
                avg_selling_rate: None,
                valuation_rate: None,
                selling_amount: sell,
                buying_amount: buy,
                gross_profit: gp,
                gross_profit_percent: pct,
                project: None,
                currency: Some("MMK".into()),
                empty_total: false,
            },
            InvoiceRenderedRow {
                is_total: false,
                indent: Some(1.0),
                parent_invoice: Some(inv.into()),
                sales_invoice: "ITEM-A".into(),
                customer: Some("CUST-1".into()),
                customer_group: Some("Retail".into()),
                customer_name: Some("Customer 1".into()),
                posting_date: Some(d.into()),
                item_code: Some("ITEM-A".into()),
                item_name: Some("Item A".into()),
                item_group: Some("Beverages".into()),
                brand: Some("Brand X".into()),
                description: Some("Desc".into()),
                warehouse: Some("Shop 1 - KMD".into()),
                qty: Some(2.0),
                avg_selling_rate: Some(sell / 2.0),
                valuation_rate: Some(buy / 2.0),
                selling_amount: sell,
                buying_amount: buy,
                gross_profit: gp,
                gross_profit_percent: pct,
                project: None,
                currency: Some("MMK".into()),
                empty_total: false,
            },
        ]
    };

    let day1_rows = mk_day_rows("ACC-SINV-2026-0010", "2026-11-25", 5000.0, 3200.0);
    let day2_rows = mk_day_rows("ACC-SINV-2026-0005", "2026-11-24", 7500.0, 4100.0);

    // 1. Cold full stream (header + day1 + day2 + Total) while populating segment store!
    let mut cold_csv = Vec::new();
    let mut scratch = String::new();
    write_csv_record(&mut cold_csv, &invoice_csv_headers(true)).unwrap();
    let mut cold_base = 0.0_f64;
    let mut cold_buying = 0.0_f64;
    for (day, rows) in [(day1, &day1_rows), (day2, &day2_rows)] {
        let mut day_buf = Vec::new();
        let mut day_base = 0.0_f64;
        let mut day_buy = 0.0_f64;
        let mut day_pairs: Vec<[f64; 2]> = Vec::new();
        for row in rows {
            if row.indent == Some(1.0) {
                day_base += row.selling_amount;
                day_buy += row.buying_amount;
                day_pairs.push([row.selling_amount, row.buying_amount]);
                // Ordered per-row fold exactly like the export MISS path!
                cold_base += row.selling_amount;
                cold_buying += row.buying_amount;
            }
            write_invoice_row_csv_direct(&mut day_buf, row, true, &mut scratch).unwrap();
        }
        cold_csv.extend_from_slice(&day_buf);

        let stamp = SegmentStamp::build(
            "Khit Me Distribution",
            day,
            false,
            1,
            &sig,
            &flags,
            true,
            Some("MMK"),
            100,
            None,
        );
        let totals = SegmentTotals::from_accumulators(
            rows.len() as u64,
            true,
            day_base,
            day_buy,
            dec("2"),
            dec("5000"),
            dec("3200"),
            day_buf.len() as u64,
            day_pairs,
        );
        write_segment_atomic(&tmp_dir, &stamp, &totals, day, &day_buf).unwrap();
    }
    let cold_total = build_invoice_total_row(
        cold_base,
        cold_buying,
        true,
        Some("MMK"),
        3,
        RoundingMethod::BankersLegacy,
    );
    write_invoice_row_csv_direct(&mut cold_csv, &cold_total, true, &mut scratch).unwrap();

    // 2. Warm full stream reading BOTH days from `lz4_flex` segments!
    let mut warm_csv = Vec::new();
    write_csv_record(&mut warm_csv, &invoice_csv_headers(true)).unwrap();
    let mut warm_base = 0.0_f64;
    let mut warm_buying = 0.0_f64;
    let mut seg_buf = Vec::new();
    for day in [day1, day2] {
        let stamp = SegmentStamp::build(
            "Khit Me Distribution",
            day,
            false,
            1,
            &sig,
            &flags,
            true,
            Some("MMK"),
            100,
            None,
        );
        let totals = try_read_verified_segment(&tmp_dir, &stamp, day, &mut seg_buf)
            .expect("warm segment HIT");
        warm_csv.extend_from_slice(&seg_buf);
        // Ordered per-pair fold exactly like the export HIT path!
        for [base, buying] in &totals.child_amounts {
            warm_base += base;
            warm_buying += buying;
        }
    }
    let warm_total = build_invoice_total_row(
        warm_base,
        warm_buying,
        true,
        Some("MMK"),
        3,
        RoundingMethod::BankersLegacy,
    );
    write_invoice_row_csv_direct(&mut warm_csv, &warm_total, true, &mut scratch).unwrap();

    assert_eq!(warm_csv, cold_csv, "warm segment CSV must match cold DB CSV byte-for-byte!");
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn batched_flags_case_insensitivity_and_fast_site_now_timezone_resolution() {
    let flags = parse_site_profit_flags_from_pairs(
        &[("CURRENCY_PRECISION".into(), Some("3".into()))],
        &[
            ("float_precision".into(), Some("2".into())),
            ("rounding_method".into(), Some("Commercial Rounding".into())),
        ],
    );
    assert_eq!(flags.currency_precision, 3);
    assert_eq!(flags.float_precision, 2);
    assert_eq!(flags.rounding_method, RoundingMethod::Commercial);

    let utc = NaiveDateTime::parse_from_str("2026-11-25 18:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
    let db = utc;
    // Asia/Yangon is +06:30 -> crosses midnight into 2026-11-26 00:30:00!
    let (local_dt, local_date) = resolve_site_now_fast(Some("Asia/Yangon"), utc, db).unwrap();
    assert_eq!(local_date, NaiveDate::from_ymd_opt(2026, 11, 26).unwrap());
    assert_eq!(
        local_dt,
        NaiveDateTime::parse_from_str("2026-11-26 00:30:00", "%Y-%m-%d %H:%M:%S").unwrap()
    );
    // `None` / empty `System Settings.time_zone` MUST default to `Asia/Kolkata` (UTC+05:30)
    // matching `frappe/utils/data.py::get_system_timezone()`!
    let utc_late =
        NaiveDateTime::parse_from_str("2026-12-06 23:47:00", "%Y-%m-%d %H:%M:%S").unwrap();
    for empty_tz in [None, Some(""), Some("   ")] {
        let (ist_dt, ist_date) = resolve_site_now_fast(empty_tz, utc_late, utc_late).unwrap();
        assert_eq!(ist_date, NaiveDate::from_ymd_opt(2026, 12, 7).unwrap());
        assert_eq!(
            ist_dt,
            NaiveDateTime::parse_from_str("2026-12-07 05:17:00", "%Y-%m-%d %H:%M:%S").unwrap()
        );
    }

    // Unknown DST zone returns None so caller falls back to MariaDB CONVERT_TZ.
    assert!(resolve_site_now_fast(Some("America/New_York"), utc, db).is_none());
}

#[test]
fn mariadb_time_text_parsing_multi_batch_day_chunking_and_v4_segment_invalidation() {
    // 1. Regression for #144: MariaDB `COALESCE(posting_time, '00:00:00')` returns VAR_STRING!
    assert_eq!(
        parse_mariadb_time_str("00:00:00"),
        Some(NaiveTime::from_hms_opt(0, 0, 0).unwrap())
    );
    assert_eq!(
        parse_mariadb_time_str("9:05:03"),
        Some(NaiveTime::from_hms_opt(9, 5, 3).unwrap())
    );
    assert_eq!(
        parse_mariadb_time_str("14:22:01.123456"),
        Some(NaiveTime::from_hms_micro_opt(14, 22, 1, 123456).unwrap())
    );
    assert_eq!(
        parse_mariadb_time_str("23:59:59.5"),
        Some(NaiveTime::from_hms_micro_opt(23, 59, 59, 500000).unwrap())
    );
    assert_eq!(parse_mariadb_time_str(""), None);

    // 2. Multi-batch day chunking (> EXPORT_INVOICE_BATCH_SIZE = 400) never truncates invoices!
    assert_eq!(EXPORT_INVOICE_BATCH_SIZE, 400);
    let day_names: Vec<String> = (0..1_076)
        .map(|i| format!("ACC-SINV-2026-{i:06}"))
        .collect();
    let chunks: Vec<&[String]> = day_names.chunks(EXPORT_INVOICE_BATCH_SIZE).collect();
    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].len(), 400);
    assert_eq!(chunks[1].len(), 400);
    assert_eq!(chunks[2].len(), 276);
    let reassembled: Vec<String> = chunks.into_iter().flatten().cloned().collect();
    assert_eq!(reassembled, day_names);

    // 3. Schema version bump (v4, packed `name` order + ordered child amount pairs) automatically
    //    rejects any stale v3 segment persisted without canonical packed ordering or pairs!
    assert_eq!(SEGMENT_SCHEMA_VERSION, 4);
    let tmp_dir = std::env::temp_dir().join(format!("khitmee_seg_v4_{}", generate_uuid_v4()));
    let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let mut v3_stamp = SegmentStamp::build(
        "Khit Me Distribution",
        day,
        false,
        1,
        &RepostSignature::default(),
        &SiteProfitFlags::default(),
        true,
        Some("MMK"),
        100,
        None,
    );
    let v4_stamp = v3_stamp.clone();
    v3_stamp.schema_version = 3;
    let payload = b"row1\r\n";
    let totals = SegmentTotals::from_accumulators(
        1,
        true,
        10.0,
        5.0,
        dec("1"),
        dec("10"),
        dec("5"),
        payload.len() as u64,
        vec![[10.0, 5.0]],
    );
    write_segment_atomic(&tmp_dir, &v3_stamp, &totals, day, payload).unwrap();
    let mut out_buf = Vec::new();
    assert!(try_read_verified_segment(&tmp_dir, &v4_stamp, day, &mut out_buf).is_none());
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn ordered_child_amount_fold_matches_python_sequential_summation() {
    // Python sums child amounts in strict CSV row order across the whole export. Pre-summing
    // per-day loses low-order bits: day1=[1e16], day2=[-1e16, 1] must fold sequentially to 1.0,
    // whereas day-level pre-summing collapses day2 to -1e16 (the `1` is below 1e16's ULP) and
    // the grand total to 0.0 — a bit-for-bit divergence the ordered pairs now prevent.
    let tmp_dir = std::env::temp_dir().join(format!(
        "khitmee_seg_fold_{}",
        generate_uuid_v4()
    ));
    let flags = SiteProfitFlags::default();
    let sig = RepostSignature::default();
    let day1 = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
    let day2 = NaiveDate::from_ymd_opt(2026, 11, 24).unwrap();

    let write_day = |day: NaiveDate, pairs: Vec<[f64; 2]>| {
        let stamp = SegmentStamp::build(
            "Khit Me Distribution",
            day,
            false,
            1,
            &sig,
            &flags,
            true,
            Some("MMK"),
            100,
            None,
        );
        let payload = b"x\r\n";
        let base: f64 = pairs.iter().map(|p| p[0]).sum();
        let buying: f64 = pairs.iter().map(|p| p[1]).sum();
        let totals = SegmentTotals::from_accumulators(
            pairs.len() as u64,
            true,
            base,
            buying,
            dec("1"),
            dec("1"),
            dec("1"),
            payload.len() as u64,
            pairs,
        );
        write_segment_atomic(&tmp_dir, &stamp, &totals, day, payload).unwrap();
    };
    write_day(day1, vec![[1e16, 0.0]]);
    write_day(day2, vec![[-1e16, 0.0], [1.0, 0.0]]);

    // Warm path: ordered per-pair fold across BOTH days in row order!
    let mut seq_total = 0.0_f64;
    let mut seg_buf = Vec::new();
    for day in [day1, day2] {
        let stamp = SegmentStamp::build(
            "Khit Me Distribution",
            day,
            false,
            1,
            &sig,
            &flags,
            true,
            Some("MMK"),
            100,
            None,
        );
        let totals = try_read_verified_segment(&tmp_dir, &stamp, day, &mut seg_buf)
            .expect("warm segment HIT");
        for [base, _buying] in &totals.child_amounts {
            seq_total += base;
        }
    }
    assert_eq!(seq_total, 1.0, "sequential row-order fold must match Python exactly");

    // The buggy day-level pre-sum loses the `1` inside day2 and ends at 0.0 — proving the
    // ordered fold is observably different and required.
    let day1_sum: f64 = [1e16].iter().sum();
    let day2_sum: f64 = [-1e16, 1.0].iter().sum();
    let day_presummed_total = day1_sum + day2_sum;
    assert_eq!(day_presummed_total, 0.0);
    assert_ne!(seq_total, day_presummed_total);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
